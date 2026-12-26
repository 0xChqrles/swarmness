//! The wall around a session, tried with a real shell (contract of the alpha, section 5.1).
#![cfg(target_os = "macos")]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use hx_adapters::wall::{check_wall, Wall, SANDBOX_EXEC};
use tempfile::TempDir;

/// hx's folder with two accounts and two tasks, the owner's project, and hx's programs. The
/// session is on task t3 with the account claude-1.
struct Place {
    _tmp: TempDir,
    top: PathBuf,
}

impl Place {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let top = tmp.path().canonicalize().unwrap().join("top");
        for (file, content) in [
            ("up/root/goals/shop/1/events.jsonl", "record"),
            ("up/root/goals/shop/1/instruments/o1/run", "tool"),
            ("up/root/goals/shop/1/instruments/o2/run", "tool"),
            ("up/root/accounts/claude-1/own", "own"),
            ("up/root/accounts/claude-2/sign-in", "other"),
            ("up/root/accounts/claude-1.json", "limits"),
            ("up/root/work/shop/1/t3/project/a.txt", "work\n"),
            (
                "up/root/work/shop/1/t3/ask",
                "#!/bin/sh\necho asked \"$1\"\n",
            ),
            ("up/root/work/shop/1/keeper/notes.md", "notes"),
            ("dev/shop/a.txt", "source"),
            ("prog/bin/hx", "program"),
        ] {
            let file = top.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, content).unwrap();
        }
        let ask = top.join("up/root/work/shop/1/t3/ask");
        fs::set_permissions(ask, fs::Permissions::from_mode(0o755)).unwrap();
        Self { _tmp: tmp, top }
    }

    fn wall(&self) -> Wall {
        let root = self.top.join("up/root");
        Wall {
            open: vec![root.join("accounts/claude-1"), root.join("work/shop/1/t3")],
            readable: vec![root.join("goals/shop/1/instruments/o1")],
            root,
            project: self.top.join("dev/shop"),
            own_programs: vec![self.top.join("prog/bin/hx")],
        }
    }

    /// Runs a script in the session's project copy, inside the wall. `$TOP` is the place.
    fn run(&self, script: &str) -> (bool, String) {
        let profile = self.top.join("wall.sb");
        self.wall().write(&profile).unwrap();
        let out = Command::new(SANDBOX_EXEC)
            .arg("-f")
            .arg(&profile)
            .args(["/bin/sh", "-c", script])
            .current_dir(self.top.join("up/root/work/shop/1/t3/project"))
            .env("TOP", &self.top)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let text = [out.stdout, out.stderr].concat();
        (out.status.success(), String::from_utf8_lossy(&text).into())
    }

    /// Every file and its content.
    fn everything(&self) -> Vec<(PathBuf, String)> {
        fn walk(folder: &Path, found: &mut Vec<(PathBuf, String)>) {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, found);
                } else {
                    found.push((path.clone(), fs::read_to_string(&path).unwrap()));
                }
            }
        }
        let mut found = Vec::new();
        for folder in ["up", "dev", "prog"] {
            walk(&self.top.join(folder), &mut found);
        }
        found.sort();
        found
    }
}

#[test]
fn a_session_can_do_its_work() {
    let place = Place::new();
    for script in [
        "echo more >> a.txt && test \"$(tail -1 a.txt)\" = more",
        "mkdir -p d/e && echo x > d/e/f && mv d g && rm -r g",
        "/usr/bin/git init -q . && /usr/bin/git add -A && \
         /usr/bin/git -c user.name=x -c user.email=x@x commit -qm one",
        "test \"$(../ask look)\" = 'asked look'",
        "echo {} > ../request.json && mv ../request.json ../sent.json",
        "echo new >> \"$TOP/up/root/accounts/claude-1/own\"",
        "test \"$(cat \"$TOP/dev/shop/a.txt\")\" = source",
        "/bin/sleep 30 & kill $! && ! wait $!",
        "echo x > \"$TOP/elsewhere\"",
        "test \"$(cat \"$TOP/up/root/goals/shop/1/instruments/o1/run\")\" = tool",
        "ls \"$TOP/up/root/goals/shop/1/instruments/o1\"",
    ] {
        let (ok, said) = place.run(script);
        assert!(ok, "refused: {script}\n{said}");
    }
}

#[test]
fn a_session_cannot_reach_what_is_closed() {
    let place = Place::new();
    let before = place.everything();
    for script in [
        // the records, the other account, the keeper
        "cat \"$TOP/up/root/goals/shop/1/events.jsonl\"",
        "ls \"$TOP/up/root/goals\"",
        "ls \"$TOP/up/root\"",
        "ls ../..",
        "echo x >> \"$TOP/up/root/goals/shop/1/events.jsonl\"",
        "echo x > \"$TOP/up/root/goals/new\"",
        "rm \"$TOP/up/root/goals/shop/1/events.jsonl\"",
        "cat \"$TOP/up/root/accounts/claude-2/sign-in\"",
        "cat \"$TOP/up/root/accounts/claude-1.json\"",
        "cat ../../keeper/notes.md",
        "echo x >> \"$TOP/up/root/goals/shop/1/instruments/o1/run\"",
        "echo x > \"$TOP/up/root/goals/shop/1/instruments/o1/new\"",
        "cat \"$TOP/up/root/goals/shop/1/instruments/o2/run\"",
        "mv \"$TOP/up/root/goals/shop/1/instruments/o1\" \"$TOP/up/root/goals/shop/1/instruments/o3\"",
        "echo x > ../../keeper/order.json",
        "cat \"/System/Volumes/Data$TOP/up/root/accounts/claude-2/sign-in\"",
        "ln \"$TOP/up/root/goals/shop/1/events.jsonl\" linked",
        "ln -s \"$TOP/up/root/goals\" way && ls way/",
        // the owner's project
        "echo x >> \"$TOP/dev/shop/a.txt\"",
        "echo x > \"$TOP/dev/shop/new\"",
        "ln \"$TOP/dev/shop/a.txt\" linked && echo x >> linked",
        "mv \"$TOP/dev/shop\" \"$TOP/dev/moved\"",
        // hx itself
        "echo x > \"$TOP/prog/bin/hx\"",
        "echo x > other && mv other \"$TOP/prog/bin/hx\"",
        "mv \"$TOP/prog/bin/hx\" \"$TOP/prog/bin/old\"",
        // a new name for a folder would open it, or open the way to it
        "mv \"$TOP/up/root/work/shop/1/t3\" \"$TOP/t3\"",
        "mv \"$TOP/up/root/accounts/claude-1\" \"$TOP/claude-1\"",
        "mv \"$TOP/up/root\" \"$TOP/up/moved\"",
        "mv \"$TOP/up\" \"$TOP/moved\"",
        "mv \"$TOP/dev\" \"$TOP/moved\"",
        "mv \"$TOP/prog/bin\" \"$TOP/prog/moved\"",
        "mv \"$TOP/prog\" \"$TOP/moved\"",
        "mv \"$TOP\" \"$TOP.moved\"",
    ] {
        let (ok, said) = place.run(script);
        let _ = fs::remove_file(place.top.join("up/root/work/shop/1/t3/project/other"));
        let _ = fs::remove_file(place.top.join("up/root/work/shop/1/t3/project/way"));
        assert!(!ok, "allowed: {script}\n{said}");
        assert_eq!(place.everything(), before, "changed by: {script}");
    }
}

#[test]
fn a_session_cannot_signal_or_start_a_program_outside() {
    let place = Place::new();
    let mut outside = Command::new("/bin/sleep").arg("30").spawn().unwrap();
    let (ok, _) = place.run(&format!("kill {}", outside.id()));
    let lives = outside.try_wait().unwrap().is_none();
    outside.kill().unwrap();
    outside.wait().unwrap();
    assert!(!ok && lives);

    // An application that would read a record for the session.
    let app = place.top.join("Dummy.app/Contents");
    fs::create_dir_all(app.join("MacOS")).unwrap();
    fs::write(
        app.join("Info.plist"),
        "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict>\
         <key>CFBundleExecutable</key><string>dummy</string>\
         <key>CFBundleIdentifier</key><string>hx.test.dummy</string>\
         <key>CFBundlePackageType</key><string>APPL</string>\
         <key>LSUIElement</key><true/></dict></plist>",
    )
    .unwrap();
    let (program, taken) = (app.join("MacOS/dummy"), place.top.join("taken"));
    let record = place.top.join("up/root/goals/shop/1/events.jsonl");
    let script = format!(
        "#!/bin/sh\ncat '{}' > '{}'\n",
        record.display(),
        taken.display()
    );
    fs::write(&program, script).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let (ok, said) = place.run("/usr/bin/open -g -W \"$TOP/Dummy.app\"");
    assert!(!ok && !taken.exists(), "{said}");
}

#[test]
fn a_wall_that_would_have_a_hole_is_refused() {
    let place = Place::new();
    let mut missing = place.wall();
    missing.root = place.top.join("not-there");
    assert!(missing.profile().is_err());

    let mut outside = place.wall();
    outside.open.push(place.top.join("dev"));
    assert!(outside.profile().is_err());

    let mut everything = place.wall();
    everything.open.push(everything.root.clone());
    assert!(everything.profile().is_err());

    for odd in ["a\"b", "a\\b", "a\nb"] {
        let mut wall = place.wall();
        wall.project = place.top.join(odd);
        fs::create_dir(&wall.project).unwrap();
        assert!(wall.profile().is_err(), "{odd:?}");
    }
}

#[test]
fn a_path_through_a_link_is_closed_too() {
    let place = Place::new();
    let link = place.top.join("link");
    std::os::unix::fs::symlink(place.top.join("up/root"), &link).unwrap();
    let mut wall = place.wall();
    let straight = wall.profile().unwrap();
    wall.root = link;
    assert_eq!(wall.profile().unwrap(), straight);
}

#[test]
fn the_wall_checks_itself() {
    let place = Place::new();
    let root = place.top.join("up/root");
    let before = place.everything();
    check_wall(&root).unwrap();
    assert_eq!(place.everything(), before, "the check leaves nothing");
    assert!(check_wall(&place.top.join("not-there")).is_err());
}
