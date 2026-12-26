//! The words of a model, which writes Markdown, as lines.

use std::ops::Range;

use pulldown_cmark::{Alignment, CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthChar;

use super::chat::strong;
use crate::kit::ink;
use crate::text::{clean, fold};
use crate::theme;

/// Words with the style of each letter, so that a line can be broken anywhere.
type Letters = Vec<(char, Style)>;
type Part<'a> = &'a [(char, Style)];

/// The least that a column of a table is made narrower to, and the room between two.
const COLUMN: usize = 8;
const BETWEEN: usize = 2;

pub(super) fn prose(text: &str, width: usize) -> Vec<Line<'static>> {
    let text = clean(text.trim());
    let mut page = Prose {
        text: &text,
        width: width.max(1),
        lines: Vec::new(),
        letters: Vec::new(),
        styles: vec![Style::default()],
        margins: Vec::new(),
        lists: Vec::new(),
        marks: Vec::new(),
        links: Vec::new(),
        code: None,
        table: None,
    };
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    for (event, at) in Parser::new_ext(&text, options).into_offset_iter() {
        page.take(event, at);
    }
    page.flush();
    page.lines
}

struct Prose<'a> {
    text: &'a str,
    width: usize,
    lines: Vec<Line<'static>>,
    /// The words that are not in a line yet.
    letters: Letters,
    styles: Vec<Style>,
    margins: Vec<Margin>,
    /// The number of the next point, in a list that has numbers.
    lists: Vec<Option<u64>>,
    /// For each `*` or `~` that is open: what to write at its end when it was no mark.
    marks: Vec<&'a str>,
    /// Where the words of a link begin, and where it leads.
    links: Vec<(usize, String)>,
    /// The language of the code, and the code.
    code: Option<(String, String)>,
    table: Option<Table>,
}

/// What stands before the lines of a list or of a quote.
struct Margin {
    /// Before the next line only: the mark of a point.
    first: Option<Span<'static>>,
    then: Span<'static>,
}

struct Table {
    sides: Vec<Alignment>,
    /// The first one is the head.
    rows: Vec<Vec<Letters>>,
}

impl<'a> Prose<'a> {
    fn take(&mut self, event: Event<'a>, at: Range<usize>) {
        match event {
            Event::Start(tag) => self.start(tag, at),
            Event::End(tag) => self.end(tag),
            Event::Text(words) | Event::Html(words) | Event::InlineHtml(words) => {
                match &mut self.code {
                    Some((_, code)) => code.push_str(&words),
                    None => self.say(&words, Style::default()),
                }
            }
            Event::Code(words) => self.say(&words, ink(theme::CODE)),
            // The model broke its line there, and it meant it.
            Event::SoftBreak | Event::HardBreak => self.say("\n", Style::default()),
            Event::Rule => {
                self.begin(at);
                let rule = "─".repeat(self.room());
                self.push(vec![Span::styled(rule, ink(theme::HAIR))]);
            }
            Event::TaskListMarker(done) => {
                self.say(if done { "[x] " } else { "[ ] " }, Style::default());
            }
            _ => {}
        }
    }

    fn start(&mut self, tag: Tag<'a>, at: Range<usize>) {
        match tag {
            Tag::Emphasis => self.mark(at, Modifier::ITALIC),
            Tag::Strong => self.mark(at, Modifier::BOLD),
            Tag::Strikethrough => self.mark(at, Modifier::CROSSED_OUT),
            Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                self.links.push((self.letters.len(), dest_url.to_string()));
                self.style(Style::default().add_modifier(Modifier::UNDERLINED));
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(table) = &mut self.table {
                    table.rows.push(Vec::new());
                }
            }
            Tag::TableCell => {}
            block => {
                self.begin(at);
                match block {
                    Tag::Heading { .. } => self.style(strong()),
                    Tag::BlockQuote(_) => {
                        self.margin(None, Span::styled("│ ", ink(theme::GHOST)));
                        self.style(ink(theme::MUTE));
                    }
                    Tag::CodeBlock(kind) => {
                        let language = match kind {
                            CodeBlockKind::Fenced(language) => language.to_string(),
                            CodeBlockKind::Indented => String::new(),
                        };
                        self.code = Some((language, String::new()));
                    }
                    Tag::List(first) => self.lists.push(first),
                    Tag::Item => {
                        let mark = match self.lists.last_mut() {
                            Some(Some(n)) => {
                                *n += 1;
                                format!("{}. ", *n - 1)
                            }
                            _ => "- ".to_string(),
                        };
                        let room = " ".repeat(mark.len());
                        self.margin(Some(Span::raw(mark)), Span::raw(room));
                    }
                    Tag::Table(sides) => {
                        let rows = Vec::new();
                        self.table = Some(Table { sides, rows });
                    }
                    _ => {}
                }
            }
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.styles.pop();
                let mark = self.marks.pop().unwrap_or_default();
                self.say(mark, Style::default());
            }
            TagEnd::Link | TagEnd::Image => {
                self.styles.pop();
                let Some((from, to)) = self.links.pop() else {
                    return;
                };
                let words: String = self.letters.iter().skip(from).map(|(c, _)| c).collect();
                if !to.is_empty() && to.trim_start_matches("mailto:") != words {
                    self.say(&format!(" ({to})"), ink(theme::FAINT));
                }
            }
            TagEnd::TableCell => {
                let cell = std::mem::take(&mut self.letters);
                if let Some(row) = self.table.as_mut().and_then(|t| t.rows.last_mut()) {
                    row.push(cell);
                }
            }
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    self.table(table);
                }
            }
            TagEnd::CodeBlock => {
                if let Some((language, code)) = self.code.take() {
                    self.code(&language, code.trim_end_matches('\n'));
                }
            }
            TagEnd::Heading(_) => {
                self.flush();
                self.styles.pop();
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.styles.pop();
                self.margins.pop();
            }
            TagEnd::Item => {
                self.flush();
                // A point without words.
                if self.margins.last().is_some_and(|m| m.first.is_some()) {
                    self.push(Vec::new());
                }
                self.margins.pop();
            }
            TagEnd::List(_) => {
                self.lists.pop();
            }
            _ => self.flush(),
        }
    }

    /// A block begins: with a line of air where the model left one.
    fn begin(&mut self, at: Range<usize>) {
        self.flush();
        let mut before = self.text[..at.start].rsplit('\n').skip(1);
        let has_air = before
            .next()
            .is_some_and(|l| l.trim_matches(['>', ' ']).is_empty());
        let is_bare = |l: &Line| l.to_string().trim_matches(['│', ' ']).is_empty();
        if has_air && self.lines.last().is_some_and(|l| !is_bare(l)) {
            let margins = self.margins.iter().map(|m| m.then.clone());
            self.lines.push(Line::from(margins.collect::<Vec<_>>()));
        }
    }

    fn style(&mut self, style: Style) {
        let now = self.styles.last().copied().unwrap_or_default();
        self.styles.push(now.patch(style));
    }

    fn mark(&mut self, at: Range<usize>, how: Modifier) {
        let its = &self.text[at.clone()];
        let first = its.chars().next().unwrap_or_default();
        let long = its.chars().take_while(|c| *c == first).count();
        let long = long.min(if how == Modifier::ITALIC { 1 } else { 2 });
        // `src/**/*.rs` has no bold words, and `__init__` is a name.
        let is_path = self.text[..at.start].ends_with('/') || self.text[at.end..].starts_with('/');
        if is_path || its.starts_with("__") && how == Modifier::BOLD {
            self.say(&its[..long], Style::default());
            self.marks.push(&its[..long]);
            self.style(Style::default());
        } else {
            self.marks.push("");
            self.style(Style::default().add_modifier(how));
        }
    }

    fn margin(&mut self, first: Option<Span<'static>>, then: Span<'static>) {
        let own = then.width();
        let is_deep = (self.width - self.room() + own) * 2 > self.width;
        let then = if is_deep { Span::raw("") } else { then };
        self.margins.push(Margin { first, then });
    }

    /// The cells that a line has beside its margins.
    fn room(&self) -> usize {
        let wide = |m: &Margin| m.first.as_ref().unwrap_or(&m.then).width();
        let margins: usize = self.margins.iter().map(wide).sum();
        self.width.saturating_sub(margins).max(1)
    }

    fn say(&mut self, words: &str, style: Style) {
        let style = self.styles.last().copied().unwrap_or_default().patch(style);
        self.letters.extend(words.chars().map(|c| (c, style)));
    }

    fn push(&mut self, words: Vec<Span<'static>>) {
        let margins = self.margins.iter_mut();
        let mut line: Vec<Span> = margins
            .map(|m| m.first.take().unwrap_or_else(|| m.then.clone()))
            .filter(|span| !span.content.is_empty())
            .collect();
        for span in words {
            match line.last_mut() {
                Some(last) if last.style == span.style => {
                    last.content.to_mut().push_str(&span.content);
                }
                _ => line.push(span),
            }
        }
        self.lines.push(Line::from(line));
    }

    fn flush(&mut self) {
        let mut letters = std::mem::take(&mut self.letters);
        while letters.last().is_some_and(|(c, _)| c.is_whitespace()) {
            letters.pop();
        }
        if letters.is_empty() {
            return;
        }
        let mut rest = &letters[..];
        while !rest.is_empty() {
            let (row, next) = first_row(rest, self.room());
            self.push(spans(row));
            rest = next;
        }
    }

    fn code(&mut self, language: &str, code: &str) {
        for line in code.split('\n') {
            let tone = match line.chars().next() {
                Some('+') if language == "diff" => theme::IN,
                Some('-') if language == "diff" => theme::OUT,
                _ => theme::CODE,
            };
            for row in fold(line, self.room().saturating_sub(2)) {
                self.push(vec![Span::styled(format!("  {row}"), ink(tone))]);
            }
        }
    }

    fn table(&mut self, table: Table) {
        let Table { sides, mut rows } = table;
        let Some(head) = rows.first_mut() else { return };
        for (_, style) in head.iter_mut().flatten() {
            *style = style.patch(strong());
        }
        let widest = |i: usize| rows.iter().filter_map(|r| r.get(i)).map(|c| wide(c)).max();
        let mut columns: Vec<usize> = (0..sides.len())
            .map(|i| widest(i).unwrap_or(0).max(1))
            .collect();
        let gaps = BETWEEN * columns.len().saturating_sub(1);
        let room = self.room();
        let mut is_narrower = false;
        while columns.iter().sum::<usize>() + gaps > room {
            let most = columns.iter_mut().max().filter(|most| **most > COLUMN);
            // Not even so: each row becomes a few lines.
            let Some(most) = most else {
                return self.records(&rows);
            };
            *most -= 1;
            is_narrower = true;
        }
        let rule = |mark: &str| {
            let of = columns.iter().map(|wide| mark.repeat(*wide));
            let line = of.collect::<Vec<_>>().join(&" ".repeat(BETWEEN));
            vec![Span::styled(line, ink(theme::HAIR))]
        };
        for (n, row) in rows.iter().enumerate() {
            // Where the words of a cell need several lines, a rule tells the rows apart.
            if n == 1 || n > 1 && is_narrower {
                self.push(rule("─"));
            }
            let cells: Vec<Vec<Part>> = row
                .iter()
                .zip(&columns)
                .map(|(cell, wide)| broken(cell, *wide))
                .collect();
            let high = cells.iter().map(Vec::len).max().unwrap_or(0).max(1);
            for y in 0..high {
                let mut line = Vec::new();
                // The room up to the next words. None is left behind the last ones.
                let mut gap = 0;
                for ((cell, long), side) in cells.iter().zip(&columns).zip(&sides) {
                    let words = cell.get(y).copied().unwrap_or_default();
                    let left = long.saturating_sub(wide(words));
                    let before = match side {
                        Alignment::Right => left,
                        Alignment::Center => left / 2,
                        _ => 0,
                    };
                    gap += before;
                    if !words.is_empty() {
                        line.push(Span::raw(" ".repeat(gap)));
                        line.extend(spans(words));
                        gap = 0;
                    }
                    gap += left - before + BETWEEN;
                }
                self.push(line);
            }
        }
    }

    /// A table for which there is no room: `Name: words` for each cell.
    fn records(&mut self, rows: &[Vec<Letters>]) {
        let Some((head, rows)) = rows.split_first() else {
            return;
        };
        for (n, row) in rows.iter().enumerate() {
            if n > 0 {
                self.push(Vec::new());
            }
            for (name, cell) in head.iter().zip(row) {
                self.letters.extend(name);
                self.say(": ", Style::default());
                self.letters.extend(cell);
                self.flush();
            }
        }
    }
}

fn wide(letters: Part) -> usize {
    letters.iter().map(|(c, _)| c.width().unwrap_or(0)).sum()
}

fn spans(letters: Part) -> Vec<Span<'static>> {
    let mut all: Vec<Span> = Vec::new();
    for (c, style) in letters {
        match all.last_mut() {
            Some(last) if last.style == *style => last.content.to_mut().push(*c),
            _ => all.push(Span::styled(c.to_string(), *style)),
        }
    }
    all
}

fn broken(mut letters: Part, room: usize) -> Vec<Part> {
    let mut rows = Vec::new();
    while !letters.is_empty() {
        let (row, rest) = first_row(letters, room);
        rows.push(row);
        letters = rest;
    }
    rows
}

/// What fits into a line, broken at a space where there is one, and what is left.
fn first_row(letters: Part, room: usize) -> (Part, Part) {
    let (mut end, mut used) = (0, 0);
    while let Some((c, _)) = letters.get(end) {
        if *c == '\n' {
            return (&letters[..end], &letters[end + 1..]);
        }
        used += c.width().unwrap_or(0);
        if used > room {
            break;
        }
        end += 1;
    }
    if end == letters.len() {
        return (letters, &[]);
    }
    match (1..=end).rev().find(|i| letters[*i].0 == ' ') {
        Some(space) => (&letters[..space], &letters[space + 1..]),
        // At least one letter, or it would never end.
        None => letters.split_at(end.max(1)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: &[Line]) -> Vec<String> {
        lines.iter().map(|l| l.to_string()).collect()
    }

    #[test]
    fn prose_keeps_its_lists_and_code() {
        let said = "# Done\n- the **first** point is long\n12. `a b`\n```\nlet x;\n```\nEnd";
        let lines = prose(said, 16);
        let rows = [
            "Done",
            "- the first",
            "  point is long",
            "12. a b",
            "  let x;",
            "End",
        ];
        assert_eq!(text(&lines), rows);
        assert_eq!(lines[1].spans[1].style, strong());
        assert_eq!(lines[3].spans[1].style, ink(theme::CODE));
        let said = "n ** 2 + m ** 2, src/**/*.rs, tests/**/*.rs";
        assert_eq!(text(&prose(said, 60)), [said]);
        assert_eq!(
            text(&prose("```\na    b\nabc    d\n```", 6)),
            ["  a   ", "   b", "  abc ", "     d"]
        );
        // A mark without its other half is a letter, and a long word is cut.
        assert_eq!(
            text(&prose("2 * 3 ** 4 ` 日本日本", 7)),
            ["2 * 3", "** 4 `", "日本日", "本"]
        );
    }

    #[test]
    fn a_table_fits_or_becomes_lines() {
        let said = "| Name | Checks | What |\n|---|--:|---|\n| **a** | 41 | dates |\n| b | 7 | |";
        let rows = [
            "Name  Checks  What",
            "────  ──────  ─────",
            "a         41  dates",
            "b          7",
        ];
        assert_eq!(text(&prose(said, 40)), rows);
        let rows = [
            "Name: a",
            "Checks: 41",
            "What: dates",
            "",
            "Name: b",
            "Checks: 7",
            "What:",
        ];
        assert_eq!(text(&prose(said, 12)), rows);
        let said = "| A | B |\n|---|---|\n| one two three | x |\n| four | y |";
        let rows = [
            "A         B",
            "────────  ─",
            "one two   x",
            "three",
            "────────  ─",
            "four      y",
        ];
        assert_eq!(text(&prose(said, 11)), rows);
    }

    #[test]
    fn what_stands_out_is_kept() {
        let said = "## Now\n\n- *one*\n  - ~~two~~ [here](https://a.example)\n  - [ ] three\n\n\
                    > a quote that\n> is long\n\n---\n<https://b.example> __init__ Vec<T>";
        let lines = prose(said, 34);
        let rows = [
            "Now",
            "",
            "- one",
            "  - two here (https://a.example)",
            "  - [ ] three",
            "",
            "│ a quote that",
            "│ is long",
            "",
            "──────────────────────────────────",
            "https://b.example __init__ Vec<T>",
        ];
        assert_eq!(text(&lines), rows);
        let has = |line: usize, how| {
            let style = |s: &Span| s.style.add_modifier.contains(how);
            lines[line].spans.iter().any(style)
        };
        assert!(has(0, Modifier::BOLD) && has(2, Modifier::ITALIC));
        assert!(has(3, Modifier::CROSSED_OUT) && has(3, Modifier::UNDERLINED));
        let lines = prose("```diff\n-old\n+new\n```", 20);
        let tones: Vec<_> = lines.iter().map(|l| l.spans[0].style.fg).collect();
        assert_eq!(tones, [Some(theme::OUT), Some(theme::IN)]);
    }

    /// Whatever a model writes is shown, in any window.
    #[test]
    fn nothing_that_is_written_stops_the_window() {
        let odd = "- \n1. > - ```\n[a](b\n| a |\n|-|\n\n****\n![](x) **a\n\n*b*/c* 日本 \n    x\n\n<b>\n#";
        let letters: Vec<char> = odd.chars().collect();
        for from in 0..letters.len() {
            for width in [1, 2, 7, 80] {
                prose(&letters[from..].iter().collect::<String>(), width);
            }
        }
    }
}
