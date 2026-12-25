//! Switchable piece stacks, lift porting, stack confirmation & automatic take-out runs (D14),
//! automatic base changes (D18 / M2-12 / M2-T06b), stale price invalidation (D11), and
//! permanent `never_exact` ceiling refusal in stacks (M0-T05 rerun, M2-09, M2-10, M2-12).

use crate::bench::{BenchService, EvaluatedVerdict, MeasureRequest, MeasureSeriesResult};
use crate::common::{BenchError, BuildUse, RefusalReason, Result, ScratchDir};
use crate::eval_agent::EvalAgent;
use hx_core::Ledger;
use hx_judge::{Outcome, PanelTreeInput};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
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

    /// Load all active stack pieces (`provisional` or `confirmed`) from the ledger, ordered by `id`.
    pub fn load_active_pieces(ledger: &Ledger) -> Result<Vec<PieceEntry>> {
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
            out.push(row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?);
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

        // Load patch bytes from blob store and apply cleanly one by one.
        let mut applied_pieces: Vec<(PieceEntry, Vec<u8>)> = Vec::new();
        let mut conflicting_pieces = Vec::new();
        let mut current_commit = base_commit.to_string();

        for piece in pieces {
            let patch_bytes = bench.ledger().read_blob(&piece.patch_hash)?;
            match self.apply_patches_to_new_commit(
                &current_commit,
                std::slice::from_ref(&patch_bytes),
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

                if let MeasureSeriesResult::Candidate {
                    series_id,
                    final_verdict: to_v,
                    ..
                } = bench.measure_to_verdict(to_req, eval_agent)?
                {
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
            }
        }

        // Promote to new private base ONLY when stack is `accepted` and did not need take-out drops.
        let promoted_base_id = if stack_outcome == Outcome::Accepted && dropped_ids.is_empty() {
            let new_base_id = bench.ledger().next_id("b")?;
            let piece_ids: Vec<String> = applied_pieces.iter().map(|(p, _)| p.id.clone()).collect();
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

        // Load currently active stack pieces BEFORE changing base.
        let active_pieces = Self::load_active_pieces(bench.ledger())?;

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

        // Step 3: Measure the ported stack WHOLE on the new base (single pieces via take-outs only if it disappoints).
        let (stack_confirmation, new_champion_base_id, new_champion_commit, new_champion_artifact) =
            if !ported_pieces.is_empty() {
                let report = self.confirm_stack(
                    bench,
                    eval_agent,
                    &new_public_base_id,
                    &spec.public_commit,
                    &new_pub_art.hash,
                    &spec.lineage,
                    &spec.evaluator_id,
                    &ported_pieces,
                )?;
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
        let account_question_id = file_base_change_account_question(
            bench.ledger_mut(),
            &new_champion_base_id,
            &standing_counter_jobs,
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

    /// Apply a sequence of unified diff patches cleanly onto `base_commit` in a scratch git
    /// worktree and return the resulting commit hash inside `self.repo_dir`.
    ///
    /// First tries strict `git apply`. If that fails ONLY because a patch consists solely of
    /// pure-addition hunks at EOF (0 deleted lines, context exists in file), appends those
    /// pure additions commutatively; any edit/deletion conflict returns `Err(reason)`.
    pub fn apply_patches_to_new_commit(
        &self,
        base_commit: &str,
        patches: &[Vec<u8>],
        commit_message: &str,
    ) -> std::result::Result<String, String> {
        let scratch = ScratchDir::new("stack-apply").map_err(|e| e.to_string())?;
        let wt_dir = scratch.path().join("wt");
        let wt_str = wt_dir.to_string_lossy().into_owned();

        // Create detached git worktree at base_commit.
        run_git(
            &self.repo_dir,
            &["worktree", "add", "--detach", &wt_str, base_commit],
        )
        .map_err(|e| e.to_string())?;

        let result = (|| -> std::result::Result<String, String> {
            for (idx, patch_bytes) in patches.iter().enumerate() {
                if patch_bytes.is_empty() {
                    continue;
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
                    // Fallback ONLY for commutative pure-EOF additions (zero deleted lines).
                    let stderr = String::from_utf8_lossy(&check.stderr).trim().to_string();
                    let patch_text = std::str::from_utf8(patch_bytes)
                        .map_err(|_| format!("patch conflict (non-UTF8): {stderr}"))?;
                    apply_pure_eof_additions(&wt_dir, patch_text)
                        .map_err(|_| format!("patch conflict: {stderr}"))?;
                }
            }

            run_git(&wt_dir, &["add", "-A"]).map_err(|e| e.to_string())?;
            run_git(&wt_dir, &["commit", "--allow-empty", "-m", commit_message])
                .map_err(|e| e.to_string())?;
            let commit_hash =
                run_git(&wt_dir, &["rev-parse", "HEAD"]).map_err(|e| e.to_string())?;
            Ok(commit_hash)
        })();

        // Always clean up detached worktree registration.
        let _ = run_git(&self.repo_dir, &["worktree", "remove", "--force", &wt_str]);
        result
    }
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

/// Verify whether a build question's cited price is fresh (not stale).
/// Returns `Err(price_id)` if the question cites a stale price (`05-work-lifecycle.md` §7.3, M2-T06c).
pub fn verify_question_price_not_stale(
    ledger: &Ledger,
    question_id: &str,
) -> Result<std::result::Result<(), String>> {
    let price_id: Option<String> = ledger
        .connection()
        .query_row(
            "SELECT price FROM question WHERE id = ?1",
            [question_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        .flatten();

    let Some(pid) = price_id else {
        return Ok(Ok(()));
    };

    let stale: Option<i64> = ledger
        .connection()
        .query_row("SELECT stale FROM claim WHERE id = ?1", [&pid], |r| {
            r.get(0)
        })
        .optional()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

    if stale == Some(1) {
        Ok(Err(pid))
    } else {
        Ok(Ok(()))
    }
}

fn file_port_conflict_build_question(
    ledger: &mut Ledger,
    switch: &str,
    source_id: &str,
    base_id: &str,
    reason: &str,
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
        }),
    )?;
    Ok(qid)
}

fn file_base_change_account_question(
    ledger: &mut Ledger,
    new_base_id: &str,
    standing_counter_jobs: &[String],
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
        }),
    )?;
    Ok(qid)
}

/// Apply a unified diff ONLY when every hunk is a pure addition (zero `-` deletion lines)
/// whose context lines exist in the target file. Any modification or deletion returns `Err(())`.
fn apply_pure_eof_additions(wt_dir: &Path, patch_text: &str) -> std::result::Result<(), ()> {
    struct FilePatch {
        path: String,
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
                context_lines: Vec::new(),
                added_lines: Vec::new(),
            });
            in_hunk = false;
        } else if line.starts_with("--- ")
            || line.starts_with("diff --git ")
            || line.starts_with("index ")
        {
            in_hunk = false;
        } else if line.starts_with("@@ ") {
            in_hunk = true;
        } else if in_hunk {
            let fp = current.as_mut().ok_or(())?;
            if let Some(added) = line.strip_prefix('+') {
                fp.added_lines.push(added.to_string());
            } else if line.starts_with('-') {
                // Any deletion/modification is a genuine conflict!
                return Err(());
            } else if let Some(ctx) = line.strip_prefix(' ') {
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
        if fp.added_lines.is_empty() {
            return Err(());
        }
        let target = wt_dir.join(&fp.path);
        if !target.is_file() {
            return Err(());
        }
        let mut content = fs::read_to_string(&target).map_err(|_| ())?;
        // Every context line must exist in the target file.
        for ctx in &fp.context_lines {
            if !content.lines().any(|l| l == ctx) {
                return Err(());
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
