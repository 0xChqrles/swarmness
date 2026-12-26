//! Portable service unit generators for unattended `hx` supervision on Linux (`systemd`)
//! and macOS (`launchd`) (D68).
//!
//! Guarantees:
//! - Zero vendor API-key environment variables (D30: subscription CLIs only).
//! - Hardened `systemd` defaults (`NoNewPrivileges=yes`, `PrivateTmp=yes`, `Restart=on-failure`,
//!   `RestrictSUIDSGID=yes`, `LockPersonality=yes`).
//! - Clean macOS LaunchAgent XML plist (`KeepAlive`, `StandardOutPath`, `StandardErrorPath`,
//!   `HX_HOME`).
//! - Strict rejection of newline, carriage return, NUL, control-character, and XML injection
//!   in paths and usernames, plus defensive escaping in the direct `render_*` helpers.

use crate::common::{BenchError, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Configuration for generating a portable `systemd` service unit or macOS `launchd` plist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceUnitConfig {
    /// Path to the `hx` binary (e.g. `/usr/local/bin/hx`).
    pub hx_bin: PathBuf,
    /// Path to `$HX_HOME` (harness state, ledger, and logs).
    pub hx_home: PathBuf,
    /// Path to the active problem pack directory.
    pub pack_dir: PathBuf,
    /// Path to the folder of the legs' working copies.
    #[serde(default)]
    pub work_dir: PathBuf,
    /// Optional OS user name for system-wide units (`None` emits a `systemd --user` unit).
    pub user: Option<String>,
    /// Delay in seconds before restarting after an unexpected exit (clamped to `>= 1`).
    pub restart_sec: u32,
}

impl Default for ServiceUnitConfig {
    fn default() -> Self {
        Self {
            hx_bin: PathBuf::from("/usr/local/bin/hx"),
            hx_home: PathBuf::from("/var/lib/hx"),
            pack_dir: PathBuf::from("/opt/hx/pack"),
            work_dir: PathBuf::from("/var/lib/hx/work"),
            user: None,
            restart_sec: 15,
        }
    }
}

/// Validates every field of [`ServiceUnitConfig`] against newline, control-character, and XML
/// injection before rendering a service definition.
pub fn validate_service_unit_config(cfg: &ServiceUnitConfig) -> Result<()> {
    validate_safe_path("hx_bin", &cfg.hx_bin)?;
    validate_safe_path("hx_home", &cfg.hx_home)?;
    validate_safe_path("pack_dir", &cfg.pack_dir)?;
    validate_safe_path("work_dir", &cfg.work_dir)?;
    if let Some(ref user) = cfg.user {
        if user.is_empty() || user.len() > 64 {
            return Err(BenchError::InvalidJob(
                "invalid service user: must be 1..=64 ASCII characters".to_string(),
            ));
        }
        if !user
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        {
            return Err(BenchError::InvalidJob(format!(
                "invalid service user '{}': only [A-Za-z0-9._-] allowed",
                sanitize_single_line(user)
            )));
        }
    }
    Ok(())
}

fn validate_safe_path(field: &str, path: &Path) -> Result<String> {
    let s = path.to_str().ok_or_else(|| {
        BenchError::InvalidJob(format!("invalid {field}: path must be valid UTF-8"))
    })?;
    if s.is_empty() {
        return Err(BenchError::InvalidJob(format!(
            "invalid {field}: path must not be empty"
        )));
    }
    for ch in s.chars() {
        if ch.is_control() || matches!(ch, '\n' | '\r' | '\0') {
            return Err(BenchError::InvalidJob(format!(
                "invalid {field}: path contains forbidden control/newline character"
            )));
        }
        if matches!(ch, '<' | '>' | '&' | '"' | '\'') {
            return Err(BenchError::InvalidJob(format!(
                "invalid {field}: path contains forbidden XML/quote character '{ch}'"
            )));
        }
    }
    Ok(s.to_string())
}

/// Validates `cfg` and renders a hardened Linux `systemd` service unit.
pub fn try_render_systemd_service(cfg: &ServiceUnitConfig) -> Result<String> {
    validate_service_unit_config(cfg)?;
    Ok(render_systemd_service(cfg))
}

/// Validates `cfg` and renders a macOS `launchd` LaunchAgent XML plist.
pub fn try_render_launchd_plist(cfg: &ServiceUnitConfig) -> Result<String> {
    validate_service_unit_config(cfg)?;
    Ok(render_launchd_plist(cfg))
}

/// Renders a hardened Linux VPS `systemd` unit (`systemd --user` when `cfg.user` is `None`,
/// or system service when `cfg.user` is `Some`).
///
/// Defensively strips any control/newline characters and escapes systemd syntax even if called
/// without [`validate_service_unit_config`]; never emits vendor API-key environment variables.
pub fn render_systemd_service(cfg: &ServiceUnitConfig) -> String {
    let hx_bin = sanitize_single_line(&cfg.hx_bin.to_string_lossy());
    let hx_home = sanitize_single_line(&cfg.hx_home.to_string_lossy());
    let pack_dir = sanitize_single_line(&cfg.pack_dir.to_string_lossy());
    let work_dir = sanitize_single_line(&cfg.work_dir.to_string_lossy());
    let restart_sec = cfg.restart_sec.max(1);

    let mut out = String::new();
    out.push_str("# Generated by hx service print (D68).\n");
    if cfg.user.is_none() {
        out.push_str("# Install: ~/.config/systemd/user/hx-supervisor.service\n");
    } else {
        out.push_str("# Install: /etc/systemd/system/hx-supervisor.service\n");
    }
    out.push_str("# Subscription CLIs only; zero API-key env vars (D30).\n\n");

    out.push_str("[Unit]\n");
    out.push_str("Description=swarmness (hx) unattended supervisor\n");
    out.push_str("After=network-online.target\n");
    out.push_str("Wants=network-online.target\n\n");

    out.push_str("[Service]\n");
    out.push_str("Type=simple\n");
    if let Some(ref user) = cfg.user {
        let clean_user: String = user
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
            .collect();
        if !clean_user.is_empty() {
            out.push_str(&format!("User={clean_user}\n"));
        }
    }
    out.push_str(&format!(
        "WorkingDirectory={}\n",
        format_systemd_value(&hx_home)
    ));
    out.push_str(&format!(
        "Environment=HX_HOME={}\n",
        format_systemd_env_val(&hx_home)
    ));
    out.push_str(&format!(
        "Environment=HX_PACK={}\n",
        format_systemd_env_val(&pack_dir)
    ));
    out.push_str(&format!(
        "Environment=HX_WORK={}\n",
        format_systemd_env_val(&work_dir)
    ));
    out.push_str("Environment=LANG=C.UTF-8\n");
    out.push_str("Environment=TZ=UTC\n");
    out.push_str(&format!(
        "ExecStart={} --home {} --pack {} supervisor\n",
        format_systemd_exec_arg(&hx_bin),
        format_systemd_exec_arg(&hx_home),
        format_systemd_exec_arg(&pack_dir),
    ));
    out.push_str("Restart=on-failure\n");
    out.push_str(&format!("RestartSec={restart_sec}\n"));
    // A missing setting, or another supervisor that runs: a restart changes neither.
    out.push_str("RestartPreventExitStatus=2 3\n");
    out.push_str("NoNewPrivileges=yes\n");
    out.push_str("PrivateTmp=yes\n");
    out.push_str("RestrictSUIDSGID=yes\n");
    out.push_str("LockPersonality=yes\n");
    if cfg.user.is_some() {
        out.push_str("ProtectSystem=strict\n");
        out.push_str(&format!(
            "ReadWritePaths={}\n",
            format_systemd_value(&hx_home)
        ));
        if !Path::new(&work_dir).starts_with(&hx_home) {
            out.push_str(&format!(
                "ReadWritePaths={}\n",
                format_systemd_value(&work_dir)
            ));
        }
        out.push_str(&format!(
            "ReadOnlyPaths={}\n",
            format_systemd_value(&pack_dir)
        ));
    }

    out.push_str("\n[Install]\n");
    if cfg.user.is_none() {
        out.push_str("WantedBy=default.target\n");
    } else {
        out.push_str("WantedBy=multi-user.target\n");
    }
    out
}

/// Renders a macOS `launchd` LaunchAgent XML plist with `KeepAlive`, `StandardOutPath`,
/// `StandardErrorPath`, and `HX_HOME`.
///
/// Defensively strips control/newline characters and XML-escapes every interpolated string even
/// if called without [`validate_service_unit_config`]; never emits vendor API-key env vars.
pub fn render_launchd_plist(cfg: &ServiceUnitConfig) -> String {
    let hx_bin = xml_escape(&sanitize_single_line(&cfg.hx_bin.to_string_lossy()));
    let hx_home_raw = sanitize_single_line(&cfg.hx_home.to_string_lossy());
    let hx_home = xml_escape(&hx_home_raw);
    let pack_dir = xml_escape(&sanitize_single_line(&cfg.pack_dir.to_string_lossy()));
    let work_dir = xml_escape(&sanitize_single_line(&cfg.work_dir.to_string_lossy()));
    let stdout_path = xml_escape(&format!(
        "{}/log/supervisor.stdout.log",
        hx_home_raw.trim_end_matches('/')
    ));
    let stderr_path = xml_escape(&format!(
        "{}/log/supervisor.stderr.log",
        hx_home_raw.trim_end_matches('/')
    ));
    let restart_sec = cfg.restart_sec.max(1);

    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str(
        "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
    );
    out.push_str("<!-- Before you load it, create the folder log in HX_HOME. -->\n");
    out.push_str("<plist version=\"1.0\">\n");
    out.push_str("<dict>\n");
    out.push_str("  <key>Label</key>\n");
    out.push_str("  <string>dev.swarmness.hx-supervisor</string>\n");
    if let Some(ref user) = cfg.user {
        let clean_user: String = user
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
            .collect();
        if !clean_user.is_empty() {
            out.push_str("  <key>UserName</key>\n");
            out.push_str(&format!("  <string>{}</string>\n", xml_escape(&clean_user)));
        }
    }
    out.push_str("  <key>ProgramArguments</key>\n");
    out.push_str("  <array>\n");
    out.push_str(&format!("    <string>{hx_bin}</string>\n"));
    out.push_str("    <string>--home</string>\n");
    out.push_str(&format!("    <string>{hx_home}</string>\n"));
    out.push_str("    <string>--pack</string>\n");
    out.push_str(&format!("    <string>{pack_dir}</string>\n"));
    out.push_str("    <string>supervisor</string>\n");
    out.push_str("  </array>\n");
    out.push_str("  <key>WorkingDirectory</key>\n");
    out.push_str(&format!("  <string>{hx_home}</string>\n"));
    out.push_str("  <key>EnvironmentVariables</key>\n");
    out.push_str("  <dict>\n");
    out.push_str("    <key>HX_HOME</key>\n");
    out.push_str(&format!("    <string>{hx_home}</string>\n"));
    out.push_str("    <key>HX_PACK</key>\n");
    out.push_str(&format!("    <string>{pack_dir}</string>\n"));
    out.push_str("    <key>HX_WORK</key>\n");
    out.push_str(&format!("    <string>{work_dir}</string>\n"));
    out.push_str("    <key>LANG</key>\n");
    out.push_str("    <string>C.UTF-8</string>\n");
    out.push_str("    <key>TZ</key>\n");
    out.push_str("    <string>UTC</string>\n");
    out.push_str("  </dict>\n");
    out.push_str("  <key>RunAtLoad</key>\n");
    out.push_str("  <true/>\n");
    out.push_str("  <key>KeepAlive</key>\n");
    out.push_str("  <dict>\n");
    out.push_str("    <key>SuccessfulExit</key>\n");
    out.push_str("    <false/>\n");
    out.push_str("  </dict>\n");
    out.push_str("  <key>ThrottleInterval</key>\n");
    out.push_str(&format!("  <integer>{restart_sec}</integer>\n"));
    out.push_str("  <key>StandardOutPath</key>\n");
    out.push_str(&format!("  <string>{stdout_path}</string>\n"));
    out.push_str("  <key>StandardErrorPath</key>\n");
    out.push_str(&format!("  <string>{stderr_path}</string>\n"));
    out.push_str("</dict>\n");
    out.push_str("</plist>\n");
    out
}

fn sanitize_single_line(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control() && !matches!(c, '\n' | '\r' | '\0'))
        .collect()
}

fn escape_systemd_specifiers(s: &str) -> String {
    s.replace('%', "%%")
}

fn needs_systemd_quoting(s: &str) -> bool {
    s.is_empty()
        || s.chars()
            .any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '\\'))
}

fn format_systemd_value(s: &str) -> String {
    let escaped = escape_systemd_specifiers(s);
    if needs_systemd_quoting(&escaped) {
        let q = escaped.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{q}\"")
    } else {
        escaped
    }
}

fn format_systemd_env_val(s: &str) -> String {
    let escaped = escape_systemd_specifiers(s);
    if needs_systemd_quoting(&escaped) {
        let q = escaped.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{q}\"")
    } else {
        escaped
    }
}

fn format_systemd_exec_arg(s: &str) -> String {
    format_systemd_value(s)
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_config() -> ServiceUnitConfig {
        ServiceUnitConfig {
            hx_bin: PathBuf::from("/usr/local/bin/hx"),
            hx_home: PathBuf::from("/var/lib/hx"),
            pack_dir: PathBuf::from("/opt/packs/toy"),
            work_dir: PathBuf::from("/srv/work"),
            user: None,
            restart_sec: 15,
        }
    }

    #[test]
    fn renders_hardened_systemd_user_unit_without_api_keys() {
        let cfg = sample_config();
        let unit = try_render_systemd_service(&cfg).unwrap();

        assert!(unit.contains("[Unit]"));
        assert!(unit.contains("[Service]"));
        assert!(unit.contains("[Install]"));
        assert!(unit.contains("NoNewPrivileges=yes"));
        assert!(unit.contains("PrivateTmp=yes"));
        assert!(unit.contains("RestrictSUIDSGID=yes"));
        assert!(unit.contains("LockPersonality=yes"));
        assert!(unit.contains("Restart=on-failure"));
        assert!(unit.contains("RestartSec=15"));
        assert!(unit.contains("Environment=HX_HOME=/var/lib/hx"));
        assert!(unit.contains("Environment=HX_PACK=/opt/packs/toy"));
        assert!(unit.contains("Environment=HX_WORK=/srv/work"));
        assert!(unit.contains("RestartPreventExitStatus=2 3"));
        assert!(unit.contains(
            "ExecStart=/usr/local/bin/hx --home /var/lib/hx --pack /opt/packs/toy supervisor"
        ));
        assert!(unit.contains("WantedBy=default.target"));
        assert!(!unit.contains("User="));

        // Zero API-key env vars!
        for forbidden in [
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "GEMINI_API_KEY",
            "GOOGLE_API_KEY",
        ] {
            assert!(!unit.contains(forbidden));
        }
    }

    #[test]
    fn renders_systemd_system_unit_when_user_set() {
        let mut cfg = sample_config();
        cfg.user = Some("hxworker".to_string());
        let unit = try_render_systemd_service(&cfg).unwrap();
        assert!(unit.contains("User=hxworker"));
        assert!(unit.contains("ProtectSystem=strict"));
        assert!(unit.contains("ReadWritePaths=/var/lib/hx\n"));
        assert!(unit.contains("ReadWritePaths=/srv/work\n"));
        assert!(unit.contains("ReadOnlyPaths=/opt/packs/toy"));
        assert!(unit.contains("WantedBy=multi-user.target"));
    }

    #[test]
    fn renders_valid_launchd_plist_without_api_keys() {
        let cfg = sample_config();
        let plist = try_render_launchd_plist(&cfg).unwrap();

        assert!(plist.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));
        assert!(plist.contains("<plist version=\"1.0\">"));
        assert!(plist.contains("<key>KeepAlive</key>"));
        assert!(plist.contains("<key>StandardOutPath</key>"));
        assert!(plist.contains("<string>/var/lib/hx/log/supervisor.stdout.log</string>"));
        assert!(plist.contains("<key>StandardErrorPath</key>"));
        assert!(plist.contains("<string>/var/lib/hx/log/supervisor.stderr.log</string>"));
        assert!(plist.contains("<key>HX_HOME</key>"));
        assert!(plist.contains("<key>HX_WORK</key>\n    <string>/srv/work</string>"));
        assert!(plist.contains("<string>/var/lib/hx</string>"));
        assert!(plist.contains("<key>ThrottleInterval</key>\n  <integer>15</integer>"));
        assert!(plist.ends_with("</plist>\n"));

        for forbidden in [
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "GEMINI_API_KEY",
            "GOOGLE_API_KEY",
        ] {
            assert!(!plist.contains(forbidden));
        }
    }

    #[test]
    fn rejects_newline_and_xml_injection_in_paths_and_user() {
        // Newline directive injection in hx_home.
        let mut bad_nl = sample_config();
        bad_nl.hx_home = PathBuf::from("/var/lib/hx\nExecStart=/bin/sh -c evil");
        assert!(try_render_systemd_service(&bad_nl).is_err());
        assert!(try_render_launchd_plist(&bad_nl).is_err());
        // Even direct render_systemd_service strips newlines so no injected directive line exists!
        let direct_sys = render_systemd_service(&bad_nl);
        assert!(!direct_sys
            .lines()
            .any(|l| l.starts_with("ExecStart=/bin/sh")));

        // Carriage-return injection in pack_dir.
        let mut bad_cr = sample_config();
        bad_cr.pack_dir = PathBuf::from("/opt/packs/toy\rUser=root");
        assert!(try_render_systemd_service(&bad_cr).is_err());
        assert!(try_render_launchd_plist(&bad_cr).is_err());

        // And in work_dir.
        let mut bad_work = sample_config();
        bad_work.work_dir = PathBuf::from("/srv/work\nUser=root");
        assert!(try_render_systemd_service(&bad_work).is_err());
        assert!(try_render_launchd_plist(&bad_work).is_err());

        // XML injection in hx_home.
        let mut bad_xml = sample_config();
        bad_xml.hx_home = PathBuf::from("/var/lib/hx</string><key>UserName</key><string>root");
        assert!(try_render_launchd_plist(&bad_xml).is_err());
        assert!(try_render_systemd_service(&bad_xml).is_err());
        // Even direct render_launchd_plist escapes XML so no raw tag is injected!
        let direct_plist = render_launchd_plist(&bad_xml);
        assert!(!direct_plist.contains("<key>UserName</key>"));
        assert!(direct_plist.contains("&lt;/string&gt;"));

        // Injection in user field.
        let mut bad_user = sample_config();
        bad_user.user = Some("worker\nExecStartPre=/bin/evil".to_string());
        assert!(try_render_systemd_service(&bad_user).is_err());
        assert!(try_render_launchd_plist(&bad_user).is_err());
    }
}
