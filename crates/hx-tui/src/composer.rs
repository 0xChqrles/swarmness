//! A small text editor: several lines, a cursor that moves, and a paste that stays text.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_width::UnicodeWidthChar;

use crate::text::clean;

/// Longest text kept. Enough for any message, small enough to redraw every frame.
const MAX_CHARS: usize = 8000;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Composer {
    text: String,
    /// In characters.
    cursor: usize,
}

impl Composer {
    pub fn with(text: &str) -> Self {
        Self {
            text: clean(text),
            cursor: clean(text).chars().count(),
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    fn byte(&self, at: usize) -> usize {
        self.text
            .char_indices()
            .nth(at)
            .map_or(self.text.len(), |(i, _)| i)
    }

    /// Inserts text at the cursor, line breaks included: a paste is never a key press. Returns how
    /// many characters did not fit.
    pub fn insert(&mut self, text: &str) -> usize {
        let left = MAX_CHARS.saturating_sub(self.text.chars().count());
        let whole = clean(&text.replace("\r\n", "\n").replace('\r', "\n"));
        let text: String = whole.chars().take(left).collect();
        let at = self.byte(self.cursor);
        self.text.insert_str(at, &text);
        self.cursor += text.chars().count();
        whole.chars().count() - text.chars().count()
    }

    fn remove(&mut self, from: usize, to: usize) {
        let range = self.byte(from)..self.byte(to);
        self.text.replace_range(range, "");
        self.cursor = from;
    }

    fn word_left(&self) -> usize {
        let chars: Vec<char> = self.text.chars().collect();
        let mut i = self.cursor;
        while i > 0 && chars[i - 1].is_whitespace() {
            i -= 1;
        }
        while i > 0 && !chars[i - 1].is_whitespace() {
            i -= 1;
        }
        i
    }

    fn word_right(&self) -> usize {
        let chars: Vec<char> = self.text.chars().collect();
        let mut i = self.cursor;
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        while i < chars.len() && !chars[i].is_whitespace() {
            i += 1;
        }
        i
    }

    /// The word in which the cursor stands, when it begins with an `@`: where that is, and what is
    /// typed between it and the cursor.
    pub fn at_word(&self) -> Option<(usize, String)> {
        let before: Vec<char> = self.text.chars().take(self.cursor).collect();
        let space = before.iter().rposition(|c| c.is_whitespace());
        let at = space.map_or(0, |space| space + 1);
        let typed = before[at..].strip_prefix(&['@'])?;
        Some((at, typed.iter().collect()))
    }

    /// Puts this in the place of what stands after that `@`, and a space behind it.
    pub fn fill_at_word(&mut self, path: &str) {
        let Some((at, _)) = self.at_word() else {
            return;
        };
        let rest = self.text.chars().skip(self.cursor);
        let mut end = self.cursor + rest.take_while(|c| !c.is_whitespace()).count();
        end += usize::from(self.text.chars().nth(end) == Some(' '));
        self.remove(at + 1, end);
        self.insert(&format!("{path} "));
    }

    /// Returns whether the key was one of the editor's. Enter alone is not: it sends.
    pub fn key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let end = self.text.chars().count();
        match key.code {
            KeyCode::Enter if alt || key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.insert("\n");
            }
            KeyCode::Char('j') if ctrl => {
                self.insert("\n");
            }
            KeyCode::Char('u') if ctrl => self.remove(0, self.cursor),
            KeyCode::Char('k') if ctrl => {
                let at = self.cursor;
                self.remove(at, end);
            }
            KeyCode::Char('w') if ctrl => self.remove(self.word_left(), self.cursor),
            KeyCode::Backspace if alt || ctrl => self.remove(self.word_left(), self.cursor),
            KeyCode::Char('a') if ctrl => self.cursor = 0,
            KeyCode::Char('e') if ctrl => self.cursor = end,
            KeyCode::Char('b') if alt => self.cursor = self.word_left(),
            KeyCode::Char('f') if alt => self.cursor = self.word_right(),
            KeyCode::Left if alt || ctrl => self.cursor = self.word_left(),
            KeyCode::Right if alt || ctrl => self.cursor = self.word_right(),
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(end),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = end,
            KeyCode::Backspace if self.cursor > 0 => self.remove(self.cursor - 1, self.cursor),
            KeyCode::Delete if self.cursor < end => self.remove(self.cursor, self.cursor + 1),
            KeyCode::Backspace | KeyCode::Delete => {}
            // AltGr reaches us as Ctrl+Alt on some terminals and types ordinary characters.
            KeyCode::Char(c) if ctrl == alt => {
                self.insert(c.encode_utf8(&mut [0; 4]));
            }
            _ => return false,
        }
        true
    }

    /// Moves the cursor to the line above or below, in lines of `width` cells. `false`: there is
    /// none.
    pub fn step_line(&mut self, width: usize, down: bool) -> bool {
        let chars: Vec<char> = self.text.chars().collect();
        let (rows, x, y) = self.rows(&chars, width);
        let next = if down {
            y.checked_add(1)
        } else {
            y.checked_sub(1)
        };
        let Some(&(start, end)) = next.and_then(|y| rows.get(y)) else {
            return false;
        };
        // The place after the last letter belongs to the next line, unless a line break is there.
        let is_whole = chars.get(end).is_none_or(|c| *c == '\n');
        let last = if is_whole { end } else { end - 1 };
        let fits = |at: &usize| wide(&chars[start..*at]) <= x;
        self.cursor = (start..=last).take_while(fits).last().unwrap_or(start);
        true
    }

    /// Lines of at most `width` cells, and the cursor's column and line in them.
    pub fn layout(&self, width: usize) -> (Vec<String>, usize, usize) {
        let chars: Vec<char> = self.text.chars().collect();
        let (rows, x, y) = self.rows(&chars, width);
        let rows = rows.iter().map(|r| chars[r.0..r.1].iter().collect());
        (rows.collect(), x, y)
    }

    /// The same, with each line as a range of characters.
    fn rows(&self, chars: &[char], width: usize) -> (Vec<(usize, usize)>, usize, usize) {
        let width = width.max(1);
        // Broken after a space where there is one.
        let (mut rows, mut start, mut word) = (Vec::new(), 0, 0);
        for (i, &c) in chars.iter().enumerate() {
            if c == '\n' {
                rows.push((start, i));
                (start, word) = (i + 1, i + 1);
                continue;
            }
            while i > start && wide(&chars[start..=i]) > width {
                let at = if word > start { word } else { i };
                rows.push((start, at));
                start = at;
            }
            if c == ' ' {
                word = i + 1;
            }
        }
        rows.push((start, chars.len()));
        let mut y = rows.iter().rposition(|r| r.0 <= self.cursor).unwrap_or(0);
        let mut x = wide(&chars[rows[y].0..self.cursor]);
        if self.cursor == chars.len() && x >= width {
            rows.push((chars.len(), chars.len()));
            (x, y) = (0, y + 1);
        }
        (rows, x, y)
    }
}

fn wide(chars: &[char]) -> usize {
    chars.iter().map(|c| c.width().unwrap_or(0)).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(c: &mut Composer, code: KeyCode, m: KeyModifiers) -> bool {
        c.key(KeyEvent::new(code, m))
    }

    #[test]
    fn it_edits_in_the_middle_of_any_script() {
        let mut c = Composer::with("héllo 日本");
        press(&mut c, KeyCode::Left, KeyModifiers::NONE);
        press(&mut c, KeyCode::Backspace, KeyModifiers::NONE);
        assert_eq!(c.text(), "héllo 本");
        press(&mut c, KeyCode::Home, KeyModifiers::NONE);
        press(&mut c, KeyCode::Delete, KeyModifiers::NONE);
        c.insert("H");
        assert_eq!(c.text(), "Héllo 本");
        press(&mut c, KeyCode::End, KeyModifiers::NONE);
        press(&mut c, KeyCode::Char('w'), KeyModifiers::CONTROL);
        assert_eq!(c.text(), "Héllo ");
    }

    #[test]
    fn a_name_is_filled_in_after_an_at_that_begins_a_word() {
        let mut c = Composer::with("é a@b.c @sr then");
        assert_eq!(c.at_word(), None);
        for _ in 0..5 {
            press(&mut c, KeyCode::Left, KeyModifiers::NONE);
        }
        assert_eq!(c.at_word(), Some((8, "sr".to_string())));
        press(&mut c, KeyCode::Left, KeyModifiers::NONE);
        assert_eq!(c.at_word(), Some((8, "s".to_string())));
        c.fill_at_word("src/a b.rs");
        assert_eq!(c.text(), "é a@b.c @src/a b.rs then");
        c.insert("|");
        assert_eq!(c.text(), "é a@b.c @src/a b.rs |then");
        for (text, word) in [("a@b", None), ("@", Some("")), ("a\n@b", Some("b"))] {
            let word = word.map(String::from);
            assert_eq!(Composer::with(text).at_word().map(|w| w.1), word, "{text}");
        }
    }

    #[test]
    fn chords_do_not_type_and_a_paste_keeps_its_lines() {
        let mut c = Composer::default();
        assert!(!press(&mut c, KeyCode::Char('x'), KeyModifiers::ALT));
        assert!(!press(&mut c, KeyCode::Enter, KeyModifiers::NONE));
        c.insert("too broad\r\nas is\x1b[2J");
        assert_eq!(c.text(), "too broad\nas is[2J");
    }

    #[test]
    fn lines_break_between_words() {
        let rows = |text: &str, w| Composer::with(text).layout(w).0;
        assert_eq!(rows("try stride two", 9), ["try ", "stride ", "two"]);
        assert_eq!(rows("abcdefgh ij", 5), ["abcde", "fgh ", "ij"]);
        assert_eq!(rows("a\n\nb", 5), ["a", "", "b"]);
    }

    #[test]
    fn up_and_down_move_by_the_lines_that_are_seen() {
        let mut c = Composer::with("try stride two\n\n日本語 end");
        // As drawn: "try ", "stride ", "two", "", "日本語 ", "end".
        let place = |c: &Composer| {
            let (_, x, y) = c.layout(7);
            (x, y)
        };
        assert_eq!(place(&c), (3, 5));
        assert!(!c.step_line(7, true), "nothing is below");
        for before in [(2, 4), (0, 3), (0, 2), (0, 1), (0, 0)] {
            assert!(c.step_line(7, false));
            assert_eq!(place(&c), before);
        }
        assert!(!c.step_line(7, false), "nothing is above");
        for _ in 0..9 {
            press(&mut c, KeyCode::Right, KeyModifiers::NONE);
        }
        assert_eq!(place(&c), (5, 1));
        assert!(c.step_line(7, false));
        assert_eq!(place(&c), (3, 0), "a short line ends before its break");
    }

    #[test]
    fn the_cursor_is_always_on_a_line_that_exists() {
        for text in ["", "abcdef", "abc\n", "日本語テスト", "a\n\nb"] {
            for w in 1..8 {
                let (rows, x, y) = Composer::with(text).layout(w);
                assert!(y < rows.len() && x <= w, "{text:?} {w}");
            }
        }
    }
}
