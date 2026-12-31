//! The process behind a goal (`docs/spec/processes.md`). It is the only writer of the
//! ledger, and passes about once a second: it hears the owner, then the keeper loop looks after
//! the keeper, the workers, the calls and the services ([`crate::keeper_loop`]).

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use hx_adapters::Clock;
use hx_core::Ledger;
use serde_json::json;

use crate::common::{atomic_write_bytes, BenchError, Result};
use crate::control::{
    answer_requests, apply, give_up_taken_requests, record_stop, write_stop_file, OwnerCommand,
    FINISH,
};
use crate::keeper_loop::{remove, KeeperLoop, DISK_LEFT};
use crate::records::{Records, LOCK};

/// One goal has one engine at a time, and whoever writes its ledger without one holds this too.
pub(crate) struct EngineLock {
    file: File,
}

/// Closing the file is not enough: a program that another thread is starting right now has it too,
/// for a moment, and the lock with it.
impl Drop for EngineLock {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.file);
    }
}

impl EngineLock {
    pub(crate) fn acquire(home: &Path) -> Result<Self> {
        fs::create_dir_all(home)?;
        let mut options = OpenOptions::new();
        options.create(true).read(true).write(true).truncate(false);
        let mut file = options.open(home.join(LOCK))?;
        fs2::FileExt::try_lock_exclusive(&file)
            .map_err(|_| BenchError::SupervisorAlreadyRunning)?;
        let _ = file.set_len(0);
        let _ = writeln!(file, "{}", std::process::id());
        Ok(Self { file })
    }
}

/// How many bytes a new file near `path` may have.
pub trait Disk: Send + Sync {
    fn free(&self, path: &Path) -> Result<u64>;
}

pub struct RealDisk;

impl Disk for RealDisk {
    fn free(&self, path: &Path) -> Result<u64> {
        Ok(fs2::available_space(path)?)
    }
}

pub struct Engine {
    pub(crate) records: Records,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) keeper: Option<KeeperLoop>,
    /// The owner stopped the goal: it waits.
    pub(crate) stopped: bool,
    /// Whether the disk has room for something new.
    pub(crate) has_room: bool,
    disk: Arc<dyn Disk>,
    /// This run in the ledger.
    run: String,
    _lock: EngineLock,
}

impl Engine {
    /// Takes the goal of this folder, or says that another engine has it.
    pub fn start(home: &Path, clock: Arc<dyn Clock>, disk: Arc<dyn Disk>) -> Result<Self> {
        let lock = EngineLock::acquire(home)?;
        for folder in ["control/outbox", "control/inbox"] {
            fs::create_dir_all(home.join(folder))?;
        }
        let mut records = Records::open(home)?;
        let run = format!("r{}", clock.now().timestamp());
        let started = json!({"run": run, "pid": std::process::id()});
        let ledger = records.ledger_mut();
        ledger.append("supervisor.started", "supervisor", started)?;
        give_up_taken_requests(home)?;
        Ok(Self {
            records,
            clock,
            keeper: None,
            stopped: false,
            has_room: true,
            disk,
            run,
            _lock: lock,
        })
    }

    pub fn ledger(&self) -> &Ledger {
        self.records.ledger()
    }

    pub fn ledger_mut(&mut self) -> &mut Ledger {
        self.records.ledger_mut()
    }

    /// One pass.
    pub fn tick(&mut self) -> Result<()> {
        self.hear_the_owner()?;
        if !self.stopped {
            self.has_room = self.disk.free(self.records.home_dir())? >= DISK_LEFT;
            self.tick_keeper(self.clock.now(), self.clock.monotonic())?;
            if self.has_finished()? {
                self.execute_stop()?;
            }
        }
        self.tick_services(self.clock.now(), self.clock.monotonic())
    }

    /// The file `STOP` counts also when nobody sent the command: whoever writes it stops the goal,
    /// and whoever deletes it lets it go on.
    fn hear_the_owner(&mut self) -> Result<()> {
        let home = self.records.home_dir().to_path_buf();
        let is_wanted = home.join("STOP").exists();
        if is_wanted && !self.stopped {
            self.execute_stop()?;
        }
        self.stopped = is_wanted;
        answer_requests(&home, |command| {
            match command {
                OwnerCommand::Stop => {
                    let is_clean = self.execute_stop()?;
                    let trouble = "stopped, but a program may still run or the ledger is damaged";
                    return Ok(match is_clean {
                        true => Ok("stopped".to_string()),
                        false => Err(trouble.to_string()),
                    });
                }
                OwnerCommand::Finish if !self.stopped => {
                    atomic_write_bytes(&home.join(FINISH), b"finish\n")?;
                    return Ok(Ok("what is at work ends first".to_string()));
                }
                OwnerCommand::Finish => {}
                OwnerCommand::Interrupt => self.interrupt_keeper(self.clock.now())?,
                OwnerCommand::Resume => self.stopped = false,
                OwnerCommand::Decide { .. } => {}
            }
            apply(&home, self.records.ledger_mut(), command)
        })?;
        // The start of a draft lets it go on too.
        self.stopped &= home.join("STOP").exists();
        Ok(())
    }

    /// Ends every session and call. Whether they are gone, and the ledger is whole.
    pub fn execute_stop(&mut self) -> Result<bool> {
        write_stop_file(self.records.home_dir())?;
        remove(&self.records.home_dir().join(FINISH))?;
        let is_quiet = self.stop_sessions();
        if !self.stopped {
            self.stopped = true;
            record_stop(self.records.ledger_mut(), true)?;
            self.record_end("owner_stop")?;
        }
        Ok(is_quiet && self.ledger().verify()?)
    }

    fn record_end(&mut self, reason: &str) -> Result<()> {
        let end = json!({"run": self.run, "reason": reason});
        let ledger = self.records.ledger_mut();
        ledger.append("supervisor.stopped", "supervisor", end)?;
        Ok(())
    }

    /// Passes until nothing is left to do, or `stop` is set by a signal.
    pub(crate) fn run(&mut self, stop: &AtomicBool) -> Result<()> {
        let is_told = || stop.load(Ordering::SeqCst);
        let mut reason = "signal";
        while !is_told() {
            self.tick()?;
            if self.nothing_left_to_do() {
                reason = "nothing left to do";
                break;
            }
            for _ in 0..10 {
                if !is_told() {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
        self.record_end(reason)
    }
}
