//! Switchable piece stacks, lift porting, stack confirmation & automatic take-out runs (D14),
//! automatic base changes (D18 / M2-12 / M2-T06b), stale price invalidation (D11), and
//! permanent `never_exact` ceiling refusal in stacks (M0-T05 rerun, M2-09, M2-10, M2-12).

use crate::bench::{
    BenchService, BenchState, EvaluatedVerdict, MeasureRequest, MeasureSeriesResult,
};
use crate::common::{atomic_write_json, BenchError, BuildUse, RefusalReason, Result, ScratchDir};
use crate::eval_agent::EvalAgent;
use hx_core::{goal_for_new_question, goal_for_work, has_goals, Ledger, WorkGoal};
use hx_judge::{Outcome, PanelTreeInput};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

/// Piece lifecycle state (`02-data-model.md` §10.6, `05-work-lifecycle.md` §6.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PieceState {
    Provisional,
    Confirmed,
    Rider,
    Dropped,
    Released,
}

impl PieceState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Provisional => "provisional",
            Self::Confirmed => "confirmed",
            Self::Rider => "rider",
            Self::Dropped => "dropped",
            Self::Released => "released",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "provisional" => Some(Self::Provisional),
            "confirmed" => Some(Self::Confirmed),
            "rider" => Some(Self::Rider),
            "dropped" => Some(Self::Dropped),
            "released" => Some(Self::Released),
            _ => None,
        }
    }
}

/// One switchable patch piece stored in the ledger (`02-data-model.md` §7 `piece`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PieceEntry {
    pub id: String,
    pub state: PieceState,
    pub question: Option<String>,
    pub patch_hash: String,
    pub switch: String,
    pub value: Option<f64>,
    pub se: Option<f64>,
    pub base: Option<String>,
    pub verdict: Option<String>,
    pub class: String,
    pub sealed_to: Option<String>,
    /// Optional provenance commit/artifact checked against permanent `never_exact` marks (M0-T05).
    #[serde(default)]
    pub source_commit: Option<String>,
    #[serde(default)]
    pub source_artifact: Option<String>,
}

/// Request to register a switchable piece patch into the stack store.
#[derive(Debug, Clone)]
pub struct RegisterPieceRequest {
    pub switch: String,
    pub patch_bytes: Vec<u8>,
    pub state: PieceState,
    pub question: Option<String>,
    pub value: Option<f64>,
    pub se: Option<f64>,
    pub base: Option<String>,
    pub verdict: Option<String>,
    pub class: String,
    pub sealed_to: Option<String>,
    pub source_commit: Option<String>,
    pub source_artifact: Option<String>,
}

/// Request to port an `open` lift patch onto our private champion stack (M2-09 / M2-T05).
#[derive(Debug, Clone)]
pub struct LiftPortRequest {
    pub lift_question_id: String,
    pub public_item_id: String,
    pub switch: String,
    pub patch_bytes: Vec<u8>,
    pub source_commit: Option<String>,
    pub source_artifact: Option<String>,
    pub champion_commit: String,
    pub champion_artifact: String,
    pub champion_base_id: String,
    pub evaluator_id: String,
}

/// Outcome of porting an `open` lift patch onto our private champion stack.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum LiftPortOutcome {
    /// Refused because the commit/artifact is permanently marked `never_exact` (M0-T05).
    RefusedCeiling { detail: String },
    /// Patch applied cleanly, built & checked, and measured as `private` at priority 3.
    Measured {
        ported_commit: String,
        series_id: String,
        verdict: Box<EvaluatedVerdict>,
        piece_id: Option<String>,
    },
    /// Patch conflicted or failed exactness on our champion -> filed a `build` question instead of dropping!
    ConflictFiledBuild {
        build_question_id: String,
        reason: String,
    },
}

/// Result of one automatic single-piece take-out run (`04-measuring-service.md` §11).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TakeoutResult {
    pub piece_id: String,
    pub switch: String,
    pub series_id: String,
    pub outcome: Outcome,
    pub mean: f64,
    pub se: f64,
    pub action_taken: TakeoutAction,
    pub closure_id: Option<String>,
}

/// Action taken on a piece after its take-out series.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TakeoutAction {
    /// Verdict `worse`: piece hurts the stack -> dropped (and closure recorded).
    DroppedWorse,
    /// Verdict `stopped` or `level`: removed from this stack, kept `provisional`.
    RemovedToProvisional,
    /// Verdict `accepted` or `unresolved` (positive/unclear): kept in stack.
    Kept,
}

/// Outcome of a full stack confirmation race (D14, M2-10).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StackConfirmReport {
    pub base_id: String,
    pub base_commit: String,
    pub stack_commit: String,
    pub stack_artifact: String,
    pub included_pieces: Vec<String>,
    pub conflicting_pieces: Vec<String>,
    pub sum_of_parts: f64,
    pub stack_mean: f64,
    pub stack_se: f64,
    pub stack_outcome: Outcome,
    pub under_half_sum: bool,
    pub takeouts: Vec<TakeoutResult>,
    pub promoted_base_id: Option<String>,
    pub verdict_id: String,
}

/// Specification of a newly arrived better public tree for D18 automatic base change (M2-12 / M2-T06b).
#[derive(Debug, Clone)]
pub struct NewPublicBaseSpec {
    pub public_commit: String,
    pub lineage: String,
    pub evaluator_id: String,
    /// Required when `lineage` differs from the current base's lineage (`04-measuring-service.md` §13).
    pub calibration_panel: Vec<PanelTreeInput>,
    pub s_official: f64,
}

/// Per-piece porting result during an automatic base change.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BasePortPieceOutcome {
    pub piece_id: String,
    pub switch: String,
    pub ported: bool,
    pub reason: String,
    pub build_question_id: Option<String>,
}

/// Complete report of an automatic D18 base change (M2-12 / M2-T06b).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaseChangeReport {
    pub previous_base_id: Option<String>,
    pub new_public_base_id: String,
    pub new_champion_base_id: String,
    pub new_champion_commit: String,
    pub lineage_changed: bool,
    pub calibration_id: Option<String>,
    pub ported_pieces: Vec<BasePortPieceOutcome>,
    pub stack_confirmation: Option<StackConfirmReport>,
    pub stale_price_ids: Vec<String>,
    pub standing_counter_jobs: Vec<String>,
    pub account_question_id: String,
}

/// Stack and base-change manager coordinating git patch application, `BenchService`,
/// `EvalAgent`, and `hx_core::Ledger`.
pub struct StackManager {
    repo_dir: PathBuf,
}

impl StackManager {
    pub fn new(repo_dir: impl Into<PathBuf>) -> Self {
        Self {
            repo_dir: repo_dir.into(),
        }
    }

    pub fn repo_dir(&self) -> &Path {
        &self.repo_dir
    }

    /// Generate a unified git diff (`git diff base..commit`) for a piece patch.
    pub fn diff_between_commits(&self, base_commit: &str, head_commit: &str) -> Result<Vec<u8>> {
        let out = run_git(&self.repo_dir, &["diff", base_commit, head_commit])?;
        Ok(out.into_bytes())
    }

    /// Strictly refuse any `never_exact` (`ceiling`) commit or artifact as a stack member (M0-T05).
    pub fn enforce_not_ceiling(
        bench: &BenchService,
        commit: Option<&str>,
        artifact: Option<&str>,
    ) -> Result<()> {
        if bench.check_not_marked_ceiling(commit, artifact).is_err() {
            return Err(BenchError::Refused(format!(
                "{}: ceiling/never_exact commit or artifact cannot enter a stack",
                RefusalReason::MarkedCeiling.as_str()
            )));
        }
        Ok(())
    }

    /// Register a switchable piece patch in the ledger (`piece.changed`), enforcing M0-T05
    /// `never_exact` refusal before storing anything.
    pub fn register_piece(
        &self,
        bench: &mut BenchService,
        req: RegisterPieceRequest,
    ) -> Result<PieceEntry> {
        Self::enforce_not_ceiling(
            bench,
            req.source_commit.as_deref(),
            req.source_artifact.as_deref(),
        )?;
        if req.switch.trim().is_empty() {
            return Err(BenchError::Refused(
                "piece requires a non-empty switch name".to_string(),
            ));
        }

        let patch_hash = bench.ledger().store_blob(&req.patch_bytes)?;
        let piece_id = bench.ledger().next_id("p")?;

        let mut ev = json!({
            "id": piece_id,
            "state": req.state.as_str(),
            "patch": patch_hash,
            "switch": req.switch,
            "class": req.class,
        });
        if let Some(ref q) = req.question {
            ev["question"] = json!(q);
        }
        if let Some(v) = req.value {
            ev["value"] = json!(v);
        }
        if let Some(se) = req.se {
            ev["se"] = json!(se);
        }
        if let Some(ref b) = req.base {
            ev["base"] = json!(b);
        }
        if let Some(ref vd) = req.verdict {
            ev["verdict"] = json!(vd);
        }
        if let Some(ref st) = req.sealed_to {
            ev["sealed_to"] = json!(st);
        }
        if let Some(ref sc) = req.source_commit {
            ev["source_commit"] = json!(sc);
        }
        if let Some(ref sa) = req.source_artifact {
            ev["source_artifact"] = json!(sa);
        }
        bench.ledger_mut().append("piece.changed", "bench", ev)?;

        Ok(PieceEntry {
            id: piece_id,
            state: req.state,
            question: req.question,
            patch_hash,
            switch: req.switch,
            value: req.value,
            se: req.se,
            base: req.base,
            verdict: req.verdict,
            class: req.class,
            sealed_to: req.sealed_to,
            source_commit: req.source_commit,
            source_artifact: req.source_artifact,
        })
    }

    /// Load all active stack pieces (`provisional` or `confirmed`) from the ledger, ordered by `id`,
    /// hydrating `source_commit` and `source_artifact` so `enforce_not_ceiling` holds across reloads.
    pub fn load_active_pieces(ledger: &Ledger) -> Result<Vec<PieceEntry>> {
        // Hydrate persisted source provenance from `piece.changed` events first.
        let mut event_sources: BTreeMap<String, (Option<String>, Option<String>)> = BTreeMap::new();
        for ev in ledger.all_events()? {
            if ev.event_type == "piece.changed" {
                if let Some(id) = ev.data.get("id").and_then(|v| v.as_str()) {
                    let entry = event_sources.entry(id.to_string()).or_insert((None, None));
                    if let Some(sc) = ev.data.get("source_commit").and_then(|v| v.as_str()) {
                        if !sc.is_empty() {
                            entry.0 = Some(sc.to_string());
                        }
                    }
                    if let Some(sa) = ev.data.get("source_artifact").and_then(|v| v.as_str()) {
                        if !sa.is_empty() {
                            entry.1 = Some(sa.to_string());
                        }
                    }
                }
            }
        }

        let mut stmt = ledger
            .connection()
            .prepare(
                "SELECT id, state, question, patch_hash, switch, value, se, base, verdict, class, sealed_to \
                 FROM piece WHERE state IN ('provisional', 'confirmed') ORDER BY id ASC",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

        let rows = stmt
            .query_map([], |r| {
                let state_str: String = r.get(1)?;
                Ok(PieceEntry {
                    id: r.get(0)?,
                    state: PieceState::parse(&state_str).unwrap_or(PieceState::Provisional),
                    question: r.get(2)?,
                    patch_hash: r.get(3)?,
                    switch: r.get(4)?,
                    value: r.get(5)?,
                    se: r.get(6)?,
                    base: r.get(7)?,
                    verdict: r.get(8)?,
                    class: r.get(9)?,
                    sealed_to: r.get(10)?,
                    source_commit: None,
                    source_artifact: None,
                })
            })
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

        let mut out = Vec::new();
        for row in rows {
            let mut piece = row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            if let Some((sc, sa)) = event_sources.get(&piece.id) {
                piece.source_commit = sc.clone();
                piece.source_artifact = sa.clone();
            }
            // Fall back to verdict -> series -> artifact provenance in SQLite.
            if (piece.source_commit.is_none() || piece.source_artifact.is_none())
                && piece.verdict.is_some()
            {
                if let Some(ref vid) = piece.verdict {
                    let prov: Option<(String, String)> = ledger
                        .connection()
                        .query_row(
                            "SELECT a.commit_hash, s.artifact \
                             FROM verdict v \
                             JOIN series s ON v.series = s.id \
                             JOIN artifact a ON s.artifact = a.hash \
                             WHERE v.id = ?1",
                            [vid],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()
                        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
                    if let Some((commit_h, art_h)) = prov {
                        if piece.source_commit.is_none() {
                            piece.source_commit = Some(commit_h);
                        }
                        if piece.source_artifact.is_none() {
                            piece.source_artifact = Some(art_h);
                        }
                    }
                }
            }
            out.push(piece);
        }
        Ok(out)
    }

    /// Port an `open` lift patch onto our private champion stack (M2-09 / M2-T05):
    /// - Strictly refuses any `never_exact` (ceiling) commit/artifact.
    /// - If the patch applies cleanly onto `champion_commit`: builds, checks exactness,
    ///   and measures as `private` at priority 3 (lift priority).
    /// - If the patch conflicts or fails build/exactness: automatically files a `private` `build`
    ///   question (`origin = "scheduler"`) instead of dropping the piece!
    pub fn port_lift_patch(
        &self,
        bench: &mut BenchService,
        eval_agent: &EvalAgent,
        req: LiftPortRequest,
    ) -> Result<LiftPortOutcome> {
        if Self::enforce_not_ceiling(
            bench,
            req.source_commit.as_deref(),
            req.source_artifact.as_deref(),
        )
        .is_err()
        {
            return Ok(LiftPortOutcome::RefusedCeiling {
                detail: "marked_ceiling: lift patch comes from a never_exact commit or artifact"
                    .to_string(),
            });
        }

        // Try applying patch cleanly onto champion_commit in a scratch git worktree.
        let ported_commit = match self.apply_patches_to_new_commit(
            &req.champion_commit,
            std::slice::from_ref(&req.patch_bytes),
            &format!("port lift {} ({})", req.public_item_id, req.switch),
        ) {
            Ok(commit) => commit,
            Err(conflict_reason) => {
                let build_qid = file_port_conflict_build_question(
                    bench.ledger_mut(),
                    &req.switch,
                    &req.public_item_id,
                    &req.champion_base_id,
                    &conflict_reason,
                    Some(&req.lift_question_id),
                )?;
                return Ok(LiftPortOutcome::ConflictFiledBuild {
                    build_question_id: build_qid,
                    reason: conflict_reason,
                });
            }
        };

        // Measure on our private champion at lift priority 3 (04 §4.1, 05 §3.1 rule 1).
        let measure_req = MeasureRequest {
            commit_hash: ported_commit.clone(),
            base_commit: req.champion_commit.clone(),
            base_artifact: req.champion_artifact.clone(),
            base_expected_path: None,
            use_kind: BuildUse::Candidate,
            priority: 3,
            evaluator_id: req.evaluator_id.clone(),
            switch: Some(req.switch.clone()),
            force_check: false,
            removes: None,
            blind_spot: None,
            trace_counter: None,
            question: Some(req.lift_question_id.clone()),
            leg: None,
            device_file: None,
            foreign_pid_file: None,
            poll_interval_ms: 10,
        };

        match bench.measure_to_verdict(measure_req, eval_agent)? {
            MeasureSeriesResult::Refused { reason, detail, .. } => {
                // Build or exactness failed after porting onto our champion -> file a build question!
                let why = format!("ported lift failed {}: {}", reason.as_str(), detail);
                let build_qid = file_port_conflict_build_question(
                    bench.ledger_mut(),
                    &req.switch,
                    &req.public_item_id,
                    &req.champion_base_id,
                    &why,
                    Some(&req.lift_question_id),
                )?;
                Ok(LiftPortOutcome::ConflictFiledBuild {
                    build_question_id: build_qid,
                    reason: why,
                })
            }
            MeasureSeriesResult::Candidate {
                series_id,
                artifact,
                final_verdict,
                ..
            } => {
                let outcome = final_verdict.verdict.outcome;
                let mean = final_verdict.verdict.mean.unwrap_or(0.0);
                let se = final_verdict.verdict.se.unwrap_or(0.0);

                // Piece becomes `private` once ported onto our stack (05 §6.1, D35).
                let piece_id = match outcome {
                    Outcome::Accepted => Some(
                        self.register_piece(
                            bench,
                            RegisterPieceRequest {
                                switch: req.switch.clone(),
                                patch_bytes: req.patch_bytes.clone(),
                                state: PieceState::Provisional,
                                question: Some(req.lift_question_id.clone()),
                                value: Some(mean),
                                se: Some(se),
                                base: Some(req.champion_base_id.clone()),
                                verdict: Some(final_verdict.id.clone()),
                                class: "private".to_string(),
                                sealed_to: None,
                                source_commit: Some(ported_commit.clone()),
                                source_artifact: Some(artifact),
                            },
                        )?
                        .id,
                    ),
                    Outcome::Unresolved if mean > 0.0 => Some(
                        self.register_piece(
                            bench,
                            RegisterPieceRequest {
                                switch: req.switch.clone(),
                                patch_bytes: req.patch_bytes.clone(),
                                state: PieceState::Provisional,
                                question: Some(req.lift_question_id.clone()),
                                value: Some(mean),
                                se: Some(se),
                                base: Some(req.champion_base_id.clone()),
                                verdict: Some(final_verdict.id.clone()),
                                class: "private".to_string(),
                                sealed_to: None,
                                source_commit: Some(ported_commit.clone()),
                                source_artifact: Some(artifact),
                            },
                        )?
                        .id,
                    ),
                    Outcome::Rider => Some(
                        self.register_piece(
                            bench,
                            RegisterPieceRequest {
                                switch: req.switch.clone(),
                                patch_bytes: req.patch_bytes.clone(),
                                state: PieceState::Rider,
                                question: Some(req.lift_question_id.clone()),
                                value: Some(mean),
                                se: Some(se),
                                base: Some(req.champion_base_id.clone()),
                                verdict: Some(final_verdict.id.clone()),
                                class: "private".to_string(),
                                sealed_to: None,
                                source_commit: Some(ported_commit.clone()),
                                source_artifact: Some(artifact),
                            },
                        )?
                        .id,
                    ),
                    Outcome::Level | Outcome::Worse => {
                        // Spec 05 §2.5: on `level` or `worse`, record a closure for this ported
                        // public piece on our champion base before closing the lift question.
                        let cid = bench.ledger().next_id("c")?;
                        bench.ledger_mut().append(
                            "claim.added",
                            "runner",
                            json!({
                                "id": cid,
                                "kind": "closure",
                                "statement": format!(
                                    "Ported public piece {} ({}) measured {} on base {} ({mean:+.3})",
                                    req.public_item_id,
                                    req.switch,
                                    outcome.as_str(),
                                    req.champion_base_id
                                ),
                                "origin": "derived",
                                "evidence": [final_verdict.id],
                                "class": "private",
                                "base": req.champion_base_id,
                                "scope": format!(
                                    "lift {} switch {} on base {}",
                                    req.public_item_id, req.switch, req.champion_base_id
                                ),
                                "form": format!(
                                    "public item {} switch {}",
                                    req.public_item_id, req.switch
                                ),
                                "reason": format!(
                                    "verdict {} ({}, {mean:+.3})",
                                    final_verdict.id,
                                    outcome.as_str()
                                ),
                                "depends_on": [],
                                "verdict": final_verdict.id,
                            }),
                        )?;
                        None
                    }
                    _ => None,
                };

                // Close the lift question on first verdict (`05-work-lifecycle.md` §2.5).
                let answer = if matches!(outcome, Outcome::Stopped | Outcome::Unresolved) {
                    "partial"
                } else {
                    "decisive"
                };
                bench.ledger_mut().append(
                    "question.changed",
                    "runner",
                    json!({
                        "id": req.lift_question_id,
                        "state": "closed",
                        "answer": answer,
                        "reason": final_verdict.id,
                    }),
                )?;

                Ok(LiftPortOutcome::Measured {
                    ported_commit,
                    series_id,
                    verdict: final_verdict,
                    piece_id,
                })
            }
            MeasureSeriesResult::Voided { reason, .. } => Err(BenchError::InvalidJob(format!(
                "lift measurement voided: {reason}"
            ))),
            other => Err(BenchError::InvalidJob(format!(
                "unexpected lift measurement result: {other:?}"
            ))),
        }
    }

    /// Confirm a stack of switchable pieces against `base_commit` on fresh jobs (D14, M2-10):
    /// 1. Refuses any `never_exact` (ceiling) commit/artifact among pieces (M0-T05).
    /// 2. Applies all clean pieces into one tree, racing whole against `base_commit` at priority 2.
    /// 3. If the stack reads **under half the sum of its parts**, runs automatic single-piece
    ///    take-outs (stack-without-piece as control, full stack as third arm) to isolate
    ///    cancelling or negative pieces (`04-measuring-service.md` §11).
    /// 4. If `accepted`, promotes the stack to the new private champion base (`base.changed`)
    ///    and marks its pieces `confirmed`.
    #[allow(clippy::too_many_arguments)]
    pub fn confirm_stack(
        &self,
        bench: &mut BenchService,
        eval_agent: &EvalAgent,
        base_id: &str,
        base_commit: &str,
        base_artifact: &str,
        lineage: &str,
        evaluator_id: &str,
        pieces: &[PieceEntry],
    ) -> Result<StackConfirmReport> {
        let goal = goal_of_pieces(bench.ledger(), pieces)?;
        measured_for(bench, goal, |bench| {
            self.confirm_stack_for_goal(
                bench,
                eval_agent,
                base_id,
                base_commit,
                base_artifact,
                lineage,
                evaluator_id,
                pieces,
            )
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn confirm_stack_for_goal(
        &self,
        bench: &mut BenchService,
        eval_agent: &EvalAgent,
        base_id: &str,
        base_commit: &str,
        base_artifact: &str,
        lineage: &str,
        evaluator_id: &str,
        pieces: &[PieceEntry],
    ) -> Result<StackConfirmReport> {
        if pieces.is_empty() {
            return Err(BenchError::Refused(
                "cannot confirm an empty stack".to_string(),
            ));
        }

        // Strict M0-T05 ceiling refusal before touching git or the evaluator.
        for p in pieces {
            Self::enforce_not_ceiling(
                bench,
                p.source_commit.as_deref(),
                p.source_artifact.as_deref(),
            )?;
        }

        // Load patch bytes from blob store and apply cleanly one by one cumulatively onto
        // `base_commit` so pure-EOF hunk validation always anchors against `base_commit`'s EOF.
        let mut applied_pieces: Vec<(PieceEntry, Vec<u8>)> = Vec::new();
        let mut conflicting_pieces = Vec::new();
        let mut current_commit = base_commit.to_string();

        for piece in pieces {
            let patch_bytes = bench.ledger().read_blob(&piece.patch_hash)?;
            let mut candidate_patches: Vec<Vec<u8>> =
                applied_pieces.iter().map(|(_, b)| b.clone()).collect();
            candidate_patches.push(patch_bytes.clone());
            match self.apply_patches_to_new_commit(
                base_commit,
                &candidate_patches,
                &format!("stack include {} ({})", piece.id, piece.switch),
            ) {
                Ok(next_commit) => {
                    current_commit = next_commit;
                    applied_pieces.push((piece.clone(), patch_bytes));
                }
                Err(_) => {
                    conflicting_pieces.push(piece.id.clone());
                }
            }
        }

        if applied_pieces.is_empty() {
            return Err(BenchError::Refused(
                "no pieces applied cleanly onto base".to_string(),
            ));
        }

        let stack_commit = current_commit;
        let sum_of_parts: f64 = applied_pieces.iter().filter_map(|(p, _)| p.value).sum();

        // Race full stack against confirmed base on fresh jobs at priority 2 (D14).
        let stack_req = MeasureRequest {
            commit_hash: stack_commit.clone(),
            base_commit: base_commit.to_string(),
            base_artifact: base_artifact.to_string(),
            base_expected_path: None,
            use_kind: BuildUse::Stack,
            priority: 2,
            evaluator_id: evaluator_id.to_string(),
            switch: None,
            force_check: false,
            removes: None,
            blind_spot: None,
            trace_counter: None,
            question: None,
            leg: None,
            device_file: None,
            foreign_pid_file: None,
            poll_interval_ms: 10,
        };

        let (stack_artifact, final_verdict) =
            match bench.measure_to_verdict(stack_req, eval_agent)? {
                MeasureSeriesResult::Candidate {
                    artifact,
                    final_verdict,
                    ..
                } => (artifact, *final_verdict),
                MeasureSeriesResult::Refused { reason, detail, .. } => {
                    return Err(BenchError::Refused(format!(
                        "stack refused ({}): {}",
                        reason.as_str(),
                        detail
                    )));
                }
                MeasureSeriesResult::Voided { reason, .. } => {
                    return Err(BenchError::InvalidJob(format!(
                        "stack confirmation voided: {reason}"
                    )));
                }
                other => {
                    return Err(BenchError::InvalidJob(format!(
                        "unexpected stack measurement result: {other:?}"
                    )));
                }
            };

        let stack_mean = final_verdict.verdict.mean.unwrap_or(0.0);
        let stack_se = final_verdict.verdict.se.unwrap_or(0.0);
        let stack_outcome = final_verdict.verdict.outcome;

        // D14: if stack reads under half the sum of its parts (with sum_of_parts > 0 and >= 2 pieces),
        // run automatic single-piece take-outs to isolate cancelling/negative pieces!
        let under_half_sum =
            applied_pieces.len() >= 2 && sum_of_parts > 0.0 && stack_mean < 0.5 * sum_of_parts;
        let mut takeouts = Vec::new();
        let mut dropped_ids: BTreeSet<String> = BTreeSet::new();
        let mut takeout_failed = false;

        if under_half_sum {
            for idx in 0..applied_pieces.len() {
                let (target_piece, _) = &applied_pieces[idx];
                // Build control tree: stack WITHOUT `target_piece`.
                let others: Vec<Vec<u8>> = applied_pieces
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| *i != idx)
                    .map(|(_, (_, bytes))| bytes.clone())
                    .collect();

                let without_commit = self
                    .apply_patches_to_new_commit(
                        base_commit,
                        &others,
                        &format!(
                            "takeout control without {} ({})",
                            target_piece.id, target_piece.switch
                        ),
                    )
                    .map_err(|e| {
                        BenchError::Git(format!("failed to build takeout control: {e}"))
                    })?;

                // Build, pin, check, and upload the stack-without-piece artifact WITHOUT emitting
                // a spurious `base.changed` event (keeps `latest_base()` and prices untouched).
                let build_ctrl_req = MeasureRequest {
                    commit_hash: without_commit.clone(),
                    base_commit: base_commit.to_string(),
                    base_artifact: base_artifact.to_string(),
                    base_expected_path: None,
                    use_kind: BuildUse::Stack,
                    priority: 2,
                    evaluator_id: evaluator_id.to_string(),
                    switch: None,
                    force_check: false,
                    removes: None,
                    blind_spot: None,
                    trace_counter: None,
                    question: target_piece.question.clone(),
                    leg: None,
                    device_file: None,
                    foreign_pid_file: None,
                    poll_interval_ms: 10,
                };
                let ctrl_job = bench.submit_measure(build_ctrl_req)?;
                let ctrl_ready = bench.build_and_check_job(&ctrl_job.id, eval_agent)?;
                if ctrl_ready.state != crate::common::JobState::Ready {
                    return Err(BenchError::Refused(format!(
                        "takeout control build for {} failed ({:?})",
                        target_piece.id, ctrl_ready.refusal
                    )));
                }
                let without_art_hash = bench
                    .state()
                    .series
                    .get(&ctrl_ready.series)
                    .and_then(|s| s.artifact.clone())
                    .ok_or_else(|| {
                        BenchError::InvalidJob("takeout control produced no artifact".to_string())
                    })?;
                let without_expected_path = bench
                    .state()
                    .artifacts
                    .get(&without_art_hash)
                    .and_then(|a| a.expected_path.clone());
                // Remove check-only takeout control job so `advance_evaluator_jobs` never
                // dispatches it as a leaked priority-2 timed job.
                let ctrl_job_id = ctrl_ready.id.clone();
                sync_bench_state(bench, &self.repo_dir, |st| {
                    st.jobs.remove(&ctrl_job_id);
                })?;

                // Race FULL stack (third arm) against stack-without-piece (`base_artifact`) at priority 2!
                let to_req = MeasureRequest {
                    commit_hash: stack_commit.clone(),
                    base_commit: base_commit.to_string(),
                    base_artifact: without_art_hash,
                    base_expected_path: without_expected_path,
                    use_kind: BuildUse::Stack,
                    priority: 2,
                    evaluator_id: evaluator_id.to_string(),
                    switch: None,
                    force_check: false,
                    removes: None,
                    blind_spot: None,
                    trace_counter: None,
                    question: target_piece.question.clone(),
                    leg: None,
                    device_file: None,
                    foreign_pid_file: None,
                    poll_interval_ms: 10,
                };

                match bench.measure_to_verdict(to_req, eval_agent)? {
                    MeasureSeriesResult::Candidate {
                        series_id,
                        final_verdict: to_v,
                        ..
                    } => {
                        let to_outcome = to_v.verdict.outcome;
                        let to_mean = to_v.verdict.mean.unwrap_or(0.0);
                        let to_se = to_v.verdict.se.unwrap_or(0.0);

                        let (action_taken, closure_id) = match to_outcome {
                            Outcome::Worse => {
                                dropped_ids.insert(target_piece.id.clone());
                                bench.ledger_mut().append(
                                    "piece.changed",
                                    "bench",
                                    json!({
                                        "id": target_piece.id,
                                        "state": "dropped",
                                        "value": to_mean,
                                        "se": to_se,
                                        "base": base_id,
                                        "verdict": to_v.id,
                                    }),
                                )?;
                                // Write closure "inside this stack, on this base" (04 §11, D9).
                                let cid = bench.ledger().next_id("c")?;
                                bench.ledger_mut().append(
                                    "claim.added",
                                    "runner",
                                    json!({
                                        "id": cid,
                                        "kind": "closure",
                                        "statement": format!(
                                            "Piece {} ({}) hurts the stack on base {base_id} (take-out mean {to_mean:+.3})",
                                            target_piece.id, target_piece.switch
                                        ),
                                        "origin": "derived",
                                        "evidence": [to_v.id],
                                        "class": "private",
                                        "base": base_id,
                                        "scope": format!("inside this stack, on base {base_id}"),
                                        "form": format!("piece {} switch {}", target_piece.id, target_piece.switch),
                                        "reason": format!("take-out verdict {} worse ({to_mean:+.3})", to_v.id),
                                        "depends_on": [],
                                        "verdict": to_v.id,
                                    }),
                                )?;
                                (TakeoutAction::DroppedWorse, Some(cid))
                            }
                            Outcome::Stopped | Outcome::Level => {
                                dropped_ids.insert(target_piece.id.clone());
                                bench.ledger_mut().append(
                                    "piece.changed",
                                    "bench",
                                    json!({
                                        "id": target_piece.id,
                                        "state": "provisional",
                                        "base": base_id,
                                        "verdict": to_v.id,
                                    }),
                                )?;
                                (TakeoutAction::RemovedToProvisional, None)
                            }
                            _ => (TakeoutAction::Kept, None),
                        };

                        takeouts.push(TakeoutResult {
                            piece_id: target_piece.id.clone(),
                            switch: target_piece.switch.clone(),
                            series_id,
                            outcome: to_outcome,
                            mean: to_mean,
                            se: to_se,
                            action_taken,
                            closure_id,
                        });
                    }
                    MeasureSeriesResult::Refused { .. }
                    | MeasureSeriesResult::Voided { .. }
                    | MeasureSeriesResult::Ceiling { .. }
                    | MeasureSeriesResult::Trace { .. } => {
                        // Any Refused/Voided take-out MUST block promotion of this stack!
                        takeout_failed = true;
                    }
                }
            }
        }

        // Promote to new private base ONLY when stack is `accepted`, no take-out failed,
        // and no piece was dropped by take-outs.
        let promoted_base_id =
            if stack_outcome == Outcome::Accepted && !takeout_failed && dropped_ids.is_empty() {
                let new_base_id = bench.ledger().next_id("b")?;
                let piece_ids: Vec<String> =
                    applied_pieces.iter().map(|(p, _)| p.id.clone()).collect();
                bench.ledger_mut().append(
                    "base.changed",
                    "bench",
                    json!({
                        "id": new_base_id,
                        "commit": stack_commit,
                        "artifact": stack_artifact,
                        "origin": "ours",
                        "lineage": lineage,
                        "parent": base_id,
                        "pieces": piece_ids,
                        "verdict": final_verdict.id,
                        "class": "private",
                    }),
                )?;
                for (p, _) in &applied_pieces {
                    bench.ledger_mut().append(
                        "piece.changed",
                        "bench",
                        json!({
                            "id": p.id,
                            "state": "confirmed",
                            "base": new_base_id,
                            "verdict": final_verdict.id,
                        }),
                    )?;
                }
                // Sync BenchService state so `bench.state().base_ids` sees the newly promoted base
                // immediately (ensuring standing counters and subsequent series record into ledger).
                let sc = stack_commit.clone();
                let nbid = new_base_id.clone();
                sync_bench_state(bench, &self.repo_dir, |st| {
                    st.base_ids.insert(sc, nbid);
                })?;
                Some(new_base_id)
            } else {
                None
            };

        Ok(StackConfirmReport {
            base_id: base_id.to_string(),
            base_commit: base_commit.to_string(),
            stack_commit,
            stack_artifact,
            included_pieces: applied_pieces.iter().map(|(p, _)| p.id.clone()).collect(),
            conflicting_pieces,
            sum_of_parts,
            stack_mean,
            stack_se,
            stack_outcome,
            under_half_sum,
            takeouts,
            promoted_base_id,
            verdict_id: final_verdict.id,
        })
    }

    /// Automatic base change workflow (D18 / M2-12 / M2-T06b, `05-work-lifecycle.md` §6.3):
    /// 1. If `spec.lineage` differs from current base's lineage -> run calibration panel in full FIRST.
    /// 2. Prepare the new public base commit.
    /// 3. Port the active private stack patch by patch with exactness checks (conflicts -> `build` question).
    /// 4. Measure ported stack WHOLE on the new base (single pieces via take-outs only if it disappoints).
    /// 5. Mark ALL prices `stale` (D11), emitting explicit `claim.changed` events.
    /// 6. Run the pack's standing counters on the new base.
    /// 7. Queue one `account` question (`origin = "scheduler"`) on the new base's stored trials
    ///    BEFORE any `build` leg can start (Rule 2)!
    pub fn absorb_base_change(
        &self,
        bench: &mut BenchService,
        eval_agent: &EvalAgent,
        spec: NewPublicBaseSpec,
    ) -> Result<BaseChangeReport> {
        // Settled before anything is written: a stack of two goals would stop half way.
        let pieces = Self::load_active_pieces(bench.ledger())?;
        let goal = match goal_of_pieces(bench.ledger(), &pieces)? {
            Some(goal) => Some(goal),
            None => goal_for_new_question(bench.ledger(), None)?,
        };
        measured_for(bench, goal, |bench| {
            self.absorb_base_change_for_goal(bench, eval_agent, spec, pieces)
        })
    }

    fn absorb_base_change_for_goal(
        &self,
        bench: &mut BenchService,
        eval_agent: &EvalAgent,
        spec: NewPublicBaseSpec,
        active_pieces: Vec<PieceEntry>,
    ) -> Result<BaseChangeReport> {
        let prev_base = bench.ledger().latest_base()?;
        let previous_base_id = prev_base.as_ref().map(|b| b.0.clone());
        let previous_lineage = prev_base.as_ref().map(|b| b.3.clone());
        let lineage_changed = previous_lineage
            .as_deref()
            .is_some_and(|prev| prev != spec.lineage);

        // Step 1: If lineage differs, run full calibration panel FIRST (`05 §6.3` step 1, `04 §13`).
        let calibration_id = if lineage_changed {
            if spec.calibration_panel.len() < 2 {
                return Err(BenchError::Refused(format!(
                    "lineage changed to '{}' without >= 2 calibration panel trees (D23)",
                    spec.lineage
                )));
            }
            let (cal_id, _) = bench.calibrate_lineage(
                &spec.lineage,
                &spec.evaluator_id,
                &spec.calibration_panel,
                spec.s_official,
                None,
            )?;
            Some(cal_id)
        } else {
            None
        };

        // Record the new public base artifact & `base.changed`.
        let new_pub_art =
            bench.prepare_base_with_lineage(&spec.public_commit, &spec.lineage, eval_agent)?;
        let new_public_base_id = bench
            .state()
            .base_ids
            .get(&spec.public_commit)
            .cloned()
            .or_else(|| bench.ledger().latest_base().ok().flatten().map(|b| b.0))
            .ok_or_else(|| BenchError::InvalidJob("failed to resolve new public base id".into()))?;

        // Step 2: Port stack patch by patch onto new public base with exactness checks.
        let mut ported_outcomes = Vec::new();
        let mut ported_pieces = Vec::new();

        for piece in &active_pieces {
            // M0-T05 check.
            if Self::enforce_not_ceiling(
                bench,
                piece.source_commit.as_deref(),
                piece.source_artifact.as_deref(),
            )
            .is_err()
            {
                ported_outcomes.push(BasePortPieceOutcome {
                    piece_id: piece.id.clone(),
                    switch: piece.switch.clone(),
                    ported: false,
                    reason: "marked_ceiling".to_string(),
                    build_question_id: None,
                });
                continue;
            }

            let patch_bytes = bench.ledger().read_blob(&piece.patch_hash)?;
            match self.apply_patches_to_new_commit(
                &spec.public_commit,
                std::slice::from_ref(&patch_bytes),
                &format!(
                    "port {} ({}) onto {}",
                    piece.id, piece.switch, new_public_base_id
                ),
            ) {
                Ok(ported_single_commit) => {
                    // Check exactness (including switch-off equals base) via BenchService gate.
                    let check_req = MeasureRequest {
                        commit_hash: ported_single_commit,
                        base_commit: spec.public_commit.clone(),
                        base_artifact: new_pub_art.hash.clone(),
                        base_expected_path: new_pub_art.expected_path.clone(),
                        use_kind: BuildUse::Candidate,
                        priority: 2,
                        evaluator_id: spec.evaluator_id.clone(),
                        switch: Some(piece.switch.clone()),
                        force_check: false,
                        removes: None,
                        blind_spot: None,
                        trace_counter: None,
                        question: piece.question.clone(),
                        leg: None,
                        device_file: None,
                        foreign_pid_file: None,
                        poll_interval_ms: 10,
                    };
                    let job = bench.submit_measure(check_req)?;
                    let checked = if job.state == crate::common::JobState::Refused {
                        job
                    } else {
                        bench.build_and_check_job(&job.id, eval_agent)?
                    };

                    if checked.state == crate::common::JobState::Ready {
                        // Remove check-only port verification job so it never leaks as a
                        // priority-2 `Ready` timed job into `advance_evaluator_jobs`.
                        let checked_job_id = checked.id.clone();
                        sync_bench_state(bench, &self.repo_dir, |st| {
                            st.jobs.remove(&checked_job_id);
                        })?;
                        ported_pieces.push(piece.clone());
                        ported_outcomes.push(BasePortPieceOutcome {
                            piece_id: piece.id.clone(),
                            switch: piece.switch.clone(),
                            ported: true,
                            reason: "clean_and_exact".to_string(),
                            build_question_id: None,
                        });
                    } else {
                        let why = format!(
                            "ported piece failed {:?}: {}",
                            checked.refusal,
                            checked.detail.unwrap_or_default()
                        );
                        let bq = file_port_conflict_build_question(
                            bench.ledger_mut(),
                            &piece.switch,
                            &piece.id,
                            &new_public_base_id,
                            &why,
                            piece.question.as_deref(),
                        )?;
                        ported_outcomes.push(BasePortPieceOutcome {
                            piece_id: piece.id.clone(),
                            switch: piece.switch.clone(),
                            ported: false,
                            reason: why,
                            build_question_id: Some(bq),
                        });
                    }
                }
                Err(conflict_msg) => {
                    let bq = file_port_conflict_build_question(
                        bench.ledger_mut(),
                        &piece.switch,
                        &piece.id,
                        &new_public_base_id,
                        &conflict_msg,
                        piece.question.as_deref(),
                    )?;
                    ported_outcomes.push(BasePortPieceOutcome {
                        piece_id: piece.id.clone(),
                        switch: piece.switch.clone(),
                        ported: false,
                        reason: conflict_msg,
                        build_question_id: Some(bq),
                    });
                }
            }
        }

        // Step 3: Measure the ported stack WHOLE on the new base (single pieces via take-outs only
        // if it disappoints). If take-outs removed bad pieces leaving survivors, re-confirm the
        // surviving pieces before promoting.
        let (stack_confirmation, new_champion_base_id, new_champion_commit, new_champion_artifact) =
            if !ported_pieces.is_empty() {
                let mut report = self.confirm_stack(
                    bench,
                    eval_agent,
                    &new_public_base_id,
                    &spec.public_commit,
                    &new_pub_art.hash,
                    &spec.lineage,
                    &spec.evaluator_id,
                    &ported_pieces,
                )?;
                if report.promoted_base_id.is_none() && !report.takeouts.is_empty() {
                    let dropped: BTreeSet<&str> = report
                        .takeouts
                        .iter()
                        .filter(|t| t.action_taken != TakeoutAction::Kept)
                        .map(|t| t.piece_id.as_str())
                        .collect();
                    let survivors: Vec<PieceEntry> = ported_pieces
                        .iter()
                        .filter(|p| !dropped.contains(p.id.as_str()))
                        .cloned()
                        .collect();
                    if !survivors.is_empty() && survivors.len() < ported_pieces.len() {
                        if let Ok(reconfirm) = self.confirm_stack(
                            bench,
                            eval_agent,
                            &new_public_base_id,
                            &spec.public_commit,
                            &new_pub_art.hash,
                            &spec.lineage,
                            &spec.evaluator_id,
                            &survivors,
                        ) {
                            report = reconfirm;
                        }
                    }
                }
                if let Some(ref champ_id) = report.promoted_base_id {
                    let cid = champ_id.clone();
                    let ccommit = report.stack_commit.clone();
                    let cart = report.stack_artifact.clone();
                    (Some(report), cid, ccommit, cart)
                } else {
                    (
                        Some(report),
                        new_public_base_id.clone(),
                        spec.public_commit.clone(),
                        new_pub_art.hash.clone(),
                    )
                }
            } else {
                (
                    None,
                    new_public_base_id.clone(),
                    spec.public_commit.clone(),
                    new_pub_art.hash.clone(),
                )
            };

        // Step 4: Mark ALL prices stale (D11), appending explicit `claim.changed` events for every price on prior bases.
        let stale_price_ids = mark_all_prices_stale(bench.ledger_mut(), &new_champion_base_id)?;

        // Step 5: Run the pack's standing counters on the new base (`05 §6.3` step 5, `03 §2.3`).
        let standing_counters = bench.pack().counters.standing.clone();
        let mut standing_counter_jobs = Vec::new();
        for counter_name in standing_counters {
            let trace_req = MeasureRequest {
                commit_hash: new_champion_commit.clone(),
                base_commit: new_champion_commit.clone(),
                base_artifact: new_champion_artifact.clone(),
                base_expected_path: None,
                use_kind: BuildUse::Trace,
                priority: 4,
                evaluator_id: spec.evaluator_id.clone(),
                switch: None,
                force_check: false,
                removes: None,
                blind_spot: None,
                trace_counter: Some(counter_name),
                question: None,
                leg: None,
                device_file: None,
                foreign_pid_file: None,
                poll_interval_ms: 10,
            };
            if let MeasureSeriesResult::Trace { job_id, .. } =
                bench.measure_to_verdict(trace_req, eval_agent)?
            {
                standing_counter_jobs.push(job_id);
            }
        }

        // Step 6: Queue one `account` question on the new base's stored trials BEFORE any `build` leg (Rule 2).
        let goal = bench.goal().map(str::to_string);
        let account_question_id = file_base_change_account_question(
            bench.ledger_mut(),
            &new_champion_base_id,
            &standing_counter_jobs,
            goal.as_deref(),
        )?;

        Ok(BaseChangeReport {
            previous_base_id,
            new_public_base_id,
            new_champion_base_id,
            new_champion_commit,
            lineage_changed,
            calibration_id,
            ported_pieces: ported_outcomes,
            stack_confirmation,
            stale_price_ids,
            standing_counter_jobs,
            account_question_id,
        })
    }

    /// Apply a sequence of unified diff patches cleanly onto `base_commit` in an isolated scratch
    /// git repository (respecting D5: never uses `git worktree add`) and transfer the resulting
    /// commit object into `self.repo_dir`.
    ///
    /// First tries strict `git apply`. If that fails ONLY because a patch consists solely of
    /// genuine pure-EOF addition hunks (0 deleted lines, leading context matches original EOF),
    /// appends those pure EOF additions commutatively; any mid-file hunk, path escape, or
    /// edit/deletion conflict returns `Err(reason)`.
    pub fn apply_patches_to_new_commit(
        &self,
        base_commit: &str,
        patches: &[Vec<u8>],
        commit_message: &str,
    ) -> std::result::Result<String, String> {
        let scratch = ScratchDir::new("stack-apply").map_err(|e| e.to_string())?;
        let wt_dir = scratch.path().join("wt");
        let wt_str = wt_dir.to_string_lossy().into_owned();

        // Resolve source repo objects dir so isolated scratch repo can read any commit (including
        // dangling commits) read-only via git alternates without creating a git worktree (D5).
        let obj_rel = run_git(&self.repo_dir, &["rev-parse", "--git-path", "objects"])
            .map_err(|e| e.to_string())?;
        let obj_path = {
            let p = PathBuf::from(&obj_rel);
            let joined = if p.is_absolute() {
                p
            } else {
                self.repo_dir.join(p)
            };
            joined.canonicalize().map_err(|e| e.to_string())?
        };

        let init_out = Command::new("git")
            .args(["init", "--quiet", &wt_str])
            .stdin(Stdio::null())
            .output()
            .map_err(|e| e.to_string())?;
        if !init_out.status.success() {
            return Err(format!(
                "git init failed: {}",
                String::from_utf8_lossy(&init_out.stderr).trim()
            ));
        }

        let alternates_path = wt_dir
            .join(".git")
            .join("objects")
            .join("info")
            .join("alternates");
        if let Some(parent) = alternates_path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::write(&alternates_path, format!("{}\n", obj_path.display()))
            .map_err(|e| e.to_string())?;

        run_git(&wt_dir, &["checkout", "--detach", base_commit]).map_err(|e| e.to_string())?;

        // Snapshot original file line counts at `base_commit` before applying any patches so
        // pure-EOF fallback strictly rejects mid-file hunks.
        let mut base_line_counts: BTreeMap<String, usize> = BTreeMap::new();

        for (idx, patch_bytes) in patches.iter().enumerate() {
            if patch_bytes.is_empty() {
                continue;
            }
            // Record original line counts for any file touched by this patch before mutation.
            if let Ok(text) = std::str::from_utf8(patch_bytes) {
                for line in text.lines() {
                    if let Some(rest) = line.strip_prefix("+++ b/") {
                        let rel = rest.trim();
                        if !base_line_counts.contains_key(rel) {
                            if let Ok(target) = validate_relative_wt_path(&wt_dir, rel) {
                                if let Ok(content) = fs::read_to_string(&target) {
                                    base_line_counts
                                        .insert(rel.to_string(), content.lines().count());
                                }
                            }
                        }
                    }
                }
            }

            let patch_file = scratch.path().join(format!("p{idx}.patch"));
            fs::write(&patch_file, patch_bytes).map_err(|e| e.to_string())?;
            let patch_str = patch_file.to_string_lossy().into_owned();

            let check = Command::new("git")
                .arg("-C")
                .arg(&wt_dir)
                .args(["apply", "--check", "--whitespace=nowarn", &patch_str])
                .stdin(Stdio::null())
                .output()
                .map_err(|e| e.to_string())?;

            if check.status.success() {
                let applied = Command::new("git")
                    .arg("-C")
                    .arg(&wt_dir)
                    .args(["apply", "--whitespace=nowarn", &patch_str])
                    .stdin(Stdio::null())
                    .output()
                    .map_err(|e| e.to_string())?;
                if !applied.status.success() {
                    return Err(format!(
                        "git apply failed: {}",
                        String::from_utf8_lossy(&applied.stderr).trim()
                    ));
                }
            } else {
                // Fallback ONLY for genuine commutative pure-EOF additions (zero deleted lines,
                // validated symlink-free path inside `wt_dir`, hunk anchored at original EOF).
                let stderr = String::from_utf8_lossy(&check.stderr).trim().to_string();
                let patch_text = std::str::from_utf8(patch_bytes)
                    .map_err(|_| format!("patch conflict (non-UTF8): {stderr}"))?;
                apply_pure_eof_additions(&wt_dir, patch_text, &base_line_counts)
                    .map_err(|_| format!("patch conflict: {stderr}"))?;
            }
        }

        run_git(&wt_dir, &["add", "-A"]).map_err(|e| e.to_string())?;
        run_git(&wt_dir, &["commit", "--allow-empty", "-m", commit_message])
            .map_err(|e| e.to_string())?;
        let commit_hash = run_git(&wt_dir, &["rev-parse", "HEAD"]).map_err(|e| e.to_string())?;
        run_git(&wt_dir, &["branch", "-f", "hx-stack-out", "HEAD"]).map_err(|e| e.to_string())?;
        // Fetch ONLY the new commit object back into `self.repo_dir` without creating refs/worktrees.
        run_git(
            &self.repo_dir,
            &["fetch", "--no-tags", &wt_str, "refs/heads/hx-stack-out"],
        )
        .map_err(|e| e.to_string())?;
        Ok(commit_hash)
    }
}

/// Synchronize a `BenchState` mutation (such as registering a promoted base ID or cleaning up a
/// check-only `Ready` job) via `bench_state.json` and `BenchService::open`, without mutating `bench.rs`.
pub(crate) fn sync_bench_state(
    bench: &mut BenchService,
    repo_dir: &Path,
    mutate: impl FnOnce(&mut BenchState),
) -> Result<()> {
    let home_dir = bench.home_dir().to_path_buf();
    let pack_dir = bench.core_pack().dir.clone();
    let goal = bench.goal().map(str::to_string);
    let mut state = bench.state().clone();
    mutate(&mut state);
    atomic_write_json(&home_dir.join("bench_state.json"), &state)?;
    *bench = BenchService::open(&home_dir, &pack_dir, repo_dir)?;
    bench.set_goal(goal);
    Ok(())
}

/// The one goal that a stack of `pieces` is measured for (`11-goals-and-judges.md` §3). Pieces of
/// two goals make no stack: its verdict could count for neither.
fn goal_of_pieces(ledger: &Ledger, pieces: &[PieceEntry]) -> Result<Option<String>> {
    if !has_goals(ledger)? {
        return Ok(None);
    }
    let mut goals: BTreeSet<Option<String>> = BTreeSet::new();
    for piece in pieces {
        goals.insert(match goal_for_work(ledger, piece.question.as_deref())? {
            WorkGoal::One(goal) => Some(goal),
            WorkGoal::None | WorkGoal::Several(_) => None,
        });
    }
    if goals.len() > 1 {
        let names: Vec<String> = goals
            .into_iter()
            .map(|g| g.unwrap_or_else(|| "none".to_string()))
            .collect();
        return Err(BenchError::Refused(format!(
            "the pieces belong to different goals ({}); a stack holds the pieces of one goal",
            names.join(", ")
        )));
    }
    Ok(goals.into_iter().next().flatten())
}

/// Runs `work` with the requests that carry no question counted for `goal`, and puts the goal of
/// the bench back on every way out.
fn measured_for<T>(
    bench: &mut BenchService,
    goal: Option<String>,
    work: impl FnOnce(&mut BenchService) -> Result<T>,
) -> Result<T> {
    let before = bench.goal().map(str::to_string);
    bench.set_goal(goal);
    let done = work(bench);
    bench.set_goal(before);
    done
}

/// Mark every non-stale price claim on older bases as `stale = true` (`claim.changed`, D11).
pub fn mark_all_prices_stale(ledger: &mut Ledger, new_base_id: &str) -> Result<Vec<String>> {
    // Select all price claims whose base differs from `new_base_id` (or is NULL).
    // Even if `base.changed` already updated SQLite's `stale` column, emitting `claim.changed`
    // records the explicit stale event for every affected price claim.
    let price_ids: Vec<String> = {
        let mut stmt = ledger
            .connection()
            .prepare(
                "SELECT id FROM claim \
                 WHERE kind = 'price' AND withdrawn = 0 AND (base IS NULL OR base <> ?1) \
                 ORDER BY id ASC",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

        let rows = stmt
            .query_map([new_base_id], |r| r.get(0))
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        rows
    };

    for cid in &price_ids {
        ledger.append(
            "claim.changed",
            "runner",
            json!({
                "id": cid,
                "stale": true,
                "reason": format!("base changed to {new_base_id}"),
            }),
        )?;
    }

    Ok(price_ids)
}

/// Whether the price `c` that question `q` cites is stale: marked so, or measured on another base
/// than the question's, as the compiler of briefs reads it (D11). A ceiling that ends after a base
/// change gives such a price.
pub(crate) const PRICE_IS_STALE: &str = "(c.stale = 1 OR COALESCE(c.base <> COALESCE(q.base, \
    (SELECT id FROM base ORDER BY since DESC, id DESC LIMIT 1)), 0))";

/// Verify whether a build question's cited price is fresh (not stale).
/// Returns `Err(price_id)` if the question cites a stale price (`05-work-lifecycle.md` §7.3, M2-T06c).
pub fn verify_question_price_not_stale(
    ledger: &Ledger,
    question_id: &str,
) -> Result<std::result::Result<(), String>> {
    let sql = format!(
        "SELECT c.id FROM question q JOIN claim c ON c.id = q.price \
         WHERE q.id = ?1 AND {PRICE_IS_STALE}"
    );
    let stale: Option<String> = ledger
        .connection()
        .query_row(&sql, [question_id], |r| r.get(0))
        .optional()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    Ok(stale.map_or(Ok(()), Err))
}

fn file_port_conflict_build_question(
    ledger: &mut Ledger,
    switch: &str,
    source_id: &str,
    base_id: &str,
    reason: &str,
    parent: Option<&str>,
) -> Result<String> {
    let pool = format!("port:{switch}:{base_id}");
    if let Some(existing) = ledger
        .connection()
        .query_row(
            "SELECT id FROM question WHERE kind = 'build' AND pool = ?1 AND state <> 'closed' LIMIT 1",
            [&pool],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
    {
        return Ok(existing);
    }

    let qid = ledger.next_id("q")?;
    let goal = goal_for_new_question(ledger, parent)?;
    let statement = format!(
        "Re-implement switch {switch} from {source_id} onto base {base_id} after automatic port conflict ({reason})"
    );
    ledger.append(
        "question.created",
        "runner",
        json!({
            "id": qid,
            "kind": "build",
            "statement": statement,
            "pool": pool,
            "class": "private",
            "origin": "scheduler",
            "card_allowance": 3,
            "state": "open",
            "base": base_id,
            "sources": [source_id],
            "goal": goal,
        }),
    )?;
    Ok(qid)
}

fn file_base_change_account_question(
    ledger: &mut Ledger,
    new_base_id: &str,
    standing_counter_jobs: &[String],
    goal: Option<&str>,
) -> Result<String> {
    let pool = format!("base_account:{new_base_id}");
    if let Some(existing) = ledger
        .connection()
        .query_row(
            "SELECT id FROM question WHERE kind = 'account' AND pool = ?1 AND state <> 'closed' LIMIT 1",
            [&pool],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
    {
        return Ok(existing);
    }

    let qid = ledger.next_id("q")?;
    let statement = format!(
        "Account for new base {new_base_id} from its stored trials and standing counters before any build leg"
    );
    let mut sources: Vec<String> = vec![new_base_id.to_string()];
    sources.extend(standing_counter_jobs.iter().cloned());
    ledger.append(
        "question.created",
        "runner",
        json!({
            "id": qid,
            "kind": "account",
            "statement": statement,
            "pool": pool,
            "class": "private",
            "origin": "scheduler",
            "card_allowance": 3,
            "state": "open",
            "base": new_base_id,
            "sources": sources,
            "goal": goal,
        }),
    )?;
    Ok(qid)
}

/// Validate that `rel` is a clean relative, symlink-free path strictly inside `wt_dir`
/// (rejecting `..`, absolute paths, `.git`, and any symlink component).
fn validate_relative_wt_path(wt_dir: &Path, rel: &str) -> std::result::Result<PathBuf, ()> {
    if rel.is_empty() || rel.contains('\0') {
        return Err(());
    }
    let rel_path = Path::new(rel);
    if rel_path.is_absolute() {
        return Err(());
    }
    let mut cur = wt_dir.to_path_buf();
    let mut has_normal = false;
    for comp in rel_path.components() {
        match comp {
            Component::Normal(part) => {
                if part == ".git" {
                    return Err(());
                }
                has_normal = true;
                cur.push(part);
                let meta = fs::symlink_metadata(&cur).map_err(|_| ())?;
                if meta.file_type().is_symlink() {
                    return Err(());
                }
            }
            _ => return Err(()),
        }
    }
    if !has_normal {
        return Err(());
    }
    let canon_wt = wt_dir.canonicalize().map_err(|_| ())?;
    let canon_target = cur.canonicalize().map_err(|_| ())?;
    if !canon_target.starts_with(&canon_wt) || !canon_target.is_file() {
        return Err(());
    }
    Ok(canon_target)
}

/// Parse `@@ -old_start[,old_count] +new_start[,new_count] @@` hunk header.
fn parse_hunk_header(line: &str) -> Option<(usize, usize, usize, usize)> {
    let rest = line.strip_prefix("@@ -")?;
    let end = rest.find(" @@")?;
    let body = &rest[..end];
    let mut parts = body.split_whitespace();
    let old_part = parts.next()?;
    let new_part = parts.next()?.strip_prefix('+')?;
    let parse_range = |s: &str| -> Option<(usize, usize)> {
        if let Some((a, b)) = s.split_once(',') {
            Some((a.parse().ok()?, b.parse().ok()?))
        } else {
            Some((s.parse().ok()?, 1))
        }
    };
    let (old_start, old_count) = parse_range(old_part)?;
    let (new_start, new_count) = parse_range(new_part)?;
    Some((old_start, old_count, new_start, new_count))
}

/// Apply a unified diff ONLY when every touched file has:
/// 1. A validated relative symlink-free path strictly inside `wt_dir`,
/// 2. Exactly one pure-EOF addition hunk (zero `-` deletion lines, zero context lines after `+`),
/// 3. Valid `@@ -old_start,old_count +new_start,new_count @@` anchored at the original file's EOF,
/// 4. Leading context lines matching contiguously at `old_start..old_start+old_count`.
///
/// Any path escape, symlink, mid-file hunk, or edit/deletion returns `Err(())`.
fn apply_pure_eof_additions(
    wt_dir: &Path,
    patch_text: &str,
    base_line_counts: &BTreeMap<String, usize>,
) -> std::result::Result<(), ()> {
    struct FilePatch {
        path: String,
        hunk_count: usize,
        old_start: usize,
        old_count: usize,
        new_count: usize,
        seen_add: bool,
        context_lines: Vec<String>,
        added_lines: Vec<String>,
    }

    let mut file_patches: Vec<FilePatch> = Vec::new();
    let mut current: Option<FilePatch> = None;
    let mut in_hunk = false;

    for line in patch_text.lines() {
        if let Some(rest) = line.strip_prefix("+++ b/") {
            if let Some(fp) = current.take() {
                file_patches.push(fp);
            }
            current = Some(FilePatch {
                path: rest.trim().to_string(),
                hunk_count: 0,
                old_start: 0,
                old_count: 0,
                new_count: 0,
                seen_add: false,
                context_lines: Vec::new(),
                added_lines: Vec::new(),
            });
            in_hunk = false;
        } else if line.starts_with("+++ ") {
            // Non-`b/` target header (e.g. `+++ /dev/null` or absolute path): refuse.
            return Err(());
        } else if line.starts_with("--- ")
            || line.starts_with("diff --git ")
            || line.starts_with("index ")
        {
            in_hunk = false;
        } else if line.starts_with("@@ ") {
            let fp = current.as_mut().ok_or(())?;
            let (os, oc, _ns, nc) = parse_hunk_header(line).ok_or(())?;
            fp.hunk_count += 1;
            if fp.hunk_count > 1 {
                // Multiple hunks cannot all be pure-EOF additions.
                return Err(());
            }
            fp.old_start = os;
            fp.old_count = oc;
            fp.new_count = nc;
            in_hunk = true;
        } else if in_hunk {
            let fp = current.as_mut().ok_or(())?;
            if let Some(added) = line.strip_prefix('+') {
                fp.seen_add = true;
                fp.added_lines.push(added.to_string());
            } else if line.starts_with('-') {
                // Any deletion/modification is a genuine conflict!
                return Err(());
            } else if let Some(ctx) = line.strip_prefix(' ') {
                if fp.seen_add {
                    // Trailing context after `+` proves this is a mid-file insertion, NOT EOF!
                    return Err(());
                }
                fp.context_lines.push(ctx.to_string());
            } else if line.starts_with('\\') {
                // "\ No newline at end of file"
            } else {
                return Err(());
            }
        }
    }
    if let Some(fp) = current.take() {
        file_patches.push(fp);
    }

    if file_patches.is_empty() {
        return Err(());
    }

    // Validate all files first before mutating any file (all-or-nothing).
    let mut planned_writes: Vec<(PathBuf, String)> = Vec::new();
    for fp in &file_patches {
        if fp.hunk_count != 1 || fp.added_lines.is_empty() {
            return Err(());
        }
        if fp.context_lines.len() != fp.old_count
            || fp.old_count + fp.added_lines.len() != fp.new_count
        {
            return Err(());
        }
        let target = validate_relative_wt_path(wt_dir, &fp.path)?;
        let mut content = fs::read_to_string(&target).map_err(|_| ())?;
        let target_lines: Vec<&str> = content.lines().collect();

        // Anchor check: hunk must end at the original file's EOF (never mid-file!).
        let orig_eof = base_line_counts
            .get(&fp.path)
            .copied()
            .unwrap_or(target_lines.len());
        if fp.old_count == 0 {
            if orig_eof != 0 {
                return Err(());
            }
        } else {
            if fp.old_start == 0 {
                return Err(());
            }
            let start_idx = fp.old_start - 1;
            let end_idx = start_idx.checked_add(fp.old_count).ok_or(())?;
            if end_idx != orig_eof || end_idx > target_lines.len() {
                return Err(());
            }
            // Leading context lines must match contiguously at exact `old_start..end_idx`.
            for (i, ctx) in fp.context_lines.iter().enumerate() {
                if target_lines[start_idx + i] != ctx {
                    return Err(());
                }
            }
        }

        if !content.ends_with('\n') && !content.is_empty() {
            content.push('\n');
        }
        for added in &fp.added_lines {
            content.push_str(added);
            content.push('\n');
        }
        planned_writes.push((target, content));
    }

    for (path, content) in planned_writes {
        fs::write(&path, content).map_err(|_| ())?;
    }
    Ok(())
}

fn run_git(repo: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_AUTHOR_NAME", "hx-bench")
        .env("GIT_AUTHOR_EMAIL", "hx-bench@invalid")
        .env("GIT_COMMITTER_NAME", "hx-bench")
        .env("GIT_COMMITTER_EMAIL", "hx-bench@invalid")
        .stdin(Stdio::null())
        .output()?;
    if !out.status.success() {
        return Err(BenchError::Git(format!(
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reopened_bench_keeps_its_goal() {
        let tmp = tempfile::TempDir::new().unwrap();
        let pack = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/toy");
        let mut bench = BenchService::open(tmp.path(), pack, tmp.path()).unwrap();
        bench.set_goal(Some("g1".to_string()));
        sync_bench_state(&mut bench, tmp.path(), |_| {}).unwrap();
        assert_eq!(bench.goal(), Some("g1"));
    }
}
