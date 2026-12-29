//! What the owner tells a tool in every project, for the accounts that hx keeps in folders of their
//! own: links to the owner's instructions and skills. Never to settings, connectors or a sign-in.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

use crate::types::ProviderKind;

/// Where the tool looks, below the folder of an account and below the same one of the owner: the
/// owner's folder in their home, then files, then folders whose entries are shared one by one.
type Places = (
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
);

fn places(vendor: ProviderKind) -> Places {
    match vendor {
        ProviderKind::Claude => (
            ".claude",
            &["CLAUDE.md"],
            &["skills", "agents", "commands", "rules", "output-styles"],
        ),
        // What is in `~/.agents/skills` it finds by itself: its home is the owner's.
        ProviderKind::Codex => (
            ".codex",
            &["AGENTS.md", "AGENTS.override.md"],
            &["skills", "prompts"],
        ),
        // Its account is a home of its own.
        ProviderKind::Agy => (
            "",
            &[
                ".gemini/AGENTS.md",
                ".gemini/GEMINI.md",
                ".gemini/config/AGENTS.md",
                ".gemini/config/GEMINI.md",
            ],
            &[
                ".agents/skills",
                ".gemini/skills",
                ".gemini/antigravity-cli/skills",
                ".gemini/config/skills",
                ".gemini/config/rules",
                ".gemini/config/agents",
            ],
        ),
    }
}

/// Brings the links in the folder of an account up to date. What cannot be linked is missing there,
/// and holds up nobody.
pub(crate) fn share_setup(vendor: ProviderKind, home: &Path, account: &Path) {
    let (usual, files, folders) = places(vendor);
    // An account that is gone gets no folder again.
    let Ok(account) = account.canonicalize() else {
        return;
    };
    let theirs = home.join(usual);
    for file in files {
        share(&theirs.join(file), &account.join(file));
    }
    for folder in folders {
        let (theirs, own) = (theirs.join(folder), account.join(folder));
        // Those that are only in the account can be links to what the owner has deleted.
        let names: BTreeSet<OsString> = [&theirs, &own]
            .into_iter()
            .filter_map(|folder| fs::read_dir(folder).ok())
            .flatten()
            .filter_map(|entry| Some(entry.ok()?.file_name()))
            .collect();
        for name in names.iter().filter(|name| !is_of_tool(vendor, name)) {
            share(&theirs.join(name), &own.join(name));
        }
    }
}

/// The tools keep things of their own among the owner's: `.system`, `.trash`, and in Claude the
/// skills that come with the account.
fn is_of_tool(vendor: ProviderKind, name: &OsStr) -> bool {
    name.as_encoded_bytes().starts_with(b".")
        || vendor == ProviderKind::Claude && name.eq_ignore_ascii_case("synced")
}

/// Makes the link, or deletes it when what it leads to is gone. Anything else that has the name
/// stays: it was not made here. Another goal can do the same at this moment, so no error counts.
fn share(theirs: &Path, own: &Path) {
    let is_ours = fs::read_link(own).is_ok_and(|to| to == theirs);
    match theirs.try_exists() {
        Ok(true) if !is_ours => {
            let Some(folder) = own.parent() else {
                return;
            };
            // A folder that is a link itself leads out of the account, perhaps to the owner's own:
            // nothing is made in there, also no folder.
            let there = folder.ancestors().find(|folder| folder.exists());
            if there.is_some_and(|f| f.canonicalize().is_ok_and(|real| real == f)) {
                let _ = fs::create_dir_all(folder);
                let _ = symlink(theirs, own);
            }
        }
        Ok(false) if is_ours => {
            let _ = fs::remove_file(own);
        }
        _ => {}
    }
}
