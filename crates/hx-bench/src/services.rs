//! The services of a goal (`docs/spec/instruments.md`): the `serve` of each instrument in
//! use, that hx keeps running at one address, and the `stop` that it starts before such an
//! instrument ends for good. The service named `page` is the one that the owner's window shows
//! (`docs/spec/keeper.md`).

use std::fs;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::Duration as StdDuration;

use chrono::{DateTime, Utc};
use hx_adapters::accounts::can_start;
use hx_adapters::stop_process_group;
use hx_core::keeper::{instruments_in_use, GoalFile, Instrument};

use crate::calls::how_it_ended;
use crate::common::{atomic_write_bytes, atomic_write_json, plain, Result};
use crate::instrument::{begin, instrument_dir, last_bytes, program, shorten, MOST_OUTPUT};
use crate::keeper_loop::{
    end_leftover, entries, forget_leader, remove, KeeperConfig, KeeperLoop, STOP_GRACE,
};
use crate::records::Records;

const AGAIN_AFTER: StdDuration = StdDuration::from_secs(10);
/// How long a `stop` may take.
const STOP_TIME: StdDuration = StdDuration::from_secs(120);

/// An instrument in use, or one that is on its way out.
pub(crate) struct Service {
    /// [`service_desk`]
    desk: PathBuf,
    set: String,
    serve: Option<Child>,
    /// After a start: before this time there is no other one.
    again_at: Option<StdDuration>,
    /// Its last run ended with an error, and the one after it has not lasted yet.
    is_broken: bool,
    /// Its `stop`, and when hx waits for it no longer. The rest ends after it.
    stop: Option<(Child, StdDuration)>,
}

impl Service {
    fn new(records: &Records, set: &Instrument) -> Self {
        Self {
            desk: service_desk(records, &set.name),
            set: set.id.clone(),
            serve: None,
            again_at: None,
            is_broken: false,
            stop: None,
        }
    }

    /// It has a `serve`: that one runs, or is started again.
    pub(crate) fn is_kept_up(&self) -> bool {
        self.serve.is_some() || self.again_at.is_some()
    }

    /// Its process groups.
    pub(crate) fn groups(&self) -> impl Iterator<Item = u32> + '_ {
        let stop = self.stop.iter().map(|(child, _)| child.id());
        self.serve.iter().map(Child::id).chain(stop)
    }

    fn end_now(&mut self) {
        let stop = self
            .stop
            .take()
            .map(|(child, _)| (child, stop_desk(&self.desk)));
        let serve = self.serve.take().map(|child| (child, self.desk.clone()));
        for (mut child, desk) in stop.into_iter().chain(serve) {
            stop_process_group(child.id(), STOP_GRACE);
            let _ = child.try_wait();
            // From now on its number can be somebody else's.
            let _ = forget_leader(&desk);
        }
    }
}

/// What hx keeps of a service: `out`, `pid.json`, its `ask`, and `trouble` for the owner's window.
fn service_desk(records: &Records, name: &str) -> PathBuf {
    records.home_dir().join("services").join(name)
}

/// The same for its `stop`.
fn stop_desk(desk: &Path) -> PathBuf {
    desk.join("stop")
}

pub fn address(port: u16) -> String {
    format!("http://localhost:{port}")
}

/// The port of an instrument, which it keeps for as long as the goal lives.
pub(crate) fn port_of(records: &Records, name: &str) -> Result<u16> {
    let file = records.home_dir().join("goal.json");
    let mut goal: GoalFile = serde_json::from_slice(&fs::read(&file)?)?;
    if let Some(port) = goal.ports.get(name) {
        return Ok(*port);
    }
    let port = TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port();
    goal.ports.insert(name.to_string(), port);
    atomic_write_json(&file, &goal)?;
    Ok(port)
}

impl KeeperLoop {
    /// One pass over the instruments. Without `goes_on` none is in use any more: the goal is stopped
    /// or closed.
    pub(crate) fn see_to_services(
        &mut self,
        records: &mut Records,
        goes_on: bool,
        now: DateTime<Utc>,
        mono: StdDuration,
    ) -> Result<()> {
        let sets = match goes_on {
            true => instruments_in_use(records.ledger())?,
            false => Vec::new(),
        };
        for set in &sets {
            let service = self.services.entry(set.name.clone());
            service.or_insert_with(|| Service::new(records, set));
        }
        let mut over = Vec::new();
        for (name, service) in &mut self.services {
            let desk = service.desk.clone();
            shorten(&desk.join("out"), MOST_OUTPUT);
            shorten(&stop_desk(&desk).join("out"), MOST_OUTPUT);
            let set = sets.iter().find(|set| set.name == *name);
            // One that is put in use again while it ends has to end first.
            let Some(set) = set.filter(|_| service.stop.is_none()) else {
                if service.end(&self.config, records, name, mono) {
                    remove(&desk.join("trouble"))?;
                    over.push(name.clone());
                }
                continue;
            };
            if service.set != set.id {
                // The next pass starts the new one, when what this one has asked is answered.
                service.end_now();
                remove(&desk.join("trouble"))?;
                *service = Service::new(records, set);
            } else {
                service.keep_up(&self.config, records, name, self.has_room, mono)?;
            }
        }
        for (name, service) in &self.services {
            for desk in [&stop_desk(&service.desk), &service.desk] {
                self.answer_program(records, desk, name, None, now)?;
            }
        }
        self.services.retain(|name, _| !over.contains(name));
        if !goes_on && !over.is_empty() && self.services.is_empty() {
            // Now nothing in their data is still in use.
            self.end_rest(&self.config.work);
        }
        Ok(())
    }

    /// Ends all of them at once, without their `stop`.
    pub(crate) fn end_services(&mut self) {
        self.services.values_mut().for_each(Service::end_now);
        self.services.clear();
    }

    pub(crate) fn recover_services(&self, records: &Records) {
        for desk in entries(&records.home_dir().join("services")) {
            end_leftover(&desk);
            end_leftover(&stop_desk(&desk));
        }
    }

    /// `running` or `has ended`, for an instrument in use that has a `serve`.
    pub(crate) fn service_state(&self, records: &Records, set: &Instrument) -> Option<&str> {
        let runs = |s: &Service| s.serve.is_some() && s.set == set.id;
        can_start(&instrument_dir(records, &set.id).join("serve")).then(|| {
            match self.services.get(&set.name).is_some_and(runs) {
                true => "running",
                false => "has ended",
            }
        })
    }

    /// The same in full, with the end of what it printed.
    pub(crate) fn look_at_service(
        &self,
        records: &Records,
        set: &Instrument,
    ) -> Result<Option<String>> {
        let Some(state) = self.service_state(records, set) else {
            return Ok(None);
        };
        let desk = service_desk(records, &set.name);
        let trouble = fs::read_to_string(desk.join("trouble"));
        let trouble = trouble.map_or(String::new(), |words| format!("{words}\n"));
        let address = address(port_of(records, &set.name)?);
        let printed = last_bytes(&desk.join("out"));
        let words = format!("{trouble}its serve, {address}: {state}\n{printed}");
        Ok(Some(words.trim_end().to_string()))
    }
}

impl Service {
    /// Starts its `serve`, also again when it has ended.
    fn keep_up(
        &mut self,
        config: &KeeperConfig,
        records: &Records,
        name: &str,
        has_room: bool,
        mono: StdDuration,
    ) -> Result<()> {
        let trouble = self.desk.join("trouble");
        if let Some(child) = &mut self.serve {
            let Some(status) = child.try_wait()? else {
                if self.is_broken && self.again_at.is_none_or(|at| at <= mono) {
                    self.is_broken = false;
                    remove(&trouble)?;
                }
                return Ok(());
            };
            self.end_now();
            self.again_at = Some(mono + AGAIN_AFTER);
            self.is_broken = !status.success();
            if self.is_broken {
                let words = format!("The {name} {}. I start it again.", how_it_ended(status));
                atomic_write_bytes(&trouble, words.as_bytes())?;
            } else {
                // One that ends well may only have to look now and then.
                remove(&trouble)?;
            }
        }
        let file = instrument_dir(records, &self.set).join("serve");
        let is_due = self.again_at.is_none_or(|at| at <= mono);
        if !is_due || !has_room || !can_start(&file) {
            return Ok(());
        }
        self.again_at = Some(mono + AGAIN_AFTER);
        let desk = &self.desk;
        let port = port_of(records, name)?;
        let start = || -> Result<Child> {
            let mut serve = program(config, name, &file, desk)?;
            begin(serve.env("PORT", port.to_string()), desk)
        };
        let words = if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            let address = address(port);
            format!("Another program uses the address of the {name}, {address}.")
        } else {
            match start() {
                Ok(child) => {
                    self.serve = Some(child);
                    // One that breaks at every start would come and go in the window.
                    return match self.is_broken {
                        true => Ok(()),
                        false => remove(&trouble),
                    };
                }
                Err(e) => format!("The {name} could not be started: {}.", plain(e)),
            }
        };
        fs::create_dir_all(desk)?;
        self.is_broken = false;
        atomic_write_bytes(&trouble, words.as_bytes())
    }

    /// One look at an instrument that goes out of use: first its `stop`, then the rest. `true` when
    /// nothing of it runs any more.
    fn end(
        &mut self,
        config: &KeeperConfig,
        records: &Records,
        name: &str,
        mono: StdDuration,
    ) -> bool {
        let file = instrument_dir(records, &self.set).join("stop");
        if self.stop.is_none() && can_start(&file) {
            let desk = stop_desk(&self.desk);
            let started =
                program(config, name, &file, &desk).and_then(|mut p| begin(&mut p, &desk));
            self.stop = started.ok().map(|child| (child, mono + STOP_TIME));
        }
        if let Some((child, until)) = &mut self.stop {
            if mono < *until && matches!(child.try_wait(), Ok(None)) {
                return false;
            }
        }
        self.end_now();
        true
    }
}
