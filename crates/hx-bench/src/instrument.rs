//! The instruments of a goal (`docs/spec/instruments.md`): folders with programs in them
//! that the keeper or a worker puts in use. What they are for is not the business of hx. The calls
//! of `run` are in `calls.rs`, and what `serve` keeps up is in `services.rs`.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{symlink, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use chrono::{DateTime, Utc};
use hx_adapters::accounts::{can_start, owner_env};
use hx_adapters::{spawn_in_process_group, stop_process_group};
use hx_core::keeper::{
    instruments_in_use, is_name, next_id, one_line, Instrument, InstrumentState, Wake,
    SAID_MAX_BYTES,
};
use hx_core::Ledger;

use crate::ask::{self, Ask, Reply};
use crate::common::Result;
use crate::keeper_loop::{
    note_leader, record, refused, remove, KeeperConfig, KeeperLoop, STOP_GRACE,
};
use crate::records::Records;
use crate::services::{address, port_of};
use crate::versions::make_whole;

/// A program that prints without an end must not fill the disk.
pub(crate) const MOST_OUTPUT: u64 = 64 * 1024 * 1024;

/// The files of a set, as they were when it was put in use.
pub(crate) fn instrument_dir(records: &Records, set: &str) -> PathBuf {
    records.home_dir().join("instruments").join(set)
}

/// The folder in which an instrument is built.
fn draft_dir(config: &KeeperConfig, name: &str) -> PathBuf {
    config.work.join("keeper/instruments").join(name)
}

/// What is the instrument's own: every set of it finds the same.
pub(crate) fn data_dir(config: &KeeperConfig, name: &str) -> PathBuf {
    draft_dir(config, name).join("data")
}

pub(crate) fn find_in_use(l: &Ledger, name: &str) -> Result<Instrument> {
    let found = instruments_in_use(l)?.into_iter().find(|o| o.name == name);
    found.ok_or_else(|| refused(&format!("there is no instrument {name} in use")))
}

impl KeeperLoop {
    /// Puts `instruments/NAME` of the keeper in use as it is now, for the worker of `task` or for the
    /// keeper. Whatever is in it is not checked.
    pub(crate) fn use_instrument(
        &self,
        records: &mut Records,
        task: Option<&str>,
        name: String,
        text: String,
    ) -> Result<String> {
        if !is_name(&name) {
            return Err(refused(
                "a name has only letters, digits, - and _, and is not like an ID such as t3 or c7",
            ));
        }
        let draft = draft_dir(&self.config, &name);
        if !fs::symlink_metadata(&draft).is_ok_and(|m| m.is_dir()) {
            return Err(refused(&format!("there is no folder {}", draft.display())));
        }
        let id = next_id(records.ledger(), "o")?;
        let to = instrument_dir(records, &id);
        remove(&to)?;
        make_whole(&to, |new| copy_folder(&draft, new, &draft.join("data")))?;
        let mut said = format!("{id} is in use");
        for file in ["run", "serve", "stop"] {
            if to.join(file).exists() && !can_start(&to.join(file)) {
                said += &format!(", but its {file} is no program that can start");
            }
        }
        if can_start(&to.join("serve")) {
            let port = port_of(records, &name)?;
            said += &format!("; its serve gets the address {}", address(port));
        }
        let set = Instrument {
            id,
            name,
            state: InstrumentState::InUse,
            text,
            task: task.map(String::from),
            at: DateTime::UNIX_EPOCH,
        };
        record(records, "instrument.set", &set)?;
        Ok(said)
    }

    /// Its service ends in the next passes.
    pub(crate) fn drop_instrument(
        &self,
        records: &mut Records,
        name: String,
        why: String,
    ) -> Result<String> {
        find_in_use(records.ledger(), &name)?;
        let said = format!("{name} is not in use any more");
        let set = Instrument {
            id: next_id(records.ledger(), "o")?,
            name,
            state: InstrumentState::Dropped,
            text: why,
            task: None,
            at: DateTime::UNIX_EPOCH,
        };
        record(records, "instrument.set", &set)?;
        Ok(said)
    }

    /// Answers what a program of an instrument has asked. `call` is `None` for its service.
    pub(crate) fn answer_program(
        &self,
        records: &mut Records,
        desk: &Path,
        instrument: &str,
        call: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<()> {
        for request in ask::take_requests(desk) {
            if let Ask::Look { id: Some(id) } = &request.ask {
                // When the accounts cannot be read, `look` says so.
                if let Ok(Some(account)) = self.find_account(records, id, true) {
                    self.ask_models(desk, request.id, account, String::new(), now);
                    continue;
                }
            }
            let done = match request.ask {
                Ask::Look { id } => self.look(records, id.as_deref(), true, now),
                Ask::Wake { text } => {
                    let wake = Wake {
                        id: next_id(records.ledger(), "k")?,
                        instrument: instrument.to_string(),
                        call: call.map(String::from),
                        text: short(&text),
                        at: DateTime::UNIX_EPOCH,
                    };
                    record(records, "keeper.woken", &wake)?;
                    // Without a word: it would stand in what the program prints.
                    Ok(String::new())
                }
                _ => Err(refused("a program has look and wake")),
            };
            // A program that has ended does not hear the answer.
            let _ = ask::send_reply(desk, &Reply::new(request.id, done));
        }
        Ok(())
    }
}

/// All of a text in one line, as short as a record wants it.
pub(crate) fn short(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    one_line(&words.join(" ")).unwrap_or_default()
}

/// The program `file` of the instrument `name`, ready to start as the owner would. `desk` is a
/// folder of its own: there hx keeps what it prints, and there is its `ask`.
pub(crate) fn program(
    config: &KeeperConfig,
    name: &str,
    file: &Path,
    desk: &Path,
) -> Result<Command> {
    let data = data_dir(config, name);
    fs::create_dir_all(&data)?;
    fs::create_dir_all(desk)?;
    ask::prepare(desk, &config.ask_program)?;
    let out = fresh_output(&desk.join("out"))?;
    let env = owner_env()?;
    let mut command = Command::new(file);
    command
        .env_clear()
        .env("HOME", env.home)
        .env("PATH", format!("{}:{}", desk.display(), env.path))
        .env("USER", env.user)
        .env("LANG", env.lang)
        .envs(env.session)
        // One that starts `claude` is not billed apart from the plan either.
        .env("CLAUDE_CODE_DISABLE_FAST_MODE", "1")
        .env("HX_DATA", &data)
        .current_dir(&data)
        .stdin(Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(out);
    Ok(command)
}

/// Starts it. From here on a later supervisor finds it by `pid.json`.
pub(crate) fn begin(program: &mut Command, desk: &Path) -> Result<Child> {
    let child = spawn_in_process_group(program)?;
    if let Err(e) = note_leader(desk, child.id()) {
        stop_process_group(child.id(), STOP_GRACE);
        return Err(e);
    }
    Ok(child)
}

/// Written at its end only: [`shorten`] frees what stands before.
pub(crate) fn fresh_output(path: &Path) -> Result<File> {
    remove(path)?;
    let mut options = OpenOptions::new();
    Ok(options.append(true).create(true).open(path)?)
}

/// Gives back the disk of all but the end of a file that takes more than `most` bytes. A program
/// may be writing in it, and its last line stands for its result: so nothing is moved or cut.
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

#[cfg(target_os = "linux")]
fn free_start(file: &File, length: u64) {
    let how = libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE;
    // SAFETY: the descriptor is open. A file system without holes refuses, and the file stays as it
    // is.
    unsafe {
        libc::fallocate(file.as_raw_fd(), how, 0, length as libc::off_t);
    }
}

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

/// Copies files, folders and links, and nothing else that a folder can hold. `left_out` stays.
pub(crate) fn copy_folder(from: &Path, to: &Path, left_out: &Path) -> Result<()> {
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let (kind, to) = (entry.file_type()?, to.join(entry.file_name()));
        if entry.path() == left_out {
            continue;
        }
        if kind.is_dir() {
            fs::create_dir(&to)?;
            copy_folder(&entry.path(), &to, left_out)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), &to)?;
        } else if kind.is_symlink() {
            symlink(fs::read_link(entry.path())?, &to)?;
        }
    }
    Ok(())
}

#[cfg(test)]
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
