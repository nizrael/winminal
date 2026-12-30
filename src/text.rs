//! A text in memory, together with where its rows begin. Only what is on the
//! screen is prepared for drawing, so large files cost little more than their size.
use std::ops::Range;
use unicode_width::UnicodeWidthChar;

/// Lines longer than this go on in another row. Otherwise a file that is one
/// single line would be slow.
const LONG: usize = 8192;
const TAB: usize = 4;

#[derive(Default, PartialEq)]
pub struct Text {
    s: String,
    /// Where each row begins.
    rows: Vec<u32>,
    /// Rows that only go on with the line above.
    split: Vec<u32>,
}

/// One character: its place in bytes and in columns, and how wide it is.
pub struct Cell {
    pub at: usize,
    pub c: char,
    pub col: usize,
    pub width: usize,
}

pub fn cells(s: &str) -> impl Iterator<Item = Cell> {
    let mut col = 0;
    s.char_indices().map(move |(at, c)| {
        let width = match c {
            '\t' => TAB - col % TAB,
            ' '..='~' => 1,
            // Anything that can't be seen gets a dot.
            _ => c.width().unwrap_or(1),
        };
        col += width;
        Cell { at, c, col: col - width, width }
    })
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl Text {
    pub fn new(s: String) -> Self {
        let mut t = Self { rows: vec![0], split: vec![], s };
        let (rows, split) = t.cut(0, t.s.len(), 1);
        t.rows.extend(rows);
        t.rows.shrink_to_fit();
        t.split = split;
        t
    }

    /// Where rows begin behind `from`, and which of them only go on with a line.
    /// The first of them gets the number `n`.
    fn cut(&self, mut from: usize, to: usize, n: usize) -> (Vec<u32>, Vec<u32>) {
        let (mut rows, mut split, base) = (vec![], vec![], from);
        for end in memchr::memchr_iter(b'\n', &self.s.as_bytes()[from..to]).map(|i| Some(base + i)).chain([None]) {
            let stop = end.unwrap_or(to);
            while stop - from > LONG {
                from += LONG;
                while !self.s.is_char_boundary(from) {
                    from -= 1;
                }
                split.push((n + rows.len()) as u32);
                rows.push(from as u32);
            }
            if end.is_some() {
                from = stop + 1;
                rows.push(from as u32);
            }
        }
        (rows, split)
    }

    /// Replaces a part. Returns the first row concerned, and how many rows there
    /// were in its place before and are now.
    pub fn replace(&mut self, r: Range<usize>, new: &str) -> (usize, usize, usize) {
        let mut first = self.row_of(r.start);
        while !self.line(first).1 {
            first -= 1;
        }
        let mut next = self.row_of(r.end) + 1;
        while next < self.rows.len() && !self.line(next).1 {
            next += 1;
        }
        let grow = new.len() as i64 - r.len() as i64;
        let moved = |v: u32, by: i64| (v as i64 + by) as u32;
        let more = next < self.rows.len();
        let end = self.rows.get(next).map_or(self.s.len(), |e| *e as usize);
        self.s.replace_range(r, new);
        let end = (end as i64 + grow) as usize;
        let start = self.rows[first] as usize;
        // The line end belongs to the last row, not to a new one.
        let (rows, split) = self.cut(start, end - usize::from(more), first + 1);
        let now = rows.len() + 1;
        self.rows[next..].iter_mut().for_each(|v| *v = moved(*v, grow));
        self.rows.splice(first + 1..next, rows);
        let (a, b) = (self.split.partition_point(|s| (*s as usize) <= first), self.split.partition_point(|s| (*s as usize) < next));
        let shift = now as i64 - (next - first) as i64;
        self.split[b..].iter_mut().for_each(|v| *v = moved(*v, shift));
        self.split.splice(a..b, split);
        (first, next - first, now)
    }

    pub fn as_str(&self) -> &str {
        &self.s
    }

    pub fn rows(&self) -> usize {
        self.rows.len()
    }

    /// Lines of the file, without the empty one after the last line end.
    pub fn lines(&self) -> usize {
        self.rows.len() - self.split.len() - usize::from(self.s.is_empty() || self.s.ends_with('\n'))
    }

    /// The row without its line end.
    pub fn row(&self, i: usize) -> Range<usize> {
        let from = self.rows[i] as usize;
        let to = self.rows.get(i + 1).map_or(self.s.len(), |n| *n as usize);
        let s = &self.s[from..to];
        let s = s.strip_suffix('\n').map_or(s, |s| s.strip_suffix('\r').unwrap_or(s));
        from..from + s.len()
    }

    pub fn row_of(&self, at: usize) -> usize {
        self.rows.partition_point(|r| *r as usize <= at) - 1
    }

    /// The number of the line, counted from 0, and whether it begins in this row.
    pub fn line(&self, row: usize) -> (usize, bool) {
        let before = self.split.partition_point(|s| *s as usize <= row);
        (row - before, before == 0 || self.split[before - 1] as usize != row)
    }

    /// The parts of a row that are shown below each other. No width: just one.
    pub fn wrap(&self, row: usize, width: Option<usize>) -> Vec<Range<usize>> {
        let all = self.row(row);
        let Some(width) = width else { return vec![all] };
        let (mut out, mut from) = (vec![], all.start);
        // Surely fits.
        while all.end - from > width.min(LONG) || self.s[from..all.end].contains('\t') {
            let (mut gap, mut cut) = (0, None);
            for c in cells(&self.s[from..all.end]) {
                if c.col + c.width > width && c.at > 0 && c.c != ' ' {
                    cut = Some(if gap > 0 { gap } else { c.at });
                    break;
                }
                if c.c == ' ' || c.c == '\t' {
                    gap = c.at + 1;
                }
            }
            let Some(cut) = cut else { break };
            out.push(from..from + cut);
            from += cut;
        }
        out.push(from..all.end);
        out
    }

    /// The place in `part` that is nearest to a column.
    pub fn at(&self, part: Range<usize>, col: f32) -> usize {
        cells(&self.s[part.clone()]).find(|c| c.width > 0 && c.col as f32 + c.width as f32 / 2.0 > col).map_or(part.end, |c| part.start + c.at)
    }

    pub fn column(&self, part: Range<usize>, at: usize) -> usize {
        cells(&self.s[part.start..at.clamp(part.start, part.end)]).last().map_or(0, |c| c.col + c.width)
    }

    pub fn before(&self, at: usize) -> usize {
        match self.s[..at].chars().next_back() {
            Some('\n') if self.s[..at].ends_with("\r\n") => at - 2,
            c => at - c.map_or(0, char::len_utf8),
        }
    }

    pub fn after(&self, at: usize) -> usize {
        if self.s[at..].starts_with("\r\n") { at + 2 } else { at + self.s[at..].chars().next().map_or(0, char::len_utf8) }
    }

    pub fn word_before(&self, at: usize) -> usize {
        let s = self.s[..at].trim_end_matches(|c| !is_word(c));
        s.trim_end_matches(is_word).len()
    }

    pub fn word_after(&self, at: usize) -> usize {
        let s = self.s[at..].trim_start_matches(is_word);
        self.s.len() - s.trim_start_matches(|c| !is_word(c)).len()
    }

    /// The word around a place, or the single character there.
    pub fn word(&self, at: usize) -> Range<usize> {
        let row = self.row(self.row_of(at));
        let at = at.clamp(row.start, row.end);
        let start = row.start + self.s[row.start..at].trim_end_matches(is_word).len();
        let end = row.end - self.s[at..row.end].trim_start_matches(is_word).len();
        if start < end || at == row.end { start..end } else { at..self.after(at) }
    }
}

/// Bytes of any file as a text to look at.
pub struct Decoded {
    pub text: String,
    pub name: &'static str,
    /// Nothing got lost, so it could be edited as well.
    pub exact: bool,
}

pub fn decode(mut data: Vec<u8>) -> Decoded {
    let (utf8, wide) = (data.starts_with(b"\xef\xbb\xbf"), data.starts_with(b"\xff\xfe") || data.starts_with(b"\xfe\xff"));
    if wide {
        let little = data[0] == 0xff;
        let units = data[2..].as_chunks::<2>().0.iter().map(|b| if little { u16::from_le_bytes(*b) } else { u16::from_be_bytes(*b) });
        return Decoded { text: char::decode_utf16(units).map(|c| c.unwrap_or('\u{fffd}')).collect(), name: "UTF-16", exact: false };
    }
    if memchr::memchr(0, &data).is_some() {
        // Without taking more memory; the readable parts can still be found.
        data.iter_mut().filter(|b| !matches!(b, b'\n' | b'\t' | b' '..=b'~')).for_each(|b| *b = b'.');
        return Decoded { text: String::from_utf8(data).unwrap_or_default(), name: "not a text file", exact: false };
    }
    if utf8 {
        data.drain(..3);
    }
    match String::from_utf8(data) {
        Ok(text) => Decoded { text, name: if utf8 { "UTF-8 with BOM" } else { "UTF-8" }, exact: true },
        Err(e) => {
            let data = e.into_bytes();
            // A log with a few broken places, or another encoding?
            let (mut good, mut bad) = (0, 0);
            for c in data.utf8_chunks() {
                good += c.valid().chars().filter(|c| !c.is_ascii()).count();
                bad += usize::from(!c.invalid().is_empty());
            }
            if good >= bad {
                return Decoded { text: String::from_utf8_lossy(&data).into_owned(), name: "UTF-8 with errors", exact: false };
            }
            Decoded { text: ansi(&data), name: if cfg!(windows) { "Windows encoding" } else { "Latin-1" }, exact: false }
        }
    }
}

/// The encoding that old programs use on this computer.
#[cfg(windows)]
fn ansi(data: &[u8]) -> String {
    use windows_sys::Win32::Globalization::{CP_ACP, MultiByteToWideChar};
    let mut out = String::with_capacity(data.len() * 2);
    let mut rest = data;
    while !rest.is_empty() {
        // In pieces that end with a line, for encodings with two bytes.
        let n = rest.len().min(1 << 20);
        let n = if n < rest.len() { memchr::memrchr(b'\n', &rest[..n]).map_or(n, |i| i + 1) } else { n };
        let mut wide = vec![0u16; n];
        let len = unsafe { MultiByteToWideChar(CP_ACP, 0, rest.as_ptr(), n as i32, wide.as_mut_ptr(), wide.len() as i32) };
        out.extend(char::decode_utf16(wide[..len.max(0) as usize].iter().copied()).map(|c| c.unwrap_or('\u{fffd}')));
        rest = &rest[n..];
    }
    out
}

#[cfg(not(windows))]
fn ansi(data: &[u8]) -> String {
    data.iter().map(|b| *b as char).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_and_lines() {
        let t = Text::new("a\r\nжук\n\nb".into());
        assert_eq!((0..t.rows()).map(|i| &t.as_str()[t.row(i)]).collect::<Vec<_>>(), ["a", "жук", "", "b"]);
        assert_eq!((t.lines(), t.row_of(0), t.row_of(2), t.row_of(3), t.row_of(12)), (4, 0, 0, 1, 3));
        assert_eq!((Text::new(String::new()).lines(), Text::new("a\n".into()).lines(), Text::new("a\n".into()).rows()), (0, 1, 2));
        assert_eq!((t.after(1), t.before(3), t.after(3)), (3, 1, 5));
    }

    #[test]
    fn long_lines_are_split() {
        let t = Text::new(format!("x\n{}\ny", "ж".repeat(10_000)));
        assert_eq!((t.rows(), t.lines()), (5, 3));
        assert_eq!((t.line(1), t.line(2), t.line(3), t.line(4)), ((1, true), (1, false), (1, false), (2, true)));
        assert_eq!((1..4).map(|i| t.row(i).len()).sum::<usize>(), 20_000);
    }

    #[test]
    fn wraps_at_words() {
        let t = Text::new("one two three\nabcdefghij\n\ta b\nшесть слов".into());
        let w = |r, n| t.wrap(r, Some(n)).into_iter().map(|p| &t.as_str()[p]).collect::<Vec<_>>();
        assert_eq!(w(0, 8), ["one two ", "three"]);
        assert_eq!(w(1, 4), ["abcd", "efgh", "ij"]);
        assert_eq!(w(2, 5), ["\ta ", "b"]);
        assert_eq!(w(3, 6), ["шесть ", "слов"]);
        assert_eq!((w(3, 80), w(2, 1).concat()), (vec!["шесть слов"], "\ta b".into()));
    }

    #[test]
    fn columns() {
        let t = Text::new("a\tb日本c".into());
        let all = t.row(0);
        assert_eq!((t.column(all.clone(), 2), t.column(all.clone(), 3), t.column(all.clone(), 6), t.column(all.clone(), 99)), (4, 5, 7, 10));
        assert_eq!((t.at(all.clone(), 0.4), t.at(all.clone(), 4.2), t.at(all.clone(), 6.2), t.at(all.clone(), 50.0)), (0, 2, 6, 10));
    }

    #[test]
    fn words() {
        let t = Text::new("ab  cd_1, e\n".into());
        assert_eq!((t.word(5), t.word(2), t.word(8), t.word(11)), (4..8, 0..2, 4..8, 10..11));
        assert_eq!((t.word_after(0), t.word_after(4), t.word_before(8), t.word_before(4)), (4, 10, 4, 0));
    }

    #[test]
    fn any_bytes_become_text() {
        let d = |b: &[u8]| { let d = decode(b.to_vec()); (d.text, d.exact) };
        assert_eq!(d("\u{feff}ж".as_bytes()), ("ж".into(), true));
        assert_eq!(d(b"\xff\xfea\0\x36\x04"), ("aж".into(), false));
        assert_eq!(d(b"ELF\0\xff\n"), ("ELF..\n".into(), false));
        assert_eq!(d(b"\xd0\xb6\xd0\xb6 \xff"), ("жж \u{fffd}".into(), false));
        assert_eq!(d(b"caf\xe9").0.chars().count(), 4);
        assert_eq!(d(b""), (String::new(), true));
    }
}
