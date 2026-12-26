//! The instrument of a goal (`docs/spec/03-pack-interface.md` §13): the folder that the keeper puts
//! in use, and the calls of the program `run` in it. hx starts it, keeps what it prints, and does
//! not read that.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{symlink, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::Duration as StdDuration;

use chrono::{DateTime, Utc};
use hx_adapters::accounts::{can_start, owner_env};
use hx_adapters::wall::{Wall, SANDBOX_EXEC};
use hx_adapters::{is_process_group_alive, spawn_in_process_group, stop_process_group};
use hx_core::keeper::{
    instrument_in_use, next_id, versions, Instrument, InstrumentState, Measure, Version, FAILED,
    MEASURED, SAID_MAX_BYTES,
};

use crate::bench::BenchService;
use crate::common::{plain, Result};
use crate::keeper_loop::{
    end_leftover, end_noted, find_version, note_leader, record, refused, remove, KeeperLoop,
    SILENT, STOP_GRACE,
};
use crate::versions::make_whole;

/// The exit code that means "not yet".
const NOT_YET: i32 = 75;
const ASKED_AGAIN_AFTER: StdDuration = StdDuration::from_secs(5 * 60);
/// A program that prints without an end must not fill the disk.
const MOST_OUTPUT: u64 = 64 * 1024 * 1024;

/// One call of the instrument. One runs at a time.
pub(crate) struct Call {
    pub(crate) version: String,
    child: Child,
    pub(crate) started: StdDuration,
    /// The keeper has been told that it takes long.
    pub(crate) length_said: bool,
}

impl Call {
    pub(crate) fn is_long(&self, mono: StdDuration) -> bool {
        mono.saturating_sub(self.started) >= SILENT
    }
}

pub(crate) fn instrument_dir(bench: &BenchService, id: &str) -> PathBuf {
    bench.home_dir().join("instruments").join(id)
}

fn run_of(bench: &BenchService, id: &str) -> PathBuf {
    instrument_dir(bench, id).join("run")
}

/// Its last measure has not ended: it runs, waits for its turn, or waits to be asked again.
fn is_open(version: &Version) -> bool {
    version.measures.last().is_some_and(|m| m.end.is_none())
}

/// What a measure needs from its first call to its last: the files of the version and a temporary
/// folder, which the program may change, and what it printed, which it may not.
fn measure_dir(bench: &BenchService, version: &Version) -> PathBuf {
    let name = format!("{}-{}", version.id, version.measures.len());
    bench.home_dir().join("measures").join(name)
}

impl KeeperLoop {
    /// Puts `instrument/` of the keeper in use as it is now. Whatever is in it is the keeper's
    /// choice.
    pub(crate) fn use_instrument(&self, bench: &mut BenchService, text: String) -> Result<String> {
        let id = next_id(bench.ledger(), "o")?;
        let (draft, to) = (
            self.keeper_dir().join("instrument"),
            instrument_dir(bench, &id),
        );
        if !fs::symlink_metadata(&draft).is_ok_and(|m| m.is_dir()) {
            return Err(refused("there is no folder instrument/"));
        }
        remove(&to)?;
        make_whole(&to, |new| copy_folder(&draft, new))?;
        self.change_instrument(bench, &id, InstrumentState::InUse, text)?;
        let run = to.join("run");
        Ok(match (can_start(&run), run.exists()) {
            (true, _) => format!("{id} is in use"),
            (false, true) => format!("{id} is in use, but its run is no program that can start"),
            (false, false) => format!("{id} is in use; it has no run, so it measures nothing"),
        })
    }

    pub(crate) fn drop_instrument(&self, bench: &mut BenchService, why: String) -> Result<String> {
        if instrument_in_use(bench.ledger())?.is_none() {
            return Err(refused("there is no instrument in use"));
        }
        let id = next_id(bench.ledger(), "o")?;
        self.change_instrument(bench, &id, InstrumentState::Dropped, why)?;
        Ok("no instrument is in use".to_string())
    }

    fn change_instrument(
        &self,
        bench: &mut BenchService,
        id: &str,
        state: InstrumentState,
        text: String,
    ) -> Result<()> {
        let id = id.to_string();
        let at = DateTime::UNIX_EPOCH;
        let set = Instrument {
            id,
            state,
            text,
            at,
        };
        record(bench, "instrument.set", &set)
    }

    /// Has a version measured, again if it was before. One that waits is asked for now.
    pub(crate) fn measure(&mut self, bench: &mut BenchService, id: &str) -> Result<String> {
        self.can_measure(bench)?;
        let mut version = find_version(bench.ledger(), id)?;
        self.due.remove(id);
        if !is_open(&version) {
            let instrument = instrument_in_use(bench.ledger())?;
            version.measures.push(Measure {
                instrument: instrument.map(|o| o.id).unwrap_or_default(),
                result: None,
                end: None,
                asked_at: None,
                at: None,
            });
            record(bench, "version.kept", &version)?;
        }
        Ok(format!(
            "{id} is being measured; ./ask look {id} shows the result"
        ))
    }

    /// The error says what is missing.
    pub(crate) fn can_measure(&self, bench: &BenchService) -> Result<()> {
        let instrument = instrument_in_use(bench.ledger())?;
        let instrument = instrument.ok_or_else(|| refused("there is no instrument in use"))?;
        match can_start(&run_of(bench, &instrument.id)) {
            true => Ok(()),
            false => Err(refused("there is no run in the instrument")),
        }
    }

    pub(crate) fn stop_measure(
        &mut self,
        bench: &mut BenchService,
        id: &str,
        why: &str,
    ) -> Result<String> {
        let version = find_version(bench.ledger(), id)?;
        if !is_open(&version) {
            return Err(refused(&format!("{id} is not being measured")));
        }
        self.end_measure(bench, version, &format!("stopped: {why}"), None)?;
        Ok(format!("the measure of {id} is stopped"))
    }

    pub(crate) fn see_to_measures(
        &mut self,
        bench: &mut BenchService,
        mono: StdDuration,
        may_start: bool,
    ) -> Result<()> {
        let in_use = instrument_in_use(bench.ledger())?.map(|o| o.id);
        for version in versions(bench.ledger())? {
            let of_another = |m: &Measure| Some(&m.instrument) != in_use.as_ref();
            if is_open(&version) && version.measures.last().is_some_and(of_another) {
                self.end_measure(bench, version, "the instrument changed", None)?;
            }
        }
        self.read_call(bench, mono)?;
        if may_start && self.call.is_none() {
            self.start_call(bench, mono)?;
        }
        Ok(())
    }

    fn read_call(&mut self, bench: &mut BenchService, mono: StdDuration) -> Result<()> {
        let Some(call) = &mut self.call else {
            return Ok(());
        };
        let mut version = find_version(bench.ledger(), &call.version)?;
        let dir = measure_dir(bench, &version);
        let Some(status) = call.child.try_wait()? else {
            ["out", "err"]
                .iter()
                .for_each(|name| shorten(&dir.join(name), MOST_OUTPUT));
            return Ok(());
        };
        let group = call.child.id();
        if status.code() != Some(NOT_YET) {
            stop_process_group(group, STOP_GRACE);
            let printed = last_bytes(&dir.join("out"));
            let (end, result) = match status.success() {
                true => (MEASURED.to_string(), printed),
                false => {
                    let complaint = last_bytes(&dir.join("err"));
                    let both = format!("{printed}\n{complaint}");
                    (failed(status), last_part(both.trim()))
                }
            };
            return self.end_measure(bench, version, &end, Some(result));
        }
        self.call = None;
        self.due
            .insert(version.id.clone(), mono + ASKED_AGAIN_AFTER);
        // What it has started and left running goes on until the measure ends.
        let noted = dir.join("pid.json");
        if is_process_group_alive(group) {
            fs::rename(noted, dir.join(format!("pid-{group}.json")))?;
        } else {
            remove(&noted)?;
        }
        let result = Some(last_bytes(&dir.join("out")));
        if let Some(measure) = version.measures.last_mut() {
            if measure.asked_at.is_none() || measure.result != result {
                measure.result = result;
                // The clock of the ledger, because it is compared with times of the ledger.
                measure.asked_at.get_or_insert_with(Utc::now);
                record(bench, "version.kept", &version)?;
            }
        }
        Ok(())
    }

    /// The one that has waited longest since it was due.
    fn start_call(&mut self, bench: &mut BenchService, mono: StdDuration) -> Result<()> {
        let mut open = versions(bench.ledger())?;
        open.retain(is_open);
        for version in &open {
            self.due.entry(version.id.clone()).or_insert(mono);
        }
        let due = |v: &Version| self.due.get(&v.id).copied().unwrap_or_default();
        let next = open.into_iter().min_by_key(due);
        let Some(version) = next.filter(|v| due(v) <= mono) else {
            return Ok(());
        };
        match self.spawn(bench, &version) {
            Ok(child) => {
                self.call = Some(Call {
                    version: version.id,
                    child,
                    started: mono,
                    length_said: false,
                });
                Ok(())
            }
            Err(e) => {
                let end = format!("{FAILED}, it could not be started: {}", plain(e));
                self.end_measure(bench, version, &end, None)
            }
        }
    }

    fn spawn(&self, bench: &BenchService, version: &Version) -> Result<Child> {
        let dir = measure_dir(bench, version);
        let (files, tmp) = (dir.join("version"), dir.join("tmp"));
        fs::create_dir_all(&tmp)?;
        self.versions.plain_copy(&version.id, &files)?;
        let instrument = version.measures.last().map(|m| m.instrument.as_str());
        let instrument = instrument.unwrap_or_default();
        let wall = self.wall(
            vec![files.clone(), tmp.clone()],
            vec![instrument_dir(bench, instrument), self.keeper_dir()],
        );
        let mut run = inside(&wall, &dir.join("wall.sb"), &run_of(bench, instrument))?;
        run.arg(&files)
            .arg(&version.id)
            .current_dir(&files)
            .env("TMPDIR", &tmp)
            .stdout(fresh_output(&dir.join("out"))?)
            .stderr(fresh_output(&dir.join("err"))?);
        let child = spawn_in_process_group(&mut run)?;
        note_leader(&dir, child.id())?;
        Ok(child)
    }

    fn end_measure(
        &mut self,
        bench: &mut BenchService,
        mut version: Version,
        end: &str,
        result: Option<String>,
    ) -> Result<()> {
        if self.call.as_ref().is_some_and(|c| c.version == version.id) {
            self.stop_call();
        }
        self.due.remove(&version.id);
        let dir = measure_dir(bench, &version);
        if let Some(measure) = version.measures.last_mut() {
            measure.end = Some(end.to_string());
            measure.result = result.or(measure.result.take());
            measure.at = Some(Utc::now());
        }
        record(bench, "version.kept", &version)?;
        end_all_in(&dir);
        // A folder that stays costs room, and nothing else.
        let _ = remove(&dir);
        Ok(())
    }

    /// `true` when nothing of it runs any more.
    fn stop_call(&mut self) -> bool {
        self.call.take().is_none_or(|mut call| {
            let gone = stop_process_group(call.child.id(), STOP_GRACE);
            let _ = call.child.try_wait();
            gone
        })
    }

    /// Ends the call, and what earlier ones left running. The measures stay open.
    pub(crate) fn stop_calls(&mut self, bench: &BenchService) -> bool {
        let gone = self.stop_call();
        for dir in entries(&bench.home_dir().join("measures")) {
            end_all_in(&dir);
        }
        gone
    }

    /// After a crash: the call that ran is made again, with the files that it had.
    pub(crate) fn recover_measures(&self, bench: &BenchService) -> Result<()> {
        // The walls name it, and a wall names no folder that is missing.
        fs::create_dir_all(bench.home_dir().join("instruments"))?;
        let mut open = versions(bench.ledger())?;
        open.retain(is_open);
        let open: Vec<PathBuf> = open.iter().map(|v| measure_dir(bench, v)).collect();
        for dir in entries(&bench.home_dir().join("measures")) {
            if open.contains(&dir) {
                end_leftover(&dir);
            } else {
                end_all_in(&dir);
                let _ = remove(&dir);
            }
        }
        Ok(())
    }
}

/// A program inside `wall`, with the owner's own folder and programs, and without input.
pub(crate) fn inside(wall: &Wall, file: &Path, program: &Path) -> Result<Command> {
    wall.write(file)?;
    let env = owner_env()?;
    let mut command = Command::new(SANDBOX_EXEC);
    command
        .arg("-f")
        .arg(file)
        .arg(program)
        .env_clear()
        .env("HOME", env.home)
        .env("PATH", env.path)
        .env("USER", env.user)
        .env("LANG", env.lang)
        .stdin(Stdio::null());
    Ok(command)
}

/// Written at its end only: [`shorten`] frees what stands before.
pub(crate) fn fresh_output(path: &Path) -> Result<File> {
    remove(path)?;
    let mut options = OpenOptions::new();
    Ok(options.append(true).create(true).open(path)?)
}

/// Gives back the disk of all but the end of a file that takes more than `most` bytes. A program
/// may be writing in it, and its last line is the result: so nothing is moved or cut.
pub(crate) fn shorten(path: &Path, most: u64) {
    let Ok(file) = OpenOptions::new().write(true).open(path) else {
        return;
    };
    if let Ok(m) = file.metadata() {
        if m.blocks() * 512 > most {
            // Whole blocks only.
            let keep = m.len().saturating_sub(SAID_MAX_BYTES as u64);
            free_start(&file, keep - keep % m.blksize().max(1));
        }
    }
}

/// The first `length` bytes read as zeros from now on, and take no room.
#[cfg(target_os = "macos")]
fn free_start(file: &File, length: u64) {
    let hole = libc::fpunchhole_t {
        fp_flags: 0,
        reserved: 0,
        fp_offset: 0,
        fp_length: length as i64,
    };
    // SAFETY: the descriptor is open and `hole` outlives the call. A file system without holes
    // refuses, and the file stays as it is.
    unsafe {
        libc::fcntl(file.as_raw_fd(), libc::F_PUNCHHOLE, &hole);
    }
}

/// `hx` only runs on a Mac.
#[cfg(not(target_os = "macos"))]
fn free_start(_file: &File, _length: u64) {}

/// The end of what a program printed, as much as a record holds.
pub(crate) fn last_bytes(path: &Path) -> String {
    let read = || -> std::io::Result<Vec<u8>> {
        let mut file = File::open(path)?;
        let start = file.metadata()?.len().saturating_sub(SAID_MAX_BYTES as u64);
        file.seek(SeekFrom::Start(start))?;
        let mut end = Vec::new();
        file.take(SAID_MAX_BYTES as u64).read_to_end(&mut end)?;
        Ok(end)
    };
    let end = read().unwrap_or_default();
    last_part(String::from_utf8_lossy(&end).trim_end())
}

fn last_part(text: &str) -> String {
    let mut start = text.len().saturating_sub(SAID_MAX_BYTES);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_string()
}

fn failed(status: ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt;
    match (status.code(), status.signal()) {
        (Some(code), _) => format!("{FAILED}, exit code {code}"),
        (None, signal) => format!("{FAILED}, signal {}", signal.unwrap_or_default()),
    }
}

/// Ends every process group that is noted in a folder.
fn end_all_in(dir: &Path) {
    for file in entries(dir) {
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        if name.starts_with("pid") && name.ends_with(".json") {
            end_noted(&file);
        }
    }
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    entries.map(|e| e.path()).collect()
}

/// Copies files, folders and links, and nothing else that a folder can hold.
fn copy_folder(from: &Path, to: &Path) -> Result<()> {
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let (kind, to) = (entry.file_type()?, to.join(entry.file_name()));
        if kind.is_dir() {
            fs::create_dir(&to)?;
            copy_folder(&entry.path(), &to)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), &to)?;
        } else if kind.is_symlink() {
            symlink(fs::read_link(entry.path())?, &to)?;
        }
    }
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn shortening_a_long_output_gives_its_disk_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out");
        let long = "a line\n".repeat(1_000_000) + "last\n";
        fs::write(&path, &long).unwrap();
        shorten(&path, 1024 * 1024);
        let size = fs::metadata(&path).unwrap();
        assert_eq!(size.len(), long.len() as u64);
        assert!(size.blocks() * 512 < size.len() / 2, "{}", size.blocks());
        assert!(last_bytes(&path).ends_with("a line\na line\nlast"));
    }

    #[test]
    fn no_line_is_lost_while_a_program_writes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out");
        let mut output = fresh_output(&path).unwrap();
        let writer = std::thread::spawn(move || {
            for n in 0..200_000 {
                writeln!(output, "line {n}").unwrap();
            }
        });
        while !writer.is_finished() {
            shorten(&path, 64 * 1024);
        }
        writer.join().unwrap();
        let end = last_bytes(&path);
        let lines: Vec<&str> = end.lines().skip(1).collect();
        let first = 200_000 - lines.len();
        let all: Vec<String> = (first..200_000).map(|n| format!("line {n}")).collect();
        assert_eq!(lines, all);
        assert!(lines.len() > 200);
    }
}
