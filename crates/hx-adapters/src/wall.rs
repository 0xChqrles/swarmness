//! The wall around one agent session (`sandbox-exec`): it closes hx's records, the owner's project
//! and the folders of the other accounts.
//!
//! It is one file of rules, given to `sandbox-exec` around the whole vendor tool. The last rule
//! that matches wins. The network and the rest of the home folder stay open.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use crate::adapter::run_command_with_timeout;
use crate::error::{AdapterError, Result};

pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

pub struct Wall {
    pub root: PathBuf,
    pub project: PathBuf,
    /// The account's own folder and the session's own work folder.
    pub open: Vec<PathBuf>,
    /// Folders inside `root` that may be read and not changed.
    pub readable: Vec<PathBuf>,
    /// `hx` and `hx-ask-goal`: no session may change them.
    pub own_programs: Vec<PathBuf>,
}

impl Wall {
    pub fn profile(&self) -> Result<String> {
        let root = real(&self.root)?;
        let project = real(&self.project)?;
        let open = all_real(&self.open)?;
        let readable = all_real(&self.readable)?;
        let programs = all_real(&self.own_programs)?;

        // To enter an open folder a program must see the closed folders above it, but not list them.
        let mut on_the_way = BTreeSet::new();
        // Whoever renames a folder above a closed one reads it under its new name.
        let mut stay = BTreeSet::new();
        for folder in open.iter().chain(&readable) {
            if folder == &root || !folder.starts_with(&root) {
                return Err(AdapterError::InvalidConfig(format!(
                    "{} is not inside {}",
                    folder.display(),
                    root.display()
                )));
            }
            on_the_way.extend(folder.ancestors().skip(1).filter(|a| a.starts_with(&root)));
            stay.extend(folder.ancestors());
        }
        stay.extend(root.ancestors());
        stay.extend(project.ancestors());
        for program in &programs {
            stay.extend(program.ancestors());
        }

        let mut rules = vec![
            "(version 1)(allow default)".to_string(),
            rule("deny file-read* file-write*", "subpath", [root.as_path()])?,
            rule("deny file-write*", "subpath", [project.as_path()])?,
        ];
        if !programs.is_empty() {
            let programs = programs.iter().map(PathBuf::as_path);
            rules.push(rule("deny file-write*", "literal", programs)?);
        }
        if !on_the_way.is_empty() {
            rules.push(rule("allow file-read-metadata", "literal", on_the_way)?);
        }
        for (what, folders) in [
            ("allow file-read*", &readable),
            ("allow file-read* file-write*", &open),
        ] {
            if !folders.is_empty() {
                let folders = folders.iter().map(PathBuf::as_path);
                rules.push(rule(what, "subpath", folders)?);
            }
        }
        rules.push(rule("deny file-write-unlink", "literal", stay)?);
        // `open` and Apple events would start or steer a program that has no wall.
        rules.push("(deny lsopen)(deny appleevent-send)".to_string());
        rules.push("(deny signal)(allow signal (target same-sandbox))".to_string());
        Ok(rules.join("\n") + "\n")
    }

    pub fn write(&self, file: &Path) -> Result<()> {
        Ok(fs::write(file, self.profile()?)?)
    }
}

/// Fails unless a wrapped shell can neither read nor write a file under `root`.
pub fn check_wall(root: &Path) -> Result<()> {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    // The shell must also say that it ran: a wall that lets nothing start proves nothing.
    const TRY: &str = r#"cat "$1" && echo read; echo x >> "$1" && echo written; echo ran"#;

    let root = real(root)?;
    let profile = Wall {
        project: root.clone(),
        root: root.clone(),
        open: Vec::new(),
        readable: Vec::new(),
        own_programs: Vec::new(),
    }
    .profile()?;
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    let dummy = root.join(format!(".wall-check-{}-{count}", std::process::id()));
    fs::write(&dummy, "closed")?;

    let mut shell = Command::new(SANDBOX_EXEC);
    shell
        .args(["-p", &profile, "/bin/sh", "-c", TRY, "sh"])
        .arg(&dummy)
        .current_dir("/");
    let said = run_command_with_timeout(
        &mut shell,
        Duration::from_secs(10),
        Duration::from_millis(200),
    );
    let untouched = fs::read(&dummy).is_ok_and(|now| now == b"closed");
    let _ = fs::remove_file(&dummy);

    if untouched && said.is_ok_and(|out| out.stdout == b"ran\n") {
        return Ok(());
    }
    Err(AdapterError::Plain(
        "The protection around the agents does not work on this Mac, so I start none.".to_string(),
    ))
}

/// The rules compare real paths: `/tmp/x` in a rule would not close `/private/tmp/x`.
fn real(path: &Path) -> Result<PathBuf> {
    fs::canonicalize(path).map_err(|e| {
        AdapterError::InvalidConfig(format!("no wall without {}: {e}", path.display()))
    })
}

fn all_real(paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
    paths.iter().map(|p| real(p)).collect()
}

fn rule<'a>(what: &str, how: &str, paths: impl IntoIterator<Item = &'a Path>) -> Result<String> {
    let mut line = format!("({what}");
    for path in paths {
        let text = path
            .to_str()
            .filter(|t| !t.contains(['"', '\\', '\n']))
            .ok_or_else(|| {
                AdapterError::InvalidConfig(format!(
                    "{} has a character that a wall cannot hold",
                    path.display()
                ))
            })?;
        line.push_str(&format!(" ({how} \"{text}\")"));
    }
    line.push(')');
    Ok(line)
}
