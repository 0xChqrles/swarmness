//! Strict allow-list environment builder and API-key guard (`docs/spec/tools.md`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::{AdapterError, Result};
use crate::types::PreflightRefusalReason;

/// Exact environment variable names forbidden in addition to `*API_KEY*` / `*APIKEY*` patterns.
const FORBIDDEN_EXACT_VARS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "CLAUDE_API_KEY",
    "CODEX_API_KEY",
    "AGY_API_KEY",
];

/// Returns `true` if `name` is an API-key or forbidden credential environment variable.
///
/// Matches any variable whose name contains `API_KEY` or `APIKEY` in any letter case,
/// plus the vendor-specific forbidden names.
pub fn is_forbidden_api_key_var(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    if upper.contains("API_KEY") || upper.contains("APIKEY") {
        return true;
    }
    FORBIDDEN_EXACT_VARS.iter().any(|&f| f == upper)
}

/// Scans an iterator of `(name, value)` pairs and returns sorted forbidden variable names.
///
/// Only variables with non-empty values (or even empty values — presence alone can confuse
/// some CLIs) are flagged; we treat ANY present forbidden key as a refusal to fail closed.
/// Notice that values are NEVER returned so secrets cannot leak into alerts or logs.
pub fn scan_env_for_api_keys<I, K, V>(vars: I) -> Vec<String>
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let mut found: Vec<String> = vars
        .into_iter()
        .filter_map(|(k, _)| {
            let key = k.as_ref();
            if is_forbidden_api_key_var(key) {
                Some(key.to_string())
            } else {
                None
            }
        })
        .collect();
    found.sort();
    found.dedup();
    found
}

/// Scans the current process environment (`std::env::vars()`) for API-key variables.
pub fn scan_process_env_for_api_keys() -> Vec<String> {
    scan_env_for_api_keys(std::env::vars())
}

/// Whether the owner has a browser here. On Linux there may be none, as on a computer that they
/// reach over SSH; `BROWSER` can name one all the same.
pub fn has_browser() -> bool {
    let is_set = |name: &&str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    let screen = ["DISPLAY", "WAYLAND_DISPLAY", "BROWSER"];
    cfg!(target_os = "macos") || screen.iter().any(is_set)
}

/// On Linux a program finds the services and the screen of the owner's login by these. A Mac needs
/// none.
const SESSION_VARS: &[&str] = &[
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XAUTHORITY",
];

/// Those of `SESSION_VARS` that are set here.
pub fn session_vars() -> BTreeMap<String, String> {
    let names = SESSION_VARS.iter().filter(|_| cfg!(target_os = "linux"));
    let set = names.filter_map(|name| Some((name.to_string(), std::env::var(name).ok()?)));
    set.collect()
}

/// Base allow-list configuration for the environment of a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvConfig {
    pub path: String,
    pub home: String,
    pub user: String,
    pub logname: String,
    pub lang: String,
    pub term: String,
    pub tmpdir: String,
    /// How programs reach what belongs to the login of the owner, such as their screen.
    #[serde(default)]
    pub session: BTreeMap<String, String>,
}

impl Default for EnvConfig {
    fn default() -> Self {
        Self {
            path: "/usr/local/bin:/usr/bin:/bin".to_string(),
            home: "/tmp/hx-worker-home".to_string(),
            user: "hx-worker".to_string(),
            logname: "hx-worker".to_string(),
            lang: "C.UTF-8".to_string(),
            term: "dumb".to_string(),
            tmpdir: "/tmp/hx-worker-tmp".to_string(),
            session: BTreeMap::new(),
        }
    }
}

/// Builds a clean child process environment strictly from an allow-list.
///
/// Nothing from the parent process is inherited unless explicitly added.
/// Refuses to produce an environment if any forbidden API-key variable is present.
#[derive(Debug, Clone)]
pub struct AllowListEnvBuilder {
    vars: BTreeMap<String, String>,
}

impl AllowListEnvBuilder {
    /// Initializes the allow-listed base variables.
    pub fn from_config(cfg: &EnvConfig) -> Self {
        let mut vars = cfg.session.clone();
        vars.insert("PATH".to_string(), cfg.path.clone());
        vars.insert("HOME".to_string(), cfg.home.clone());
        vars.insert("USER".to_string(), cfg.user.clone());
        vars.insert("LOGNAME".to_string(), cfg.logname.clone());
        vars.insert("LANG".to_string(), cfg.lang.clone());
        vars.insert("TERM".to_string(), cfg.term.clone());
        vars.insert("TMPDIR".to_string(), cfg.tmpdir.clone());
        Self { vars }
    }

    /// Inserts a single variable (validated on `build()`).
    pub fn insert(&mut self, key: impl Into<String>, value: impl Into<String>) -> &mut Self {
        self.vars.insert(key.into(), value.into());
        self
    }

    /// Inserts pack-declared or tool-specific variables (validated on `build()`).
    pub fn extend<I, K, V>(&mut self, extra: I) -> &mut Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        for (k, v) in extra {
            self.vars.insert(k.into(), v.into());
        }
        self
    }

    /// Strips any forbidden API-key variables (useful when constructing sanitized diagnostic env).
    pub fn strip_api_keys(&mut self) -> &mut Self {
        self.vars.retain(|k, _| !is_forbidden_api_key_var(k));
        self
    }

    /// Validates that zero API-key variables exist and returns the final map.
    pub fn build(self, tool: &str) -> Result<BTreeMap<String, String>> {
        let forbidden = scan_env_for_api_keys(&self.vars);
        if !forbidden.is_empty() {
            return Err(AdapterError::PreflightRefused {
                tool: tool.to_string(),
                reason: PreflightRefusalReason::ApiKeyPresent,
                detail: Some(forbidden.join(",")),
            });
        }
        Ok(self.vars)
    }
}
