//! What Linux says of the programs that run, in `/proc`.

use std::fs;
use std::path::PathBuf;

/// The fields of `/proc/<id>/stat` that hx reads.
#[derive(Debug, PartialEq)]
pub struct Stat {
    /// It has ended, and nobody has asked how: only its number is still there.
    pub has_ended: bool,
    pub group: u32,
    pub has_terminal: bool,
    /// In ticks since the computer started.
    started: u64,
}

pub fn stat(id: u32) -> Option<Stat> {
    // The name of a program can be any bytes.
    let raw = fs::read(folder(id).join("stat")).ok()?;
    read_stat(&String::from_utf8_lossy(&raw))
}

/// The name stands in brackets, and can hold brackets and spaces itself: the fields count from the
/// last one.
fn read_stat(line: &str) -> Option<Stat> {
    let (_, fields) = line.rsplit_once(')')?;
    let fields: Vec<&str> = fields.split_whitespace().collect();
    Some(Stat {
        has_ended: matches!(*fields.first()?, "Z" | "X"),
        group: fields.get(2)?.parse().ok()?,
        has_terminal: *fields.get(4)? != "0",
        started: fields.get(19)?.parse().ok()?,
    })
}

/// When a program started, in words that no other program with its number ever has, also after a
/// restart of the computer.
pub fn started_at(id: u32) -> Option<String> {
    let started = stat(id)?.started;
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    Some(format!("{started} of {}", boot.trim()))
}

pub fn folder(id: u32) -> PathBuf {
    PathBuf::from(format!("/proc/{id}"))
}

/// The numbers of all programs.
pub fn all() -> Vec<u32> {
    let entries = fs::read_dir("/proc").into_iter().flatten().flatten();
    let number = |e: fs::DirEntry| e.file_name().to_str()?.parse().ok();
    entries.filter_map(number).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_with_brackets_hides_no_field() {
        let line = "42 (a) b (c) S 1 40 40 34816 42 4194560 1 0 0 0 0 0 0 0 20 0 1 0 98765 1 1";
        let expected = Stat {
            has_ended: false,
            group: 40,
            has_terminal: true,
            started: 98765,
        };
        assert_eq!(read_stat(line), Some(expected));
        assert_eq!(read_stat("42 (sh) S 1"), None);
        let me = std::process::id();
        assert!(stat(me).is_some() && all().contains(&me));
        assert_eq!(started_at(me), started_at(me));
        assert_eq!(started_at(u32::MAX), None);
    }
}
