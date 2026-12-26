//! The page that the keeper keeps for the owner (`docs/spec/12-strategist-and-owner-loop.md` §15):
//! a program of the keeper, `page/serve`, that hx keeps running at one address.

use std::fs;
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Child;
use std::time::Duration as StdDuration;

use chrono::{DateTime, Utc};
use hx_adapters::accounts::can_start;
use hx_adapters::{spawn_in_process_group, stop_process_group};
use hx_core::keeper::{next_id, page_online, GoalFile, Page, PageState};

use crate::ask::{self, Ask, Reply};
use crate::bench::BenchService;
use crate::common::{atomic_write_bytes, atomic_write_json, Result};
use crate::instrument::{fresh_output, inside, last_bytes, shorten};
use crate::keeper_loop::{
    end_leftover, is_open, note_leader, record, refused, remove, KeeperLoop, STOP_GRACE,
};

const AGAIN_AFTER: StdDuration = StdDuration::from_secs(10);
const MOST_OUTPUT: u64 = 1024 * 1024;

#[derive(Default)]
pub(crate) struct PageRun {
    child: Option<Child>,
    /// After it has ended: when it is started again.
    again_at: Option<StdDuration>,
}

impl PageRun {
    pub(crate) fn runs(&self) -> bool {
        self.child.is_some()
    }

    /// Its process group.
    pub(crate) fn group(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }
}

/// What hx keeps of the page: `out`, `pid.json`, `wall.sb`, and `trouble` for the owner's window.
fn page_dir(bench: &BenchService) -> PathBuf {
    bench.home_dir().join("page")
}

pub fn address(port: u16) -> String {
    format!("http://localhost:{port}")
}

impl KeeperLoop {
    /// Puts `page/` online as it is now, at the address that the first one got.
    pub(crate) fn put_page_online(&mut self, bench: &mut BenchService) -> Result<String> {
        if !can_start(&self.keeper_dir().join("page/serve")) {
            return Err(refused("page/serve is missing or cannot be started"));
        }
        let mut goal = goal_file(bench)?;
        let port = match goal.port {
            Some(port) => port,
            None => TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port(),
        };
        if goal.port.is_none() {
            goal.port = Some(port);
            atomic_write_json(&bench.home_dir().join("goal.json"), &goal)?;
        }
        // The next pass starts the new one.
        self.stop_page();
        remove(&page_dir(bench))?;
        set_page(bench, PageState::Online)?;
        Ok(format!("the page is online: {}", address(port)))
    }

    pub(crate) fn drop_page(&mut self, bench: &mut BenchService) -> Result<String> {
        if page_online(bench.ledger())?.is_none() {
            return Err(refused("no page is online"));
        }
        self.stop_page();
        set_page(bench, PageState::Dropped)?;
        Ok("the page is not online any more".to_string())
    }

    pub(crate) fn see_to_page(
        &mut self,
        bench: &mut BenchService,
        now: DateTime<Utc>,
        mono: StdDuration,
    ) -> Result<()> {
        if !is_open(bench.ledger())? || page_online(bench.ledger())?.is_none() {
            self.stop_page();
            return remove(&page_dir(bench).join("trouble"));
        }
        let mut has_ended = false;
        if let Some(child) = &mut self.page.child {
            has_ended = child.try_wait()?.is_some();
            shorten(&page_dir(bench).join("out"), MOST_OUTPUT);
        }
        if has_ended {
            self.stop_page();
            self.page.again_at = Some(mono + AGAIN_AFTER);
        }
        if !self.page.runs() && self.page.again_at.is_none_or(|at| at <= mono) {
            self.start_page(bench, mono)?;
        }
        self.answer_page(bench, now)
    }

    fn start_page(&mut self, bench: &BenchService, mono: StdDuration) -> Result<()> {
        self.page.again_at = Some(mono + AGAIN_AFTER);
        let (Some(port), dir) = (goal_file(bench)?.port, page_dir(bench)) else {
            return Ok(());
        };
        fs::create_dir_all(&dir)?;
        let trouble = dir.join("trouble");
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            let words = format!(
                "Another program uses the address of the page, {}.",
                address(port)
            );
            return atomic_write_bytes(&trouble, words.as_bytes());
        }
        let start = || -> Result<Child> {
            let keeper = self.keeper_dir();
            // A box of its own: the one of a session is made new with each session.
            let desk = keeper.join(".page");
            ask::fresh_box(&desk)?;
            let wall = self.wall(
                vec![keeper.clone()],
                vec![bench.home_dir().join("instruments")],
            );
            let serve = keeper.join("page/serve");
            let mut serve = inside(&wall, &dir.join("wall.sb"), &serve)?;
            let out = fresh_output(&dir.join("out"))?;
            serve
                .current_dir(&keeper)
                .env("PORT", port.to_string())
                .env(ask::BOX, desk)
                .stdout(out.try_clone()?)
                .stderr(out);
            let child = spawn_in_process_group(&mut serve)?;
            note_leader(&dir, child.id())?;
            Ok(child)
        };
        match start() {
            Ok(child) => {
                self.page.child = Some(child);
                remove(&trouble)
            }
            Err(e) => {
                let words = format!("The page could not be started: {e}");
                Ok(atomic_write_bytes(&trouble, words.as_bytes())?)
            }
        }
    }

    /// The page may look, as the keeper does. It hears nothing of what the owner writes.
    fn answer_page(&self, bench: &BenchService, now: DateTime<Utc>) -> Result<()> {
        let desk = self.keeper_dir().join(".page");
        for request in ask::take_requests(&desk) {
            let done = match request.ask {
                Ask::Look { id } => self.look(bench, id.as_deref(), true, now),
                _ => Err(refused("the page can only look")),
            };
            let reply = Reply::new(request.id, done);
            let _ = ask::send_reply(&desk, &reply);
        }
        Ok(())
    }

    pub(crate) fn stop_page(&mut self) {
        if let Some(mut child) = self.page.child.take() {
            stop_process_group(child.id(), STOP_GRACE);
            let _ = child.try_wait();
        }
        self.page.again_at = None;
    }

    pub(crate) fn recover_page(&self, bench: &BenchService) {
        end_leftover(&page_dir(bench));
    }

    pub(crate) fn look_at_page(&self, bench: &BenchService) -> Result<String> {
        if page_online(bench.ledger())?.is_none() {
            return Err(refused("no page is online"));
        }
        let dir = page_dir(bench);
        let state = match (self.page.runs(), fs::read_to_string(dir.join("trouble"))) {
            (_, Ok(trouble)) => trouble,
            (true, _) => "page/serve is running".to_string(),
            (false, _) => "page/serve has ended; it is started again in 10 seconds".to_string(),
        };
        let last = last_bytes(&dir.join("out"));
        Ok(format!("{state}\n{last}").trim_end().to_string())
    }
}

fn goal_file(bench: &BenchService) -> Result<GoalFile> {
    let raw = fs::read(bench.home_dir().join("goal.json"))?;
    Ok(serde_json::from_slice(&raw)?)
}

fn set_page(bench: &mut BenchService, state: PageState) -> Result<()> {
    let page = Page {
        id: next_id(bench.ledger(), "p")?,
        state,
        at: DateTime::UNIX_EPOCH,
    };
    record(bench, "page.set", &page)
}
