//! Text editor for one file of this computer or of a server.
use crate::edit::{self, Edit};
use crate::encoding::{self, Encoding, UTF8};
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

/// Lines of the editor end with a single sign. True when all in the file end the
/// way Windows does it; with mixed ends nothing is touched, so that only real
/// changes are saved.
fn unify(text: String) -> (String, bool) {
    let n = text.matches('\n').count();
    let crlf = n > 0 && text.matches("\r\n").count() == n;
    (if crlf { text.replace("\r\n", "\n") } else { text }, crlf)
}

fn encode(text: &str, crlf: bool, e: Encoding) -> Result<Vec<u8>, usize> {
    if crlf {
        // The place of a problem is needed in the text of the editor.
        e.encode(&text.replace("\r\n", "\n").replace('\n', "\r\n")).map_err(|_| e.encode(text).err().unwrap_or(0))
    } else {
        e.encode(text)
    }
}

/// A file as it was read.
struct Loaded {
    page: Box<Page>,
    crlf: bool,
    encoding: Encoding,
    print: Vec<u8>,
}

enum Event {
    Read(Result<Loaded, String>),
    /// Number of the text, its encoding, and the print of the file.
    Saved(u64, Encoding, Vec<u8>),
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
    crlf: bool,
    /// Used for saving, and what the file has now.
    encoding: Encoding,
    in_file: Encoding,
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
    pub fn open(rt: &tokio::runtime::Handle, wake: Wake, disk: Disk, path: String, line: usize, chosen: Option<Encoding>) -> Self {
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
                    let print = print(&data);
                    let d = encoding::decode(data, chosen);
                    let encoding = match d.encoding {
                        None => return Err(format!("{p}: this is not a text file. F3 can show it").into()),
                        Some(e) if !d.exact => return Err(format!("{p}: some bytes don't fit the encoding {} and would get lost. F3 can show the file, also in another encoding", e.name()).into()),
                        Some(e) => e,
                    };
                    let (text, crlf) = unify(d.text);
                    let (language, tab) = (syntax::language(&crate::files::split(&p).1, &text), edit::tab(&p, &text));
                    let mut page = Page::new(Text::new(text), language);
                    page.edit = Some(Edit::new(tab));
                    page.go_to_line(line);
                    Ok(Loaded { page: Box::new(page), crlf, encoding, print })
                }).await?
            };
            let r = read.await.map_err(|e: crate::ssh::Error| e.to_string());
            e.lock().unwrap().push(Event::Read(r));
            wake();
        });
        Self {
            disk, path, page: None, crlf: false, encoding: UTF8, in_file: UTF8, file: vec![], busy: false, leaving: false, problem: None, ask: None, events, wrap: false, find: None,
        }
    }

    /// Whether something would be lost.
    pub fn changed(&self) -> bool {
        self.page.as_ref().is_some_and(|p| p.changed()) || self.encoding != self.in_file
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
        let changed = self.changed();
        let Some(page) = &mut self.page else { return };
        if self.busy || !force && !changed {
            return;
        }
        let encoding = self.encoding;
        let new = match encode(page.text.as_str(), self.crlf, encoding) {
            Ok(d) => d,
            Err(at) => {
                let c = page.text.as_str()[at..].chars().next().unwrap_or_default();
                let line = page.text.line(page.text.row_of(at)).0 + 1;
                page.select(at..at + c.len_utf8());
                self.problem = Some(format!("Not saved: there is no “{c}” (line {line}) in the encoding {}. Remove it, or choose UTF-8 below", encoding.name()));
                self.leaving = false;
                return;
            }
        };
        (self.busy, self.problem) = (true, None);
        let (disk, path, old, rev, events) = (self.disk.clone(), self.path.clone(), self.file.clone(), page.rev, self.events.clone());
        rt.spawn(async move {
            let job = async {
                // A deleted file is simply written again.
                if !force && disk.exists(&path).await? && print(&disk.read(&path, LIMIT * 4).await?) != old {
                    return Ok(Event::Conflict);
                }
                disk.write(&path, &new).await?;
                Ok::<_, crate::ssh::Error>(Event::Saved(rev, encoding, print(&new)))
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
                Event::Read(Ok(l)) => (self.page, self.crlf, self.encoding, self.in_file, self.file) = (Some(l.page), l.crlf, l.encoding, l.encoding, l.print),
                Event::Saved(rev, encoding, file) => {
                    (self.file, self.in_file) = (file, encoding);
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
            self.foot(ui, rt, wake);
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
                self.again(rt, wake, Some(self.in_file));
            }
            _ => self.leaving = false,
        }
        false
    }

    /// Reads the file once more, staying at the same line.
    fn again(&mut self, rt: &tokio::runtime::Handle, wake: &Wake, encoding: Option<Encoding>) {
        let line = self.page.as_ref().map_or(0, |p| p.text.line(p.text.row_of(p.cursor)).0);
        *self = Self { wrap: self.wrap, ..Self::open(rt, wake.clone(), self.disk.clone(), self.path.clone(), line, encoding) };
    }

    fn foot(&mut self, ui: &mut egui::Ui, rt: &tokio::runtime::Handle, wake: &Wake) {
        let Some(p) = &self.page else { return };
        let line = p.text.line(p.text.row_of(p.cursor)).0 + 1;
        let column = p.text.as_str()[p.line_start(p.cursor)..p.cursor].chars().count() + 1;
        let ends = if self.crlf { "Windows line ends" } else { "Unix line ends" };
        let (mut read, mut write) = (None, None);
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("Line {line}, column {column}   ·   {ends}")).color(pal().muted).size(12.0));
            encoding::button(ui, &self.encoding.name(), "Encoding of the file", |ui| {
                ui.set_min_width(200.0);
                // Reading again would lose the changes.
                ui.add_enabled_ui(!self.changed() && !self.busy, |ui| {
                    ui.menu_button("Read it again as", |ui| read = encoding::choose(ui, Some(self.encoding))).response
                        .on_hover_text("When the letters look wrong").on_disabled_hover_text("Save or undo your changes first");
                });
                ui.menu_button("Save it in", |ui| write = encoding::choose(ui, Some(self.encoding))).response.on_hover_text("The text stays, the file changes with the next Ctrl+S");
            });
        });
        if read.is_some() {
            self.again(rt, wake, read);
        }
        if let Some(e) = write {
            (self.encoding, self.problem) = (e, None);
            self.focus();
        }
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
        for data in [&b""[..], b"a\nb", b"a\r\nb\r\n", b"a\r\nb\n", b"\xef\xbb\xbfa\r\n", b"\r", b"\xff\xfea\0\r\0\n\0", b"\xcf\xf0\xe8\xe2\xe5\xf2\r\n"] {
            let d = encoding::decode(data.to_vec(), None);
            let (text, crlf) = unify(d.text);
            assert_eq!(encode(&text, crlf, d.encoding.unwrap()).unwrap(), data);
        }
        assert_eq!(unify("a\r\nb\r\n".into()), ("a\nb\n".into(), true));
    }

    #[test]
    fn tells_which_character_does_not_fit() {
        let e = encoding::decode(b"\xcf\xf0\xe8\xe2\xe5\xf2".to_vec(), None).encoding.unwrap();
        assert_eq!((encode("a\nb≈", true, e), encode("a\nb≈", false, e)), (Err(3), Err(3)));
    }
}
