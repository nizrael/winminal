//! Searching a large text in short steps, so that the window never stops.
use std::ops::Range;
use std::time::{Duration, Instant};

const MOST: usize = 1_000_000;

#[derive(Default)]
pub struct Search {
    what: Vec<char>,
    case: bool,
    /// How far the text has been looked through.
    at: usize,
    pub hits: Vec<(u32, u32)>,
    pub done: bool,
}

fn lower(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

impl Search {
    pub fn new(what: &str, case: bool) -> Self {
        let what: Vec<_> = what.chars().map(|c| if case { c } else { lower(c) }).collect();
        Self { done: what.is_empty(), what, case, ..Default::default() }
    }

    /// There are more places than are remembered.
    pub fn too_many(&self) -> bool {
        self.hits.len() >= MOST
    }

    /// Goes on for about this long.
    pub fn run(&mut self, text: &str, time: Duration) {
        let (begin, b) = (Instant::now(), text.as_bytes());
        let Some(&first) = self.what.first() else { return };
        let lead = |c: char| c.encode_utf8(&mut [0; 4]).as_bytes()[0];
        let other = if self.case { first } else { first.to_uppercase().next().unwrap_or(first) };
        let (one, two) = (lead(first), lead(other));
        while !self.done {
            let end = (self.at + (1 << 18)).min(b.len());
            while let Some(i) = memchr::memchr2(one, two, &b[self.at..end]) {
                let from = self.at + i;
                let mut rest = text[from..].chars();
                self.at = from + 1;
                if self.what.iter().all(|w| rest.next().is_some_and(|c| *w == if self.case { c } else { lower(c) })) {
                    let to = b.len() - rest.as_str().len();
                    self.hits.push((from as u32, to as u32));
                    self.at = to;
                    if to >= end {
                        break;
                    }
                }
            }
            self.at = self.at.max(end);
            self.done = self.at >= b.len() || self.too_many();
            if begin.elapsed() > time {
                break;
            }
        }
    }

    pub fn hit(&self, i: usize) -> Range<usize> {
        self.hits[i].0 as usize..self.hits[i].1 as usize
    }

    /// The first place that begins at `at` or later.
    pub fn from(&self, at: usize) -> usize {
        self.hits.partition_point(|h| (h.0 as usize) < at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(text: &str, what: &str, case: bool) -> Vec<Range<usize>> {
        let mut s = Search::new(what, case);
        while !s.done {
            s.run(text, Duration::ZERO);
        }
        (0..s.hits.len()).map(|i| s.hit(i)).collect()
    }

    #[test]
    fn finds() {
        assert_eq!(all("Порт порт", "порт", false), [0..8, 9..17]);
        assert_eq!(all("Порт порт", "порт", true), [9..17]);
        assert_eq!(all("aaaA", "aa", false), [0..2, 2..4]);
        assert!(all("abc", "", true).is_empty() && all("a", "ab", true).is_empty() && all("", "a", true).is_empty());
    }

    #[test]
    fn finds_across_steps() {
        let step = 1 << 18;
        let text = format!("{}needle{}NEEDLE", "x".repeat(step - 3), "ж".repeat(step));
        assert_eq!(all(&text, "needle", false), [step - 3..step + 3, 3 * step + 3..3 * step + 9]);
        assert_eq!(all(&"e".repeat(step * 2 + 1), "ee", true).len(), step);
    }
}
