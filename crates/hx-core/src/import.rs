//! Importer for historical notes (`docs/spec/09-owner-controls.md` `hx import`,
//! `docs/spec/02-data-model.md` §5.6, `docs/spec/05-work-lifecycle.md` §7.4,
//! M1-12, M1-T04b, D8, D9, D11).
//!
//! # Supported Input Formats
//!
//! [`import_notes`] auto-detects three clean, deterministic text formats:
//!
//! 1. **JSONL** (first non-blank, non-comment line starts with `{`):
//!    One JSON object per line. Blank lines and `#` comment lines are skipped.
//!    ```json
//!    {"kind":"price","statement":"Removing alpha saves 2.4 units","removed":"alpha","value":2.4,"se":0.2,"jobs":2,"pool":"P","base":"b0","scope":"arm A on b0","topics":["alpha"],"source_line":"old_notes.md:14"}
//!    {"kind":"closure","statement":"Form A did not help","form":"form A switch A1","base":"b0","reason":"no gain observed","scope":"form A on b0","source_line":"old_notes.md:22"}
//!    ```
//!
//! 2. **TOML** (contains `[[record]]`, `[[claim]]`, or `[[note]]` tables):
//!    ```toml
//!    [[record]]
//!    kind = "price"
//!    statement = "Removing alpha saves 2.4 units"
//!    removed = "alpha"
//!    value = 2.4
//!    pool = "P"
//!    base = "b0"
//!    scope = "arm A on b0"
//!    source_line = "old_notes.md:14"
//!    ```
//!
//! 3. **Structured Markdown** (sections headed by `## price`, `## closure`, `## fact`, or `## note`):
//!    Key-value pairs (`key: value` or `- key: value`) under each `## <kind>` heading.
//!    ```markdown
//!    ## price
//!    statement: Removing alpha saves 2.4 units
//!    removed: alpha
//!    value: 2.4
//!    pool: P
//!    base: b0
//!    scope: arm A on b0
//!    topics: alpha, memory
//!    source_line: old_notes.md:14
//!    ```
//!
//! # Epistemic Rules Enforced
//!
//! - Every imported record receives `origin = "read"` (NEVER `"measured"`, even if the note file
//!   requests `"measured"` — D8, M1-T04b) and `class = "private"` (`09-owner-controls.md`).
//! - Every record requires a non-empty `source_line`. Records without `source_line` are dropped
//!   and counted in [`ImportReport::dropped_records`] with their 1-based line number (M1-T04b).
//! - Imported `price` records are marked `stale = true` by definition until measured again on the
//!   current base (D11).
//! - Imported `closure` records missing any required field (`form`, `base`, `reason`, `scope`)
//!   are downgraded to `kind = "note"` and counted in [`ImportReport::downgraded`] (M1-12 PROPOSED).

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::{HxCoreError, Result};
use crate::ledger::Ledger;

/// One record dropped during [`import_notes`] (e.g. missing `source_line`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DroppedRecord {
    /// 1-based starting line number in the input notes text.
    pub line: usize,
    pub kind: Option<String>,
    pub reason: String,
}

/// One record kept or downgraded during [`import_notes`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedRecord {
    /// Assigned claim ID in the ledger (`None` when `dry_run == true`).
    pub id: Option<String>,
    /// 1-based starting line number in the input notes text.
    pub line: usize,
    pub requested_kind: String,
    pub imported_kind: String,
    pub origin: String,
    pub class: String,
    pub stale: bool,
    pub source_line: String,
    pub downgraded_reason: Option<String>,
}

/// Summary returned by [`import_notes`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportReport {
    pub dry_run: bool,
    /// Records imported as their requested kind (`price`, `closure`, `fact`, `note`).
    pub kept: usize,
    /// Records downgraded to `note` because required fields were missing (e.g. incomplete closure).
    pub downgraded: usize,
    /// Records dropped (e.g. missing `source_line` or empty statement).
    pub dropped: usize,
    pub records: Vec<ImportedRecord>,
    pub dropped_records: Vec<DroppedRecord>,
}

#[derive(Debug, Clone, Default)]
struct RawNoteRecord {
    line: usize,
    kind: Option<String>,
    statement: Option<String>,
    source_line: Option<String>,
    base: Option<String>,
    scope: Option<String>,
    topics: Vec<String>,
    // price fields
    removed: Option<String>,
    value: Option<f64>,
    se: Option<f64>,
    jobs: Option<i64>,
    pool: Option<String>,
    // closure fields
    form: Option<String>,
    reason: Option<String>,
    depends_on: Vec<String>,
    verdict: Option<String>,
}

/// Imports historical notes into `ledger` as `origin = "read"`, `class = "private"` claims.
///
/// When `dry_run` is `true`, validates and classifies every record without appending any event
/// to `ledger`. Returns an error if nothing could be parsed from `notes_text`.
pub fn import_notes(ledger: &mut Ledger, notes_text: &str, dry_run: bool) -> Result<ImportReport> {
    let raw_records = parse_notes(notes_text)?;
    if raw_records.is_empty() {
        return Err(HxCoreError::InvalidEvent {
            event_type: "import".to_string(),
            message: "nothing could be read from notes input".to_string(),
        });
    }

    let mut report = ImportReport {
        dry_run,
        kept: 0,
        downgraded: 0,
        dropped: 0,
        records: Vec::new(),
        dropped_records: Vec::new(),
    };

    for raw in raw_records {
        let requested_kind = raw
            .kind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("note")
            .to_ascii_lowercase();

        // M1-T04b: source_line is strictly required; records without it are dropped and counted.
        let Some(source_line) = non_empty(raw.source_line.as_deref()) else {
            report.dropped += 1;
            report.dropped_records.push(DroppedRecord {
                line: raw.line,
                kind: Some(requested_kind),
                reason: "missing required source_line".to_string(),
            });
            continue;
        };

        if !matches!(
            requested_kind.as_str(),
            "price" | "closure" | "fact" | "note"
        ) {
            report.dropped += 1;
            report.dropped_records.push(DroppedRecord {
                line: raw.line,
                kind: Some(requested_kind.clone()),
                reason: format!("unsupported import kind '{requested_kind}'"),
            });
            continue;
        }

        let (imported_kind, downgraded_reason, is_stale) = match requested_kind.as_str() {
            "closure" => {
                let mut missing = Vec::new();
                if non_empty(raw.form.as_deref()).is_none() {
                    missing.push("form");
                }
                if non_empty(raw.base.as_deref()).is_none() {
                    missing.push("base");
                }
                if non_empty(raw.reason.as_deref()).is_none() {
                    missing.push("reason");
                }
                if non_empty(raw.scope.as_deref()).is_none() {
                    missing.push("scope");
                }
                if !missing.is_empty() {
                    (
                        "note".to_string(),
                        Some(format!(
                            "closure missing required field(s): {}",
                            missing.join(", ")
                        )),
                        false,
                    )
                } else {
                    ("closure".to_string(), None, false)
                }
            }
            "price" => {
                let mut missing = Vec::new();
                if non_empty(raw.removed.as_deref()).is_none() {
                    missing.push("removed");
                }
                if raw.value.filter(|v| v.is_finite()).is_none() {
                    missing.push("value");
                }
                if !missing.is_empty() {
                    (
                        "note".to_string(),
                        Some(format!(
                            "price missing required field(s): {}",
                            missing.join(", ")
                        )),
                        false,
                    )
                } else {
                    // D11: imported prices are stale by definition until measured on current base.
                    ("price".to_string(), None, true)
                }
            }
            other => (other.to_string(), None, false),
        };

        let statement = build_statement(&raw, &imported_kind);
        let Some(statement) = non_empty(Some(&statement)) else {
            report.dropped += 1;
            report.dropped_records.push(DroppedRecord {
                line: raw.line,
                kind: Some(requested_kind),
                reason: "missing statement".to_string(),
            });
            continue;
        };

        let assigned_id = if dry_run {
            None
        } else {
            let cid = ledger.next_id("c")?;
            let mut data = serde_json::Map::new();
            data.insert("id".to_string(), json!(cid));
            data.insert("kind".to_string(), json!(imported_kind));
            data.insert("statement".to_string(), json!(statement));
            // D8 & M1-T04b: ALWAYS "read", NEVER "measured".
            data.insert("origin".to_string(), json!("read"));
            data.insert("evidence".to_string(), json!([]));
            // 09-owner-controls.md: imported records default to "private".
            data.insert("class".to_string(), json!("private"));
            data.insert("source_line".to_string(), json!(source_line));

            if let Some(b) = non_empty(raw.base.as_deref()) {
                data.insert("base".to_string(), json!(b));
            }
            if let Some(sc) = non_empty(raw.scope.as_deref()) {
                data.insert("scope".to_string(), json!(sc));
            }
            if !raw.topics.is_empty() {
                data.insert("topics".to_string(), json!(raw.topics));
            }
            if let Some(pool) = non_empty(raw.pool.as_deref()) {
                data.insert("pool".to_string(), json!(pool));
            }

            if imported_kind == "price" {
                data.insert(
                    "removed".to_string(),
                    json!(non_empty(raw.removed.as_deref()).unwrap()),
                );
                data.insert("value".to_string(), json!(raw.value.unwrap()));
                if let Some(se) = raw.se.filter(|v| v.is_finite()) {
                    data.insert("se".to_string(), json!(se));
                }
                if let Some(jobs) = raw.jobs {
                    data.insert("jobs".to_string(), json!(jobs));
                }
            } else if imported_kind == "closure" {
                data.insert(
                    "form".to_string(),
                    json!(non_empty(raw.form.as_deref()).unwrap()),
                );
                data.insert(
                    "reason".to_string(),
                    json!(non_empty(raw.reason.as_deref()).unwrap()),
                );
                if !raw.depends_on.is_empty() {
                    data.insert("depends_on".to_string(), json!(raw.depends_on));
                }
                if let Some(verdict) = non_empty(raw.verdict.as_deref()) {
                    data.insert("verdict".to_string(), json!(verdict));
                }
            }

            ledger.append("claim.added", "owner", Value::Object(data))?;

            // D11: mark every imported price stale immediately via `claim.changed`.
            if is_stale {
                ledger.append(
                    "claim.changed",
                    "owner",
                    json!({
                        "id": cid,
                        "stale": true,
                        "reason": "imported price is stale until measured on the current base (D11)"
                    }),
                )?;
            }

            Some(cid)
        };

        if downgraded_reason.is_some() {
            report.downgraded += 1;
        } else {
            report.kept += 1;
        }

        report.records.push(ImportedRecord {
            id: assigned_id,
            line: raw.line,
            requested_kind,
            imported_kind,
            origin: "read".to_string(),
            class: "private".to_string(),
            stale: is_stale,
            source_line: source_line.to_string(),
            downgraded_reason,
        });
    }

    Ok(report)
}

// ---------------------------------------------------------------------------
// Format detection & parsers
// ---------------------------------------------------------------------------

fn parse_notes(text: &str) -> Result<Vec<RawNoteRecord>> {
    let first_significant = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("//"));

    let Some(first) = first_significant else {
        return Ok(Vec::new());
    };

    if first.starts_with('{') {
        return parse_jsonl_notes(text);
    }

    let has_toml_tables = text.lines().any(|l| {
        let t = l.trim();
        t == "[[record]]" || t == "[[claim]]" || t == "[[note]]"
    });
    if has_toml_tables {
        return parse_toml_notes(text);
    }

    if text.lines().any(|l| l.trim_start().starts_with("## ")) {
        return parse_markdown_notes(text);
    }

    // Fallback: if non-comment lines start with `{` after `#` comments, treat as JSONL.
    if text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .is_some_and(|l| l.starts_with('{'))
    {
        return parse_jsonl_notes(text);
    }

    Err(HxCoreError::InvalidEvent {
        event_type: "import".to_string(),
        message: "unrecognized notes format: expected JSONL, TOML ([[record]]), or structured Markdown (## <kind>)".to_string(),
    })
}

fn parse_jsonl_notes(text: &str) -> Result<Vec<RawNoteRecord>> {
    let mut records = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let val: Value = serde_json::from_str(trimmed).map_err(|e| HxCoreError::InvalidEvent {
            event_type: "import".to_string(),
            message: format!("invalid JSON on line {line_no}: {e}"),
        })?;
        let obj = val.as_object().ok_or_else(|| HxCoreError::InvalidEvent {
            event_type: "import".to_string(),
            message: format!("line {line_no}: expected JSON object"),
        })?;
        records.push(raw_from_json_object(line_no, obj));
    }
    Ok(records)
}

fn parse_toml_notes(text: &str) -> Result<Vec<RawNoteRecord>> {
    // Record 1-based line numbers of each `[[record]]`/`[[claim]]`/`[[note]]` header.
    let mut header_lines: Vec<usize> = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let t = line.trim();
        if t == "[[record]]" || t == "[[claim]]" || t == "[[note]]" {
            header_lines.push(idx + 1);
        }
    }

    let doc: toml::Value = toml::from_str(text)?;
    let table = doc.as_table().ok_or_else(|| HxCoreError::InvalidEvent {
        event_type: "import".to_string(),
        message: "TOML root must be a table".to_string(),
    })?;

    let mut out = Vec::new();
    let mut header_idx = 0usize;
    for key in ["record", "claim", "note"] {
        if let Some(arr) = table.get(key).and_then(toml::Value::as_array) {
            for item in arr {
                let line_no = header_lines.get(header_idx).copied().unwrap_or(1);
                header_idx += 1;
                let json_val = serde_json::to_value(item)?;
                if let Some(obj) = json_val.as_object() {
                    out.push(raw_from_json_object(line_no, obj));
                }
            }
        }
    }
    Ok(out)
}

fn parse_markdown_notes(text: &str) -> Result<Vec<RawNoteRecord>> {
    let mut out = Vec::new();
    let mut current: Option<RawNoteRecord> = None;

    for (idx, line) in text.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = line.trim();

        if let Some(heading) = trimmed.strip_prefix("## ") {
            if let Some(rec) = current.take() {
                out.push(rec);
            }
            let kind = heading.trim().to_ascii_lowercase();
            current = Some(RawNoteRecord {
                line: line_no,
                kind: Some(kind),
                ..RawNoteRecord::default()
            });
            continue;
        }

        let Some(ref mut rec) = current else {
            continue;
        };

        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed == "---" {
            continue;
        }

        let kv_line = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .unwrap_or(trimmed);
        let Some((k, v)) = kv_line.split_once(':') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim();
        if val.is_empty() {
            continue;
        }

        match key.as_str() {
            "kind" => rec.kind = Some(val.to_string()),
            "statement" => rec.statement = Some(val.to_string()),
            "source_line" | "source" => rec.source_line = Some(val.to_string()),
            "base" => rec.base = Some(val.to_string()),
            "scope" => rec.scope = Some(val.to_string()),
            "topics" => {
                rec.topics = val
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
            "removed" => rec.removed = Some(val.to_string()),
            "value" => rec.value = val.parse::<f64>().ok(),
            "se" => rec.se = val.parse::<f64>().ok(),
            "jobs" => rec.jobs = val.parse::<i64>().ok(),
            "pool" => rec.pool = Some(val.to_string()),
            "form" => rec.form = Some(val.to_string()),
            "reason" | "killed_by" => rec.reason = Some(val.to_string()),
            "depends_on" => {
                rec.depends_on = val
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
            "verdict" => rec.verdict = Some(val.to_string()),
            // Note: `origin` and `class` from input notes are deliberately ignored (always `read` / `private`).
            _ => {}
        }
    }

    if let Some(rec) = current {
        out.push(rec);
    }

    Ok(out)
}

fn raw_from_json_object(line: usize, obj: &serde_json::Map<String, Value>) -> RawNoteRecord {
    let get_str = |k: &str| obj.get(k).and_then(Value::as_str).map(ToString::to_string);
    let get_vec_str = |k: &str| -> Vec<String> {
        match obj.get(k) {
            Some(Value::Array(arr)) => arr
                .iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            Some(Value::String(s)) => s
                .split(',')
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect(),
            _ => Vec::new(),
        }
    };

    RawNoteRecord {
        line,
        kind: get_str("kind"),
        statement: get_str("statement"),
        source_line: get_str("source_line"),
        base: get_str("base"),
        scope: get_str("scope"),
        topics: get_vec_str("topics"),
        removed: get_str("removed"),
        value: obj.get("value").and_then(Value::as_f64),
        se: obj.get("se").and_then(Value::as_f64),
        jobs: obj.get("jobs").and_then(Value::as_i64),
        pool: get_str("pool"),
        form: get_str("form"),
        reason: get_str("reason").or_else(|| get_str("killed_by")),
        depends_on: get_vec_str("depends_on"),
        verdict: get_str("verdict"),
    }
}

fn build_statement(raw: &RawNoteRecord, imported_kind: &str) -> String {
    if let Some(s) = non_empty(raw.statement.as_deref()) {
        return s.to_string();
    }
    match imported_kind {
        "price" => match (non_empty(raw.removed.as_deref()), raw.value) {
            (Some(rem), Some(v)) => format!("Imported price: removing {rem} gave {v}"),
            _ => String::new(),
        },
        "closure" => match (
            non_empty(raw.form.as_deref()),
            non_empty(raw.reason.as_deref()),
        ) {
            (Some(form), Some(reason)) => format!("Imported closure: {form} ({reason})"),
            _ => String::new(),
        },
        _ => {
            // Synthesize fallback statement for downgraded closures/prices that omitted `statement`.
            let parts: Vec<String> = [
                non_empty(raw.form.as_deref()).map(|s| format!("form={s}")),
                non_empty(raw.removed.as_deref()).map(|s| format!("removed={s}")),
                non_empty(raw.reason.as_deref()).map(|s| format!("reason={s}")),
                non_empty(raw.scope.as_deref()).map(|s| format!("scope={s}")),
            ]
            .into_iter()
            .flatten()
            .collect();
            parts.join("; ")
        }
    }
}

fn non_empty(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|v| !v.is_empty())
}
