//! `hx judge plan <goal> <plan.toml>`: records a measurement plan that the owner supplies
//! (`11-goals-and-judges.md` §4, D43). It adopts nothing.

use std::path::Path;

use hx_core::{load_charter, validate_new_measurement_plan, Ledger};
use serde_json::json;

use crate::{acquire_write_lock, CliError};

pub(crate) fn run(
    home: &Path,
    goal: &str,
    plan_toml: &Path,
    json_mode: bool,
) -> Result<i32, CliError> {
    let failed = |e: hx_core::HxCoreError| CliError::Failed(e.to_string());
    let text = std::fs::read_to_string(plan_toml).map_err(|e| {
        CliError::BadArgs(format!("cannot read plan '{}': {e}", plan_toml.display()))
    })?;
    let _lock = acquire_write_lock(home)?;
    let mut ledger = Ledger::open(home).map_err(failed)?;
    let (_, charter, _, _) = load_charter(&ledger, goal).map_err(failed)?;
    let validated = validate_new_measurement_plan(&charter, &text).map_err(|e| {
        let text = e.to_string();
        // The owner reads what to change, not which part of the program says it.
        let said = text
            .split_once("plan_invalid: ")
            .map_or(text.as_str(), |(_, said)| said);
        CliError::Failed(format!("the plan is not valid: {said}"))
    })?;
    let header = &validated.plan.plan;
    if header.goal != goal {
        return Err(CliError::Failed(format!(
            "the plan is for goal '{}', not '{goal}'",
            header.goal
        )));
    }

    let blob = ledger.store_blob(text.as_bytes()).map_err(failed)?;
    let id = ledger.next_id("m").map_err(failed)?;
    let cost = &validated.computed_cost;
    ledger
        .append(
            "plan.recorded",
            "owner",
            json!({
                "id": id,
                "goal": goal,
                "kind": header.kind.as_str(),
                "plan": blob,
                "valid": true,
                "costs": cost,
            }),
        )
        .map_err(failed)?;

    if json_mode {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "plan": id,
                "goal": goal,
                "kind": header.kind.as_str(),
                "computed_cost": cost,
                "next": format!("hx judge adopt {id}"),
            }))
            .map_err(|e| CliError::Failed(e.to_string()))?
        );
    } else {
        println!("plan {id} recorded for {goal}");
        println!(
            "cost of one job: {} seconds, {} sessions, {} money; of one verdict: about {:.0} seconds, {:.0} sessions",
            cost.per_job_seconds,
            cost.per_job_sessions,
            cost.per_job_money,
            cost.per_verdict_expected_seconds,
            cost.per_verdict_expected_sessions
        );
        for line in &validated.unresolved_forbidden_blind_spots {
            println!("no program enforces this: {line}");
        }
        println!("next: hx judge adopt {id}");
    }
    Ok(0)
}
