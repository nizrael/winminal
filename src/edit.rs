//! What an editor adds to a page: changing the text, undoing, indenting.
use crate::page::Page;
use crate::syntax;
use std::ops::Range;
use std::time::{Duration, Instant};

/// All steps together keep at most this many bytes.
const KEEP: usize = 64 << 20;

/// One change: `old` at this place became `new`.
struct Step {
    at: usize,
    old: String,
    new: String,
    /// Anchor and cursor before it.
    before: (usize, usize),
    /// Number of the text before and after.
    revs: (u64, u64),
    kind: How,
    time: Instant,
}

#[derive(Clone, Copy, PartialEq)]
pub enum How {
    /// Typing and deleting next to each other is undone together.
    Typed,
    Erased,
    Once,
}

pub struct Edit {
    undo: Vec<Step>,
    redo: Vec<Step>,
    /// The number of the text that is in the file.
    pub saved: u64,
    last: u64,
    /// What one press of Tab puts in.
    tab: String,
}

impl Edit {
    pub fn new(tab: String) -> Self {
        Self { undo: vec![], redo: vec![], saved: 0, last: 0, tab }
    }

    fn remember(&mut self, s: Step) {
        self.redo.clear();
        if let Some(l) = self.undo.last_mut()
            && l.kind == s.kind
            && l.revs.1 != self.saved
            && s.time - l.time < Duration::from_secs(3)
        {
            let blank = |t: &str| t.ends_with(char::is_whitespace);
            if s.kind == How::Typed && s.old.is_empty() && s.at == l.at + l.new.len() && !(blank(&l.new) && !blank(&s.new)) {
                l.new += &s.new;
                (l.revs.1, l.time) = (s.revs.1, s.time);
                return;
            }
            if s.kind == How::Erased && (s.at + s.old.len() == l.at || s.at == l.at) {
                if s.at == l.at { l.old += &s.old } else { l.old.insert_str(0, &s.old) }
                (l.at, l.revs.1, l.time) = (s.at, s.revs.1, s.time);
                return;
            }
        }
        self.undo.push(s);
        let mut size: usize = self.undo.iter().map(|s| s.old.len() + s.new.len()).sum();
        let mut n = 0;
        while size > KEEP && n + 1 < self.undo.len() {
            size -= self.undo[n].old.len() + self.undo[n].new.len();
            n += 1;
        }
        self.undo.drain(..n);
    }
}

impl Page {
    pub fn changed(&self) -> bool {
        self.edit.as_ref().is_some_and(|e| e.saved != self.rev)
    }

    /// Changes the text itself and all that is known about its rows.
    fn swap(&mut self, r: Range<usize>, new: &str) {
        let (first, old, now) = self.text.replace(r, new);
        if !self.states.is_empty() {
            let from = self.states[first];
            self.states.splice(first + 1..first + old, std::iter::repeat_n(from, now - 1));
            let mut s = from;
            for i in first..self.text.rows() - 1 {
                s = syntax::pieces(&self.text.as_str()[self.text.row(i)], &self.language, s).1;
                if i + 1 >= first + now && self.states[i + 1] == s {
                    break;
                }
                self.states[i + 1] = s;
            }
        }
        // What is remembered of the screen doesn't fit any more.
        self.drawn.clear();
        self.top.0 = self.top.0.min(self.text.rows() - 1);
        self.top.1 = self.top.1.min(self.parts(self.top.0).len() - 1);
    }

    /// Replaces a part and puts the cursor behind it.
    pub fn change(&mut self, r: Range<usize>, new: &str, how: How) {
        let Some(e) = &mut self.edit else { return };
        if self.text.as_str()[r.clone()] == *new {
            return self.select(r.end..r.end);
        }
        e.last += 1;
        let rev = e.last;
        let old = self.text.as_str()[r.clone()].to_owned();
        e.remember(Step { at: r.start, old, new: new.to_owned(), before: (self.anchor, self.cursor), revs: (self.rev, rev), kind: how, time: Instant::now() });
        self.rev = rev;
        self.swap(r.clone(), new);
        let end = r.start + new.len();
        self.select(end..end);
    }

    pub fn undo(&mut self) {
        let Some(s) = self.edit.as_mut().and_then(|e| e.undo.pop()) else { return };
        self.swap(s.at..s.at + s.new.len(), &s.old);
        self.rev = s.revs.0;
        self.select(s.before.0..s.before.1);
        self.edit.as_mut().unwrap().redo.push(s);
    }

    pub fn redo(&mut self) {
        let Some(s) = self.edit.as_mut().and_then(|e| e.redo.pop()) else { return };
        self.swap(s.at..s.at + s.old.len(), &s.new);
        self.rev = s.revs.1;
        let end = s.at + s.new.len();
        self.select(end..end);
        self.edit.as_mut().unwrap().undo.push(s);
    }

    pub fn insert(&mut self, new: &str) {
        let one = new.chars().count() == 1 && self.selection().is_empty();
        self.change(self.selection(), new, if one { How::Typed } else { How::Once });
    }

    /// Deletes what is selected, otherwise up to `to`.
    pub fn erase(&mut self, to: usize) {
        let s = self.selection();
        let (r, how) = if s.is_empty() { (to.min(self.cursor)..to.max(self.cursor), How::Erased) } else { (s, How::Once) };
        if !r.is_empty() {
            self.change(r, "", how);
        }
    }

    /// Where the line around a place begins.
    pub fn line_start(&self, at: usize) -> usize {
        self.text.as_str()[..at].rfind('\n').map_or(0, |i| i + 1)
    }

    /// A new line begins where the last one did.
    pub fn enter(&mut self) {
        let at = self.selection().start;
        let line = &self.text.as_str()[self.line_start(at)..at];
        let blank = &line[..line.len() - line.trim_start_matches([' ', '\t']).len()];
        let new = format!("\n{blank}");
        self.change(self.selection(), &new, How::Once);
    }

    /// Tab: moves the selected lines, or puts in what the file uses.
    pub fn indent(&mut self, back: bool) {
        let Some(tab) = self.edit.as_ref().map(|e| e.tab.clone()) else { return };
        let s = self.selection();
        let many = self.text.as_str()[s.clone()].contains('\n');
        if !back && !many {
            return self.change(s, &tab, How::Once);
        }
        let from = self.line_start(s.start);
        // A line whose beginning is just touched doesn't count.
        let last = if many && s.end == self.line_start(s.end) { self.text.before(s.end) } else { s.end };
        let to = memchr::memchr(b'\n', &self.text.as_str().as_bytes()[last..]).map_or(self.text.as_str().len(), |i| last + i);
        let old = &self.text.as_str()[from..to];
        let line = |l: &str| match back {
            false if l.trim().is_empty() => l.to_owned(),
            false => format!("{tab}{l}"),
            true => match l.strip_prefix('\t') {
                Some(l) => l.to_owned(),
                None => l[l.bytes().take(if tab == "\t" { 4 } else { tab.len() }).take_while(|b| *b == b' ').count()..].to_owned(),
            },
        };
        let new = old.split('\n').map(line).collect::<Vec<_>>().join("\n");
        if new == old {
            return;
        }
        // Without a selection the cursor stays at its character.
        let keep = self.text.as_str().len() - self.cursor;
        self.change(from..to, &new, How::Once);
        if many {
            (self.anchor, self.cursor) = (from, from + new.len());
        } else {
            let at = (self.text.as_str().len() - keep).max(from);
            (self.anchor, self.cursor) = (at, at);
        }
    }
}

/// What the file already uses, otherwise what is common for its kind.
pub fn tab(path: &str, text: &str) -> String {
    let name = crate::files::split(path).1.to_lowercase();
    if name == "makefile" || name.ends_with(".mk") || name.ends_with(".go") {
        return "\t".into();
    }
    let blank = |l: &str| l.len() - l.trim_start_matches(' ').len();
    let (mut tabs, mut least, mut spaces) = (0, usize::MAX, 0);
    for l in text.lines().take(2000) {
        match blank(l) {
            _ if l.starts_with('\t') => tabs += 1,
            n @ 2..=8 if l.len() > n => (spaces, least) = (spaces + 1, least.min(n)),
            _ => {}
        }
    }
    let common = if [".yml", ".yaml", ".json", ".html", ".xml", ".js", ".ts", ".css"].iter().any(|e| name.ends_with(e)) { 2 } else { 4 };
    if tabs > spaces { "\t".into() } else { " ".repeat(if spaces > 0 { least } else { common }) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syntax::language;
    use crate::text::Text;

    fn page(name: &str, text: &str) -> Page {
        let mut p = Page::new(Text::new(text.into()), language(name, text));
        p.edit = Some(Edit::new("  ".into()));
        p
    }

    fn typed(p: &mut Page, s: &str) {
        s.chars().for_each(|c| p.insert(&c.to_string()));
    }

    #[test]
    fn words_are_undone_together() {
        let mut p = page("a", "");
        typed(&mut p, "one two");
        p.undo();
        assert_eq!(p.text.as_str(), "one ");
        p.undo();
        assert_eq!((p.text.as_str(), p.changed()), ("", false));
        p.redo();
        p.redo();
        assert_eq!((p.text.as_str(), p.cursor, p.changed()), ("one two", 7, true));
        for _ in 0..3 {
            p.erase(p.text.before(p.cursor));
        }
        p.undo();
        assert_eq!(p.text.as_str(), "one two");
    }

    #[test]
    fn knows_what_is_saved() {
        let mut p = page("a", "");
        typed(&mut p, "ab");
        p.edit.as_mut().unwrap().saved = p.rev;
        typed(&mut p, "c");
        assert!(p.changed());
        p.undo();
        assert_eq!((p.text.as_str(), p.changed()), ("ab", false));
        p.undo();
        assert!(p.changed());
    }

    #[test]
    fn lines_and_indents() {
        let mut p = page("a", "  a\nb\n\nc");
        p.select(3..3);
        p.enter();
        assert_eq!((p.text.as_str(), p.cursor), ("  a\n  \nb\n\nc", 6));
        p.undo();
        p.select(2..6);
        p.indent(false);
        assert_eq!((p.text.as_str(), p.selection()), ("    a\n  b\n\nc", 0..9));
        p.indent(true);
        p.indent(true);
        assert_eq!(p.text.as_str(), "a\nb\n\nc");
        p.select(4..4);
        p.select(3..3);
        p.indent(false);
        assert_eq!((p.text.as_str(), p.cursor), ("a\nb  \n\nc", 5));
        p.indent(true);
        assert_eq!(p.text.as_str(), "a\nb  \n\nc");
    }

    /// After any changes everything is as if the text had just been opened.
    #[test]
    fn rows_and_colors_stay_right() {
        let parts = ["/*", "*/", "\n", "\r\n", "\"", "`", "ж", "ab ", "\\", "//", &"long".repeat(3000), ""];
        let mut p = page("a.js", "let a;\n/* b\n*/\n");
        let begin = p.text.as_str().to_owned();
        let mut seed = 7u32;
        let mut random = |n: usize| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 8) as usize % n
        };
        let check = |p: &Page| {
            let fresh = page("a.js", p.text.as_str());
            assert!(p.text == fresh.text, "rows");
            assert!(p.states == fresh.states, "colors");
        };
        let mut steps = 0;
        for i in 0..600 {
            let n = p.text.as_str().len() + 1;
            let at = |mut x: usize, p: &Page| {
                while !p.text.as_str().is_char_boundary(x) {
                    x -= 1;
                }
                x
            };
            let a = at(random(n), &p);
            let b = if random(3) == 0 { at((a + random(if i % 50 == 0 { n } else { 9 })).min(n - 1), &p).max(a) } else { a };
            p.change(a..b, parts[random(parts.len())], How::Once);
            steps += 1;
            check(&p);
            if random(5) == 0 {
                p.undo();
                check(&p);
                p.redo();
                check(&p);
            }
        }
        for _ in 0..steps {
            p.undo();
        }
        check(&p);
        assert_eq!((p.text.as_str(), p.changed()), (begin.as_str(), false));
    }

    #[test]
    fn indents_like_the_file() {
        assert_eq!(tab("a.yml", "a:\n  b: 1\n"), "  ");
        assert_eq!(tab("a.py", "if x:\n   y\n"), "   ");
        assert_eq!(tab("a.c", "{\n\tx;\n}"), "\t");
        assert_eq!((tab("a.conf", "x").as_str(), tab("Makefile", "").as_str()), ("    ", "\t"));
    }
}
