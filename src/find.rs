//! The bar for searching in a page, and for replacing when it can be edited.
use crate::edit::How;
use crate::look::pal;
use crate::page::Page;
use crate::search::Search;
use eframe::egui::{self, Key, Margin, Modifiers, RichText};
use std::time::Duration;

#[derive(Default)]
pub struct Find {
    what: String,
    with: String,
    case: bool,
    pub focus: bool,
    pub search: Search,
    /// The text that `search` is for.
    rev: u64,
    /// Go to the first place behind this one as soon as it is known.
    seek: Option<usize>,
}

fn field<'a>(v: &'a mut String, hint: &'static str) -> egui::TextEdit<'a> {
    egui::TextEdit::singleline(v).hint_text(hint).desired_width(200.0).margin(Margin::symmetric(8, 5))
}

impl Find {
    /// Shows the bar; true when it has to be closed.
    pub fn show(&mut self, ui: &mut egui::Ui, page: &mut Page, keys: bool) -> bool {
        let (mut step, mut close, mut one, mut all, mut anew) = (0i32, false, false, false, false);
        ui.horizontal(|ui| {
            let what = ui.add(field(&mut self.what, "Find"));
            if std::mem::take(&mut self.focus) {
                what.request_focus();
            }
            if what.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                step = if ui.input(|i| i.modifiers.shift) { -1 } else { 1 };
                what.request_focus();
            }
            anew |= what.changed();
            if ui.button("Previous").on_hover_text("Shift+Enter").clicked() {
                step = -1;
            }
            if ui.button("Next").on_hover_text("Enter, F3").clicked() || keys && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F3)) {
                step = 1;
            }
            anew |= ui.checkbox(&mut self.case, "Aa").on_hover_text("Upper and lower case matter").changed();
            if page.edit.is_some() {
                ui.add(field(&mut self.with, "Replace with"));
                one = ui.button("Replace").clicked();
                all = ui.button("All").on_hover_text("Replace everywhere").clicked();
            }
            close = ui.button("×").clicked();
            if anew {
                // Stay at the current place while it still fits.
                self.seek = Some(page.selection().start);
            }
            if anew || self.rev != page.rev {
                (self.search, self.rev) = (Search::new(&self.what, self.case), page.rev);
            }
            if !self.search.done {
                self.search.run(page.text.as_str(), Duration::from_millis(8));
                ui.ctx().request_repaint();
            }
            let s = &self.search;
            if !self.what.is_empty() {
                let n = format!("{}{}", s.hits.len(), if s.too_many() { "+" } else { "" });
                let text = match self.here(page) {
                    _ if !s.done => format!("searching… {n}"),
                    _ if s.hits.is_empty() => "nothing found".into(),
                    Some(i) => format!("{} of {n}", i + 1),
                    None => format!("{n} found"),
                };
                ui.label(RichText::new(text).color(pal().muted));
            }
        });
        if all {
            self.replace_all(page);
        } else if one && self.here(page).is_some() {
            page.change(page.selection(), &self.with, How::Once);
            // On to the next one, as soon as the text has been searched again.
            self.seek = Some(page.cursor);
        } else if one {
            step = 1;
        }
        let s = &self.search;
        let (n, now) = (s.hits.len(), page.selection());
        let mut to = None;
        if self.rev != page.rev {
            ui.ctx().request_repaint();
        } else if step != 0 && n > 0 {
            self.seek = None;
            let i = s.from(now.start + usize::from(step > 0 && !now.is_empty()));
            to = Some(match step {
                1 if i < n => i,
                1 => 0,
                _ if i > 0 => i - 1,
                _ => n - 1,
            });
        } else if let Some(at) = self.seek {
            let i = s.from(at);
            if i < n || s.done {
                self.seek = None;
                to = (n > 0).then(|| if i < n { i } else { 0 });
            }
        }
        if let Some(i) = to {
            page.select(s.hit(i));
        }
        close
    }

    /// The place that is selected now, if it is one of those found.
    fn here(&self, page: &Page) -> Option<usize> {
        let i = self.search.from(page.selection().start);
        (self.rev == page.rev && i < self.search.hits.len() && self.search.hit(i) == page.selection()).then_some(i)
    }

    /// In one step, so that it can be undone at once.
    fn replace_all(&mut self, page: &mut Page) {
        if self.rev != page.rev {
            return;
        }
        let text = page.text.as_str();
        while !self.search.done {
            self.search.run(text, Duration::from_secs(1));
        }
        let n = self.search.hits.len();
        if n == 0 {
            return;
        }
        let (from, to) = (self.search.hit(0).start, self.search.hit(n - 1).end);
        let (mut new, mut last) = (String::with_capacity(to - from), from);
        for i in 0..n {
            let h = self.search.hit(i);
            new += &text[last..h.start];
            new += &self.with;
            last = h.end;
        }
        page.change(from..to, &new, How::Once);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::Edit;
    use crate::text::Text;

    #[test]
    fn replaces_everywhere_in_one_step() {
        let mut p = Page::new(Text::new("Порт 1, порт 2\nport".into()), Default::default());
        p.edit = Some(Edit::new("\t".into()));
        let mut f = Find { what: "порт".into(), with: "p".into(), search: Search::new("порт", false), ..Default::default() };
        f.replace_all(&mut p);
        assert_eq!(p.text.as_str(), "p 1, p 2\nport");
        // The places found before don't fit any more.
        f.replace_all(&mut p);
        p.undo();
        assert_eq!((p.text.as_str(), p.changed()), ("Порт 1, порт 2\nport", false));
    }
}
