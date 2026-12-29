//! The files of the project whose names are offered while the owner types one after an `@`.

use chrono::{DateTime, TimeDelta, Utc};

use crate::kit::Cursor;

/// The most that is offered at once. PROPOSED.
const OFFERED: usize = 6;
/// How long the files count as read, while agents and the owner make new ones. PROPOSED.
const READ_AGAIN: TimeDelta = TimeDelta::minutes(1);

#[derive(Default)]
pub(super) struct Names {
    /// Every file of the project.
    files: Vec<String>,
    /// They are being read.
    reads: bool,
    read_at: Option<DateTime<Utc>>,
    /// Where the `@` stands, and what is typed after it.
    word: Option<(usize, String)>,
    /// Another page is in front of the field.
    is_hidden: bool,
    /// The `@` whose list the owner has closed.
    closed: Option<usize>,
    /// What is offered for it, the best first.
    pub(super) fit: Vec<String>,
    pub(super) chosen: Cursor,
}

impl Names {
    /// Whether the files have to be read now. They count as being read then.
    pub(super) fn wants(&mut self, now: DateTime<Utc>) -> bool {
        let is_new = self.read_at.is_some_and(|at| now - at < READ_AGAIN);
        !is_new && !std::mem::replace(&mut self.reads, true)
    }

    pub(super) fn take_in(&mut self, files: Vec<String>, now: DateTime<Utc>) {
        (self.files, self.reads, self.read_at) = (files, false, Some(now));
        self.offer();
    }

    /// Offers what fits this word. `None`: the cursor stands behind no `@`. While it is hidden nothing
    /// is offered, and what was closed stays closed.
    pub(super) fn follow(&mut self, word: Option<(usize, String)>, is_hidden: bool) {
        if word == self.word && is_hidden == self.is_hidden {
            return;
        }
        let at = word.as_ref().map(|(at, _)| *at);
        self.closed = self.closed.filter(|closed| Some(*closed) == at);
        (self.word, self.is_hidden) = (word, is_hidden);
        self.chosen = Cursor::default();
        self.offer();
    }

    fn offer(&mut self) {
        let is_open = |w: &&(usize, String)| !self.is_hidden && self.closed != Some(w.0);
        let word = self.word.as_ref().filter(is_open);
        self.fit = word.map_or(Vec::new(), |(_, typed)| best(&self.files, typed));
        self.chosen.follow(&self.fit);
    }

    /// No list for this `@` any more.
    pub(super) fn close(&mut self, word: Option<(usize, String)>) {
        self.closed = word.as_ref().map(|(at, _)| *at);
        self.word = word;
        self.offer();
    }

    /// Only so many have room.
    pub(super) fn cut_to(&mut self, room: usize) {
        self.fit.truncate(room);
        self.chosen.follow(&self.fit);
    }
}

/// The files whose path holds these letters in their order: first those whose own name does, and of
/// these the shortest. None once the whole path is typed: there is nothing to add.
fn best(files: &[String], typed: &str) -> Vec<String> {
    if typed.is_empty() || files.iter().any(|f| f == typed) {
        return Vec::new();
    }
    let name = |file: &str| file.rsplit('/').next().is_some_and(|n| holds(n, typed));
    let fit = files.iter().filter(|f| holds(f, typed));
    let mut fit: Vec<_> = fit.map(|f| (!name(f), f.len(), f)).collect();
    fit.sort_unstable();
    let fit = fit.into_iter().take(OFFERED);
    fit.map(|(.., f)| f.clone()).collect()
}

fn holds(path: &str, letters: &str) -> bool {
    let mut path = path.chars().flat_map(char::to_lowercase);
    let mut letters = letters.chars().flat_map(char::to_lowercase);
    letters.all(|letter| path.any(|c| c == letter))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_of_a_file_goes_before_its_folders_and_the_short_before_the_long() {
        let files = [
            "maps/index.txt",
            "src/deep/Main.rs",
            "src/main.rs",
            "src/mast/inner.txt",
            "readme.md",
        ];
        let files = files.map(String::from);
        let main = ["src/main.rs", "src/deep/Main.rs", "maps/index.txt"];
        assert_eq!(
            best(&files, "main"),
            [&main[..], &["src/mast/inner.txt"]].concat()
        );
        assert_eq!(
            best(&files, "s/mn"),
            ["src/main.rs", "src/deep/Main.rs", "src/mast/inner.txt"]
        );
        assert_eq!(best(&files, "AME"), ["readme.md"]);
        for typed in ["", "niam", "src/main.rs"] {
            assert!(best(&files, typed).is_empty(), "{typed}");
        }
        let many: Vec<String> = (10..30).map(|n| format!("a{n}")).collect();
        assert_eq!(best(&many, "a"), many[..6]);
    }
}
