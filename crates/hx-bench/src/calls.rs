//! The calls of instruments (`docs/spec/03-pack-interface.md` §13): each is one start of a `run`,
//! and as many run at once as the agents like. hx never starts one again by itself: a second start
//! could do a thing in the world twice.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus};

use chrono::{DateTime, Utc};
use hx_adapters::accounts::can_start;
use hx_adapters::stop_process_group;
use hx_core::keeper::{calls, next_id, one_line, Call, CUT_OFF, ENDED, FAILED, STOPPED};
use hx_core::Ledger;

use crate::ask::{named_version, Run};
use crate::bench::BenchService;
use crate::common::{plain, Result};
use crate::instrument::{
    begin, find_in_use, fresh_output, instrument_dir, last_bytes, program, short, shorten,
    MOST_OUTPUT,
};
use crate::keeper_loop::{
    end_leftover, fresh_dir, record, refused, remove, KeeperLoop, BROKE_OFF, STOP_GRACE,
};

pub(crate) struct Running {
    call: Call,
    child: Child,
}

impl Running {
    /// Its process group.
    pub(crate) fn group(&self) -> u32 {
        self.child.id()
    }
}

/// A session has asked `wait c7`, and hears of it when that call has ended.
pub(crate) struct Waiting {
    pub(crate) session: String,
    pub(crate) request: String,
    pub(crate) call: String,
}

/// `$HX_CALL`: a folder for the program, which stays.
pub(crate) fn call_dir(bench: &BenchService, id: &str) -> PathBuf {
    bench.home_dir().join("calls").join(id)
}

/// What hx keeps of a call, in the same folder.
pub(crate) fn call_desk(bench: &BenchService, id: &str) -> PathBuf {
    call_dir(bench, id).join(".hx")
}

/// The copy of a version that a call works in.
fn copy_in(desk: &Path) -> PathBuf {
    desk.join("version")
}

pub(crate) fn find_call(l: &Ledger, id: &str) -> Result<Call> {
    let found = calls(l)?.into_iter().find(|c| c.id == id);
    found.ok_or_else(|| refused(&format!("there is no call {id}")))
}

/// Those that have ended, the last one last.
pub(crate) fn by_end(mut all: Vec<Call>) -> Vec<Call> {
    all.retain(|c| c.end.is_some());
    all.sort_by_key(|c| c.ended_at);
    all
}

impl KeeperLoop {
    /// Starts a call for the worker of `task`, or for the keeper.
    pub(crate) fn run(
        &mut self,
        bench: &mut BenchService,
        task: Option<&str>,
        asked: Run,
        now: DateTime<Utc>,
    ) -> Result<String> {
        let set = find_in_use(bench.ledger(), &asked.name)?;
        if !can_start(&instrument_dir(bench, &set.id).join("run")) {
            let words = format!("{} has no run that can start", set.name);
            return Err(refused(&words));
        }
        if !self.has_room {
            return Err(refused(
                "less than 1 GB is left on the disk: nothing is started",
            ));
        }
        let version = match (asked.version.as_deref(), task) {
            (Some("."), Some(task)) => Some(self.keep(bench, task, None)?.id),
            (Some(id), _) => Some(named_version(bench.ledger(), id)?.id),
            (None, _) => None,
        };
        let call = Call {
            id: next_id(bench.ledger(), "c")?,
            instrument: set.name,
            set: set.id,
            task: task.map(String::from),
            version,
            args: short(&asked.args.join(" ")),
            line: None,
            end: None,
            started_at: DateTime::UNIX_EPOCH,
            ended_at: None,
        };
        // Before its program: after a crash in between, somebody still hears of this call.
        record(bench, "call.changed", &call)?;
        let id = call.id.clone();
        match self.start_call(bench, &call, &asked) {
            Ok(child) => {
                self.calls.push(Running { call, child });
                // As each of them has it from the folder it works in.
                let ask = task.map_or("./ask", |_| "../ask");
                let more = format!("{ask} wait {id} waits for its end");
                Ok(format!("{id} is running; {more}"))
            }
            Err(e) => {
                let end = format!("{FAILED}, it could not be started: {}", plain(e));
                self.close_call(bench, call, end.clone(), now)?;
                Err(refused(&format!("{id} {end}")))
            }
        }
    }

    fn start_call(&self, bench: &BenchService, call: &Call, asked: &Run) -> Result<Child> {
        let (dir, desk) = (call_dir(bench, &call.id), call_desk(bench, &call.id));
        fresh_dir(&dir)?;
        let file = instrument_dir(bench, &call.set).join("run");
        let mut run = program(&self.config, &call.instrument, &file, &desk)?;
        run.args(&asked.args)
            .env("HX_CALL", &dir)
            .current_dir(&dir)
            .stderr(fresh_output(&desk.join("err"))?);
        if let Some(version) = &call.version {
            self.versions.plain_copy(version, &copy_in(&desk))?;
            run.env("HX_VERSION", version).current_dir(copy_in(&desk));
        }
        if let Some(input) = &asked.stdin {
            fs::write(desk.join("in"), input)?;
            run.stdin(File::open(desk.join("in"))?);
        }
        begin(&mut run, &desk)
    }

    /// Hears what the programs ask, and takes note of those that have ended.
    pub(crate) fn see_to_calls(
        &mut self,
        bench: &mut BenchService,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let (mut ended, mut groups) = (Vec::new(), Vec::new());
        for Running { call, child } in &mut self.calls {
            let desk = call_desk(bench, &call.id);
            match child.try_wait()? {
                Some(status) => {
                    ended.push((call.id.clone(), how_it_ended(status)));
                    groups.push(child.id());
                }
                None => ["out", "err"]
                    .iter()
                    .for_each(|name| shorten(&desk.join(name), MOST_OUTPUT)),
            }
        }
        for Running { call, .. } in &self.calls {
            let desk = call_desk(bench, &call.id);
            self.answer_program(bench, &desk, &call.instrument, Some(&call.id), now)?;
        }
        end_groups(&groups);
        for (id, end) in ended {
            self.end_call(bench, &id, end, now)?;
        }
        Ok(())
    }

    pub(crate) fn stop_call(
        &mut self,
        bench: &mut BenchService,
        id: &str,
        why: &str,
        now: DateTime<Utc>,
    ) -> Result<String> {
        if find_call(bench.ledger(), id)?.end.is_some() {
            return Err(refused(&format!("{id} has already ended")));
        }
        self.end_call(bench, id, format!("{STOPPED}{why}"), now)?;
        Ok(format!("{id} is stopped"))
    }

    /// Ends what is left of its processes, and then the call. `true` when nothing of it runs.
    fn end_call(
        &mut self,
        bench: &mut BenchService,
        id: &str,
        end: String,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let Some(n) = self.calls.iter().position(|r| r.call.id == id) else {
            return Ok(true);
        };
        let Running { call, mut child } = self.calls.remove(n);
        let gone = stop_process_group(child.id(), STOP_GRACE);
        let _ = child.try_wait();
        self.close_call(bench, call, end, now)?;
        Ok(gone)
    }

    /// Writes how a call ended whose processes have gone, and tells those who wait for it.
    fn close_call(
        &mut self,
        bench: &mut BenchService,
        mut call: Call,
        end: String,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let (id, desk) = (call.id.clone(), call_desk(bench, &call.id));
        // Once more: it may have ended right after it said something.
        self.answer_program(bench, &desk, &call.instrument, Some(&id), now)?;
        // A folder that stays costs room, and nothing else.
        let _ = remove(&copy_in(&desk));
        let printed = |name: &str| one_line(&last_bytes(&desk.join(name)));
        let complaint = end.starts_with(FAILED).then(|| printed("err")).flatten();
        call.line = complaint.or_else(|| printed("out"));
        call.end = Some(end);
        record(bench, "call.changed", &call)?;

        let all = std::mem::take(&mut self.waits);
        let (told, others): (Vec<_>, Vec<_>) = all.into_iter().partition(|w| w.call == id);
        self.waits = others;
        for wait in told {
            let done = self.look(bench, Some(&id), true, now);
            self.reply(bench, &wait.session, wait.request, done, true)?;
        }
        Ok(())
    }

    /// Ends every call. `why` says what became of hx.
    pub(crate) fn cut_off_calls(
        &mut self,
        bench: &mut BenchService,
        why: &str,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let groups: Vec<u32> = self.calls.iter().map(Running::group).collect();
        end_groups(&groups);
        let mut gone = true;
        while let Some(Running { call, .. }) = self.calls.first() {
            let id = call.id.clone();
            gone &= self.end_call(bench, &id, format!("{CUT_OFF}{why}"), now)?;
        }
        Ok(gone)
    }

    /// After a crash: a call that has no end gets one, and nothing of it goes on.
    pub(crate) fn recover_calls(
        &mut self,
        bench: &mut BenchService,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let mut open = calls(bench.ledger())?;
        open.retain(|c| c.end.is_none());
        for call in open {
            end_leftover(&call_desk(bench, &call.id));
            self.close_call(bench, call, format!("{CUT_OFF}{BROKE_OFF}"), now)?;
        }
        Ok(())
    }
}

/// All at once, because each may need a moment to end, and nobody is answered meanwhile.
fn end_groups(groups: &[u32]) {
    std::thread::scope(|all| {
        for group in groups {
            all.spawn(|| stop_process_group(*group, STOP_GRACE));
        }
    });
}

fn how_it_ended(status: ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt;
    match (status.code(), status.signal()) {
        (Some(0), _) => ENDED.to_string(),
        (Some(code), _) => format!("{FAILED}, exit code {code}"),
        (None, signal) => format!("{FAILED}, signal {}", signal.unwrap_or_default()),
    }
}
