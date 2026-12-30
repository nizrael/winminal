//! Text editor for one file of this computer or of a server.
use crate::files::Disk;
use crate::look::{Look, pal, primary, secondary};
use crate::session::Wake;
use crate::syntax::{self, Kind, Language};
use crate::view;
use eframe::egui::text::{CCursor, CCursorRange, LayoutJob, TextFormat};
use eframe::egui::text_edit::TextEditState;
use eframe::egui::{self, Color32, FontId, Galley, Key, Margin, Modifiers, RichText, pos2, vec2};
use std::ops::Range;
use std::sync::{Arc, Mutex};

/// Larger files are for other programs: each character on the screen takes
/// some 200 bytes, also those that are out of view.
const LIMIT: u64 = 1 << 20;

/// How the bytes of a file and the text in the editor belong together.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Shape {
    bom: bool,
    /// All lines end the way Windows does it.
    crlf: bool,
}

fn decode(data: &[u8]) -> Result<(String, Shape), &'static str> {
    let bom = data.starts_with(b"\xef\xbb\xbf");
    let text = std::str::from_utf8(&data[if bom { 3 } else { 0 }..]).map_err(|_| "this is not a text file (or not UTF-8)")?;
    if text.contains('\0') {
        return Err("this is not a text file");
    }
    let n = text.matches('\n').count();
    // With mixed ends nothing is touched, so that only real changes are saved.
    let crlf = n > 0 && text.matches("\r\n").count() == n;
    Ok((if crlf { text.replace("\r\n", "\n") } else { text.to_owned() }, Shape { bom, crlf }))
}

fn encode(text: &str, s: Shape) -> Vec<u8> {
    let mut out = if s.bom { b"\xef\xbb\xbf".to_vec() } else { vec![] };
    if s.crlf { out.extend(text.replace("\r\n", "\n").replace('\n', "\r\n").bytes()) } else { out.extend(text.bytes()) }
    out
}

enum Event {
    Read(Result<Vec<u8>, String>),
    Saved(Vec<u8>),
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
    /// The file as it was read or saved last.
    data: Vec<u8>,
    saved: String,
    text: String,
    shape: Shape,
    language: Language,
    /// What one press of Tab puts in.
    tab: String,
    ready: bool,
    busy: bool,
    /// Close as soon as it is saved.
    leaving: bool,
    problem: Option<String>,
    ask: Option<Ask>,
    events: Arc<Mutex<Vec<Event>>>,
    /// The text on the screen; made again only when something changes.
    galley: Option<(Arc<Galley>, f32, usize)>,
    wrap: bool,
    /// Only looking: nothing can be changed.
    view: bool,
    find: Option<Find>,
    /// Characters to select and show.
    go: Option<Range<usize>>,
    focus: bool,
    cursor: usize,
    /// Characters that were visible last.
    seen: Range<usize>,
}

#[derive(Default)]
struct Find {
    what: String,
    with: String,
    case: bool,
    focus: bool,
    hits: Vec<Range<usize>>,
    /// What `hits` are for.
    of: (String, bool, usize),
}

fn field<'a>(v: &'a mut String, hint: &'static str) -> egui::TextEdit<'a> {
    egui::TextEdit::singleline(v).hint_text(hint).desired_width(200.0).margin(Margin::symmetric(8, 5))
}

/// Places of `what` in `text`, counted in characters.
fn find(text: &str, what: &str, case: bool) -> Vec<Range<usize>> {
    let fold = |s: &str| s.chars().map(|c| if case { c } else { c.to_lowercase().next().unwrap_or(c) }).collect::<Vec<_>>();
    let (text, what) = (fold(text), fold(what));
    let (mut out, mut i) = (vec![], 0);
    while !what.is_empty() && i + what.len() <= text.len() {
        if text[i] == what[0] && text[i..i + what.len()] == what[..] {
            out.push(i..i + what.len());
            i += what.len();
        } else {
            i += 1;
        }
    }
    out
}

fn byte(text: &str, char: usize) -> usize {
    text.char_indices().nth(char).map_or(text.len(), |c| c.0)
}

impl Editor {
    pub fn open(rt: &tokio::runtime::Handle, wake: Wake, disk: Disk, path: String, view: bool) -> Self {
        let events: Arc<Mutex<Vec<Event>>> = Default::default();
        let (d, p, e) = (disk.clone(), path.clone(), events.clone());
        rt.spawn(async move {
            let read = async {
                match d.meta(&p).await? {
                    None => return Err("there is no such file".into()),
                    Some(m) if m.dir => return Err("this is a folder".into()),
                    Some(m) if !m.file => return Err("this is not a normal file".into()),
                    Some(m) if m.size > LIMIT => return Err(format!("the file is too large to show ({:.1} MB, up to 1 MB is possible)", m.size as f64 / 1_048_576.0).into()),
                    Some(_) => {}
                }
                d.read(&p, LIMIT).await
            };
            let r = read.await.map_err(|e| e.to_string());
            e.lock().unwrap().push(Event::Read(r));
            wake();
        });
        Self {
            disk, path, data: vec![], saved: String::new(), text: String::new(), shape: Shape::default(), language: Language::default(), tab: "    ".into(),
            ready: false, busy: false, leaving: false, problem: None, ask: None, events, galley: None, wrap: false, view, find: None, go: None, focus: true, cursor: 0, seen: 0..0,
        }
    }

    /// Whether something would be lost.
    pub fn changed(&self) -> bool {
        self.ready && self.text != self.saved
    }

    pub fn dialog_open(&self) -> bool {
        self.ask.is_some()
    }

    fn id(&self) -> egui::Id {
        // The place of the list of events is unique to this editor.
        egui::Id::unique(("editor", Arc::as_ptr(&self.events) as usize))
    }

    /// Frees what egui keeps for undoing.
    pub fn close(&self, ctx: &egui::Context) {
        ctx.data_mut(|d| d.remove::<TextEditState>(self.id()));
        if self.text.len() > 200_000 {
            // Whatever is still needed comes back by itself.
            crate::look::release_memory();
        }
    }

    fn save(&mut self, rt: &tokio::runtime::Handle, wake: Wake, force: bool) {
        if !self.ready || self.busy || !force && !self.changed() {
            return;
        }
        (self.busy, self.problem) = (true, None);
        let (disk, path, old, new, events) = (self.disk.clone(), self.path.clone(), self.data.clone(), encode(&self.text, self.shape), self.events.clone());
        rt.spawn(async move {
            let job = async {
                // A deleted file is simply written again.
                if !force && disk.exists(&path).await? && disk.read(&path, LIMIT * 4).await? != old {
                    return Ok(Event::Conflict);
                }
                disk.write(&path, &new).await?;
                Ok::<_, crate::ssh::Error>(Event::Saved(new))
            };
            let e = job.await.unwrap_or_else(|e| Event::Failed(if e.to_string() == "cancelled" { "Not saved".into() } else { e.to_string() }));
            events.lock().unwrap().push(e);
            wake();
        });
    }

    fn take_events(&mut self, ctx: &egui::Context) {
        for e in std::mem::take(&mut *self.events.lock().unwrap()) {
            self.busy = false;
            match e {
                Event::Read(Err(e)) => self.problem = Some(e),
                Event::Read(Ok(data)) => match decode(&data) {
                    Err(e) => self.problem = Some(format!("{}: {e}", self.path)),
                    Ok((text, shape)) => {
                        self.language = syntax::language(&crate::files::split(&self.path).1, &text);
                        self.tab = indent(&self.path, &text);
                        (self.saved, self.text, self.shape, self.data, self.ready) = (text.clone(), text, shape, data, true);
                        // Each step keeps the whole text, so fewer of them for large files.
                        let mut state = TextEditState::default();
                        let max_undos = (16_000_000 / self.text.len().max(1)).clamp(4, 100);
                        state.set_undoer(egui::util::undoer::Undoer::with_settings(egui::util::undoer::Settings { max_undos, ..Default::default() }));
                        state.cursor.set_char_range(Some(CCursorRange::one(CCursor::new(0))));
                        state.store(ctx, self.id());
                        self.focus = true;
                    }
                },
                Event::Saved(data) => {
                    self.saved = decode(&data).map(|d| d.0).unwrap_or_default();
                    self.data = data;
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
    pub fn show(&mut self, ui: &mut egui::Ui, look: &Look, rt: &tokio::runtime::Handle, wake: &Wake, theme: usize, size: f32, keys: bool) -> bool {
        let ctx = ui.ctx().clone();
        self.take_events(&ctx);
        if self.leaving && !self.busy && !self.changed() {
            return true;
        }
        let (mut save, mut leave, mut edit) = (false, false, false);
        if keys && self.ask.is_none() {
            ui.input_mut(|i| {
                if self.view {
                    edit = i.consume_key(Modifiers::NONE, Key::F4);
                    // With the search open F3 goes to the next place.
                    leave = self.find.is_none() && i.consume_key(Modifiers::NONE, Key::F3);
                } else {
                    save = i.consume_key(Modifiers::CTRL, Key::S) || i.consume_key(Modifiers::NONE, Key::F2);
                }
                if i.consume_key(Modifiers::CTRL, Key::F) || i.consume_key(Modifiers::NONE, Key::F7) || i.consume_key(Modifiers::CTRL, Key::H) {
                    self.find.get_or_insert_default().focus = true;
                }
                if i.consume_key(Modifiers::NONE, Key::Escape) {
                    match self.find.take() {
                        Some(_) => self.focus = true,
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
            if self.view {
                ui.label(RichText::new("view only").color(pal().muted));
            } else if self.changed() {
                ui.label(RichText::new("changed").color(pal().busy));
            } else if self.busy {
                ui.label(RichText::new("saving…").color(pal().muted));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                leave |= ui.button("Close").on_hover_text("Esc").clicked();
                if self.view {
                    edit |= ui.add_enabled(self.ready, egui::Button::new("Edit")).on_hover_text("F4").clicked();
                } else {
                    save |= ui.add_enabled(self.changed() && !self.busy, egui::Button::new("Save")).on_hover_text("Ctrl+S").clicked();
                }
                if ui.add_enabled(self.ready, egui::Button::new("Find")).on_hover_text("Ctrl+F").clicked() {
                    self.find.get_or_insert_default().focus = true;
                }
                if ui.selectable_label(self.wrap, "Wrap lines").clicked() {
                    self.wrap = !self.wrap;
                    self.galley = None;
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let path = egui::Label::new(RichText::new(&self.path).color(pal().muted)).truncate();
                    ui.add(path);
                });
            });
        });
        if edit && self.ready {
            (self.view, self.focus) = (false, true);
            // Go on with what is on the screen, not where the unseen cursor is.
            if !self.seen.contains(&self.cursor) {
                let mut state = TextEditState::load(&ctx, self.id()).unwrap_or_default();
                state.cursor.set_char_range(Some(CCursorRange::one(CCursor::new(self.seen.start))));
                state.store(&ctx, self.id());
            }
        }
        if let Some(p) = &self.problem {
            ui.colored_label(pal().danger, p);
        }
        if self.find.is_some() {
            self.find_bar(ui);
        }
        ui.add_space(2.0);
        if self.ready {
            let bottom = ui.max_rect().bottom() - 20.0;
            self.text_area(ui, theme, size, bottom, keys);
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
        self.focus = true;
        match ask {
            Some(Ask::Leave) if yes => {
                self.leaving = true;
                self.save(rt, wake.clone(), false);
            }
            Some(Ask::Leave) if other => return true,
            Some(Ask::Conflict) if other => self.save(rt, wake.clone(), true),
            Some(Ask::Conflict) if yes => {
                self.close(ctx);
                *self = Self { wrap: self.wrap, ..Self::open(rt, wake.clone(), self.disk.clone(), self.path.clone(), self.view) };
            }
            _ => self.leaving = false,
        }
        false
    }

    fn find_bar(&mut self, ui: &mut egui::Ui) {
        let Some(f) = &mut self.find else { return };
        let (mut step, mut one, mut all, mut close) = (0i32, false, false, false);
        ui.horizontal(|ui| {
            let what = ui.add(field(&mut f.what, "Find"));
            if std::mem::take(&mut f.focus) {
                what.request_focus();
            }
            if what.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                step = if ui.input(|i| i.modifiers.shift) { -1 } else { 1 };
                what.request_focus();
            }
            if what.changed() && !f.what.is_empty() {
                // Stay at the current place while it still fits.
                step = 2;
            }
            if ui.button("Previous").on_hover_text("Shift+Enter").clicked() {
                step = -1;
            }
            if ui.button("Next").on_hover_text("Enter, F3").clicked() || ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F3)) {
                step = 1;
            }
            ui.checkbox(&mut f.case, "Aa").on_hover_text("Upper and lower case matter");
            if !self.view {
                ui.add(field(&mut f.with, "Replace with"));
                one = ui.button("Replace").clicked();
                all = ui.button("All").on_hover_text("Replace everywhere").clicked();
            }
            close = ui.button("×").clicked();
            let of = (f.what.clone(), f.case, print(&self.text));
            if f.of != of {
                f.hits = find(&self.text, &f.what, f.case);
                f.of = of;
            }
            if !f.what.is_empty() {
                let here = f.hits.iter().position(|h| h.end == self.cursor || h.start == self.cursor);
                let text = match here {
                    _ if f.hits.is_empty() => "nothing found".into(),
                    Some(i) => format!("{} of {}", i + 1, f.hits.len()),
                    None => format!("{} found", f.hits.len()),
                };
                ui.label(RichText::new(text).color(pal().muted));
            }
        });
        let at = self.cursor;
        if all && !f.hits.is_empty() {
            let mut out = String::with_capacity(self.text.len());
            let (mut from, mut chars) = (0, self.text.char_indices().map(|c| c.0).chain([self.text.len()]).enumerate());
            let mut pos = |n: usize| chars.by_ref().find(|c| c.0 == n).unwrap().1;
            for h in &f.hits {
                let (a, b) = (pos(h.start), pos(h.end - 1));
                out += &self.text[from..a];
                out += &f.with;
                from = b + self.text[b..].chars().next().map_or(0, char::len_utf8);
            }
            out += &self.text[from..];
            self.text = out;
            self.galley = None;
        } else if one && let Some(h) = f.hits.iter().find(|h| h.end == at || h.start == at).cloned() {
            let (a, b) = (byte(&self.text, h.start), byte(&self.text, h.end));
            self.text.replace_range(a..b, &f.with);
            self.galley = None;
            let end = h.start + f.with.chars().count();
            // On to the next one.
            self.go = find(&self.text, &f.what, f.case).into_iter().find(|n| n.start >= end).or(Some(end..end));
        } else if one {
            step = 1;
        }
        let hit = match step {
            1 => f.hits.iter().find(|h| h.start >= at).or(f.hits.first()),
            2 => f.hits.iter().find(|h| h.end >= at).or(f.hits.first()),
            -1 => f.hits.iter().rfind(|h| h.end < at).or(f.hits.last()),
            _ => None,
        };
        if let Some(h) = hit {
            self.go = Some(h.clone());
        }
        if close {
            self.find = None;
            self.focus = true;
        }
    }

    fn text_area(&mut self, ui: &mut egui::Ui, theme: usize, size: f32, bottom: f32, keys: bool) {
        let id = self.id();
        let ctx = ui.ctx().clone();
        let font = FontId::monospace(size);
        let state = TextEditState::load(&ctx, id).unwrap_or_default();
        if let Some(r) = self.go.clone() {
            let mut state = state;
            // The cursor is at the end, so searching goes on behind it.
            state.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(r.start), CCursor::new(r.end))));
            state.store(&ctx, id);
            self.cursor = r.end;
        }
        if std::mem::take(&mut self.focus) {
            ctx.memory_mut(|m| m.request_focus(id));
        }
        let focused = keys && ctx.memory(|m| m.has_focus(id));
        if focused && !self.view {
            self.indenting(ui);
        }
        let area = egui::Rect::from_min_max(ui.cursor().min, pos2(ui.max_rect().right(), bottom));
        ui.painter().rect_filled(area, 8.0, view::background(theme).gamma_multiply(view::THEMES[theme].opacity()));
        let lines = self.text.bytes().filter(|b| *b == b'\n').count() + 1;
        let digit = ui.painter().layout_no_wrap("0".into(), font.clone(), Color32::WHITE).size().x;
        let gutter = digit * lines.to_string().len().max(3) as f32 + 18.0;
        let muted = view::palette(theme, 8);
        let step = if focused && self.view { scrolling(ui, ui.fonts_mut(|f| f.row_height(&font)), area.height()) } else { egui::Vec2::ZERO };
        let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(area));
        let scroll = if self.wrap { egui::ScrollArea::vertical() } else { egui::ScrollArea::both() };
        let hits: &[Range<usize>] = self.find.as_ref().map_or(&[], |f| &f.hits);
        let (cache, visible) = (&mut self.galley, &mut self.seen);
        let language = &self.language;
        let (text, go, cursor, wrap, view) = (&mut self.text, &mut self.go, &mut self.cursor, self.wrap, self.view);
        scroll.id_salt(id).auto_shrink(false).show(&mut inner, |ui| {
            if step != egui::Vec2::ZERO {
                ui.scroll_with_delta_animation(step, egui::style::ScrollAnimation::none());
            }
            let mut layouter = |ui: &egui::Ui, buf: &dyn egui::TextBuffer, width: f32| {
                let width = if wrap { width } else { f32::INFINITY };
                match cache {
                    Some((g, w, t)) if *w == width && *t == theme && g.job.text == buf.as_str() => g.clone(),
                    _ => {
                        let job = layout(buf.as_str(), language, theme, &font, width);
                        let g = ui.fonts_mut(|f| f.layout_job(job));
                        *cache = Some((g.clone(), width, theme));
                        g
                    }
                }
            };
            let out = ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.add_space(gutter);
                let mut fixed = text.as_str();
                let edit = if view { egui::TextEdit::multiline(&mut fixed) } else { egui::TextEdit::multiline(text) };
                edit.id(id).frame(egui::Frame::NONE).margin(Margin::symmetric(4, 4)).lock_focus(true)
                    .desired_width(if wrap { ui.available_width() - 10.0 } else { f32::INFINITY })
                    .min_size(vec2(0.0, area.height())).layouter(&mut layouter).show(ui)
            }).inner;
            if let Some(r) = out.cursor_range {
                *cursor = r.primary.index.into();
            }
            let place = |i: usize| out.galley.pos_from_cursor(CCursor::new(i)).translate(out.galley_pos.to_vec2());
            if let Some(r) = go.take() {
                ui.scroll_to_rect(place(r.end).expand2(vec2(60.0, area.height() / 3.0)), None);
            }
            let clip = ui.clip_rect().intersect(area);
            // What was found, only as far as it is visible.
            let at = |p: egui::Pos2| usize::from(out.galley.cursor_from_pos(p - out.galley_pos).index);
            let seen = at(clip.min)..=at(pos2(clip.right().max(out.galley_pos.x + out.galley.size().x), clip.bottom()));
            *visible = at(clip.min + vec2(0.0, 0.5 * size))..*seen.end() + 1;
            for h in hits.iter().filter(|h| h.end >= *seen.start() && h.start <= *seen.end()) {
                let (a, b) = (place(h.start), place(h.end));
                let mark = egui::Rect::from_min_max(a.min, if a.min.y == b.min.y { b.max } else { pos2(clip.right(), a.max.y) });
                ui.painter().rect_filled(mark, 2.0, pal().busy.gamma_multiply(if h.end == *cursor { 0.5 } else { 0.22 }));
            }
            // Line numbers stay at the left when scrolling sideways.
            let left = area.left().max(out.galley_pos.x - gutter - 4.0);
            let strip = egui::Rect::from_min_max(pos2(left, clip.top()), pos2(left + gutter, clip.bottom()));
            if out.galley_pos.x - gutter - 5.0 < area.left() {
                ui.painter().rect_filled(strip, 0.0, view::background(theme));
            }
            let (mut n, mut first) = (1, true);
            for row in &out.galley.rows {
                let y = out.galley_pos.y + row.pos.y;
                if first && y < clip.bottom() && y + row.size.y > clip.top() {
                    ui.painter().text(pos2(strip.right() - 10.0, y), egui::Align2::RIGHT_TOP, n, font.clone(), muted);
                }
                first = row.ends_with_newline;
                n += usize::from(first);
            }
        });
        ui.advance_cursor_after_rect(area);
    }

    /// Tab puts in what the file uses, and a new line begins where the last one did.
    fn indenting(&mut self, ui: &egui::Ui) {
        let line = || {
            let at = byte(&self.text, self.cursor);
            let start = self.text[..at].rfind('\n').map_or(0, |i| i + 1);
            self.text[start..at].chars().take_while(|c| [' ', '\t'].contains(c)).collect::<String>()
        };
        ui.input_mut(|i| {
            for e in &mut i.events {
                match e {
                    egui::Event::Key { key: Key::Tab, pressed: true, modifiers: Modifiers::NONE, .. } if self.tab != "\t" => *e = egui::Event::Text(self.tab.clone()),
                    egui::Event::Key { key: Key::Enter, pressed: true, modifiers: Modifiers::NONE, .. } => {
                        let blank = line();
                        if !blank.is_empty() {
                            *e = egui::Event::Text(format!("\n{blank}"));
                        }
                    }
                    _ => {}
                }
            }
        });
    }

    fn foot(&self, ui: &mut egui::Ui) {
        let ends = if self.shape.crlf { "Windows line ends" } else { "Unix line ends" };
        let before = &self.text[..byte(&self.text, self.cursor)];
        let line = before.matches('\n').count() + 1;
        let column = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
        // The cursor is not to be seen when only looking.
        let place = if self.view { format!("{} lines", self.text.lines().count()) } else { format!("Line {line}, column {column}") };
        ui.label(RichText::new(format!("{place}   ·   {ends}   ·   UTF-8{}", if self.shape.bom { " with BOM" } else { "" })).color(pal().muted).size(12.0));
    }
}

/// How far the keys move a text that is only looked at.
fn scrolling(ui: &egui::Ui, row: f32, height: f32) -> egui::Vec2 {
    let page = (height - 2.0 * row).max(row);
    let all = 1e9;
    let moves = [
        (Modifiers::NONE, Key::ArrowUp, vec2(0.0, row)), (Modifiers::NONE, Key::ArrowDown, vec2(0.0, -row)),
        (Modifiers::NONE, Key::ArrowLeft, vec2(4.0 * row, 0.0)), (Modifiers::NONE, Key::ArrowRight, vec2(-4.0 * row, 0.0)),
        (Modifiers::NONE, Key::PageUp, vec2(0.0, page)), (Modifiers::NONE, Key::PageDown, vec2(0.0, -page)), (Modifiers::NONE, Key::Space, vec2(0.0, -page)),
        (Modifiers::NONE, Key::Home, vec2(all, all)), (Modifiers::NONE, Key::End, vec2(all, -all)),
        (Modifiers::CTRL, Key::Home, vec2(all, all)), (Modifiers::CTRL, Key::End, vec2(all, -all)),
    ];
    ui.input_mut(|i| {
        // Typing changes nothing, but would jump to the unseen cursor.
        i.events.retain(|e| !matches!(e, egui::Event::Text(_) | egui::Event::Paste(_) | egui::Event::Cut | egui::Event::Ime(_)
            | egui::Event::Key { key: Key::Enter | Key::Tab | Key::Backspace | Key::Delete | Key::Z | Key::Y, .. }));
        // With Shift the keys select, as in the editor.
        if i.modifiers.shift {
            return egui::Vec2::ZERO;
        }
        moves.into_iter().fold(egui::Vec2::ZERO, |sum, (m, k, by)| sum + by * i.count_and_consume_key(m, k) as f32)
    })
}

/// A cheap way to notice that a text is another one.
fn print(text: &str) -> usize {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish() as usize
}

/// What the file already uses, otherwise what is common for its kind.
fn indent(path: &str, text: &str) -> String {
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

fn layout(text: &str, language: &Language, theme: usize, font: &FontId, width: f32) -> LayoutJob {
    let mut job = LayoutJob { text: text.to_owned(), ..Default::default() };
    job.wrap.max_width = width;
    let plain = view::palette(theme, usize::MAX);
    let color = |k| match k {
        Kind::Plain => plain,
        Kind::Comment => view::palette(theme, 8),
        Kind::Text => view::palette(theme, 2),
        Kind::Number => view::palette(theme, 3),
        Kind::Word => view::palette(theme, 5),
        Kind::Key => view::palette(theme, 4),
        Kind::Mark => view::palette(theme, 6),
    };
    // Colors for very long texts would make typing slow.
    let parts = if text.len() > 400_000 { vec![(text.len(), Kind::Plain)] } else { syntax::highlight(text, language) };
    let mut from = 0;
    for (to, k) in parts {
        job.sections.push(egui::text::LayoutSection { leading_space: 0.0, wrap_indent: 0.0, byte_range: from.into()..to.into(), format: TextFormat::simple(font.clone(), color(k)) });
        from = to;
    }
    if job.sections.is_empty() {
        job.sections.push(egui::text::LayoutSection { leading_space: 0.0, wrap_indent: 0.0, byte_range: 0.into()..0.into(), format: TextFormat::simple(font.clone(), plain) });
    }
    job
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_stays_as_it_was() {
        for data in [&b""[..], b"a\nb", b"a\r\nb\r\n", b"a\r\nb\n", b"\xef\xbb\xbfa\r\n", b"\r"] {
            let (text, shape) = decode(data).unwrap();
            assert_eq!(encode(&text, shape), data);
        }
        assert_eq!(decode(b"a\r\nb\r\n").unwrap(), ("a\nb\n".into(), Shape { bom: false, crlf: true }));
        assert!(decode(b"\xff\xfe").is_err() && decode(b"a\0b").is_err());
    }

    #[test]
    fn finds_in_characters_not_bytes() {
        assert_eq!(find("Порт порт", "порт", false), [0..4, 5..9]);
        assert_eq!(find("Порт порт", "порт", true), [5..9]);
        assert_eq!(find("aaa", "aa", true), [0..2]);
        assert!(find("abc", "", true).is_empty() && find("a", "ab", true).is_empty());
        assert_eq!(byte("жа", 1), 2);
    }

    #[test]
    fn indents_like_the_file() {
        assert_eq!(indent("a.yml", "a:\n  b: 1\n"), "  ");
        assert_eq!(indent("a.py", "if x:\n   y\n"), "   ");
        assert_eq!(indent("a.c", "{\n\tx;\n}"), "\t");
        assert_eq!((indent("a.conf", "x").as_str(), indent("Makefile", "").as_str()), ("    ", "\t"));
    }
}
