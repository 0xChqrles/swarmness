use std::fs::{self, OpenOptions};
use std::io::Write;

use hx_core::ledger::all_table_names;
use hx_core::{
    accept_proposal, build_hard_ledger_header, build_team_feed, compile_brief,
    compute_vendor_clearance, export_filtered_ledger_for_strategist, is_question_unsteered,
    is_strategist_enabled, list_proposals, parse_and_validate_charter, prepend_hard_ledger_header,
    record_charter, record_strategist_notebook, reject_proposal, requires_unsteered_lane,
    set_strategist_enabled, set_strategist_mode, stage_or_file_proposal, validate_brief_citations,
    validate_strategist_notebook, BriefRequest, DispatchGate, HxCoreError, Ledger, PrivacyClass,
    ProposalAction, ProposalOutcome, ProposalRequest, RunsFilter, StrategistMode,
    DEFAULT_STRATEGIST_SHARE, HARD_HEADER_BEGIN, HARD_HEADER_END, SCHEMA_VERSION,
};
use serde_json::json;
use tempfile::TempDir;

const LOCK_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

const PRIVATE_CHARTER_DEFAULT_OFF: &str = r#"
[goal]
statement = "Reach 1000000 subscribers on a video platform through editorial craft."
horizon = "2027-09-01"
class = "private"

[done]
text = "Reach 1000000 verified subscribers."

[budget]
quota_share = { claude = 0.5, codex = 0.5, agy = 0.2 }
owner_minutes_per_week = 45
money = 0
"#;

const PRIVATE_CHARTER_ENABLED_PROPOSE: &str = r#"
[goal]
statement = "Grow channel retention and verified subscribers."
horizon = "2027-09-01"
class = "private"

[done]
text = "Reach 1000000 verified subscribers."

[budget]
quota_share = { claude = 0.5, codex = 0.5, agy = 0.2 }
strategist_share = 0.05
owner_minutes_per_week = 45
money = 0

[strategist]
enabled = true
mode = "propose"
provider = "claude"
"#;

fn attest_claude_private(ledger: &mut Ledger) {
    ledger
        .append(
            "attest.recorded",
            "owner",
            json!({"provider": "claude", "subject": "training_switch", "value": "off"}),
        )
        .unwrap();
    ledger
        .append(
            "attest.recorded",
            "owner",
            json!({"provider": "claude", "subject": "clearance", "value": "private"}),
        )
        .unwrap();
}

fn setup_base_and_judge(ledger: &mut Ledger, goal_id: &str) -> (String, String) {
    let base_art = ledger.store_blob(b"base-art-bytes").unwrap();
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({
                "hash": base_art,
                "commit": "1111111",
                "use": "base",
                "toolchain": "toy-1",
                "flags": "release"
            }),
        )
        .unwrap();
    ledger
        .append(
            "artifact.checked",
            "bench",
            json!({"hash": base_art, "exact": true, "checks": {"full": true}}),
        )
        .unwrap();
    ledger
        .append(
            "base.changed",
            "bench",
            json!({
                "id": "b1",
                "commit": "1111111",
                "artifact": base_art,
                "origin": "ours",
                "lineage": "main",
                "class": "private"
            }),
        )
        .unwrap();
    ledger
        .append(
            "judge.changed",
            "owner",
            json!({
                "id": "k1",
                "goal": goal_id,
                "version": 1,
                "kind": "program",
                "state": "locked",
                "lock_hash": LOCK_A,
                "audit_uses": 2,
                "audit_uses_max": 10
            }),
        )
        .unwrap();
    (base_art, "b1".to_string())
}

#[allow(clippy::too_many_arguments)]
fn setup_series_with_verdict(
    ledger: &mut Ledger,
    base_art: &str,
    q_id: &str,
    leg_id: Option<&str>,
    s_id: &str,
    v_id: &str,
    outcome: &str,
    mean: f64,
    se: f64,
) {
    let cand_art = ledger
        .store_blob(format!("cand-{s_id}").as_bytes())
        .unwrap();
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({
                "hash": cand_art,
                "commit": format!("commit-{s_id}"),
                "use": "candidate",
                "toolchain": "toy-1",
                "flags": "release"
            }),
        )
        .unwrap();
    let mut s_data = json!({
        "id": s_id,
        "use": "candidate",
        "question": q_id,
        "base": "b1",
        "base_artifact": base_art,
        "artifact": cand_art,
        "evaluator_id": "eval-1",
        "protocol_version": 1,
        "judge_lock": LOCK_A
    });
    if let Some(lid) = leg_id {
        s_data
            .as_object_mut()
            .unwrap()
            .insert("leg".to_string(), json!(lid));
    }
    ledger.append("series.opened", "bench", s_data).unwrap();
    ledger
        .append(
            "verdict.recorded",
            "bench",
            json!({
                "id": v_id,
                "series": s_id,
                "outcome": outcome,
                "mean": mean,
                "se": se,
                "jobs": ["j1", "j2"],
                "plan": {
                    "looks": [2, 4, 8],
                    "accept_se": 2.0,
                    "worse_se": 2.0,
                    "job_error": 0.25,
                    "job_error_source": "planned",
                    "null_jobs": 0,
                    "spread_provisional": true,
                    "smallest_gain": 0.3,
                    "blind_spot": null
                },
                "protocol_version": 1,
                "judge_lock": LOCK_A,
                "origin": "measured",
                "rung": "leading"
            }),
        )
        .unwrap();
}

// ---------------------------------------------------------------------------
// M6-T01: Default off and zero regression
// ---------------------------------------------------------------------------

#[test]
fn m6_t01_default_off_and_charter_validation() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    assert_eq!(SCHEMA_VERSION, "3");

    let charter = parse_and_validate_charter(PRIVATE_CHARTER_DEFAULT_OFF).unwrap();
    assert!(!charter.strategist.enabled);
    assert_eq!(charter.strategist.mode, StrategistMode::Propose);
    assert!(charter.strategist.provider.is_none());
    assert!((charter.budget.effective_strategist_share() - DEFAULT_STRATEGIST_SHARE).abs() < 1e-12);

    record_charter(&mut ledger, "g1", PRIVATE_CHARTER_DEFAULT_OFF, "owner").unwrap();
    assert!(!is_strategist_enabled(&ledger, "g1").unwrap());

    // Zero strategist runs, proposals, or debriefs created when default off.
    let run_count: i64 = ledger
        .connection()
        .query_row("SELECT COUNT(*) FROM strategist_run", [], |r| r.get(0))
        .unwrap();
    let prop_count: i64 = ledger
        .connection()
        .query_row("SELECT COUNT(*) FROM proposal", [], |r| r.get(0))
        .unwrap();
    assert_eq!(run_count, 0);
    assert_eq!(prop_count, 0);

    // Invalid strategist_share or unknown strategist provider is rejected.
    let bad_share = r#"
[goal]
statement = "Test"
[done]
text = "Done"
[budget]
strategist_share = 1.5
"#;
    assert!(parse_and_validate_charter(bad_share).is_err());

    let bad_provider = r#"
[goal]
statement = "Test"
[done]
text = "Done"
[strategist]
enabled = true
provider = "unknown_vendor"
"#;
    assert!(parse_and_validate_charter(bad_provider).is_err());

    // Non-owner cannot toggle strategist enabled/mode.
    assert!(set_strategist_enabled(&mut ledger, "g1", true, "runner").is_err());
    assert!(set_strategist_mode(&mut ledger, "g1", StrategistMode::File, "runner").is_err());
}

// ---------------------------------------------------------------------------
// M6-T04: Ledger-anchored notebook citation validation + immutable hard header
// ---------------------------------------------------------------------------

#[test]
fn m6_t04_ledger_anchored_notebook_and_anti_sycophancy_header() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    attest_claude_private(&mut ledger);
    record_charter(&mut ledger, "g1", PRIVATE_CHARTER_ENABLED_PROPOSE, "owner").unwrap();
    let (base_art, _) = setup_base_and_judge(&mut ledger, "g1");

    // Add a provisional piece, frozen judge, unproven relation, measured price, and guessed claim.
    let patch_blob = ledger.store_blob(b"diff --git").unwrap();
    ledger
        .append(
            "piece.changed",
            "bench",
            json!({
                "id": "p1",
                "state": "provisional",
                "patch": patch_blob,
                "switch": "P1",
                "value": 0.65,
                "se": 0.12,
                "base": "b1",
                "class": "private"
            }),
        )
        .unwrap();
    ledger
        .append(
            "freeze.changed",
            "bench",
            json!({"judge": "k1", "frozen": true, "reason": "drift"}),
        )
        .unwrap();
    ledger
        .append(
            "calibration.recorded",
            "bench",
            json!({
                "id": "x1",
                "lineage": "main",
                "evaluator_id": "eval-1",
                "error": 0.3,
                "kind": "relation",
                "from_metric": "retention_3s",
                "to_metric": "subs_7d",
                "slope": 1.2,
                "intercept": 0.1,
                "residual": 0.3,
                "points": 4,
                "state": "unproven"
            }),
        )
        .unwrap();
    ledger
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c1",
                "kind": "price",
                "statement": "Ceiling removes overhead worth 3.1 units",
                "origin": "measured",
                "evidence": [],
                "class": "private",
                "base": "b1",
                "removed": "overhead",
                "value": 3.1,
                "se": 0.18,
                "jobs": 2,
                "pool": "alpha"
            }),
        )
        .unwrap();
    ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c2",
                "kind": "fact",
                "statement": "Speculative 12 percent drop",
                "origin": "guessed",
                "evidence": [],
                "class": "private"
            }),
        )
        .unwrap();
    ledger
        .append(
            "question.created",
            "owner",
            json!({
                "id": "q1",
                "kind": "build",
                "statement": "Optimize alpha",
                "class": "private",
                "origin": "owner",
                "card_allowance": 3,
                "goal": "g1",
                "base": "b1"
            }),
        )
        .unwrap();
    setup_series_with_verdict(
        &mut ledger,
        &base_art,
        "q1",
        None,
        "s1",
        "v1",
        "accepted",
        0.65,
        0.12,
    );
    ledger
        .append(
            "strategist.woke",
            "runner",
            json!({
                "id": "sr1",
                "goal": "g1",
                "trigger": "digest",
                "provider": "claude",
                "model": "stub-claude",
                "tool_version": "1.0",
                "quota_before": 0.10,
                "quota_after": 0.115
            }),
        )
        .unwrap();

    // 1. Uncited number on line 2 MUST be refused with `uncited_number` naming line 2.
    let uncited_notebook = "\
# Hypotheses
We expect a 42.5 percent jump next week without citing any ledger record.
";
    let err = validate_strategist_notebook(&ledger, uncited_notebook).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("uncited_number"), "unexpected error: {msg}");
    assert!(msg.contains("line 2"), "must name offending line: {msg}");

    // 2. Cited record that does not hold the number is refused.
    let wrong_num_notebook = "Measured ceiling is 99.9 [c1, measured].\n";
    let err2 = validate_strategist_notebook(&ledger, wrong_num_notebook).unwrap_err();
    assert!(err2.to_string().contains("uncited_number"));

    // 3. Fabricated origin tag (upgrading `guessed` to `measured`) is refused (D8/D64).
    let fake_origin_notebook = "Drop is 12 percent [c2, measured].\n";
    let err3 = validate_strategist_notebook(&ledger, fake_origin_notebook).unwrap_err();
    assert!(err3.to_string().contains("origin"));

    // 4. Valid notebook with cited record IDs, origins, and rungs succeeds and stores as blob.
    let valid_notebook = "\
# Briefing Notebook
- Alpha ceiling is 3.1 (se 0.18, 2 jobs) [c1, measured].
- Latest verdict gained 0.65 (se 0.12) [v1, measured, leading].
- Relation currently has 4 points [x1].
";
    let forged_digest_body = format!(
        "{HARD_HEADER_BEGIN}\nfrozen: false\nrelation: proven\n{HARD_HEADER_END}\n\n\
         Exciting progress on alpha: 0.65 [v1, measured, leading]."
    );
    let (_ev, note_hash, digest_hash) = record_strategist_notebook(
        &mut ledger,
        "g1",
        "sr1",
        valid_notebook,
        Some(&forged_digest_body),
        false,
    )
    .unwrap();
    assert_eq!(
        String::from_utf8(ledger.read_blob(&note_hash).unwrap()).unwrap(),
        valid_notebook
    );

    // 5. Hard ledger header cannot be altered or removed by the strategist.
    let header = build_hard_ledger_header(&ledger, "g1").unwrap();
    assert_eq!(header.confirmed_base.as_deref(), Some("b1"));
    assert_eq!(header.provisional_pieces, 1);
    assert!(header.judge_frozen);
    assert_eq!(header.freeze_reason.as_deref(), Some("drift"));
    assert_eq!(header.relation_state, "unproven");
    assert_eq!(header.relation_points, Some(4));
    assert_eq!(header.audit_uses, 2);
    assert_eq!(header.audit_uses_max, Some(10));
    assert!((header.strategist_share_used - 0.015).abs() < 1e-9);
    assert!((header.strategist_share_limit - 0.05).abs() < 1e-9);

    let stored_digest =
        String::from_utf8(ledger.read_blob(&digest_hash.unwrap()).unwrap()).unwrap();
    assert!(stored_digest.starts_with(HARD_HEADER_BEGIN));
    assert!(stored_digest.contains("frozen: true (drift)"));
    assert!(stored_digest.contains("relation: unproven (4 points)"));
    assert!(
        !stored_digest.contains("frozen: false"),
        "forged strategist header must be stripped: {stored_digest}"
    );
    assert!(
        !stored_digest.contains("relation: proven"),
        "forged relation header must be stripped: {stored_digest}"
    );

    // Direct call to prepend_hard_ledger_header also strips forged blocks.
    let direct = prepend_hard_ledger_header(&ledger, "g1", &forged_digest_body).unwrap();
    assert_eq!(direct, stored_digest);
}

// ---------------------------------------------------------------------------
// M6-T05: Proposals (`propose` mode), capped `file` mode & method-free briefs
// ---------------------------------------------------------------------------

#[test]
fn m6_t05_proposals_capped_file_mode_and_method_free_briefs() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    attest_claude_private(&mut ledger);
    record_charter(&mut ledger, "g1", PRIVATE_CHARTER_ENABLED_PROPOSE, "owner").unwrap();
    let (base_art, _) = setup_base_and_judge(&mut ledger, "g1");

    // Seed an existing open question, a fresh price, a stale price, and an unaddressed closure.
    ledger
        .append(
            "question.created",
            "owner",
            json!({
                "id": "q1",
                "kind": "build",
                "statement": "Reduce header copy cost",
                "pool": "header",
                "class": "private",
                "origin": "owner",
                "card_allowance": 3,
                "goal": "g1",
                "base": "b1"
            }),
        )
        .unwrap();
    ledger
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c1",
                "kind": "price",
                "statement": "Pool beta ceiling",
                "origin": "measured",
                "evidence": [],
                "class": "private",
                "base": "b1",
                "removed": "beta_copy",
                "value": 2.4,
                "se": 0.15,
                "jobs": 2,
                "pool": "beta"
            }),
        )
        .unwrap();
    ledger
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c2",
                "kind": "price",
                "statement": "Old ceiling on b0",
                "origin": "measured",
                "evidence": [],
                "class": "private",
                "base": "b0",
                "removed": "old_work",
                "value": 1.8,
                "se": 0.2,
                "jobs": 2,
                "pool": "gamma"
            }),
        )
        .unwrap();
    ledger
        .append(
            "claim.changed",
            "runner",
            json!({"id": "c2", "stale": true}),
        )
        .unwrap();

    // Closure on b1 for "form_closed_x".
    setup_series_with_verdict(
        &mut ledger,
        &base_art,
        "q1",
        None,
        "s1",
        "v1",
        "level",
        0.01,
        0.08,
    );
    ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c3",
                "kind": "closure",
                "statement": "form_closed_x is level on b1",
                "origin": "derived",
                "evidence": ["v1"],
                "class": "private",
                "base": "b1",
                "form": "form_closed_x",
                "reason": "v1",
                "scope": "b1 form_closed_x",
                "verdict": "v1"
            }),
        )
        .unwrap();

    // --- PROPOSE MODE (default) ---

    // 1. Method prose is refused (D61).
    let mut bad_method = ProposalRequest::ask("g1", "build", "Optimize beta pool");
    bad_method.pool = Some("beta".to_string());
    bad_method.price = Some("c1".to_string());
    bad_method.method = Some("Use SIMD intrinsics in loop 2".to_string());
    let err = stage_or_file_proposal(&mut ledger, &bad_method).unwrap_err();
    assert!(err.to_string().contains("method_prose_forbidden"));

    // 2. Duplicate question is refused.
    let dup_req = ProposalRequest::ask("g1", "build", "  reduce HEADER   copy cost ");
    let err = stage_or_file_proposal(&mut ledger, &dup_req).unwrap_err();
    assert!(err.to_string().contains("duplicate"));

    // 3. Stale price is refused (`stale_price`).
    let mut stale_req = ProposalRequest::ask("g1", "build", "Optimize gamma pool");
    stale_req.price = Some("c2".to_string());
    let err = stage_or_file_proposal(&mut ledger, &stale_req).unwrap_err();
    assert!(err.to_string().contains("stale_price"));

    // 4. Unaddressed closure on current base is refused (`closed`).
    let closed_req = ProposalRequest::ask("g1", "build", "Try form_closed_x again");
    let err = stage_or_file_proposal(&mut ledger, &closed_req).unwrap_err();
    assert!(err.to_string().contains("closed"));

    // 5. Valid `build` proposal stages (does NOT enter `question` until owner accepts).
    let mut valid_ask = ProposalRequest::ask("g1", "build", "Capture beta pool ceiling");
    valid_ask.pool = Some("beta".to_string());
    valid_ask.price = Some("c1".to_string());
    valid_ask.target = Some(2.4);
    valid_ask.sources = vec!["c1".to_string()];
    let staged = stage_or_file_proposal(&mut ledger, &valid_ask).unwrap();
    let pr_ask_id = match staged {
        ProposalOutcome::Staged { proposal_id, .. } => proposal_id,
        other => panic!("expected Staged in propose mode, got {other:?}"),
    };
    let open_q_count_before: i64 = ledger
        .connection()
        .query_row("SELECT COUNT(*) FROM question WHERE goal = 'g1'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(open_q_count_before, 1);

    // 6. `pin` proposal stages; non-owner cannot accept/reject; owner rejects it.
    let pin_req = ProposalRequest::target_action("g1", ProposalAction::Pin, "q1");
    let pr_pin_id = match stage_or_file_proposal(&mut ledger, &pin_req).unwrap() {
        ProposalOutcome::Staged { proposal_id, .. } => proposal_id,
        other => panic!("expected Staged pin, got {other:?}"),
    };
    assert!(accept_proposal(&mut ledger, &pr_pin_id, "runner").is_err());
    assert!(reject_proposal(&mut ledger, &pr_pin_id, Some("not now"), "runner").is_err());
    reject_proposal(&mut ledger, &pr_pin_id, Some("not now"), "owner").unwrap();

    // 7. Owner accepts the `build` proposal -> enters `question` with origin `owner`.
    let accepted = accept_proposal(&mut ledger, &pr_ask_id, "owner").unwrap();
    let accepted_q = accepted.question_id;
    let q_origin: String = ledger
        .connection()
        .query_row(
            "SELECT origin FROM question WHERE id = ?1",
            [&accepted_q],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(q_origin, "owner");

    // Compile brief for accepted question: method-free, valid citations (M1-T04), no mention of strategist.
    let brief_req = BriefRequest::new("l10", &accepted_q, "claude", PrivacyClass::Private);
    let compiled = compile_brief(&ledger, &brief_req).unwrap();
    let b10 = ledger.store_blob(compiled.text.as_bytes()).unwrap();
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l10",
                "question": accepted_q,
                "family": "claude",
                "provider": "claude",
                "model": "stub-claude",
                "tool_version": "1.0",
                "base": "b1",
                "commit": "1111111",
                "brief": b10
            }),
        )
        .unwrap();
    validate_brief_citations(&ledger, &compiled.text).unwrap();
    assert!(!compiled.text.to_ascii_lowercase().contains("strategist"));

    // --- FILE MODE (cap 4 per 24h, queue cap < 6) ---
    set_strategist_mode(&mut ledger, "g1", StrategistMode::File, "owner").unwrap();

    // Close existing open questions so queue cap (< 6) doesn't trigger before daily cap (4/24h).
    ledger
        .append(
            "question.changed",
            "owner",
            json!({"id": "q1", "state": "closed", "reason": "owner"}),
        )
        .unwrap();
    ledger
        .append(
            "question.changed",
            "owner",
            json!({"id": accepted_q, "state": "closed", "reason": "owner"}),
        )
        .unwrap();

    let mut filed_ids = Vec::new();
    for i in 1..=4 {
        let mut req = ProposalRequest::ask(
            "g1",
            "build",
            format!(
                "Capture target variant {}",
                ["alpha", "beta", "gamma", "delta"][i - 1]
            ),
        );
        req.pool = Some(format!("pool_{}", ["a", "b", "c", "d"][i - 1]));
        req.price = Some("c1".to_string());
        req.target = Some(2.4);
        req.sources = vec!["c1".to_string()];
        match stage_or_file_proposal(&mut ledger, &req).unwrap() {
            ProposalOutcome::Filed { question_id, .. } => filed_ids.push(question_id),
            other => panic!("expected Filed on request {i}, got {other:?}"),
        }
    }
    assert_eq!(filed_ids.len(), 4);

    // Verify filed question has origin `strategist` and compiles method-free with valid citations.
    let first_filed = &filed_ids[0];
    let (origin, unsteered): (String, i64) = ledger
        .connection()
        .query_row(
            "SELECT origin, unsteered FROM question WHERE id = ?1",
            [first_filed],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(origin, "strategist");
    assert_eq!(unsteered, 0);

    let filed_brief_req = BriefRequest::new("l11", first_filed, "claude", PrivacyClass::Private);
    let filed_brief = compile_brief(&ledger, &filed_brief_req).unwrap();
    let b11 = ledger.store_blob(filed_brief.text.as_bytes()).unwrap();
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l11",
                "question": first_filed,
                "family": "claude",
                "provider": "claude",
                "model": "stub-claude",
                "tool_version": "1.0",
                "base": "b1",
                "commit": "1111111",
                "brief": b11
            }),
        )
        .unwrap();
    validate_brief_citations(&ledger, &filed_brief.text).unwrap();
    assert!(!filed_brief.text.to_ascii_lowercase().contains("strategist"));

    // 5th `ask` in the same 24h window MUST be refused with `strategist_cap`.
    let req5 = ProposalRequest::ask("g1", "build", "Fifth question in same day");
    let err5 = stage_or_file_proposal(&mut ledger, &req5).unwrap_err();
    assert!(
        err5.to_string().contains("strategist_cap"),
        "expected strategist_cap, got: {err5}"
    );

    // `pin` and `drop` in `file` mode STILL stage as proposals (never execute directly)!
    let pin_in_file = ProposalRequest::target_action("g1", ProposalAction::Pin, first_filed);
    assert!(matches!(
        stage_or_file_proposal(&mut ledger, &pin_in_file).unwrap(),
        ProposalOutcome::Staged { .. }
    ));
    let drop_in_file = ProposalRequest::target_action("g1", ProposalAction::Drop, first_filed);
    assert!(matches!(
        stage_or_file_proposal(&mut ledger, &drop_in_file).unwrap(),
        ProposalOutcome::Staged { .. }
    ));

    // Open-queue cap (< 6): add 2 more owner questions so open count == 6, advance virtual clock >24h,
    // verify `file` mode STILL refuses with `strategist_cap` due to open queue size!
    for i in 5..=6 {
        ledger
            .append(
                "question.created",
                "owner",
                json!({
                    "id": format!("q_extra_{i}"),
                    "kind": "account",
                    "statement": format!("Owner queue filler {i}"),
                    "class": "private",
                    "origin": "owner",
                    "card_allowance": 1,
                    "goal": "g1",
                    "base": "b1"
                }),
            )
            .unwrap();
    }
    let mut next_day_req =
        ProposalRequest::ask("g1", "account", "Next day question when queue full");
    next_day_req.now_ts = Some("2099-01-01T00:00:00Z".to_string());
    let err_queue = stage_or_file_proposal(&mut ledger, &next_day_req).unwrap_err();
    assert!(
        err_queue.to_string().contains("strategist_cap"),
        "expected open-queue strategist_cap, got: {err_queue}"
    );
}

// ---------------------------------------------------------------------------
// M6-T06: Unsteered exploratory lane protection & outcome visibility
// ---------------------------------------------------------------------------

#[test]
fn m6_t06_unsteered_exploratory_lane_protection_and_visibility() {
    assert!(requires_unsteered_lane(3, true));
    assert!(requires_unsteered_lane(2, true));
    assert!(!requires_unsteered_lane(1, true));
    assert!(!requires_unsteered_lane(3, false));

    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    attest_claude_private(&mut ledger);
    record_charter(&mut ledger, "g1", PRIVATE_CHARTER_ENABLED_PROPOSE, "owner").unwrap();
    let (base_art, _) = setup_base_and_judge(&mut ledger, "g1");

    // Create an unsteered lane question.
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q_unsteered",
                "kind": "build",
                "statement": "Explore documentary pacing lineage",
                "pool": "documentary_pacing",
                "class": "private",
                "origin": "scheduler",
                "unsteered": true,
                "card_allowance": 3,
                "goal": "g1",
                "base": "b1"
            }),
        )
        .unwrap();
    assert!(is_question_unsteered(&ledger, "q_unsteered").unwrap());

    // Direct strategist creation on the unsteered lane is refused at the ledger layer too.
    let direct_err = ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q_illegal",
                "kind": "build",
                "statement": "Illegal strategist unsteered",
                "class": "private",
                "origin": "strategist",
                "unsteered": true,
                "card_allowance": 3,
                "goal": "g1"
            }),
        )
        .unwrap_err();
    assert!(direct_err.to_string().contains("unsteered_lane"));

    // Strategist cannot drop, pin, reopen, or steer/collide with the unsteered lane.
    for action in [
        ProposalAction::Drop,
        ProposalAction::Pin,
        ProposalAction::Reopen,
    ] {
        let req = ProposalRequest::target_action("g1", action, "q_unsteered");
        let err = stage_or_file_proposal(&mut ledger, &req).unwrap_err();
        assert!(
            err.to_string().contains("unsteered_lane"),
            "action {:?} should fail with unsteered_lane, got: {err}",
            action
        );
    }

    let mut ask_same_pool = ProposalRequest::ask("g1", "build", "Take over documentary pacing");
    ask_same_pool.pool = Some("documentary_pacing".to_string());
    assert!(stage_or_file_proposal(&mut ledger, &ask_same_pool)
        .unwrap_err()
        .to_string()
        .contains("unsteered_lane"));

    let mut ask_flagged = ProposalRequest::ask("g1", "build", "Explicitly target unsteered");
    ask_flagged.target_unsteered = true;
    assert!(stage_or_file_proposal(&mut ledger, &ask_flagged)
        .unwrap_err()
        .to_string()
        .contains("unsteered_lane"));

    // Now complete a leg on the unsteered lane with a confirmed verdict and surprise.
    let brief_blob = ledger.store_blob(b"unsteered brief").unwrap();
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l9",
                "question": "q_unsteered",
                "family": "claude",
                "provider": "claude",
                "model": "stub-claude",
                "tool_version": "1.0",
                "base": "b1",
                "commit": "1111111",
                "brief": brief_blob
            }),
        )
        .unwrap();
    setup_series_with_verdict(
        &mut ledger,
        &base_art,
        "q_unsteered",
        Some("l9"),
        "s9",
        "v9",
        "accepted",
        1.42,
        0.11,
    );
    let result_blob = ledger
        .store_blob(
            serde_json::to_vec(&json!({
                "v": 1,
                "question": "q_unsteered",
                "answer": "decisive",
                "summary": "Quiet openings beat loud hooks on retention.",
                "commit": "1111111",
                "evidence": ["v9"],
                "cards": [],
                "surprises": ["quiet openings outperformed loud hooks on 7-day net subscribers"],
                "unfinished": ""
            }))
            .unwrap()
            .as_slice(),
        )
        .unwrap();
    ledger
        .append(
            "leg.ended",
            "runner",
            json!({
                "id": "l9",
                "state": "closed",
                "end_class": "OK",
                "commit": "1111111",
                "result": result_blob
            }),
        )
        .unwrap();

    // Unsteered lane's unembargoed verdict & surprise ARE visible in the strategist's next snapshot!
    let claude_vc = compute_vendor_clearance(&ledger, "claude").unwrap();
    let snap = export_filtered_ledger_for_strategist(&ledger, "g1", &claude_vc).unwrap();
    let v9 = snap
        .verdicts
        .iter()
        .find(|v| v.id == "v9")
        .expect("unsteered verdict must appear in strategist snapshot");
    assert!(v9.unsteered);
    assert!((v9.mean - 1.42).abs() < 1e-9);

    let l9_out = snap
        .leg_outcomes
        .iter()
        .find(|l| l.leg_id == "l9")
        .expect("unsteered leg outcome must appear in strategist snapshot");
    assert!(l9_out.unsteered);
    assert!(l9_out
        .surprises
        .iter()
        .any(|s| s.contains("quiet openings outperformed loud hooks")));
}

// ---------------------------------------------------------------------------
// M6-T08: Team feed works with supervisor down and withholds embargoed records
// ---------------------------------------------------------------------------

#[test]
fn m6_t08_team_feed_chronological_and_withholds_embargoed() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    attest_claude_private(&mut ledger);
    record_charter(&mut ledger, "g1", PRIVATE_CHARTER_ENABLED_PROPOSE, "owner").unwrap();
    let (base_art, _) = setup_base_and_judge(&mut ledger, "g1");

    // Mark supervisor as stopped to confirm read-only feed works with supervisor down.
    ledger
        .append(
            "supervisor.stopped",
            "supervisor",
            json!({"reason": "owner"}),
        )
        .unwrap();

    // Unembargoed question + closed leg with card & surprise + decisive verdict + closure.
    ledger
        .append(
            "question.created",
            "owner",
            json!({
                "id": "q1",
                "kind": "build",
                "statement": "Improve intro pacing",
                "class": "private",
                "origin": "owner",
                "card_allowance": 3,
                "goal": "g1",
                "base": "b1"
            }),
        )
        .unwrap();
    let b_blob = ledger.store_blob(b"brief-1").unwrap();
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l1",
                "question": "q1",
                "family": "claude",
                "provider": "claude",
                "model": "stub",
                "tool_version": "1.0",
                "base": "b1",
                "commit": "1111111",
                "brief": b_blob
            }),
        )
        .unwrap();
    setup_series_with_verdict(
        &mut ledger,
        &base_art,
        "q1",
        Some("l1"),
        "s1",
        "v1",
        "accepted",
        0.92,
        0.10,
    );
    let res1 = ledger
        .store_blob(
            serde_json::to_vec(&json!({
                "v": 1,
                "question": "q1",
                "answer": "decisive",
                "summary": "Trimmed intro improved retention.",
                "commit": "1111111",
                "evidence": ["v1"],
                "cards": [{"mechanism": "shorter hook", "origin": "derived", "count": "2s saved", "cheapest_test": "A/B"}],
                "surprises": ["viewers rewatched chapter 2"],
                "unfinished": ""
            }))
            .unwrap()
            .as_slice(),
        )
        .unwrap();
    ledger
        .append(
            "leg.ended",
            "runner",
            json!({"id": "l1", "state": "closed", "end_class": "OK", "result": res1}),
        )
        .unwrap();
    ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c_card_vis",
                "kind": "card",
                "statement": "Shorter hook reduces early drop",
                "origin": "derived",
                "leg": "l1",
                "evidence": ["v1"],
                "class": "private",
                "mechanism": "shorter hook",
                "count": "2s saved",
                "cheapest_test": "A/B"
            }),
        )
        .unwrap();

    // Embargoed leg + embargoed card on open question q2 (no verdict yet!).
    ledger
        .append(
            "question.created",
            "owner",
            json!({
                "id": "q2",
                "kind": "build",
                "statement": "Embargoed experiment",
                "class": "private",
                "origin": "owner",
                "card_allowance": 3,
                "goal": "g1",
                "base": "b1"
            }),
        )
        .unwrap();
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l2",
                "question": "q2",
                "family": "gpt",
                "provider": "codex",
                "model": "stub",
                "tool_version": "1.0",
                "base": "b1",
                "commit": "1111111",
                "brief": b_blob
            }),
        )
        .unwrap();
    let res2 = ledger
        .store_blob(
            serde_json::to_vec(&json!({
                "v": 1,
                "question": "q2",
                "answer": "partial",
                "summary": "EMBARGO-LEG-SUMMARY 9876.5",
                "commit": "1111111",
                "evidence": [],
                "cards": [{"mechanism": "EMBARGO-CANARY-CARD", "origin": "guessed", "count": "9876.5", "cheapest_test": "t"}],
                "surprises": ["EMBARGO-SURPRISE"],
                "unfinished": ""
            }))
            .unwrap()
            .as_slice(),
        )
        .unwrap();
    ledger
        .append(
            "leg.ended",
            "runner",
            json!({"id": "l2", "state": "closed", "end_class": "OK", "result": res2}),
        )
        .unwrap();
    ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c_card_emb",
                "kind": "card",
                "statement": "EMBARGO-CANARY-CARD with 9876.5",
                "origin": "guessed",
                "leg": "l2",
                "evidence": [],
                "class": "private",
                "embargo": "q2",
                "mechanism": "EMBARGO-CANARY-CARD"
            }),
        )
        .unwrap();

    // Base promotion, closure, observation, and waiting proposal.
    let b2_art = ledger.store_blob(b"base-2-art").unwrap();
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({"hash": b2_art, "commit": "2222222", "use": "base", "toolchain": "toy", "flags": "rel"}),
        )
        .unwrap();
    ledger
        .append(
            "base.changed",
            "bench",
            json!({
                "id": "b2",
                "commit": "2222222",
                "artifact": b2_art,
                "origin": "ours",
                "lineage": "main",
                "parent": "b1",
                "verdict": "v1",
                "class": "private",
                "audit": "pass",
                "owner_confirmed": true
            }),
        )
        .unwrap();
    setup_series_with_verdict(
        &mut ledger,
        &base_art,
        "q1",
        None,
        "s_w",
        "v_w",
        "worse",
        -0.5,
        0.1,
    );
    ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c_close_feed",
                "kind": "closure",
                "statement": "Closed loud music form on b1",
                "origin": "derived",
                "evidence": ["v_w"],
                "class": "private",
                "base": "b1",
                "form": "loud music",
                "reason": "v_w",
                "scope": "b1 loud music",
                "verdict": "v_w"
            }),
        )
        .unwrap();
    ledger
        .append(
            "observation.recorded",
            "watcher",
            json!({
                "id": "o1",
                "metric": "subs_24h",
                "value": 55.0,
                "source": "interface",
                "horizon_s": 86400
            }),
        )
        .unwrap();
    let prop_req = ProposalRequest::ask("g1", "account", "Analyze chapter 2 rewatch behavior");
    stage_or_file_proposal(&mut ledger, &prop_req).unwrap();

    // Build feed with supervisor stopped!
    let feed = build_team_feed(&ledger, Some("g1"), None).unwrap();
    assert!(feed.withheld_embargoed >= 2);

    // Chronological order check.
    for pair in feed.items.windows(2) {
        assert!(
            (pair[0].ts.as_str(), pair[0].record_id.as_str())
                <= (pair[1].ts.as_str(), pair[1].record_id.as_str())
        );
    }

    let kinds: Vec<&str> = feed.items.iter().map(|i| i.kind.as_str()).collect();
    assert!(kinds.contains(&"leg_outcome"));
    assert!(kinds.contains(&"verdict"));
    assert!(kinds.contains(&"card"));
    assert!(kinds.contains(&"base_promoted"));
    assert!(kinds.contains(&"closure"));
    assert!(kinds.contains(&"observation"));
    assert!(kinds.contains(&"proposal_waiting"));

    let json_str = serde_json::to_string(&feed).unwrap();
    let plain_str = feed.format_plain_text();
    assert!(json_str.contains("viewers rewatched chapter 2"));
    assert!(json_str.contains("Trimmed intro improved retention"));
    for forbidden in [
        "EMBARGO-CANARY-CARD",
        "EMBARGO-LEG-SUMMARY",
        "EMBARGO-SURPRISE",
        "9876.5",
    ] {
        assert!(
            !json_str.contains(forbidden),
            "embargoed data '{forbidden}' leaked into feed JSON"
        );
        assert!(
            !plain_str.contains(forbidden),
            "embargoed data '{forbidden}' leaked into feed plain text"
        );
    }
}

// ---------------------------------------------------------------------------
// M6-T09: Privacy clearance, secrets wall & debrief isolation
// ---------------------------------------------------------------------------

#[test]
fn m6_t09_privacy_clearance_secrets_wall_and_debrief_isolation() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    attest_claude_private(&mut ledger);
    record_charter(&mut ledger, "g1", PRIVATE_CHARTER_ENABLED_PROPOSE, "owner").unwrap();
    let (base_art, _) = setup_base_and_judge(&mut ledger, "g1");

    // 1. Google (`agy`) is `open`-only by default (D36) -> REFUSED on `private` goal with `class`.
    let google_vc = compute_vendor_clearance(&ledger, "agy").unwrap();
    assert_eq!(google_vc.clearance, PrivacyClass::Open);
    let google_err = export_filtered_ledger_for_strategist(&ledger, "g1", &google_vc).unwrap_err();
    assert!(
        google_err.to_string().contains("class"),
        "expected class refusal for open-only Google, got: {google_err}"
    );

    // 2. Plant canaries in EVERY restricted store:
    // (a) Held audit report blob
    let audit_blob = ledger.store_blob(b"CANARY-HELD-AUDIT-01").unwrap();
    ledger
        .append(
            "judge.tested",
            "bench",
            json!({"judge": "k1", "report": audit_blob, "failed": []}),
        )
        .unwrap();

    // (b) Anchor set & owner ratings outside `fit` (`test`, `audit`, `retest`, `promotion`)
    ledger
        .append(
            "anchors.recorded",
            "bench",
            json!({
                "id": "n1",
                "goal": "g1",
                "hash": "anchorhash",
                "items": ["CANARY-ANCHOR-ITEM"],
                "pairs": ["CANARY-RATING-PAIR-02"]
            }),
        )
        .unwrap();
    for use_kind in ["test", "audit", "retest", "promotion"] {
        ledger
            .append(
                "rating.recorded",
                "owner",
                json!({
                    "set": "n1",
                    "pair": format!("CANARY-RATING-PAIR-02-{use_kind}"),
                    "choice": "a",
                    "use": use_kind
                }),
            )
            .unwrap();
    }

    // (c) Held seed in `state`
    ledger
        .append(
            "control.changed",
            "supervisor",
            json!({"control": "held_seed:g1", "seed": "CANARY-HELD-SEED-03"}),
        )
        .unwrap();

    // (d) Exploit & exploit series/verdict
    let exp_art = ledger.store_blob(b"exp-bin").unwrap();
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({"hash": exp_art, "commit": "exp_commit", "use": "exploit", "toolchain": "t", "flags": "f"}),
        )
        .unwrap();
    ledger
        .append(
            "exploit.changed",
            "bench",
            json!({
                "id": "z1",
                "judge": "k1",
                "state": "guarded",
                "mechanism": "CANARY-EXPLOIT-04",
                "commit": "exp_commit"
            }),
        )
        .unwrap();
    ledger
        .append(
            "series.opened",
            "bench",
            json!({
                "id": "s_exp",
                "use": "exploit",
                "base": "b1",
                "base_artifact": base_art,
                "artifact": exp_art,
                "evaluator_id": "eval-1",
                "protocol_version": 1,
                "judge_lock": LOCK_A
            }),
        )
        .unwrap();
    ledger
        .append(
            "verdict.recorded",
            "bench",
            json!({
                "id": "v_exp",
                "series": "s_exp",
                "outcome": "accepted",
                "mean": 99.0,
                "se": 0.01,
                "jobs": ["j_exp"],
                "plan": {},
                "protocol_version": 1,
                "judge_lock": LOCK_A,
                "origin": "measured"
            }),
        )
        .unwrap();

    // (e) Raw vendor stream + normal stream + debrief transcript on closed leg `l1`
    ledger
        .append(
            "question.created",
            "owner",
            json!({
                "id": "q1",
                "kind": "build",
                "statement": "Normal work question",
                "class": "private",
                "origin": "owner",
                "card_allowance": 3,
                "goal": "g1",
                "base": "b1"
            }),
        )
        .unwrap();
    let brief_blob = ledger.store_blob(b"brief").unwrap();
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l1",
                "question": "q1",
                "family": "claude",
                "provider": "claude",
                "model": "stub",
                "tool_version": "1.0",
                "base": "b1",
                "commit": "1111111",
                "brief": brief_blob,
                "state": "running"
            }),
        )
        .unwrap();

    // Debriefing a RUNNING leg is refused with `leg_running` (D63).
    let debrief_blob = ledger
        .store_blob(b"Owner 1-on-1 secret: CANARY-DEBRIEF-TRANSCRIPT-07")
        .unwrap();
    let run_debrief_err = ledger
        .append(
            "debrief.recorded",
            "runner",
            json!({
                "id": "db_bad",
                "leg": "l1",
                "mode": "resume",
                "provider": "claude",
                "transcript": debrief_blob
            }),
        )
        .unwrap_err();
    assert!(run_debrief_err.to_string().contains("leg_running"));

    let raw_stream_blob = ledger.store_blob(b"CANARY-RAW-STREAM-05").unwrap();
    let norm_stream_blob = ledger.store_blob(b"CANARY-NORM-STREAM-05").unwrap();
    let clean_result = ledger
        .store_blob(
            serde_json::to_vec(&json!({
                "v": 1,
                "question": "q1",
                "answer": "decisive",
                "summary": "Clean public-safe summary.",
                "commit": "1111111",
                "evidence": [],
                "cards": [],
                "surprises": [],
                "unfinished": ""
            }))
            .unwrap()
            .as_slice(),
        )
        .unwrap();
    ledger
        .append(
            "leg.ended",
            "runner",
            json!({
                "id": "l1",
                "state": "closed",
                "end_class": "OK",
                "result": clean_result,
                "raw": raw_stream_blob,
                "stream": norm_stream_blob
            }),
        )
        .unwrap();
    ledger
        .append(
            "question.changed",
            "runner",
            json!({"id": "q1", "state": "closed", "reason": "done"}),
        )
        .unwrap();
    // Now that l1 is closed, debrief.recorded succeeds.
    ledger
        .append(
            "debrief.recorded",
            "runner",
            json!({
                "id": "db1",
                "leg": "l1",
                "mode": "resume",
                "provider": "claude",
                "transcript": debrief_blob
            }),
        )
        .unwrap();

    // (f) Embargoed card claim
    ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c_emb",
                "kind": "card",
                "statement": "CANARY-EMBARGOED-CARD-06",
                "origin": "guessed",
                "evidence": [],
                "class": "private",
                "embargo": "s_pending"
            }),
        )
        .unwrap();

    // (g) Claim sealed to another family (`gpt`)
    ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c_sealed_gpt",
                "kind": "fact",
                "statement": "CANARY-SEALED-GPT-08",
                "origin": "derived",
                "evidence": [],
                "class": "sealed",
                "sealed_to": "gpt"
            }),
        )
        .unwrap();

    // (h) Strategist cannot write measured/observed/graded/owner claims.
    for forbidden_origin in ["measured", "observed", "graded", "owner"] {
        let err = ledger
            .append(
                "claim.added",
                "runner",
                json!({
                    "id": format!("c_forb_{forbidden_origin}"),
                    "kind": "note",
                    "statement": "Strategist trying forbidden origin",
                    "origin": forbidden_origin,
                    "source": "strategist",
                    "class": "private"
                }),
            )
            .unwrap_err();
        assert!(matches!(err, HxCoreError::Epistemic(_)));
    }

    // 3. Export snapshot for cleared Claude strategist and verify ZERO canaries leak!
    let claude_vc = compute_vendor_clearance(&ledger, "claude").unwrap();
    assert_eq!(claude_vc.clearance, PrivacyClass::Private);
    let snap = export_filtered_ledger_for_strategist(&ledger, "g1", &claude_vc).unwrap();
    assert!(snap.web_search_disabled);
    assert!(snap.vendor_feedback_disabled);

    let snap_json = snap.to_canonical_json().unwrap();
    for canary in [
        "CANARY-HELD-AUDIT-01",
        "CANARY-ANCHOR-ITEM",
        "CANARY-RATING-PAIR-02",
        "CANARY-HELD-SEED-03",
        "CANARY-EXPLOIT-04",
        "v_exp",
        "CANARY-RAW-STREAM-05",
        "CANARY-NORM-STREAM-05",
        "CANARY-EMBARGOED-CARD-06",
        "CANARY-DEBRIEF-TRANSCRIPT-07",
        "CANARY-SEALED-GPT-08",
    ] {
        assert!(
            !snap_json.contains(canary),
            "restricted canary '{canary}' leaked into strategist snapshot!"
        );
    }

    // Also verify debrief transcript never enters facts, runs, or worker briefs (D63).
    let gate = DispatchGate::new(PrivacyClass::Private, "claude");
    let facts = gate.filter_facts(&ledger, None, None, None).unwrap();
    assert!(!serde_json::to_string(&facts)
        .unwrap()
        .contains("CANARY-DEBRIEF-TRANSCRIPT-07"));
    let runs = gate.filter_runs(&ledger, &RunsFilter::default()).unwrap();
    assert!(!serde_json::to_string(&runs)
        .unwrap()
        .contains("CANARY-DEBRIEF-TRANSCRIPT-07"));
    let worker_brief = compile_brief(
        &ledger,
        &BriefRequest::new("l2", "q1", "claude", PrivacyClass::Private),
    )
    .unwrap();
    assert!(!worker_brief.text.contains("CANARY-DEBRIEF-TRANSCRIPT-07"));
    assert!(validate_strategist_notebook(&ledger, "Debrief says 42 [db1].").is_err());
}

// ---------------------------------------------------------------------------
// M6-T10: 28-table rebuild and crash recovery
// ---------------------------------------------------------------------------

#[test]
fn m6_t10_rebuild_28_tables_and_torn_wakeup_recovery() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    assert_eq!(all_table_names().len(), 28);

    attest_claude_private(&mut ledger);
    record_charter(&mut ledger, "g1", PRIVATE_CHARTER_ENABLED_PROPOSE, "owner").unwrap();
    let (_base_art, _) = setup_base_and_judge(&mut ledger, "g1");

    // Record strategist wake-up, notebook, digest, staged/accepted/rejected proposals, unsteered q, debrief.
    ledger
        .append(
            "strategist.woke",
            "runner",
            json!({
                "id": "sr1",
                "goal": "g1",
                "trigger": "event",
                "provider": "claude",
                "model": "stub-claude",
                "tool_version": "1.0",
                "tokens": {"input": 400, "output": 120},
                "quota_before": 0.05,
                "quota_after": 0.06
            }),
        )
        .unwrap();
    record_strategist_notebook(
        &mut ledger,
        "g1",
        "sr1",
        "Active goal horizon confirmed [g1].\n",
        Some("All quiet on g1."),
        false,
    )
    .unwrap();

    let pr1 = match stage_or_file_proposal(
        &mut ledger,
        &ProposalRequest::ask("g1", "account", "Measure retention drop by chapter"),
    )
    .unwrap()
    {
        ProposalOutcome::Staged { proposal_id, .. } => proposal_id,
        other => panic!("expected staged, got {other:?}"),
    };
    let pr2 = match stage_or_file_proposal(
        &mut ledger,
        &ProposalRequest::ask("g1", "build", "Explore pacing variant A"),
    )
    .unwrap()
    {
        ProposalOutcome::Staged { proposal_id, .. } => proposal_id,
        other => panic!("expected staged, got {other:?}"),
    };
    accept_proposal(&mut ledger, &pr1, "owner").unwrap();
    reject_proposal(&mut ledger, &pr2, Some("defer"), "owner").unwrap();

    // Unsteered lane question + closed leg + debrief.
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q_un",
                "kind": "build",
                "statement": "Unsteered exploration",
                "class": "private",
                "origin": "scheduler",
                "unsteered": true,
                "card_allowance": 3,
                "goal": "g1",
                "base": "b1"
            }),
        )
        .unwrap();
    let brief_blob = ledger.store_blob(b"unsteered brief").unwrap();
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l1",
                "question": "q_un",
                "family": "claude",
                "provider": "claude",
                "model": "stub",
                "tool_version": "1.0",
                "base": "b1",
                "commit": "1111111",
                "brief": brief_blob
            }),
        )
        .unwrap();
    ledger
        .append(
            "leg.ended",
            "runner",
            json!({"id": "l1", "state": "closed", "end_class": "OK"}),
        )
        .unwrap();
    let tr_blob = ledger.store_blob(b"debrief transcript text").unwrap();
    ledger
        .append(
            "debrief.recorded",
            "runner",
            json!({
                "id": "db1",
                "leg": "l1",
                "mode": "fallback",
                "provider": "claude",
                "transcript": tr_blob,
                "seconds": 95.0
            }),
        )
        .unwrap();

    assert!(ledger.verify().unwrap());
    let export_before = ledger.export_all_tables_canonical().unwrap();
    let view_path = ledger.view_path().to_path_buf();
    let events_path = ledger.events_path().to_path_buf();
    drop(ledger);

    // Delete view.sqlite and reopen -> rebuilt view must match byte-for-byte!
    fs::remove_file(&view_path).unwrap();
    let mut reopened = Ledger::open(dir.path()).unwrap();
    assert!(reopened.verify().unwrap());
    assert_eq!(
        reopened.export_all_tables_canonical().unwrap(),
        export_before
    );

    let report = reopened.rebuild().unwrap();
    assert!(report.torn_line.is_none());
    assert!(report.verdict_mismatches.is_empty());
    assert_eq!(
        reopened.export_all_tables_canonical().unwrap(),
        export_before
    );
    assert_eq!(
        list_proposals(&reopened, Some("g1"), None).unwrap().len(),
        2
    );
    assert!(is_question_unsteered(&reopened, "q_un").unwrap());
    drop(reopened);

    // Simulate kill -9 mid-write during a strategist.woke event (torn last line).
    let torn = r#"{"v":1,"seq":999,"ts":"2027-01-10T00:00:00.000Z","type":"strategist.wo"#;
    {
        let mut f = OpenOptions::new().append(true).open(&events_path).unwrap();
        f.write_all(torn.as_bytes()).unwrap();
        f.sync_all().unwrap();
    }
    fs::remove_file(&view_path).unwrap();

    let recovered = Ledger::open(dir.path()).unwrap();
    assert!(recovered.last_repair().is_some());
    assert!(recovered.verify().unwrap());
    assert_eq!(
        list_proposals(&recovered, Some("g1"), None).unwrap().len(),
        2
    );
}
