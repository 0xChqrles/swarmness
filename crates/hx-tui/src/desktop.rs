//! What the window asks of the owner's desktop. On Linux there may be none.

use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

use hx_adapters::env::has_browser;

/// Opens an address in the owner's browser. `false`: nothing here could.
pub(crate) fn open(address: &str) -> bool {
    let program = match cfg!(target_os = "macos") {
        true => "/usr/bin/open",
        false => "xdg-open",
    };
    // Without a screen `xdg-open` would take a browser for the terminal, which is the window's.
    has_browser()
        && quiet(program)
            .arg(address)
            .status()
            .is_ok_and(|s| s.success())
}

/// Puts words to where every other program pastes from. `false`: nothing here took them.
pub(crate) fn copy(words: &str) -> bool {
    let all: &[&[&str]] = match cfg!(target_os = "macos") {
        true => &[&["/usr/bin/pbcopy"]],
        // Those that find no screen fail.
        false => &[
            &["wl-copy"],
            &["xclip", "-selection", "clipboard"],
            &["xsel", "--clipboard", "--input"],
        ],
    };
    let mut all = all
        .iter()
        .filter(|program| program[0] != "wl-copy" || !is_far_away());
    all.any(|program| gives(program, words))
}

/// Over SSH `wl-copy` would find the screen of the same user on this computer, where nobody sits.
fn is_far_away() -> bool {
    let var = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
    let screen = var("XDG_RUNTIME_DIR").map(|dir| Path::new(&dir).join("wayland-0"));
    var("WAYLAND_DISPLAY").is_none() && screen.is_some_and(|screen| screen.exists())
}

fn gives(program: &[&str], words: &str) -> bool {
    let mut command = quiet(program[0]);
    let Ok(mut child) = command.args(&program[1..]).stdin(Stdio::piped()).spawn() else {
        return false;
    };
    let mut to = child.stdin.take();
    let written = to.as_mut().map(|to| to.write_all(words.as_bytes()));
    drop(to);
    let ended = child.wait();
    written.is_some_and(|w| w.is_ok()) && ended.is_ok_and(|s| s.success())
}

/// Nothing of it reaches the screen, and it stays when the terminal closes: a browser that it
/// started is the owner's, and some of these programs keep what was copied for as long as they run.
fn quiet(program: &str) -> Command {
    let mut command = Command::new(program);
    command
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_that_is_missing_or_fails_took_nothing() {
        assert!(gives(&["/bin/sh", "-c", "test \"$(cat)\" = 'a b'"], "a b"));
        assert!(!gives(&["/bin/sh", "-c", "cat; exit 1"], "a b"));
        assert!(!gives(&["/nowhere/copy"], "a b"));
    }
}
