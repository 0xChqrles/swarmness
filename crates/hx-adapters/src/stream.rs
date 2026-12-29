//! The raw stream of a session while it grows: its lines, and which of them are no sign of life
//! (`docs/spec/tools.md`).

use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::claude::limits_in;
use crate::types::{ProviderKind, QuotaProbeRow};

/// Reads a file that grows, each line once.
#[derive(Debug, Default)]
pub struct Lines {
    file: Option<File>,
    /// The start of a line that is not whole yet.
    rest: Vec<u8>,
}

impl Lines {
    /// Gives every line that has become whole since the last time.
    pub fn read(&mut self, path: &Path, mut take: impl FnMut(&str)) {
        if self.file.is_none() {
            self.file = File::open(path).ok();
        }
        // What cannot be read now is read the next time.
        let Some(file) = &mut self.file else { return };
        let _ = file.read_to_end(&mut self.rest);
        let Some(end) = self.rest.iter().rposition(|b| *b == b'\n') else {
            return;
        };
        for line in self.rest[..end].split(|b| *b == b'\n') {
            take(&String::from_utf8_lossy(line));
        }
        self.rest.drain(..=end);
    }
}

/// The tool only says that it asks its server again: it got no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retry {
    /// Which try it is, when the tool says it.
    pub number: Option<u64>,
}

impl Retry {
    /// `None` for every other line of the stream, also for one of Claude that waits for the limit of
    /// a plan. How Antigravity says it is not known.
    pub fn of(vendor: ProviderKind, line: &Value) -> Option<Self> {
        let is = |field: &str, word: &str| line[field].as_str() == Some(word);
        let number = match vendor {
            ProviderKind::Claude => {
                let is_retry = is("type", "system") && is("subtype", "api_retry");
                let is_limit = is("error", "rate_limit") && line["usage_limit"].is_object();
                if !is_retry || is_limit {
                    return None;
                }
                line["attempt"].as_u64()
            }
            // `Reconnecting... 4/5 (REASON)`
            ProviderKind::Codex => {
                let message = line["message"].as_str().filter(|_| is("type", "error"))?;
                let tries = message.strip_prefix("Reconnecting...")?;
                let (number, _) = tries.split_once('/').unwrap_or_default();
                number.trim().parse().ok()
            }
            ProviderKind::Agy => return None,
        };
        Some(Self { number })
    }
}

/// What a line says about usage that is billed.
#[derive(Debug, Clone, PartialEq)]
pub struct Billing {
    /// Usage beyond the plan is on.
    pub is_on: bool,
    /// This session uses it already.
    pub is_used: bool,
    /// How much of each limit is used.
    pub limits: Vec<QuotaProbeRow>,
}

impl Billing {
    /// `None` for every line that is not about it. Also when the vendor refuses extra usage, whatever
    /// else is set: nothing can be billed then. Only Claude says it in its stream.
    pub fn of(vendor: ProviderKind, line: &Value, now: DateTime<Utc>) -> Option<Self> {
        if vendor != ProviderKind::Claude || line["type"] != "rate_limit_event" {
            return None;
        }
        let info = &line["rate_limit_info"];
        let is_used = info["isUsingOverage"] == true;
        if !is_used && info["overageStatus"] == "rejected" {
            return None;
        }
        let mut limits = limits_in(info, now);
        if let Some(first) = limits.first_mut().filter(|_| info["status"] == "rejected") {
            first.used_fraction.get_or_insert(1.0);
        }
        Some(Self {
            is_on: is_used || info["overageEnabled"] == true,
            is_used,
            limits,
        })
    }
}

/// `Retrying, try 54`
impl fmt::Display for Retry {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Retrying")?;
        match self.number {
            Some(number) => write!(f, ", try {number}"),
            None => Ok(()),
        }
    }
}
