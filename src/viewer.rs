//! Shows a file without changing it, also a large one or one that isn't text.
use crate::files::Disk;
use crate::look::pal;
use crate::page::{Page, Style};
use crate::search::Search;
use crate::session::Wake;
use crate::syntax;
use crate::text::{self, Text};
use eframe::egui::{self, Key, Margin, Modifiers, RichText};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncReadExt;

const LIMIT: u64 = 100 << 20;

struct Loaded {
    page: Page,
    encoding: &'static str,
    exact: bool,
}

pub enum Done {
    Close,
    /// Go on in the editor at this line.
    Edit(usize),
}

pub struct Viewer {
    pub disk: Disk,
    pub path: String,
    loading: tokio::task::JoinHandle<()>,
    /// Bytes read so far, and all of them.
    progress: Arc<(AtomicU64, AtomicU64)>,
    result: Arc<Mutex<Option<Result<Loaded, String>>>>,
    file: Option<Loaded>,
    problem: Option<String>,
    find: Option<Find>,
    wrap: bool,
}

#[derive(Default)]
struct Find {
    what: String,
    case: bool,
    focus: bool,
    search: Search,
    /// Go to the first place behind this one as soon as it is known.
    seek: Option<usize>,
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.loading.abort();
        if self.file.take().is_some_and(|f| f.page.text.as_str().len() > 1_000_000) {
            // Whatever is still needed comes back by itself.
            crate::look::release_memory();
        }
    }
}

impl Viewer {
    pub fn open(rt: &tokio::runtime::Handle, wake: Wake, disk: Disk, path: String) -> Self {
        let (progress, result): (Arc<(AtomicU64, AtomicU64)>, Arc<Mutex<_>>) = Default::default();
        let (d, p, pr, re) = (disk.clone(), path.clone(), progress.clone(), result.clone());
        let loading = rt.spawn(async move {
            let read = async {
                let size = match d.meta(&p).await? {
                    None => return Err("there is no such file".into()),
                    Some(m) if m.dir => return Err("this is a folder".into()),
                    Some(m) if !m.file => return Err("this is not a normal file".into()),
                    Some(m) if m.size > LIMIT => return Err(format!("the file is too large to show ({:.0} MB, up to 100 MB is possible)", m.size as f64 / 1_048_576.0).into()),
                    Some(m) => m.size,
                };
                pr.1.store(size, Relaxed);
                let mut data = Vec::with_capacity(size as usize + 1);
                let mut from = d.reader(&p).await?.take(LIMIT + 1);
                let mut shown = 0;
                while from.read_buf(&mut data).await? > 0 {
                    pr.0.store(data.len() as u64, Relaxed);
                    if data.len() - shown > 1 << 20 {
                        shown = data.len();
                        wake();
                    }
                }
                if data.len() as u64 > LIMIT {
                    return Err("the file is too large to show".into());
                }
                let name = crate::files::split(&p).1.to_owned();
                Ok::<_, crate::ssh::Error>(tokio::task::spawn_blocking(move || {
                    let d = text::decode(data);
                    let language = if d.name == "not a text file" { Default::default() } else { syntax::language(&name, &d.text) };
                    Loaded { page: Page::new(Text::new(d.text), language), encoding: d.name, exact: d.exact }
                }).await?)
            };
            let r = read.await.map_err(|e| e.to_string());
            *re.lock().unwrap() = Some(r);
            wake();
        });
        Self { disk, path, loading, progress, result, file: None, problem: None, find: None, wrap: false }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, style: &Style, keys: bool) -> Option<Done> {
        match self.result.lock().unwrap().take() {
            Some(Ok(f)) => self.file = Some(f),
            Some(Err(e)) => self.problem = Some(e),
            None => {}
        }
        let (mut leave, mut edit) = (false, false);
        if keys {
            ui.input_mut(|i| {
                if self.file.is_some() && (i.consume_key(Modifiers::CTRL, Key::F) || i.consume_key(Modifiers::NONE, Key::F7)) {
                    self.find.get_or_insert_default().focus = true;
                }
                if i.consume_key(Modifiers::NONE, Key::Escape) {
                    match (self.find.take(), &mut self.file) {
                        (Some(_), Some(f)) => f.page.focus = true,
                        _ => leave = true,
                    }
                }
                edit = i.consume_key(Modifiers::NONE, Key::F4);
                // With the search open F3 goes to the next place.
                leave |= i.consume_key(Modifiers::NONE, Key::F10) || self.find.is_none() && i.consume_key(Modifiers::NONE, Key::F3);
            });
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.set_min_height(30.0);
            ui.label(RichText::new(crate::files::split(&self.path).1).size(16.0).strong()).on_hover_text(&self.path);
            ui.label(RichText::new("view only").color(pal().muted));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                leave |= ui.button("Close").on_hover_text("Esc, F3").clicked();
                edit |= ui.add_enabled(self.file.is_some(), egui::Button::new("Edit")).on_hover_text("F4").clicked();
                if ui.add_enabled(self.file.is_some(), egui::Button::new("Find")).on_hover_text("Ctrl+F").clicked() {
                    self.find.get_or_insert_default().focus = true;
                }
                if ui.selectable_label(self.wrap, "Wrap lines").clicked() {
                    self.wrap = !self.wrap;
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new(&self.path).color(pal().muted)).truncate());
                });
            });
        });
        if let Some(p) = &self.problem {
            ui.colored_label(pal().danger, p);
        }
        self.find_bar(ui, keys);
        ui.add_space(2.0);
        let id = egui::Id::unique(("viewer", Arc::as_ptr(&self.result) as usize));
        if let Some(f) = &mut self.file {
            let area = egui::Rect::from_min_max(ui.cursor().min, ui.max_rect().max - egui::vec2(0.0, 20.0));
            f.page.wrap = self.wrap;
            f.page.show(ui, id, area, style, keys, self.find.as_ref().map(|f| &f.search));
            ui.advance_cursor_after_rect(area);
            let (n, bytes) = (f.page.text.lines(), f.page.selection().len());
            let mut foot = format!("{n} line{}   ·   {}", if n == 1 { "" } else { "s" }, f.encoding);
            if bytes > 0 {
                let chars = f.page.text.as_str()[f.page.selection()].chars().take(1_000_000).count();
                foot += &if chars < 1_000_000 { format!("   ·   {chars} selected") } else { "   ·   more than a million selected".into() };
            }
            ui.label(RichText::new(foot).color(pal().muted).size(12.0));
            if edit && !f.exact {
                self.problem = Some(format!("The editor is only for UTF-8 text; this file is {}", if f.encoding == "not a text file" { "not text" } else { f.encoding }));
            } else if edit && f.page.text.as_str().len() as u64 > crate::editor::LIMIT {
                self.problem = Some("The file is too large for the editor, up to 1 MB is possible".into());
            } else if edit {
                let row = if f.page.sees(f.page.cursor) { f.page.text.row_of(f.page.cursor) } else { f.page.top() };
                return Some(Done::Edit(f.page.text.line(row).0));
            }
        } else if self.problem.is_none() {
            let (now, all) = (self.progress.0.load(Relaxed), self.progress.1.load(Relaxed));
            let text = if all > 1 << 20 { format!("Loading… {} %", (now * 100 / all).min(100)) } else { "Loading…".into() };
            ui.label(RichText::new(text).color(pal().muted));
        }
        leave.then_some(Done::Close)
    }

    fn find_bar(&mut self, ui: &mut egui::Ui, keys: bool) {
        let (Some(f), Some(file)) = (&mut self.find, &mut self.file) else { return };
        let page = &mut file.page;
        let (mut step, mut close, mut anew) = (0i32, false, false);
        ui.horizontal(|ui| {
            let what = ui.add(egui::TextEdit::singleline(&mut f.what).hint_text("Find").desired_width(200.0).margin(Margin::symmetric(8, 5)));
            if std::mem::take(&mut f.focus) {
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
            anew |= ui.checkbox(&mut f.case, "Aa").on_hover_text("Upper and lower case matter").changed();
            close = ui.button("×").clicked();
            if anew {
                f.search = Search::new(&f.what, f.case);
                // Stay at the current place while it still fits.
                f.seek = Some(page.selection().start);
            }
            if !f.search.done {
                f.search.run(page.text.as_str(), Duration::from_millis(8));
                ui.ctx().request_repaint();
            }
            let s = &f.search;
            if !f.what.is_empty() {
                let i = s.from(page.selection().start);
                let n = format!("{}{}", s.hits.len(), if s.too_many() { "+" } else { "" });
                let text = match i {
                    _ if !s.done => format!("searching… {n}"),
                    _ if s.hits.is_empty() => "nothing found".into(),
                    i if i < s.hits.len() && s.hit(i) == page.selection() => format!("{} of {n}", i + 1),
                    _ => format!("{n} found"),
                };
                ui.label(RichText::new(text).color(pal().muted));
            }
        });
        let s = &f.search;
        let (n, now) = (s.hits.len(), page.selection());
        let mut to = None;
        if let Some(at) = f.seek {
            let i = s.from(at);
            if i < n || s.done {
                f.seek = None;
                to = (n > 0).then(|| if i < n { i } else { 0 });
            }
        }
        if step != 0 && n > 0 {
            f.seek = None;
            let i = s.from(now.start + usize::from(step > 0 && !now.is_empty()));
            to = Some(match step {
                1 if i < n => i,
                1 => 0,
                _ if i > 0 => i - 1,
                _ => n - 1,
            });
        }
        if let Some(i) = to {
            page.select(s.hit(i));
        }
        if close {
            self.find = None;
            page.focus = true;
        }
    }
}
