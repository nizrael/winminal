//! Shows a file without changing it, also a large one or one that isn't text.
use crate::encoding::{self, Encoding};
use crate::files::Disk;
use crate::find::Find;
use crate::look::pal;
use crate::page::{Page, Style};
use crate::session::Wake;
use crate::syntax;
use crate::text::Text;
use eframe::egui::{self, Key, Modifiers, RichText};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use tokio::io::AsyncReadExt;

const LIMIT: u64 = 100 << 20;

struct Loaded {
    page: Page,
    encoding: Option<Encoding>,
    name: String,
    exact: bool,
}

pub enum Done {
    Close,
    /// Go on in the editor at this line.
    Edit(usize, Option<Encoding>),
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
    pub fn open(rt: &tokio::runtime::Handle, wake: Wake, disk: Disk, path: String, line: usize, chosen: Option<Encoding>) -> Self {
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
                    let d = encoding::decode(data, chosen);
                    let language = if d.encoding.is_none() { Default::default() } else { syntax::language(&name, &d.text) };
                    let (name, encoding, exact) = (d.name(), d.encoding, d.exact);
                    let mut page = Page::new(Text::new(d.text), language);
                    page.go_to_line(line);
                    Loaded { page, encoding, name, exact }
                }).await?)
            };
            let r = read.await.map_err(|e| e.to_string());
            *re.lock().unwrap() = Some(r);
            wake();
        });
        Self { disk, path, loading, progress, result, file: None, problem: None, find: None, wrap: false }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, rt: &tokio::runtime::Handle, wake: &Wake, style: &Style, keys: bool) -> Option<Done> {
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
        if let (Some(find), Some(file)) = (&mut self.find, &mut self.file)
            && find.show(ui, &mut file.page, keys)
        {
            self.find = None;
            file.page.focus = true;
        }
        ui.add_space(2.0);
        let id = egui::Id::unique(("viewer", Arc::as_ptr(&self.result) as usize));
        if let Some(f) = &mut self.file {
            let area = egui::Rect::from_min_max(ui.cursor().min, ui.max_rect().max - egui::vec2(0.0, 20.0));
            f.page.wrap = self.wrap;
            f.page.show(ui, id, area, style, keys, self.find.as_ref().map(|f| &f.search));
            ui.advance_cursor_after_rect(area);
            let (n, bytes) = (f.page.text.lines(), f.page.selection().len());
            let mut foot = format!("{n} line{}", if n == 1 { "" } else { "s" });
            if bytes > 0 {
                let chars = f.page.text.as_str()[f.page.selection()].chars().take(1_000_000).count();
                foot += &if chars < 1_000_000 { format!("   ·   {chars} selected") } else { "   ·   more than a million selected".into() };
            }
            let mut other = None;
            ui.horizontal(|ui| {
                ui.label(RichText::new(foot).color(pal().muted).size(12.0));
                encoding::button(ui, &f.name, "Read the file in another encoding", |ui| other = encoding::choose(ui, f.encoding));
            });
            let row = if f.page.sees(f.page.cursor) { f.page.text.row_of(f.page.cursor) } else { f.page.top() };
            let line = f.page.text.line(row).0;
            if other.is_some() {
                let new = Self::open(rt, wake.clone(), self.disk.clone(), self.path.clone(), line, other);
                let old = std::mem::replace(self, new);
                self.wrap = old.wrap;
            } else if edit && self.progress.0.load(Relaxed) > crate::editor::LIMIT {
                self.problem = Some("The file is too large for the editor, up to 20 MB is possible".into());
            } else if edit && !f.exact {
                self.problem = Some(if f.encoding.is_none() { "This is not a text file, so it can't be edited" } else { "Some bytes of this file don't fit its encoding and would get lost, so it can't be edited. Another encoding may fit (below)" }.into());
            } else if edit {
                return Some(Done::Edit(line, f.encoding));
            }
        } else if self.problem.is_none() {
            let (now, all) = (self.progress.0.load(Relaxed), self.progress.1.load(Relaxed));
            let text = if all > 1 << 20 { format!("Loading… {} %", (now * 100 / all).min(100)) } else { "Loading…".into() };
            ui.label(RichText::new(text).color(pal().muted));
        }
        leave.then_some(Done::Close)
    }
}
