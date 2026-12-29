//! What the window asks of the owner's desktop. On Linux there may be none.

use std::io::{self, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::channel;
use std::time::Duration;

use hx_adapters::env::has_browser;
use hx_bench::images::Image;

/// How long a program may take to give what was copied: the one that holds it may hang. PROPOSED.
const PATIENCE: Duration = Duration::from_secs(10);

/// Prints what was copied as an image. A file that was copied has the picture of its kind there and
/// not its own, so of that one it prints the path.
const COPIED_ON_A_MAC: &str = "if (clipboard info for «class furl») is not {} then
    return POSIX path of (the clipboard as «class furl»)
end if
return the clipboard as «class PNGf»";
/// How `osascript` prints an image: its bytes as hexadecimal digits between these.
const PRINTED: (&str, &str) = ("«data PNGf", "»");

/// What the owner has copied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Copied {
    Image(Image),
    /// Also the path of a file.
    Text(String),
    Nothing,
}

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

/// What every other program would paste. An error says why that is not known. It is in no file on
/// the way, where it would stay if the window were closed meanwhile.
pub(crate) fn copied() -> io::Result<Copied> {
    // The clipboard of a screen that is not named is that of nobody here.
    let is_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|name| !name.is_empty());
    let (as_image, as_text): (&[&str], &[&str]) = if cfg!(target_os = "macos") {
        (
            &["/usr/bin/osascript", "-e", COPIED_ON_A_MAC],
            &["/usr/bin/pbpaste"],
        )
    } else if is_wayland {
        (
            &["wl-paste", "--type", "image/png"],
            &["wl-paste", "--no-newline", "--type", "text"],
        )
    } else {
        (
            &["xclip", "-selection", "clipboard", "-t", "image/png", "-o"],
            &["xclip", "-selection", "clipboard", "-o"],
        )
    };
    first_of(as_image, as_text, PATIENCE)
}

/// What the first program prints that is no image is the path of a file, in a line of its own.
fn first_of(as_image: &[&str], as_text: &[&str], patience: Duration) -> io::Result<Copied> {
    if let Some(printed) = printed_by(as_image, patience)? {
        if let Some(bytes) = png_of(&printed) {
            return Image::new("png".to_string(), bytes).map(Copied::Image);
        }
        let path = String::from_utf8_lossy(&printed);
        let path = path.strip_suffix('\n').unwrap_or(&path);
        if !path.trim().is_empty() {
            return Ok(Copied::Text(path.to_string()));
        }
    }
    let text = printed_by(as_text, patience)?.unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    Ok(match text.trim().is_empty() {
        true => Copied::Nothing,
        false => Copied::Text(text.into_owned()),
    })
}

/// The image that was printed, as it is or in digits.
fn png_of(printed: &[u8]) -> Option<Vec<u8>> {
    let digits = printed.strip_prefix(PRINTED.0.as_bytes());
    let digits = digits.and_then(|rest| rest.trim_ascii_end().strip_suffix(PRINTED.1.as_bytes()));
    let bytes = match digits {
        None => printed.to_vec(),
        Some(digits) => {
            let byte = |two: &[u8]| u8::from_str_radix(std::str::from_utf8(two).ok()?, 16).ok();
            digits.chunks(2).map(byte).collect::<Option<_>>()?
        }
    };
    bytes.starts_with(b"\x89PNG\r\n\x1a\n").then_some(bytes)
}

/// What a program prints. `None`: it failed, as one that finds nothing does, and may have printed a
/// part.
fn printed_by(program: &[&str], patience: Duration) -> io::Result<Option<Vec<u8>>> {
    let mut command = quiet(program[0]);
    let started = command.args(&program[1..]).stdout(Stdio::piped()).spawn();
    let mut child = started.map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => io::Error::other(format!("{} is missing", program[0])),
        _ => e,
    })?;
    let (tell, told) = channel();
    let from = child.stdout.take();
    std::thread::spawn(move || {
        let mut printed = Vec::new();
        let read = from.map_or(Ok(0), |mut from| from.read_to_end(&mut printed));
        let _ = tell.send(read.map(|_| printed));
    });
    let printed = told.recv_timeout(patience);
    if printed.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let printed = printed.map_err(|_| io::Error::other("it does not answer"))??;
    Ok(status.success().then_some(printed))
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

    #[test]
    fn what_was_copied_is_an_image_before_it_is_text() {
        let copied = |as_image: &str, as_text: &str| {
            let [as_image, as_text] = [as_image, as_text].map(|does| ["/bin/sh", "-c", does]);
            first_of(&as_image, &as_text, Duration::from_secs(1)).map_err(|e| e.to_string())
        };
        let text = |words: &str| Ok(Copied::Text(words.to_string()));
        // As the programs on Linux print it, and as `osascript` does.
        for way in [
            "printf '\\211PNG\\r\\n\\032\\n1'",
            "echo '«data PNGf89504E470D0A1A0A31»'",
        ] {
            let Ok(Copied::Image(image)) = copied(way, "echo words") else {
                panic!("no image: {way}");
            };
            assert_eq!(*image.bytes, b"\x89PNG\r\n\x1a\n1");
        }
        // The path of a file ends its line, and that is no part of it.
        assert_eq!(copied("echo /a/b", "echo b"), text("/a/b"));
        assert_eq!(copied("echo no; exit 1", "echo words"), text("words\n"));
        assert_eq!(copied("exit 1", "exit 1"), Ok(Copied::Nothing));
        assert_eq!(copied("exit 1", "exit 0"), Ok(Copied::Nothing));
        assert_eq!(
            copied("exec sleep 60", ""),
            Err("it does not answer".into())
        );
        let missing = first_of(&["wl-nothing"], &[], PATIENCE);
        assert_eq!(missing.unwrap_err().to_string(), "wl-nothing is missing");
    }

    /// What `osascript` prints of an image, asked with one that is in no clipboard.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_mac_prints_an_image_as_it_is_read_here() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.png");
        let bytes = [b"\x89PNG\r\n\x1a\n".as_slice(), &[0, 0xAB, 0xFF]].concat();
        std::fs::write(&file, &bytes).unwrap();
        let script = format!("read POSIX file \"{}\" as «class PNGf»", file.display());
        let printed = printed_by(&["/usr/bin/osascript", "-e", &script], PATIENCE);
        assert_eq!(png_of(&printed.unwrap().unwrap()), Some(bytes));
    }
}
