//! Keeps the computer from going to sleep by itself.

use std::mem::replace;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// How often each lock is taken anew: the desktop that gives one can come later than hx, or go and
/// come back.
const ANEW: Duration = Duration::from_secs(5 * 60);

/// A lock holds for as long as its program runs.
#[derive(Default)]
pub(crate) struct Awake {
    held: Vec<Child>,
    /// Those from before stay as long again, so that there is no moment without a lock.
    before: Vec<Child>,
    taken_at: Option<Duration>,
}

impl Awake {
    pub(crate) fn hold(&mut self, mono: Duration) {
        if self.taken_at.is_some_and(|at| mono < at + ANEW) {
            return;
        }
        self.taken_at = Some(mono);
        let locks = locks().into_iter().filter_map(|mut lock| {
            lock.stdout(Stdio::null()).stderr(Stdio::null());
            lock.spawn().ok()
        });
        let held = replace(&mut self.held, locks.collect());
        end(replace(&mut self.before, held));
    }

    pub(crate) fn is_held(&self) -> bool {
        self.taken_at.is_some()
    }

    pub(crate) fn let_go(&mut self) {
        self.taken_at = None;
        end(self.held.drain(..).chain(self.before.drain(..)));
    }
}

fn end(locks: impl IntoIterator<Item = Child>) {
    for mut lock in locks {
        let _ = lock.kill();
        let _ = lock.wait();
    }
}

/// What holds the computer awake. Each ends by itself with this process, however that ends.
fn locks() -> Vec<Command> {
    if cfg!(target_os = "macos") {
        let mut lock = Command::new("/usr/bin/caffeinate");
        lock.args(["-i", "-w", &std::process::id().to_string()]);
        return vec![lock];
    }
    // GNOME does not look at the lock of systemd before it goes to sleep, so it is asked too. Where
    // one of the two is missing, or nobody listens to it, it ends at once.
    let mut systemd = Command::new("systemd-inhibit");
    systemd.args(["--what=idle", "--who=hx", "--why=hx is at work"]);
    let mut gnome = Command::new("gnome-session-inhibit");
    gnome.args(["--inhibit", "suspend", "--app-id", "hx"]);
    gnome.args(["--reason", "hx is at work"]);
    let mut all = vec![systemd, gnome];
    for lock in &mut all {
        // `cat` waits for the end of its input, which comes when this process has gone.
        lock.arg("cat").stdin(Stdio::piped());
    }
    all
}
