//! Text editor for one file of this computer or of a server.
use crate::edit::{self, Edit};
use crate::files::Disk;
use crate::find::Find;
use crate::look::{Look, pal, primary, secondary};
use crate::page::{Page, Style};
use crate::session::Wake;
use crate::syntax;
use crate::text::Text;
use eframe::egui::{self, Key, Modifiers, RichText};
use std::sync::{Arc, Mutex};

/// Every change moves what is behind it, so typing would get slow in larger files.
pub const LIMIT: u64 = 20 << 20;

/// How the bytes of a file and the text in the editor belong together.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Shape {
    bom: bool,
    /// All lines end the way Windows does it.
    crlf: bool,
}

fn decode(mut data: Vec<u8>) -> Result<(String, Shape), &'static str> {
    let bom = data.starts_with(b"\xef\xbb\xbf");
    if bom {
        data.drain(..3);
    }
    let text = String::from_utf8(data).map_err(|_| "this is not a text file (or not UTF-8). F3 can show it")?;
    if text.contains('\0') {
        return Err("this is not a text file. F3 can show it");
    }
    let n = text.matches('\n').count();
    // With mixed ends nothing is touched, so that only real changes are saved.
    let crlf = n > 0 && text.matches("\r\n").count() == n;
    Ok((if crlf { text.replace("\r\n", "\n") } else { text }, Shape { bom, crlf }))
}

fn encode(text: &str, s: Shape) -> Vec<u8> {
    let mut out = if s.bom { b"\xef\xbb\xbf".to_vec() } else { vec![] };
    if s.crlf { out.extend(text.replace("\r\n", "\n").replace('\n', "\r\n").bytes()) } else { out.extend(text.bytes()) }
    out
}

enum Event {
    Read(Result<(Box<Page>, Shape, Vec<u8>), String>),
    /// Number of the text, and the print of the file.
    Saved(u64, Vec<u8>),
    /// Someone else has changed the file.
    Conflict,
    Failed(String),
}

#[derive(PartialEq)]
enum Ask {
    Leave,
    Conflict,
}

pub struct Editor {
    disk: Disk,
    pub path: String,
    page: Option<Box<Page>>,
    shape: Shape,
    /// The print of the file as it was read or saved last.
    file: Vec<u8>,
    busy: bool,
    /// Close as soon as it is saved.
    leaving: bool,
    problem: Option<String>,
    ask: Option<Ask>,
    events: Arc<Mutex<Vec<Event>>>,
    wrap: bool,
    find: Option<Find>,
}

impl Editor {
    pub fn open(rt: &tokio::runtime::Handle, wake: Wake, disk: Disk, path: String, line: usize) -> Self {
        let events: Arc<Mutex<Vec<Event>>> = Default::default();
        let (d, p, e) = (disk.clone(), path.clone(), events.clone());
        rt.spawn(async move {
            let read = async {
                match d.meta(&p).await? {
                    None => return Err("there is no such file".into()),
                    Some(m) if m.dir => return Err("this is a folder".into()),
                    Some(m) if !m.file => return Err("this is not a normal file".into()),
                    Some(m) if m.size > LIMIT => return Err(format!("the file is too large for the editor ({:.0} MB, up to 20 MB is possible). F3 can show it", m.size as f64 / 1_048_576.0).into()),
                    Some(_) => {}
                }
                let data = d.read(&p, LIMIT).await?;
                tokio::task::spawn_blocking(move || {
                    let file = print(&data);
                    let (text, shape) = decode(data).map_err(|e| format!("{p}: {e}"))?;
                    let (language, tab) = (syntax::language(&crate::files::split(&p).1, &text), edit::tab(&p, &text));
                    let mut page = Page::new(Text::new(text), language);
                    page.edit = Some(Edit::new(tab));
                    page.go_to_line(line);
                    Ok((Box::new(page), shape, file))
                }).await?
            };
            let r = read.await.map_err(|e: crate::ssh::Error| e.to_string());
            e.lock().unwrap().push(Event::Read(r));
            wake();
        });
        Self {
            disk, path, page: None, shape: Shape::default(), file: vec![], busy: false, leaving: false, problem: None, ask: None, events, wrap: false, find: None,
        }
    }

    /// Whether something would be lost.
    pub fn changed(&self) -> bool {
        self.page.as_ref().is_some_and(|p| p.changed())
    }

    pub fn dialog_open(&self) -> bool {
        self.ask.is_some()
    }

    fn focus(&mut self) {
        if let Some(p) = &mut self.page {
            p.focus = true;
        }
    }

    pub fn close(self) {
        let large = self.page.as_ref().is_some_and(|p| p.text.as_str().len() > 1_000_000);
        drop(self);
        if large {
            // Whatever is still needed comes back by itself.
            crate::look::release_memory();
        }
    }

    fn save(&mut self, rt: &tokio::runtime::Handle, wake: Wake, force: bool) {
        let Some(page) = &self.page else { return };
        if self.busy || !force && !self.changed() {
            return;
        }
        (self.busy, self.problem) = (true, None);
        let (disk, path, old, new, rev, events) = (self.disk.clone(), self.path.clone(), self.file.clone(), encode(page.text.as_str(), self.shape), page.rev, self.events.clone());
        rt.spawn(async move {
            let job = async {
                // A deleted file is simply written again.
                if !force && disk.exists(&path).await? && print(&disk.read(&path, LIMIT * 4).await?) != old {
                    return Ok(Event::Conflict);
                }
                disk.write(&path, &new).await?;
                Ok::<_, crate::ssh::Error>(Event::Saved(rev, print(&new)))
            };
            let e = job.await.unwrap_or_else(|e| Event::Failed(if e.to_string() == "cancelled" { "Not saved".into() } else { e.to_string() }));
            events.lock().unwrap().push(e);
            wake();
        });
    }

    fn take_events(&mut self) {
        for e in std::mem::take(&mut *self.events.lock().unwrap()) {
            self.busy = false;
            match e {
                Event::Read(Err(e)) => self.problem = Some(e),
                Event::Read(Ok((page, shape, file))) => (self.page, self.shape, self.file) = (Some(page), shape, file),
                Event::Saved(rev, file) => {
                    self.file = file;
                    if let Some(e) = self.page.as_mut().and_then(|p| p.edit.as_mut()) {
                        e.saved = rev;
                    }
                    if self.leaving && self.changed() {
                        self.leaving = false;
                    }
                }
                Event::Conflict => self.ask = Some(Ask::Conflict),
                Event::Failed(e) => (self.problem, self.leaving) = (Some(e), false),
            }
        }
    }

    /// Shows the editor; true when it has to be closed.
    pub fn show(&mut self, ui: &mut egui::Ui, look: &Look, rt: &tokio::runtime::Handle, wake: &Wake, style: &Style, keys: bool) -> bool {
        let ctx = ui.ctx().clone();
        self.take_events();
        if self.leaving && !self.busy && !self.changed() {
            return true;
        }
        let (mut save, mut leave) = (false, false);
        if keys && self.ask.is_none() {
            ui.input_mut(|i| {
                save = i.consume_key(Modifiers::CTRL, Key::S) || i.consume_key(Modifiers::NONE, Key::F2);
                if i.consume_key(Modifiers::CTRL, Key::F) || i.consume_key(Modifiers::NONE, Key::F7) || i.consume_key(Modifiers::CTRL, Key::H) {
                    self.find.get_or_insert_default().focus = true;
                }
                if i.consume_key(Modifiers::NONE, Key::Escape) {
                    match self.find.take() {
                        Some(_) => self.focus(),
                        None => leave = true,
                    }
                }
                leave |= i.consume_key(Modifiers::NONE, Key::F10);
            });
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.set_min_height(30.0);
            let (_, name) = crate::files::split(&self.path);
            ui.label(RichText::new(name).size(16.0).strong()).on_hover_text(&self.path);
            if self.changed() {
                ui.label(RichText::new("changed").color(pal().busy));
            } else if self.busy {
                ui.label(RichText::new("saving…").color(pal().muted));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                leave |= ui.button("Close").on_hover_text("Esc").clicked();
                save |= ui.add_enabled(self.changed() && !self.busy, egui::Button::new("Save")).on_hover_text("Ctrl+S").clicked();
                if ui.add_enabled(self.page.is_some(), egui::Button::new("Find")).on_hover_text("Ctrl+F").clicked() {
                    self.find.get_or_insert_default().focus = true;
                }
                if ui.selectable_label(self.wrap, "Wrap lines").clicked() {
                    self.wrap = !self.wrap;
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let path = egui::Label::new(RichText::new(&self.path).color(pal().muted)).truncate();
                    ui.add(path);
                });
            });
        });
        if let Some(p) = &self.problem {
            ui.colored_label(pal().danger, p);
        }
        let keys = keys && self.ask.is_none();
        if let (Some(find), Some(page)) = (&mut self.find, &mut self.page)
            && find.show(ui, page, keys)
        {
            self.find = None;
            page.focus = true;
        }
        ui.add_space(2.0);
        let id = egui::Id::unique(("editor", Arc::as_ptr(&self.events) as usize));
        if let Some(page) = &mut self.page {
            let area = egui::Rect::from_min_max(ui.cursor().min, ui.max_rect().max - egui::vec2(0.0, 20.0));
            page.wrap = self.wrap;
            page.show(ui, id, area, style, keys, self.find.as_ref().map(|f| &f.search));
            ui.advance_cursor_after_rect(area);
            self.foot(ui);
        } else if self.problem.is_none() {
            ui.label(RichText::new("Loading…").color(pal().muted));
        }
        if save {
            self.save(rt, wake.clone(), false);
        }
        if leave {
            if !self.changed() && !self.busy {
                return true;
            }
            self.ask = Some(Ask::Leave);
        }
        self.dialogs(&ctx, look, rt, wake)
    }

    fn dialogs(&mut self, ctx: &egui::Context, look: &Look, rt: &tokio::runtime::Handle, wake: &Wake) -> bool {
        let (mut yes, mut other, mut no) = (false, false, false);
        let (_, name) = crate::files::split(&self.path);
        match self.ask {
            None => return false,
            Some(Ask::Leave) => {
                no |= look.modal(ctx, "leave", "Save the changes?", |ui| {
                    ui.label(format!("{name} has changes that are not saved."));
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        yes = ui.add(primary("Save")).clicked() || ui.input(|i| i.key_pressed(Key::Enter));
                        other = ui.add(secondary("Don't save")).clicked();
                        no |= ui.add(secondary("Cancel")).clicked();
                    });
                });
            }
            Some(Ask::Conflict) => {
                no |= look.modal(ctx, "changed", "The file has changed meanwhile", |ui| {
                    ui.label(format!("{name} was changed by someone else after you opened it.\nSaving now would undo their changes."));
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        other = ui.add(secondary("Save anyway")).clicked();
                        yes = ui.add(secondary("Load it again")).on_hover_text("Your own changes are lost").clicked();
                        no |= ui.add(primary("Cancel")).clicked();
                    });
                });
            }
        }
        if !(yes || no || other) {
            return false;
        }
        let ask = self.ask.take();
        self.focus();
        match ask {
            Some(Ask::Leave) if yes => {
                self.leaving = true;
                self.save(rt, wake.clone(), false);
            }
            Some(Ask::Leave) if other => return true,
            Some(Ask::Conflict) if other => self.save(rt, wake.clone(), true),
            Some(Ask::Conflict) if yes => {
                *self = Self { wrap: self.wrap, ..Self::open(rt, wake.clone(), self.disk.clone(), self.path.clone(), 0) };
            }
            _ => self.leaving = false,
        }
        false
    }

    fn foot(&self, ui: &mut egui::Ui) {
        let Some(p) = &self.page else { return };
        let line = p.text.line(p.text.row_of(p.cursor)).0 + 1;
        let column = p.text.as_str()[p.line_start(p.cursor)..p.cursor].chars().count() + 1;
        let ends = if self.shape.crlf { "Windows line ends" } else { "Unix line ends" };
        ui.label(RichText::new(format!("Line {line}, column {column}   ·   {ends}   ·   UTF-8{}", if self.shape.bom { " with BOM" } else { "" })).color(pal().muted).size(12.0));
    }
}

/// To notice whether a file is still the same, without keeping it twice.
fn print(data: &[u8]) -> Vec<u8> {
    ring::digest::digest(&ring::digest::SHA256, data).as_ref().to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_stays_as_it_was() {
        for data in [&b""[..], b"a\nb", b"a\r\nb\r\n", b"a\r\nb\n", b"\xef\xbb\xbfa\r\n", b"\r"] {
            let (text, shape) = decode(data.to_vec()).unwrap();
            assert_eq!(encode(&text, shape), data);
        }
        assert_eq!(decode(b"a\r\nb\r\n".to_vec()).unwrap(), ("a\nb\n".into(), Shape { bom: false, crlf: true }));
        assert!(decode(b"\xff\xfe".to_vec()).is_err() && decode(b"a\0b".to_vec()).is_err());
    }
}
