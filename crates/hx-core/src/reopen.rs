//! Closure reopening logic (`docs/spec/05-work-lifecycle.md` §7.2,
//! `docs/spec/02-data-model.md` §5.6 & §10.5, M2-11, M2-T06a, D9).

use std::collections::BTreeSet;

use rusqlite::OptionalExtension;
use serde_json::json;

use crate::brief::ReopenContext;
use crate::charter::goal_for_new_question;
use crate::error::{HxCoreError, Result};
use crate::ledger::Ledger;
use crate::privacy::{compute_derived_class, effective_class_of_record, RecordClass};

/// Default card allowance for an automatically filed reopen `build` question.
pub const DEFAULT_REOPEN_CARD_ALLOWANCE: i64 = 3;

struct ActiveClosure {
    id: String,
    pool: Option<String>,
    base: Option<String>,
    depends_on: Vec<String>,
}

/// Inspects active closures (`reopened_by IS NULL`, not withdrawn, not embargoed)
/// when `new_fact_claim_id` is recorded, and files reopen `build` questions for
/// every closure whose `depends_on` (or closure id itself) is cited in the fact's
/// `evidence` (`docs/spec/05-work-lifecycle.md` §7.2, M2-11, M2-T06a).
///
/// Rules:
/// - Facts with `origin == "guessed"` reopen nothing.
/// - Embargoed or withdrawn facts reopen nothing.
/// - Non-fact claims (e.g., `closure`, `card`) reopen nothing.
/// - For each touched active closure:
///   1. Marks `reopened_by = new_fact_claim_id` via `claim.changed` (preserving all closure text!).
///   2. Files exactly ONE `build` question (`origin = "reopen"`) with `[closure_id, new_fact_claim_id]`
///      in `sources` and the strictest inherited privacy class of its sources.
/// - Untouched closures remain untouched (`reopened_by IS NULL`).
/// - Idempotent: calling again with the same `new_fact_claim_id` files zero duplicates.
pub fn check_and_file_reopens(ledger: &mut Ledger, new_fact_claim_id: &str) -> Result<Vec<String>> {
    #[allow(clippy::type_complexity)]
    let fact_row: Option<(String, String, String, Option<String>, Option<String>, i64)> = ledger
        .connection()
        .query_row(
            "SELECT kind, origin, evidence, base, embargo, withdrawn FROM claim WHERE id = ?1",
            [new_fact_claim_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?;

    let (kind, origin, evidence_json, fact_base, embargo, withdrawn) =
        fact_row.ok_or_else(|| HxCoreError::NotFound(format!("claim '{new_fact_claim_id}'")))?;

    // Only non-guessed, non-withdrawn, non-embargoed facts trigger closure reopens.
    if kind != "fact" || origin == "guessed" || withdrawn != 0 || embargo.is_some() {
        return Ok(Vec::new());
    }

    let evidence_vec: Vec<String> = serde_json::from_str(&evidence_json).unwrap_or_default();
    let evidence_set: BTreeSet<String> = evidence_vec.into_iter().collect();
    if evidence_set.is_empty() {
        return Ok(Vec::new());
    }

    // Collect active closures in deterministic ID order.
    let mut touched: Vec<ActiveClosure> = Vec::new();
    {
        let mut stmt = ledger.connection().prepare(
            "SELECT id, pool, base, depends_on \
             FROM claim \
             WHERE kind = 'closure' \
               AND reopened_by IS NULL \
               AND withdrawn = 0 \
               AND embargo IS NULL \
             ORDER BY id ASC",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let id: String = r.get(0)?;
            let pool: Option<String> = r.get(1)?;
            let base: Option<String> = r.get(2)?;
            let dep_json: Option<String> = r.get(3)?;
            let depends_on: Vec<String> = dep_json
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default();

            let touches_closure = evidence_set.contains(&id)
                || depends_on.iter().any(|dep| evidence_set.contains(dep));
            if touches_closure {
                touched.push(ActiveClosure {
                    id,
                    pool,
                    base,
                    depends_on,
                });
            }
        }
    }

    if touched.is_empty() {
        return Ok(Vec::new());
    }

    let latest_base_id = ledger.latest_base()?.map(|(id, _, _, _)| id);
    let mut filed_questions = Vec::with_capacity(touched.len());

    for closure in touched {
        let target_base = latest_base_id
            .clone()
            .or_else(|| fact_base.clone())
            .or_else(|| closure.base.clone());

        let base_class = match &target_base {
            Some(bid) => Some(effective_class_of_record(ledger, bid)?),
            None => None,
        };

        let source_ids = vec![closure.id.clone(), new_fact_claim_id.to_string()];
        // Include touched dependency ids in class inheritance check so strictest class holds.
        let mut class_sources = source_ids.clone();
        for dep in &closure.depends_on {
            if evidence_set.contains(dep) {
                class_sources.push(dep.clone());
            }
        }
        let derived_class = compute_derived_class(ledger, &class_sources, base_class)?;

        // 1. Mark closure `reopened_by = new_fact_claim_id` (keeping all closure text intact!).
        ledger.append(
            "claim.changed",
            "runner",
            json!({
                "id": closure.id,
                "reopened_by": new_fact_claim_id,
                "reason": format!("reopened by fact {new_fact_claim_id}")
            }),
        )?;

        // 2. File exactly one `build` question of origin `reopen` with the closure attached.
        let q_id = ledger.next_id("q")?;
        let statement = format!(
            "Reopen closure {} after new fact {}",
            closure.id, new_fact_claim_id
        );

        let mut q_data = serde_json::Map::new();
        q_data.insert("id".to_string(), json!(q_id));
        q_data.insert("kind".to_string(), json!("build"));
        q_data.insert("statement".to_string(), json!(statement));
        q_data.insert("class".to_string(), json!(derived_class.level().as_str()));
        if let RecordClass::Sealed(ref fam) = derived_class {
            q_data.insert("sealed_to".to_string(), json!(fam));
        }
        q_data.insert(
            "card_allowance".to_string(),
            json!(DEFAULT_REOPEN_CARD_ALLOWANCE),
        );
        q_data.insert("origin".to_string(), json!("reopen"));
        q_data.insert("sources".to_string(), json!(source_ids));
        if let Some(ref pool) = closure.pool {
            q_data.insert("pool".to_string(), json!(pool));
        }
        if let Some(ref base_id) = target_base {
            q_data.insert("base".to_string(), json!(base_id));
        }
        let parent = question_of_record(ledger, &closure.id)?;
        if let Some(goal) = goal_for_new_question(ledger, parent.as_deref())? {
            q_data.insert("goal".to_string(), json!(goal));
        }

        ledger.append(
            "question.created",
            "runner",
            serde_json::Value::Object(q_data),
        )?;
        filed_questions.push(q_id);
    }

    Ok(filed_questions)
}

/// The question that a claim or a piece comes from: the question of its leg, else of the series
/// behind its verdict.
pub fn question_of_record(ledger: &Ledger, record_id: &str) -> Result<Option<String>> {
    Ok(ledger
        .connection()
        .query_row(
            "SELECT question FROM piece WHERE id = ?1 \
             UNION ALL \
             SELECT COALESCE(l.question, s.question) \
             FROM claim c \
             LEFT JOIN leg l ON l.id = c.leg \
             LEFT JOIN verdict v ON v.id = c.verdict \
             LEFT JOIN series s ON s.id = v.series \
             WHERE c.id = ?1",
            [record_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten())
}

/// Extracts [`ReopenContext`] (`closure_id`, `fact_id`) from a `reopen`-origin question's
/// `sources` array, if present.
pub fn reopen_context_for_question(
    ledger: &Ledger,
    question_id: &str,
) -> Result<Option<ReopenContext>> {
    let row: Option<(String, String)> = ledger
        .connection()
        .query_row(
            "SELECT origin, sources FROM question WHERE id = ?1",
            [question_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((origin, sources_json)) = row else {
        return Err(HxCoreError::NotFound(format!("question '{question_id}'")));
    };
    if origin != "reopen" {
        return Ok(None);
    }
    let sources: Vec<String> = serde_json::from_str(&sources_json).unwrap_or_default();
    if sources.len() < 2 {
        return Ok(None);
    }
    Ok(Some(ReopenContext {
        closure_id: sources[0].clone(),
        fact_id: sources[1].clone(),
    }))
}
