//! Text that comes from models, tools and ledgers: made harmless, then measured in cells.

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Characters that could move the cursor, reorder a line or hide in it.
fn is_unsafe(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{00AD}' | '\u{061C}' | '\u{180E}' | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}' | '\u{E0000}'..='\u{E007F}'
            // They change how wide a character is, and terminals do not agree on how.
            | '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}')
}

/// Drops everything that is not text. Line breaks stay, tabs become two spaces.
pub fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' => out.push('\n'),
            '\t' => out.push_str("  "),
            c if is_unsafe(c) => {}
            c => out.push(c),
        }
    }
    out
}

/// True when a drawn cell holds nothing a terminal could act on.
pub fn is_clean(symbol: &str) -> bool {
    !symbol.chars().any(is_unsafe)
}

pub fn width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

/// At most `max` cells, on one line, with an ellipsis when something was left out.
pub fn cut(text: &str, max: usize) -> String {
    let line = clean(text).replace('\n', " ");
    if width(&line) <= max {
        return line;
    }
    let mut out = String::new();
    let mut used = 0;
    for c in line.chars() {
        let w = c.width().unwrap_or(0);
        if used + w + 1 > max {
            break;
        }
        used += w;
        out.push(c);
    }
    if max > 0 {
        while out.ends_with(' ') {
            out.pop();
        }
        out.push('…');
    }
    out
}

/// The end of a line in at most `max` cells, with an ellipsis before it when something was left out:
/// of a path the end says most.
pub fn cut_start(line: &str, max: usize) -> String {
    if width(line) <= max {
        return line.to_string();
    }
    let ends = line.char_indices().map(|(at, _)| &line[at..]);
    let end = ends.skip(1).find(|end| width(end) < max);
    format!("…{}", end.unwrap_or_default())
}

/// Breaks text into lines of at most `max` cells, on spaces where it can.
pub fn wrap(text: &str, max: usize) -> Vec<String> {
    let max = max.max(1);
    let mut lines = Vec::new();
    for raw in clean(text).split('\n') {
        // What stands in columns stays in them.
        if width(raw) <= max {
            lines.push(raw.trim_end().to_string());
            continue;
        }
        let indent: String = raw.chars().take_while(|c| *c == ' ').collect();
        let indent = if width(&indent) * 2 > max {
            String::new()
        } else {
            indent
        };
        let mut line = indent.clone();
        let mut empty = true;
        for word in raw.split_whitespace() {
            let gap = usize::from(!empty);
            if !empty && width(&line) + gap + width(word) > max {
                lines.push(std::mem::replace(&mut line, indent.clone()));
                empty = true;
            }
            if !empty {
                line.push(' ');
            }
            for c in word.chars() {
                // A word longer than the line is cut where the line ends.
                if width(&line) + c.width().unwrap_or(0) > max {
                    lines.push(std::mem::replace(&mut line, indent.clone()));
                }
                line.push(c);
            }
            empty = false;
        }
        lines.push(line);
    }
    lines
}

/// Breaks text into lines of at most `max` cells where they are full, and keeps every space: for
/// code, and for what a program printed.
pub fn fold(text: &str, max: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for raw in clean(text).split('\n') {
        let (mut line, mut used) = (String::new(), 0);
        for c in raw.chars() {
            let wide = c.width().unwrap_or(0);
            if used + wide > max.max(1) && used > 0 {
                lines.push(std::mem::take(&mut line));
                used = 0;
            }
            line.push(c);
            used += wide;
        }
        lines.push(line);
    }
    lines
}

/// `n` followed by the right form of a word: `1 worker`, `3 workers`.
pub fn count(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untrusted_text_cannot_reach_the_terminal() {
        let evil = "a\x1b[2Jb\u{9b}31m\u{202E}c\u{200B}d\te\r\nf";
        assert_eq!(clean(evil), "a[2Jb31mcd  e\nf");
        assert!(is_clean(&cut(evil, 40)) && !is_clean("\x1b"));
    }

    #[test]
    fn cut_and_wrap_count_cells_and_not_characters() {
        assert_eq!(cut("日本語テスト", 7), "日本語…");
        assert_eq!(width(&cut("日本語テスト", 8)), 7);
        assert_eq!(cut("abc", 3), "abc");
        assert_eq!(cut("abc", 0), "");
        assert_eq!(cut_start("abc", 3), "abc");
        assert_eq!(cut_start("ab/日本.rs", 7), "…本.rs");
        for max in 1..20 {
            for line in wrap("un deux 日本語 anticonstitutionnellement\n  - trois", max) {
                assert!(width(&line) <= max.max(2), "{line:?} at {max}");
            }
        }
        assert_eq!(wrap("a b\n\nc", 10), ["a b", "", "c"]);
    }
}
