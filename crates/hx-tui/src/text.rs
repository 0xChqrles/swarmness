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

/// First letter in upper case. A command keeps its own spelling.
pub fn capital(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) if !text.starts_with("hx ") => first.to_uppercase().chain(chars).collect(),
        _ => text.to_string(),
    }
}

/// A name from the ledger as words: `scratch_align` reads `scratch align`.
pub fn plain(name: &str) -> String {
    name.replace('_', " ")
}

/// Where a claim comes from, for its origin in the ledger.
pub fn origin(name: &str) -> &'static str {
    match name {
        "measured" => "measured here",
        "derived" => "worked out from other records",
        "read" => "read somewhere, not measured here",
        "guessed" => "a guess, not measured",
        "observed" => "read from the outside world",
        "graded" => "graded blind by models",
        "owner" => "from you",
        _ => "of unknown origin",
    }
}

/// `n` followed by the right form of a word: `1 leg`, `3 legs`.
pub fn count(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

/// A duration as one or two units: `42 s`, `12 min`, `11 h 59`, `4 d 6 h`.
pub fn span(secs: f64) -> String {
    let s = secs.max(0.0).round() as i64;
    match s {
        0..=59 => format!("{s} s"),
        60..=3599 => format!("{} min", s / 60),
        3600..=86_399 if s % 3600 < 60 => format!("{} h", s / 3600),
        3600..=86_399 => format!("{} h {:02}", s / 3600, s % 3600 / 60),
        _ if s % 86_400 < 3600 => format!("{} d", s / 86_400),
        _ => format!("{} d {} h", s / 86_400, s % 86_400 / 3600),
    }
}

/// How long ago, in one unit: `now`, `12 min ago`, `3 h ago`, `9 d ago`.
pub fn ago(secs: f64) -> String {
    match secs.max(0.0) as i64 {
        0..=59 => "now".to_string(),
        s @ 60..=3599 => format!("{} min ago", s / 60),
        s @ 3600..=86_399 => format!("{} h ago", s / 3600),
        s => format!("{} d ago", s / 86_400),
    }
}

/// A measured value with its sign and a real minus: `+0.94`, `−0.14`.
pub fn signed(v: f64) -> String {
    if v < -0.004_999 {
        format!("−{:.2}", v.abs())
    } else {
        format!("+{:.2}", v.abs())
    }
}

/// A quantity as people write it: `2,519`, `0.9`.
pub fn number(v: f64) -> String {
    let digits = format!("{:.0}", v.abs());
    if (v.abs() - v.abs().round()).abs() > 0.004_999 {
        let digits = format!("{v:.2}");
        return digits.trim_end_matches('0').replace('-', "−");
    }
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if v < 0.0 && digits != "0" {
        out.insert(0, '−');
    }
    out
}

/// What a result is worth, in the words of the judge that ruled. Blind graders give a share of
/// pairs around one half. A count or a timing is a number in the unit of its pack.
pub fn worth(origin: &str, mean: f64, unit: Option<&str>) -> String {
    let sign = if mean < 0.0 { "" } else { "+" };
    match (origin, unit) {
        ("graded", _) => format!("preferred {:.0} %", (mean + 0.5) * 100.0),
        (_, Some(unit)) => format!("{sign}{} {unit}", number(mean)),
        (_, None) => signed(mean),
    }
}

/// What an owner's rule asks for: `checks passed is at least 0.9`.
pub fn rule(metric: &str, op: &str, value: f64) -> String {
    let how = match op {
        ">=" => "at least ",
        ">" => "more than ",
        "<=" => "at most ",
        "<" => "less than ",
        _ => "",
    };
    format!("{} is {how}{}", plain(metric), number(value))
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
        for max in 1..20 {
            for line in wrap("un deux 日本語 anticonstitutionnellement\n  - trois", max) {
                assert!(width(&line) <= max.max(2), "{line:?} at {max}");
            }
        }
        assert_eq!(wrap("a b\n\nc", 10), ["a b", "", "c"]);
    }

    #[test]
    fn durations_and_values_read_like_words() {
        assert_eq!(span(43_140.0), "11 h 59");
        assert_eq!(span(7_200.0), "2 h");
        assert_eq!(span(367_200.0), "4 d 6 h");
        assert_eq!(ago(30.0), "now");
        assert_eq!(signed(-0.14), "−0.14");
        assert_eq!(signed(-0.001), "+0.00");
    }
}
