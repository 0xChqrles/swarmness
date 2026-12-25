use hx_core::{
    compile_brief, import_notes, sha256_hex, validate_brief_citations, validate_result_json,
    AccountRow, BoardEntry, BriefMode, BriefRequest, HandoffContext, HxCoreError, Ledger,
    PrivacyClass, ReopenContext, ACCOUNT_TEMPLATE, BUILD_TEMPLATE, MAX_FACT_LINES,
};
use serde_json::json;
use tempfile::TempDir;

const LOCK_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn setup_base(ledger: &mut Ledger, base_id: &str, commit: &str, class: &str) -> String {
    let art = ledger
        .store_blob(format!("binary-{base_id}-{commit}").as_bytes())
        .unwrap();
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({
                "hash": art,
                "commit": commit,
                "use": "base",
                "toolchain": "toy-1",
                "flags": "release",
                "expected_path": "base"
            }),
        )
        .unwrap();
    ledger
        .append(
            "artifact.checked",
            "bench",
            json!({"hash": art, "exact": true, "checks": {"full": true}}),
        )
        .unwrap();
    ledger
        .append(
            "base.changed",
            "bench",
            json!({
                "id": base_id,
                "commit": commit,
                "artifact": art,
                "origin": "public",
                "lineage": "main",
                "class": class
            }),
        )
        .unwrap();
    art
}

fn setup_series_and_verdict(
    ledger: &mut Ledger,
    base_id: &str,
    base_art: &str,
    question_id: &str,
    verdict_id: &str,
    outcome: &str,
    (mean, se): (f64, f64),
) -> String {
    let cand_art = ledger
        .store_blob(format!("cand-{verdict_id}").as_bytes())
        .unwrap();
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({
                "hash": cand_art,
                "commit": "3e1b7a9",
                "use": "candidate",
                "toolchain": "toy-1",
                "flags": "release",
                "expected_path": "fast"
            }),
        )
        .unwrap();
    let s_id = ledger.next_id("s").unwrap();
    ledger
        .append(
            "series.opened",
            "bench",
            json!({
                "id": s_id,
                "use": "candidate",
                "question": question_id,
                "base": base_id,
                "base_artifact": base_art,
                "artifact": cand_art,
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
                "id": verdict_id,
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
                "origin": "measured"
            }),
        )
        .unwrap();
    s_id
}

fn record_leg_started(
    ledger: &mut Ledger,
    leg_id: &str,
    question_id: &str,
    family: &str,
    (base_id, commit): (&str, &str),
    brief_text: &str,
    ceiling_minutes: u32,
) {
    let brief_hash = ledger.store_blob(brief_text.as_bytes()).unwrap();
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": leg_id,
                "question": question_id,
                "family": family,
                "provider": family,
                "model": "test-model",
                "tool_version": "1.0.0",
                "base": base_id,
                "commit": commit,
                "brief": brief_hash,
                "quota_before": [{"window": "week", "used": 0.1}],
                "ceiling_minutes": ceiling_minutes
            }),
        )
        .unwrap();
}

#[test]
fn templates_hold_no_bare_digits() {
    assert!(
        !ACCOUNT_TEMPLATE.chars().any(|c| c.is_ascii_digit()),
        "account.txt must contain no digits in fixed template prose"
    );
    assert!(
        !BUILD_TEMPLATE.chars().any(|c| c.is_ascii_digit()),
        "build.txt must contain no digits in fixed template prose"
    );
}

#[test]
fn m1_t04a_account_and_build_briefs_strict_citations() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    let base_art = setup_base(&mut ledger, "b5", "9f2ca11", "open");

    // Measured price claim on pool P.
    ledger
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c88",
                "kind": "price",
                "statement": "Removing the cost of alpha gains 3.1",
                "origin": "measured",
                "evidence": ["s11"],
                "class": "private",
                "base": "b5",
                "scope": "this arm, this base",
                "topics": ["alpha", "P"],
                "removed": "alpha",
                "value": 3.1,
                "se": 0.18,
                "jobs": 2,
                "pool": "P"
            }),
        )
        .unwrap();

    // Derived fact & measured fact & guessed fact (guessed MUST be excluded!).
    ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c71",
                "kind": "fact",
                "statement": "Phase B copies 118 bytes while contract requires 100 bytes (excess 18)",
                "origin": "derived",
                "evidence": ["t410"],
                "class": "private",
                "base": "b5",
                "topics": ["P", "alpha"]
            }),
        )
        .unwrap();
    ledger
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c72",
                "kind": "fact",
                "statement": "Standing counter shows 44 stalls per pass",
                "origin": "measured",
                "evidence": ["t410"],
                "class": "private",
                "base": "b5",
                "topics": ["P", "alpha"]
            }),
        )
        .unwrap();
    ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c73",
                "kind": "fact",
                "statement": "Guessed unverified gain of 9.5 units",
                "origin": "guessed",
                "evidence": [],
                "class": "private",
                "base": "b5",
                "topics": ["P", "alpha"]
            }),
        )
        .unwrap();

    // Account question `q10` and priced build question `q12`.
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q10",
                "kind": "account",
                "statement": "Account for subsystem alpha on the current base",
                "pool": "P",
                "class": "private",
                "card_allowance": 2,
                "origin": "scheduler",
                "base": "b5"
            }),
        )
        .unwrap();
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q12",
                "kind": "build",
                "statement": "Capture at least 1.0 of the 3.1 units measured on pool P",
                "pool": "P",
                "price": "c88",
                "target": 1.0,
                "class": "private",
                "card_allowance": 3,
                "origin": "account",
                "base": "b5"
            }),
        )
        .unwrap();

    // Verdict + closure + piece.
    setup_series_and_verdict(
        &mut ledger,
        "b5",
        &base_art,
        "q12",
        "v31",
        "level",
        (0.02, 0.09),
    );
    ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c93",
                "kind": "closure",
                "statement": "Form A did not capture pool P",
                "origin": "derived",
                "evidence": ["v31"],
                "class": "private",
                "base": "b5",
                "pool": "P",
                "topics": ["P"],
                "form": "form A, commit 3e1b",
                "reason": "c72",
                "scope": "base b5, form A only",
                "verdict": "v31"
            }),
        )
        .unwrap();
    let patch_blob = ledger
        .store_blob(b"diff --git a/src/a.rs b/src/a.rs")
        .unwrap();
    ledger
        .append(
            "piece.changed",
            "bench",
            json!({
                "id": "p3",
                "state": "confirmed",
                "question": "q12",
                "patch": patch_blob,
                "switch": "P1",
                "value": 0.45,
                "se": 0.11,
                "base": "b5",
                "verdict": "v31",
                "class": "private"
            }),
        )
        .unwrap();

    // Active leg on board.
    record_leg_started(
        &mut ledger,
        "l1",
        "q10",
        "gpt",
        ("b5", "9f2ca11"),
        "brief",
        90,
    );

    // 1. Compile `account` brief.
    let mut acct_req = BriefRequest::new("l2", "q10", "claude", PrivacyClass::Private);
    acct_req.subsystem = Some("alpha".to_string());
    acct_req.editable = vec!["src/alpha.rs".to_string()];
    let acct_brief = compile_brief(&ledger, &acct_req).unwrap();
    assert_eq!(acct_brief.sha256, sha256_hex(acct_brief.text.as_bytes()));
    assert_eq!(acct_brief.class, PrivacyClass::Private);
    assert_eq!(acct_brief.line_count, acct_brief.text.lines().count());
    assert!(acct_brief.text.contains("kind account"));
    assert!(
        acct_brief.text.contains("must / does / excess / owner")
            || acct_brief.text.contains("- must:")
    );
    assert!(!acct_brief.text.contains("Guessed unverified gain"));
    assert!(acct_brief.text.contains("c72, measured"));
    assert!(acct_brief.text.contains("c71, derived"));
    // Measured facts come before derived facts.
    assert!(
        acct_brief.text.find("[c72, measured]").unwrap()
            < acct_brief.text.find("[c71, derived]").unwrap()
    );
    // Record leg.started and run standalone strict validator.
    record_leg_started(
        &mut ledger,
        "l2",
        "q10",
        "claude",
        ("b5", "9f2ca11"),
        &acct_brief.text,
        90,
    );
    validate_brief_citations(&ledger, &acct_brief.text).unwrap();

    // 2. Compile priced `build` brief (including account rows).
    let mut build_req = BriefRequest::new("l3", "q12", "claude", PrivacyClass::Private);
    build_req.editable = vec!["src/alpha.rs".to_string()];
    build_req.account_rows = vec![AccountRow {
        what: "phase B copy".to_string(),
        must: 100.0,
        does: 118.0,
        excess: 18.0,
        unit: "bytes".to_string(),
        owner: "alpha".to_string(),
        evidence: vec!["c71".to_string()],
    }];
    let build_brief = compile_brief(&ledger, &build_req).unwrap();
    assert!(build_brief
        .text
        .contains("This pool was measured at 3.1 units (standard error 0.18, 2 jobs) [c88]"));
    assert!(build_brief.text.contains("Assume an exact form exists"));
    assert!(build_brief.text.contains("Target: 1.0 units [q12]."));
    assert!(build_brief.text.contains("form A, commit 3e1b"));
    assert!(build_brief.text.contains("piece p3"));
    assert!(build_brief
        .text
        .contains("q10 | kind account | pool P | family gpt"));
    assert!(!build_brief.text.contains("Guessed unverified gain"));

    record_leg_started(
        &mut ledger,
        "l3",
        "q12",
        "claude",
        ("b5", "9f2ca11"),
        &build_brief.text,
        90,
    );
    validate_brief_citations(&ledger, &build_brief.text).unwrap();
}

#[test]
fn m1_t04a_rejects_uncited_and_mismatched_numbers() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    setup_base(&mut ledger, "b1", "a1b2c3d", "open");

    ledger
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c1",
                "kind": "price",
                "statement": "Removing beta gains 2.5",
                "origin": "measured",
                "evidence": ["s1"],
                "class": "private",
                "base": "b1",
                "removed": "beta",
                "value": 2.5,
                "se": 0.12,
                "jobs": 2,
                "pool": "beta"
            }),
        )
        .unwrap();
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q1",
                "kind": "build",
                "statement": "Capture at least 1.0 of the 2.5 units on beta",
                "pool": "beta",
                "price": "c1",
                "target": 1.0,
                "class": "private",
                "card_allowance": 3,
                "origin": "account",
                "base": "b1"
            }),
        )
        .unwrap();

    let req = BriefRequest::new("l1", "q1", "claude", PrivacyClass::Private);
    let compiled = compile_brief(&ledger, &req).unwrap();
    record_leg_started(
        &mut ledger,
        "l1",
        "q1",
        "claude",
        ("b1", "a1b2c3d"),
        &compiled.text,
        90,
    );
    validate_brief_citations(&ledger, &compiled.text).unwrap();

    // 1. Bare uncited number added to prose -> MUST FAIL.
    let with_bare_num = format!("{}\nTry 5 variants.\n", compiled.text);
    assert!(matches!(
        validate_brief_citations(&ledger, &with_bare_num),
        Err(HxCoreError::Epistemic(ref msg)) if msg.contains("uncited_number")
    ));

    // 2. Number citing a nonexistent record ID -> MUST FAIL.
    let with_unknown_id = format!("{}\nGain is 2.5 [c999].\n", compiled.text);
    assert!(matches!(
        validate_brief_citations(&ledger, &with_unknown_id),
        Err(HxCoreError::Epistemic(ref msg)) if msg.contains("c999")
    ));

    // 3. Number citing an existing record that holds a DIFFERENT number -> MUST FAIL.
    let with_wrong_num = compiled.text.replace("at 2.5 units", "at 9.9 units");
    assert!(matches!(
        validate_brief_citations(&ledger, &with_wrong_num),
        Err(HxCoreError::Epistemic(ref msg)) if msg.contains("9.9")
    ));

    // 4. Tampered leg ceiling -> MUST FAIL.
    let with_wrong_ceiling = compiled.text.replace("90 [l1]", "95 [l1]");
    assert!(matches!(
        validate_brief_citations(&ledger, &with_wrong_ceiling),
        Err(HxCoreError::Epistemic(ref msg)) if msg.contains("95")
    ));

    // 5. Question statement containing an uncited number not backed elsewhere -> compilation FAILS.
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q2",
                "kind": "build",
                "statement": "Capture 7.7 units invented out of thin air",
                "pool": "beta",
                "price": "c1",
                "target": 1.0,
                "class": "private",
                "card_allowance": 3,
                "origin": "owner",
                "base": "b1"
            }),
        )
        .unwrap();
    let bad_req = BriefRequest::new("l2", "q2", "claude", PrivacyClass::Private);
    assert!(matches!(
        compile_brief(&ledger, &bad_req),
        Err(HxCoreError::Epistemic(ref msg)) if msg.contains("7.7")
    ));
}

#[test]
fn d28_unpriced_and_non_measured_price_omit_conviction_prose() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    setup_base(&mut ledger, "b1", "a1b2c3d", "open");

    // Unpriced build question.
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q1",
                "kind": "build",
                "statement": "Explore pool gamma without a price yet",
                "pool": "gamma",
                "class": "private",
                "card_allowance": 3,
                "origin": "owner",
                "base": "b1"
            }),
        )
        .unwrap();

    let req = BriefRequest::new("l1", "q1", "claude", PrivacyClass::Private);
    let brief = compile_brief(&ledger, &req).unwrap();
    assert!(brief
        .text
        .contains("This question has no price on this base."));
    assert!(!brief.text.contains("This pool was measured at"));
    assert!(!brief.text.contains("Assume an exact form exists"));

    // Non-measured price claim (origin = derived, not measured) must ALSO never emit conviction prose.
    ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c1",
                "kind": "price",
                "statement": "Derived estimate of 4.0",
                "origin": "derived",
                "evidence": [],
                "class": "private",
                "base": "b1",
                "removed": "gamma",
                "value": 4.0,
                "pool": "gamma"
            }),
        )
        .unwrap();
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q2",
                "kind": "build",
                "statement": "Explore pool gamma with derived estimate",
                "pool": "gamma",
                "price": "c1",
                "class": "private",
                "card_allowance": 3,
                "origin": "owner",
                "base": "b1"
            }),
        )
        .unwrap();
    let req2 = BriefRequest::new("l2", "q2", "claude", PrivacyClass::Private);
    let brief2 = compile_brief(&ledger, &req2).unwrap();
    assert!(!brief2.text.contains("This pool was measured at"));
    assert!(!brief2.text.contains("Assume an exact form exists"));
}

#[test]
fn d11_stale_price_refuses_build() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    setup_base(&mut ledger, "b1", "aaaa111", "open");

    ledger
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c1",
                "kind": "price",
                "statement": "Removing alpha gains 2.2",
                "origin": "measured",
                "evidence": ["s1"],
                "class": "private",
                "base": "b1",
                "removed": "alpha",
                "value": 2.2,
                "se": 0.15,
                "jobs": 2,
                "pool": "alpha"
            }),
        )
        .unwrap();
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q1",
                "kind": "build",
                "statement": "Capture pool alpha",
                "pool": "alpha",
                "price": "c1",
                "target": 1.0,
                "class": "private",
                "card_allowance": 3,
                "origin": "account",
                "base": "b1"
            }),
        )
        .unwrap();

    // Compiles fine before base change.
    let req = BriefRequest::new("l1", "q1", "claude", PrivacyClass::Private);
    assert!(compile_brief(&ledger, &req).is_ok());

    // Base change to b2 automatically marks all prices from b1 stale (D11).
    setup_base(&mut ledger, "b2", "bbbb222", "open");
    let err = compile_brief(&ledger, &req).unwrap_err();
    assert!(
        matches!(err, HxCoreError::Epistemic(ref msg) if msg.contains("stale_price")),
        "expected stale_price refusal, got: {err:?}"
    );

    // Imported price (origin='read', stale=true by definition) is also refused.
    let imported = import_notes(
        &mut ledger,
        r#"{"kind":"price","statement":"Old price 3.5","removed":"delta","value":3.5,"pool":"delta","base":"b2","source_line":"old.md:10"}"#,
        false,
    )
    .unwrap();
    let imported_price_id = imported.records[0].id.clone().unwrap();
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q2",
                "kind": "build",
                "statement": "Build on imported price",
                "pool": "delta",
                "price": imported_price_id,
                "class": "private",
                "card_allowance": 3,
                "origin": "owner",
                "base": "b2"
            }),
        )
        .unwrap();
    let req2 = BriefRequest::new("l2", "q2", "claude", PrivacyClass::Private);
    let err2 = compile_brief(&ledger, &req2).unwrap_err();
    assert!(
        matches!(err2, HxCoreError::Epistemic(ref msg) if msg.contains("stale_price")),
        "expected stale_price for imported price, got: {err2:?}"
    );
}

#[test]
fn m1_t01d_compact_brief_is_strictly_smaller_and_respects_page_cap() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    setup_base(&mut ledger, "b1", "a1b2c3d", "open");

    // Insert 55 measured facts on pool P.
    for i in 1..=55 {
        let cid = format!("c{i}");
        ledger
            .append(
                "claim.added",
                "bench",
                json!({
                    "id": cid,
                    "kind": "fact",
                    "statement": format!("Measured counter {i} is steady on base b1"),
                    "origin": "measured",
                    "evidence": ["s1"],
                    "class": "private",
                    "base": "b1",
                    "topics": ["P"]
                }),
            )
            .unwrap();
    }

    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q1",
                "kind": "account",
                "statement": "Account for subsystem P",
                "pool": "P",
                "class": "private",
                "card_allowance": 2,
                "origin": "scheduler",
                "base": "b1"
            }),
        )
        .unwrap();

    // Standard mode: capped at exactly MAX_FACT_LINES (40).
    let std_req = BriefRequest::new("l1", "q1", "claude", PrivacyClass::Private);
    let std_brief = compile_brief(&ledger, &std_req).unwrap();
    let std_fact_lines = count_section_bullets(&std_brief.text, "# Facts", "# Closed or claimed");
    assert_eq!(std_fact_lines, MAX_FACT_LINES);

    // Compact mode for CONTEXT recovery (M1-T01d): strictly fewer facts, lines, and bytes.
    let mut compact_req = BriefRequest::new("l2", "q1", "claude", PrivacyClass::Private);
    compact_req.mode = BriefMode::Compact { max_fact_lines: 6 };
    let compact_brief = compile_brief(&ledger, &compact_req).unwrap();
    let compact_fact_lines =
        count_section_bullets(&compact_brief.text, "# Facts", "# Closed or claimed");
    assert_eq!(compact_fact_lines, 6);
    assert!(compact_brief.line_count < std_brief.line_count);
    assert!(compact_brief.text.len() < std_brief.text.len());

    record_leg_started(
        &mut ledger,
        "l2",
        "q1",
        "claude",
        ("b1", "a1b2c3d"),
        &compact_brief.text,
        90,
    );
    validate_brief_citations(&ledger, &compact_brief.text).unwrap();
}

#[test]
fn privacy_class_and_embargo_filtering() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    setup_base(&mut ledger, "b1", "a1b2c3d", "open");

    // Open fact (derived from public data — D35 forbids origin='measured' on class='open'),
    // private fact, sealed-to-claude fact, embargoed fact.
    ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c1",
                "kind": "fact",
                "statement": "Open public observation",
                "origin": "derived",
                "evidence": [],
                "class": "open",
                "base": "b1",
                "topics": ["P"]
            }),
        )
        .unwrap();
    ledger
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c2",
                "kind": "fact",
                "statement": "Private internal timing",
                "origin": "measured",
                "evidence": [],
                "class": "private",
                "base": "b1",
                "topics": ["P"]
            }),
        )
        .unwrap();
    ledger
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c3",
                "kind": "fact",
                "statement": "Sealed claude-only finding",
                "origin": "measured",
                "evidence": [],
                "class": "sealed",
                "sealed_to": "claude",
                "base": "b1",
                "topics": ["P"]
            }),
        )
        .unwrap();
    ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c4",
                "kind": "fact",
                "statement": "Embargoed sibling finding",
                "origin": "derived",
                "evidence": ["c2"],
                "class": "private",
                "base": "b1",
                "embargo": "q2",
                "topics": ["P"]
            }),
        )
        .unwrap();

    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q1",
                "kind": "account",
                "statement": "Open public account",
                "pool": "P",
                "class": "open",
                "card_allowance": 1,
                "origin": "scheduler",
                "base": "b1"
            }),
        )
        .unwrap();
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q2",
                "kind": "account",
                "statement": "Private internal account",
                "pool": "P",
                "class": "private",
                "card_allowance": 2,
                "origin": "scheduler",
                "base": "b1"
            }),
        )
        .unwrap();

    // Active leg on private q2 should NOT appear on open-only vendor's board.
    record_leg_started(
        &mut ledger,
        "l9",
        "q2",
        "claude",
        ("b1", "a1b2c3d"),
        "priv",
        90,
    );

    // 1. Open-only vendor (e.g. Gemini) refused on private question.
    let open_on_priv = BriefRequest::new("l1", "q2", "gemini", PrivacyClass::Open);
    assert!(matches!(
        compile_brief(&ledger, &open_on_priv),
        Err(HxCoreError::Epistemic(ref msg)) if msg.contains("class:")
    ));

    // 2. Open-only vendor on open question sees ONLY open claims and NO private/sealed/embargoed.
    let open_req = BriefRequest::new("l2", "q1", "gemini", PrivacyClass::Open);
    let open_brief = compile_brief(&ledger, &open_req).unwrap();
    assert_eq!(open_brief.class, PrivacyClass::Open);
    assert!(open_brief.text.contains("Open public observation"));
    assert!(!open_brief.text.contains("Private internal timing"));
    assert!(!open_brief.text.contains("Sealed claude-only finding"));
    assert!(!open_brief.text.contains("Embargoed sibling finding"));
    assert!(!open_brief.text.contains("q2 | kind account"));

    // 3. Private clearance (gpt) sees open + private, NEVER sealed-to-claude or embargoed.
    let gpt_req = BriefRequest::new("l3", "q2", "gpt", PrivacyClass::Private);
    let gpt_brief = compile_brief(&ledger, &gpt_req).unwrap();
    assert_eq!(gpt_brief.class, PrivacyClass::Private);
    assert!(gpt_brief.text.contains("Open public observation"));
    assert!(gpt_brief.text.contains("Private internal timing"));
    assert!(!gpt_brief.text.contains("Sealed claude-only finding"));
    assert!(!gpt_brief.text.contains("Embargoed sibling finding"));

    // 4. Sealed clearance: claude sees sealed-to-claude; gpt does NOT; neither sees embargoed until lifted.
    let claude_sealed = BriefRequest::new("l4", "q2", "claude", PrivacyClass::Sealed);
    let claude_brief = compile_brief(&ledger, &claude_sealed).unwrap();
    assert_eq!(claude_brief.class, PrivacyClass::Sealed);
    assert!(claude_brief.text.contains("Sealed claude-only finding"));
    assert!(!claude_brief.text.contains("Embargoed sibling finding"));

    let gpt_sealed = BriefRequest::new("l5", "q2", "gpt", PrivacyClass::Sealed);
    let gpt_sealed_brief = compile_brief(&ledger, &gpt_sealed).unwrap();
    assert!(!gpt_sealed_brief.text.contains("Sealed claude-only finding"));

    // Lift embargo -> now visible to private clearance.
    ledger
        .append(
            "claim.changed",
            "runner",
            json!({"id": "c4", "embargo": null}),
        )
        .unwrap();
    let after_lift = compile_brief(&ledger, &gpt_req).unwrap();
    assert!(after_lift.text.contains("Embargoed sibling finding"));
}

#[test]
fn blind_pair_differs_only_in_leg_id_plus_handoff_reopen_d17() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    let base_art = setup_base(&mut ledger, "b5", "9f2ca11", "open");

    ledger
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c10",
                "kind": "price",
                "statement": "Removing alpha saves 4.2",
                "origin": "measured",
                "evidence": ["s1"],
                "class": "private",
                "base": "b5",
                "removed": "alpha",
                "value": 4.2,
                "se": 0.2,
                "jobs": 2,
                "pool": "P"
            }),
        )
        .unwrap();
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q1",
                "kind": "build",
                "statement": "Capture pool P",
                "pool": "P",
                "price": "c10",
                "class": "private",
                "card_allowance": 3,
                "origin": "account",
                "base": "b5"
            }),
        )
        .unwrap();

    let shared_board = vec![BoardEntry {
        question: "q1".to_string(),
        kind: "build".to_string(),
        pool: Some("P".to_string()),
        family: "claude".to_string(),
        state: "running".to_string(),
    }];

    let mut req_a = BriefRequest::new("l10", "q1", "claude", PrivacyClass::Private);
    req_a.board_snapshot = Some(shared_board.clone());
    req_a.largest_pool_lane = true;

    let mut req_b = BriefRequest::new("l11", "q1", "gpt", PrivacyClass::Private);
    req_b.board_snapshot = Some(shared_board);
    req_b.largest_pool_lane = true;

    let brief_a = compile_brief(&ledger, &req_a).unwrap();
    let brief_b = compile_brief(&ledger, &req_b).unwrap();
    assert_eq!(brief_a.text.replace("l10", "l11"), brief_b.text);
    assert!(brief_a
        .text
        .contains("This is the largest measured pool. A structural change is in scope here."));
    assert!(brief_a.text.contains("Target: 4.2 units [c10]."));

    // Handoff + reopening block test.
    setup_series_and_verdict(
        &mut ledger,
        "b5",
        &base_art,
        "q1",
        "v1",
        "worse",
        (-0.4, 0.12),
    );
    ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c11",
                "kind": "closure",
                "statement": "Form X was worse on b5",
                "origin": "derived",
                "evidence": ["v1"],
                "class": "private",
                "base": "b5",
                "pool": "P",
                "form": "form X",
                "reason": "v1",
                "scope": "form X on b5",
                "verdict": "v1"
            }),
        )
        .unwrap();
    ledger
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c12",
                "kind": "fact",
                "statement": "New trace shows queue depth is 16",
                "origin": "measured",
                "evidence": ["t1"],
                "class": "private",
                "base": "b5",
                "topics": ["P"]
            }),
        )
        .unwrap();

    // End previous leg l10 with a stored result.json blob carrying `unfinished` text with a number.
    record_leg_started(
        &mut ledger,
        "l10",
        "q1",
        "claude",
        ("b5", "9f2ca11"),
        &brief_a.text,
        90,
    );
    let prev_result_blob = ledger
        .store_blob(br#"{"v":1,"question":"q1","answer":"partial","summary":"Partial work","commit":"last","evidence":[],"cards":[],"surprises":[],"unfinished":"Second pass still copies 18 bytes."}"#)
        .unwrap();
    ledger
        .append(
            "leg.ended",
            "runner",
            json!({
                "id": "l10",
                "state": "lost",
                "end_class": "QUOTA",
                "result": prev_result_blob
            }),
        )
        .unwrap();

    let mut succ_req = BriefRequest::new("l12", "q1", "gpt", PrivacyClass::Private);
    succ_req.handoff = Some(HandoffContext {
        previous_leg: "l10".to_string(),
        end_class: "QUOTA".to_string(),
        diff_file: "inbox/diff-l10.patch".to_string(),
        unfinished: None,
    });
    succ_req.reopen = Some(ReopenContext {
        closure_id: "c11".to_string(),
        fact_id: "c12".to_string(),
    });
    let succ_brief = compile_brief(&ledger, &succ_req).unwrap();
    assert!(succ_brief.text.contains("# From the leg before you"));
    assert!(succ_brief.text.contains("inbox/diff-l10.patch"));
    assert!(succ_brief
        .text
        .contains("[l10]: Second pass still copies 18 bytes."));
    assert!(succ_brief.text.contains("# A closure to test again"));
    assert!(succ_brief
        .text
        .contains("v1: outcome worse, mean -0.4, se 0.12, jobs 2 [v1]"));

    record_leg_started(
        &mut ledger,
        "l12",
        "q1",
        "gpt",
        ("b5", "9f2ca11"),
        &succ_brief.text,
        90,
    );
    validate_brief_citations(&ledger, &succ_brief.text).unwrap();
}

#[test]
fn validate_result_json_enforces_d31_and_schema() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    let base_art = setup_base(&mut ledger, "b5", "9f2ca11", "open");

    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q12",
                "kind": "build",
                "statement": "Capture pool P",
                "pool": "P",
                "class": "private",
                "card_allowance": 3,
                "origin": "account",
                "base": "b5"
            }),
        )
        .unwrap();
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q13",
                "kind": "account",
                "statement": "Account for pool P",
                "pool": "P",
                "class": "private",
                "card_allowance": 1,
                "origin": "scheduler",
                "base": "b5"
            }),
        )
        .unwrap();
    setup_series_and_verdict(
        &mut ledger,
        "b5",
        &base_art,
        "q12",
        "v22",
        "accepted",
        (0.35, 0.11),
    );
    ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c96",
                "kind": "fact",
                "statement": "Phase B runs twice",
                "origin": "derived",
                "evidence": ["v22"],
                "class": "private",
                "base": "b5"
            }),
        )
        .unwrap();

    // Valid build result.json.
    let valid_build = json!({
        "v": 1,
        "question": "q12",
        "answer": "decisive",
        "summary": "Form B captures part of the pool and is exact.",
        "commit": "last",
        "evidence": ["v22", "c96"],
        "cards": [
            {
                "mechanism": "one buffer for two passes",
                "origin": "guessed",
                "count": "18 excess of 118",
                "cheapest_test": "ceiling arm without second pass",
                "pool": "P"
            }
        ],
        "account": [],
        "surprises": ["predicted counter did not move"],
        "unfinished": ""
    })
    .to_string();
    let parsed = validate_result_json(&ledger, "q12", &valid_build).unwrap();
    assert_eq!(parsed.answer, "decisive");
    assert_eq!(parsed.cards.len(), 1);

    // Valid account result.json.
    let valid_account = json!({
        "v": 1,
        "question": "q13",
        "answer": "decisive",
        "summary": "Accounted for phase B copy overhead.",
        "commit": "9f2ca11",
        "evidence": ["c96"],
        "cards": [],
        "account": [
            {
                "what": "phase B copy",
                "must": 100.0,
                "does": 118.0,
                "excess": 18.0,
                "unit": "bytes",
                "owner": "alpha",
                "evidence": ["c96"]
            }
        ],
        "surprises": [],
        "unfinished": ""
    })
    .to_string();
    validate_result_json(&ledger, "q13", &valid_account).unwrap();

    // Invalid cases:
    // 1. Wrong question id.
    assert!(validate_result_json(&ledger, "q13", &valid_build).is_err());

    // 2. Decisive with empty evidence.
    let empty_ev = json!({
        "v": 1, "question": "q12", "answer": "decisive", "summary": "Done.",
        "commit": "last", "evidence": [], "cards": [], "surprises": [], "unfinished": ""
    })
    .to_string();
    assert!(validate_result_json(&ledger, "q12", &empty_ev).is_err());

    // 3. Nonexistent commit hash (D31).
    let bad_commit = json!({
        "v": 1, "question": "q12", "answer": "partial", "summary": "In progress.",
        "commit": "deadbeef000", "evidence": [], "cards": [], "surprises": [], "unfinished": ""
    })
    .to_string();
    assert!(validate_result_json(&ledger, "q12", &bad_commit).is_err());

    // 4. Card claiming origin = "measured" (D8 violation).
    let bad_card_origin = json!({
        "v": 1, "question": "q12", "answer": "partial", "summary": "In progress.",
        "commit": "last", "evidence": [],
        "cards": [{
            "mechanism": "foo", "origin": "measured", "count": "1", "cheapest_test": "bar"
        }],
        "surprises": [], "unfinished": ""
    })
    .to_string();
    assert!(validate_result_json(&ledger, "q12", &bad_card_origin).is_err());

    // 5. More than 3 cards.
    let four_cards = json!({
        "v": 1, "question": "q12", "answer": "partial", "summary": "In progress.",
        "commit": "last", "evidence": [],
        "cards": [
            {"mechanism": "m1", "origin": "guessed", "count": "1", "cheapest_test": "t1"},
            {"mechanism": "m2", "origin": "guessed", "count": "2", "cheapest_test": "t2"},
            {"mechanism": "m3", "origin": "derived", "count": "3", "cheapest_test": "t3"},
            {"mechanism": "m4", "origin": "guessed", "count": "4", "cheapest_test": "t4"}
        ],
        "surprises": [], "unfinished": ""
    })
    .to_string();
    assert!(validate_result_json(&ledger, "q12", &four_cards).is_err());

    // 6. Summary exceeding 400 chars.
    let long_summary = json!({
        "v": 1, "question": "q12", "answer": "partial", "summary": "x".repeat(401),
        "commit": "last", "evidence": [], "cards": [], "surprises": [], "unfinished": ""
    })
    .to_string();
    assert!(validate_result_json(&ledger, "q12", &long_summary).is_err());

    // 7. Account row arithmetic mismatch (excess != does - must).
    let bad_excess = json!({
        "v": 1, "question": "q13", "answer": "decisive", "summary": "Bad math.",
        "commit": "last", "evidence": ["c96"], "cards": [],
        "account": [{
            "what": "copy", "must": 100.0, "does": 118.0, "excess": 25.0,
            "unit": "bytes", "owner": "alpha", "evidence": ["c96"]
        }],
        "surprises": [], "unfinished": ""
    })
    .to_string();
    assert!(validate_result_json(&ledger, "q13", &bad_excess).is_err());
}

#[test]
fn m1_t04b_import_notes_jsonl_toml_markdown_and_dry_run() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();

    // 1. JSONL format with:
    //    - line 1: price attempting origin="measured" (MUST be forced to "read", stale=true)
    //    - line 2: record WITHOUT source_line (MUST be dropped and counted with line=2)
    //    - line 3: complete closure (MUST be kept as closure with origin="read")
    //    - line 4: incomplete closure missing `scope` (MUST be downgraded to `note`)
    let jsonl = "\
{\"kind\":\"price\",\"origin\":\"measured\",\"statement\":\"Removing alpha saved 2.4\",\"removed\":\"alpha\",\"value\":2.4,\"se\":0.2,\"jobs\":2,\"pool\":\"P\",\"base\":\"b0\",\"scope\":\"arm A\",\"source_line\":\"old_notes.md:14\"}\n\
{\"kind\":\"price\",\"statement\":\"No source line here\",\"removed\":\"beta\",\"value\":1.2,\"pool\":\"Q\"}\n\
{\"kind\":\"closure\",\"origin\":\"measured\",\"statement\":\"Form X failed on b0\",\"form\":\"form X switch X1\",\"base\":\"b0\",\"reason\":\"no gain in log\",\"scope\":\"form X on b0\",\"source_line\":\"old_notes.md:29\"}\n\
{\"kind\":\"closure\",\"statement\":\"Incomplete closure without scope\",\"form\":\"form Y\",\"base\":\"b0\",\"reason\":\"too slow\",\"source_line\":\"old_notes.md:41\"}\n";

    // Dry run writes ZERO events to the ledger.
    let dry_report = import_notes(&mut ledger, jsonl, true).unwrap();
    assert!(dry_report.dry_run);
    assert_eq!(dry_report.kept, 2);
    assert_eq!(dry_report.downgraded, 1);
    assert_eq!(dry_report.dropped, 1);
    assert_eq!(dry_report.dropped_records.len(), 1);
    assert_eq!(dry_report.dropped_records[0].line, 2);
    assert!(dry_report.records.iter().all(|r| r.id.is_none()));
    assert!(ledger.all_events().unwrap().is_empty());

    // Real import writes events to ledger.
    let report = import_notes(&mut ledger, jsonl, false).unwrap();
    assert!(!report.dry_run);
    assert_eq!(report.kept, 2);
    assert_eq!(report.downgraded, 1);
    assert_eq!(report.dropped, 1);
    assert_eq!(report.dropped_records[0].line, 2);

    // Verify every single record in SQLite:
    // - zero records have origin = 'measured'
    // - all have origin = 'read', class = 'private', non-empty source_line
    // - price is marked stale = 1
    // - complete closure is kind = 'closure'
    // - incomplete closure was downgraded to kind = 'note'
    let measured_count: i64 = ledger
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM claim WHERE origin = 'measured'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(measured_count, 0);

    let price_id = report.records[0].id.as_ref().unwrap();
    let (p_kind, p_origin, p_class, p_stale, p_src): (String, String, String, i64, Option<String>) =
        ledger
            .connection()
            .query_row(
                "SELECT kind, origin, class, stale, source_line FROM claim WHERE id = ?1",
                [price_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
    assert_eq!(p_kind, "price");
    assert_eq!(p_origin, "read");
    assert_eq!(p_class, "private");
    assert_eq!(p_stale, 1);
    assert_eq!(p_src.as_deref(), Some("old_notes.md:14"));

    let closure_id = report.records[1].id.as_ref().unwrap();
    let (cl_kind, cl_origin, cl_class, cl_src): (String, String, String, Option<String>) = ledger
        .connection()
        .query_row(
            "SELECT kind, origin, class, source_line FROM claim WHERE id = ?1",
            [closure_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(cl_kind, "closure");
    assert_eq!(cl_origin, "read");
    assert_eq!(cl_class, "private");
    assert_eq!(cl_src.as_deref(), Some("old_notes.md:29"));

    let downgraded_id = report.records[2].id.as_ref().unwrap();
    let (dg_kind, dg_origin, dg_class): (String, String, String) = ledger
        .connection()
        .query_row(
            "SELECT kind, origin, class FROM claim WHERE id = ?1",
            [downgraded_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(dg_kind, "note");
    assert_eq!(dg_origin, "read");
    assert_eq!(dg_class, "private");
    assert!(report.records[2]
        .downgraded_reason
        .as_deref()
        .unwrap()
        .contains("scope"));

    // 2. TOML format.
    let toml_notes = r#"
[[record]]
kind = "price"
statement = "Removing cache flush saves 1.5"
removed = "cache_flush"
value = 1.5
pool = "cache"
base = "b0"
source_line = "journal.toml:5"

[[record]]
kind = "fact"
statement = "Dropped because no source line"
"#;
    let toml_rep = import_notes(&mut ledger, toml_notes, false).unwrap();
    assert_eq!(toml_rep.kept, 1);
    assert_eq!(toml_rep.dropped, 1);
    assert_eq!(toml_rep.dropped_records[0].line, 11);
    assert!(toml_rep.records[0].stale);
    assert_eq!(toml_rep.records[0].origin, "read");

    // 3. Structured Markdown format.
    let md_notes = r#"
## closure
statement: Loop unroll failed on b0
form: unroll factor four
base: b0
reason: register spill
scope: kernel loop on b0
topics: loop, cache
source_line: lab.md:88

## fact
statement: Missing source line markdown fact
"#;
    let md_rep = import_notes(&mut ledger, md_notes, false).unwrap();
    assert_eq!(md_rep.kept, 1);
    assert_eq!(md_rep.dropped, 1);
    assert_eq!(md_rep.dropped_records[0].line, 11);
    assert_eq!(md_rep.records[0].imported_kind, "closure");
    assert_eq!(md_rep.records[0].origin, "read");

    // 4. Ledger rebuild must succeed cleanly and stay 100% consistent after imports!
    let before = ledger.export_all_tables_canonical().unwrap();
    let rebuild = ledger.rebuild().unwrap();
    assert!(rebuild.verdict_mismatches.is_empty());
    assert!(ledger.verify().unwrap());
    assert_eq!(ledger.export_all_tables_canonical().unwrap(), before);

    // 5. Empty notes input returns an error.
    assert!(import_notes(&mut ledger, "   \n\n  ", false).is_err());
}

fn count_section_bullets(text: &str, start_header: &str, end_header: &str) -> usize {
    let mut in_section = false;
    let mut count = 0;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed == start_header {
            in_section = true;
            continue;
        }
        if in_section && trimmed == end_header {
            break;
        }
        if in_section && trimmed.starts_with("- ") {
            count += 1;
        }
    }
    count
}
