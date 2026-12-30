//! File manager with two panels, in place of the terminal of a session.
use crate::editor::Editor;
use crate::viewer::{Done, Viewer};
use crate::files::{self, Disk, Entry, Progress, join, local_time, parent, rights, split};
use crate::look::{self, Look, pal, primary, secondary};
use crate::server::{Server, quote};
use crate::session::{self, Session, Status};
use crate::{clip, local};
use eframe::egui::{self, Align2, Color32, FontId, Key, Margin, Modifiers, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, pos2, vec2};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use tokio::runtime::Handle;

const ROW: f32 = 24.0;

/// Files copied or cut here, for pasting in any session. The clipboard of
/// Windows has them as well, but not in a form a server could use.
struct Copied {
    disk: Disk,
    paths: Vec<String>,
    cut: bool,
    /// Something else has been copied since if this is different now.
    number: u32,
}

static COPIED: Mutex<Option<Copied>> = Mutex::new(None);

#[derive(Clone, Copy, PartialEq)]
enum Column {
    Name,
    Size,
    Time,
    Rights,
}

enum Event {
    Listed { side: usize, number: u64, select: Option<String>, result: Result<(String, Vec<Entry>), String> },
    /// Files have changed: look again.
    Changed,
    /// Owner of the files in the dialog about permissions.
    Owner(String),
}

#[derive(Default)]
struct Side {
    here: bool,
    /// What the panel shows; empty before the first answer.
    path: String,
    /// The folder shown last in the other place.
    other: String,
    all: Vec<Entry>,
    /// Those that are shown, in this order.
    list: Vec<usize>,
    /// Row, counting ".." as the first one if it is there.
    cursor: usize,
    marked: HashSet<String>,
    /// The row of the cursor was chosen by itself, with a click or the arrows.
    /// Ctrl with a click then adds to it, like in Explorer.
    picked: bool,
    /// Where a range selected with Shift begins.
    anchor: usize,
    /// Bring the cursor into view.
    follow: bool,
    /// How far the list is scrolled.
    offset: f32,
    loading: bool,
    problem: Option<String>,
    /// The path while it is being typed.
    typed: Option<String>,
}

enum Dialog {
    NewFolder(usize, String),
    NewFile(usize, String),
    Rename(usize, String, String),
    Delete(usize, Vec<String>),
    /// Copy or move to the other panel.
    Send { from: usize, cut: bool, paths: Vec<String> },
    Rights { paths: Vec<String>, mode: u32, owner: String, old: (u32, String), folders: bool, inside: bool },
}

/// What to do after a frame is drawn.
#[derive(Clone, PartialEq)]
enum Act {
    Go(usize, String),
    Up,
    Open,
    View,
    Edit,
    Rename,
    Copy,
    Move,
    NewFolder,
    NewFile,
    Delete,
    Rights,
    ToClipboard(bool),
    CopyPath,
    Paste,
    /// Dragged from one panel to the other.
    Drop { from: usize, cut: bool },
    Dropped(usize, Vec<std::path::PathBuf>),
    Refresh,
    MarkAll,
    Place(usize, bool),
    Terminal,
    LeaveRoot,
}

pub struct Panels {
    pub open: bool,
    server: Arc<Server>,
    /// The session was connected in the last frame.
    connected: bool,
    sides: [Side; 2],
    active: usize,
    sort: (Column, bool),
    /// The folder of the terminal when the files were opened last, whether it is
    /// another one than before, and whether this is news.
    terminal_dir: Arc<Mutex<(Option<String>, bool, bool)>>,
    dialog: Option<Dialog>,
    focus_dialog: bool,
    pub editor: Option<Editor>,
    viewer: Option<Viewer>,
    events: Arc<Mutex<Vec<Event>>>,
    number: [u64; 2],
    /// Letters typed to find a name, and when the last one was.
    search: (String, f64),
    drag: Option<usize>,
}

/// What the panels need to know about their session.
pub struct Surroundings<'a> {
    pub session: &'a Session,
    pub rt: &'a Handle,
    pub look: &'a Look,
    pub title: &'a str,
    pub address: &'a str,
    pub theme: usize,
    pub font_size: f32,
    pub transparent: f32,
    /// No dialog or menu has the keyboard.
    pub focused: bool,
}

impl Panels {
    pub fn new(s: &Session) -> Self {
        let home = std::env::var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).unwrap_or_default();
        Self {
            open: false,
            server: s.server.clone(),
            connected: false,
            sides: [Side { here: true, path: home, ..Default::default() }, Side::default()],
            active: 1,
            sort: (Column::Name, false),
            terminal_dir: Default::default(),
            dialog: None,
            focus_dialog: false,
            editor: None,
            viewer: None,
            events: Default::default(),
            number: [0; 2],
            search: Default::default(),
            drag: None,
        }
    }

    /// Some work would be lost.
    pub fn unsaved(&self) -> bool {
        self.editor.as_ref().is_some_and(Editor::changed)
    }

    pub fn dialog_open(&self) -> bool {
        self.open && match &self.editor {
            Some(e) => e.dialog_open(),
            None => self.dialog.is_some(),
        }
    }

    pub fn toggle(&mut self, s: &Session, rt: &Handle) {
        self.open = !self.open;
        if !self.open {
            return;
        }
        self.load(0, s, rt, None);
        self.follow_terminal(s, rt);
    }

    /// Goes to the folder of the terminal if that has changed.
    fn follow_terminal(&mut self, s: &Session, rt: &Handle) {
        let (server, last, wake) = (s.server.clone(), self.terminal_dir.clone(), s.wake.clone());
        rt.spawn(async move {
            let dir = match server.connection() {
                Ok(c) => c.current_dir().await.unwrap_or(None),
                Err(_) => None,
            };
            let mut last = last.lock().unwrap();
            // Without a change the folder is only read again.
            *last = (dir.clone(), last.1 || last.0 != dir, true);
            drop(last);
            wake();
        });
        if let Some(i) = self.server_side() {
            self.sides[i].loading = true;
        }
    }

    fn server_side(&self) -> Option<usize> {
        if !self.sides[self.active].here { Some(self.active) } else { self.sides.iter().position(|s| !s.here) }
    }

    fn disk(&self, side: usize) -> Disk {
        if self.sides[side].here { Disk::Here } else { Disk::Server(self.server.clone()) }
    }

    fn load(&mut self, side: usize, s: &Session, rt: &Handle, select: Option<String>) {
        let path = self.sides[side].path.clone();
        self.visit(side, path, s, rt, select);
    }

    /// Reads a folder; the old one stays until the answer is there.
    fn visit(&mut self, side: usize, path: String, s: &Session, rt: &Handle, select: Option<String>) {
        self.number[side] += 1;
        self.sides[side].loading = true;
        let (disk, number, events, wake) = (self.disk(side), self.number[side], self.events.clone(), s.wake.clone());
        rt.spawn(async move {
            let result = disk.list(&path).await.map_err(|e| e.to_string());
            events.lock().unwrap().push(Event::Listed { side, number, select, result });
            wake();
        });
    }

    fn take_events(&mut self, x: &Surroundings<'_>) {
        let events = std::mem::take(&mut *self.events.lock().unwrap());
        for e in events {
            match e {
                Event::Listed { side, number, .. } if number != self.number[side] => {}
                Event::Listed { side, select, result, .. } => {
                    let s = &mut self.sides[side];
                    s.loading = false;
                    match result {
                        Ok((path, all)) => {
                            let same = s.path == path;
                            let select = select.or(s.name_at(s.cursor).filter(|_| same));
                            let (row, before) = (s.cursor, s.name_at(s.cursor));
                            (s.path, s.all, s.problem) = (path, all, None);
                            if !same {
                                s.marked.clear();
                            }
                            s.arrange(self.sort);
                            // The next one takes the place of what was deleted.
                            s.cursor = select.and_then(|n| s.row_of(&n)).unwrap_or(if same { row } else { 0 }).min(s.rows().saturating_sub(1));
                            (s.anchor, s.follow) = (s.cursor, true);
                            s.picked &= same && s.name_at(s.cursor) == before;
                            let there: HashSet<_> = s.all.iter().map(|e| &e.name).collect();
                            s.marked.retain(|m| there.contains(m));
                        }
                        Err(e) if e == "cancelled" && !s.all.is_empty() => {}
                        Err(e) if s.all.is_empty() => s.problem = Some(if e == "cancelled" { "No access to this folder".into() } else { e }),
                        Err(e) => x.session.shared.lock().unwrap().notice = Some((e, true)),
                    }
                }
                Event::Changed => (0..2).for_each(|i| self.load(i, x.session, x.rt, None)),
                Event::Owner(name) => if let Some(Dialog::Rights { owner, old, .. }) = &mut self.dialog {
                    old.1 = name.clone();
                    *owner = name;
                },
            }
        }
        // A new connection has a server of its own.
        if !Arc::ptr_eq(&self.server, &x.session.server) {
            self.server = x.session.server.clone();
            self.connected = false;
        }
        let connected = x.session.shared.lock().unwrap().status == Status::Open;
        if connected && !self.connected {
            self.follow_terminal(x.session, x.rt);
        }
        if !connected && self.connected {
            self.sides.iter_mut().filter(|s| !s.here).for_each(|s| s.loading = false);
        }
        self.connected = connected;
        let mut terminal = self.terminal_dir.lock().unwrap();
        if std::mem::take(&mut terminal.2) {
            let dir = terminal.0.clone().filter(|_| std::mem::take(&mut terminal.1));
            drop(terminal);
            if let Some(i) = self.server_side() {
                let path = dir.unwrap_or(self.sides[i].path.clone());
                self.visit(i, path, x.session, x.rt, None);
            }
        }
    }

    /// Runs something that changes files, then looks at the folders again.
    fn job(&self, x: &Surroundings<'_>, job: impl Future<Output = crate::ssh::Result<String>> + Send + 'static) {
        let (shared, wake, events) = (x.session.shared.clone(), x.session.wake.clone(), self.events.clone());
        x.rt.spawn(async move {
            session::report(job, shared, wake.clone()).await;
            events.lock().unwrap().push(Event::Changed);
            wake();
        });
    }

    fn say(&self, x: &Surroundings<'_>, text: String, bad: bool) {
        x.session.shared.lock().unwrap().notice = Some((text, bad));
    }

    /// Copies or moves `paths` into a folder.
    fn send(&self, x: &Surroundings<'_>, from: Disk, paths: Vec<String>, side: usize, cut: bool) {
        let (to, dir) = (self.disk(side), self.sides[side].path.clone());
        if dir.is_empty() {
            return self.say(x, "Open a folder first".into(), true);
        }
        let used: HashSet<_> = self.sides[side].all.iter().map(|e| e.name.to_lowercase()).collect();
        let mut list = vec![];
        for path in paths {
            let (old, mut name) = split(&path);
            if from.same(&to) && old == dir {
                if cut {
                    continue;
                }
                let folder = self.sides[side].all.iter().any(|e| e.name == name && e.meta.dir);
                name = files::copy_name(&name, folder, |n| used.contains(&n.to_lowercase()));
            } else if from.same(&to) && (dir == path || dir.starts_with(&join(&path, ""))) {
                return self.say(x, format!("{path} can't be put into itself"), true);
            }
            if to.is_here() && !from.is_here() {
                name = files::safe_name(&name);
            }
            list.push((path, join(&dir, &name)));
        }
        if !list.is_empty() {
            self.job(x, session::transfer(from, list, to, dir, cut, x.session.shared.clone(), x.session.wake.clone()));
        }
    }

    /// Shows the files, or the editor.
    pub fn show(&mut self, ui: &mut egui::Ui, x: &Surroundings<'_>) {
        self.take_events(x);
        ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
        let mut act = None;
        self.header(ui, x, &mut act);
        if let Some(e) = &mut self.editor {
            let rect = ui.available_rect_before_wrap();
            pane(ui, rect, x, true);
            let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(12.0, 8.0))));
            if e.show(&mut inner, x.look, x.rt, &x.session.wake, &crate::page::Style { theme: x.theme, size: x.font_size }, x.focused) {
                self.editor.take().unwrap().close();
                (0..2).for_each(|i| self.load(i, x.session, x.rt, None));
            }
        } else if let Some(v) = &mut self.viewer {
            let rect = ui.available_rect_before_wrap();
            pane(ui, rect, x, true);
            let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(12.0, 8.0))));
            match v.show(&mut inner, x.rt, &x.session.wake, &crate::page::Style { theme: x.theme, size: x.font_size }, x.focused) {
                None => {}
                Some(Done::Close) => self.viewer = None,
                Some(Done::Edit(line, encoding)) => {
                    self.editor = Some(Editor::open(x.rt, x.session.wake.clone(), v.disk.clone(), v.path.clone(), line, encoding));
                    self.viewer = None;
                    ui.ctx().request_repaint();
                }
            }
        } else {
            let all = ui.available_rect_before_wrap();
            let gap = look::GAP as f32;
            let body = all.with_max_y(all.bottom() - 34.0 - gap);
            let half = (body.width() - gap) / 2.0;
            let rects = [body.with_max_x(body.left() + half), body.with_min_x(body.right() - half)];
            for (side, rect) in rects.into_iter().enumerate() {
                self.panel(ui, x, side, rect, &mut act);
            }
            self.dragging(ui, x, rects, &mut act);
            self.key_bar(ui, all.with_min_y(all.bottom() - 34.0), &mut act);
            if act.is_none() && x.focused {
                act = self.keyboard(ui);
            }
            self.dialogs(ui.ctx(), x);
        }
        if let Some(a) = act {
            self.act(ui.ctx(), x, a);
        }
    }

    /// Tells which session this is, in its color.
    fn header(&self, ui: &mut egui::Ui, x: &Surroundings<'_>, act: &mut Option<Act>) {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 50.0), Sense::hover());
        let hue = look::hue(x.title);
        let p = ui.painter();
        p.rect_filled(rect, look::RADIUS, pal().glass);
        p.rect_filled(rect, look::RADIUS, hue.gamma_multiply(0.14));
        p.rect_stroke(rect, look::RADIUS, Stroke::new(1.0, hue.gamma_multiply(0.6)), StrokeKind::Inside);
        look::avatar(p, Rect::from_min_size(rect.min + vec2(8.0, 7.0), vec2(36.0, 36.0)), x.title, true);
        let inner = Rect::from_min_max(rect.min + vec2(54.0, 0.0), rect.max - vec2(10.0, 0.0));
        let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(egui::Layout::right_to_left(egui::Align::Center)));
        if ui.button("Terminal").on_hover_text("Ctrl+Shift+F, F10").clicked() {
            *act = Some(Act::Terminal);
        }
        if self.server.has_root() {
            let b = egui::Button::new(RichText::new("root  ×").color(pal().danger).strong());
            if ui.add(b).on_hover_text("Whatever your own rights are not enough for is done as root.\nClick to give this up now.").clicked() {
                *act = Some(Act::LeaveRoot);
            }
        }
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.add_space(6.0);
                ui.add(egui::Label::new(RichText::new(format!("Files on {}", x.title)).size(16.0).strong()).truncate());
                ui.add(egui::Label::new(RichText::new(x.address).size(12.0).color(pal().muted)).truncate());
            });
        });
    }

    fn panel(&mut self, ui: &mut egui::Ui, x: &Surroundings<'_>, side: usize, rect: Rect, act: &mut Option<Act>) {
        let active = self.active == side;
        pane(ui, rect, x, active);
        let mut ui = ui.new_child(egui::UiBuilder::new().id_salt(("panel", side)).max_rect(rect.shrink2(vec2(8.0, 8.0))));
        let ui = &mut ui;
        ui.set_clip_rect(rect.intersect(ui.clip_rect()));
        // Below the rows, for clicks next to them.
        let ground = ui.interact(rect, ui.scope_id().with("ground"), Sense::click());
        if ground.clicked() || ground.secondary_clicked() {
            self.active = side;
        }
        if ground.clicked() {
            self.sides[side].clear();
        }
        let here = self.sides[side].here;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let name = if here { "This computer" } else { x.title };
            let text = RichText::new(format!("       {}", short(name, 16))).strong();
            let place = ui.add(egui::Button::new(text).min_size(vec2(0.0, 28.0)));
            let icon = Rect::from_center_size(pos2(place.rect.left() + 18.0, place.rect.center().y), vec2(16.0, 16.0));
            if here { screen(ui.painter(), icon.center()) } else { ui.painter().rect_filled(icon.shrink(2.0), 4.0, look::hue(x.title));  }
            egui::Popup::menu(&place).show(|ui| {
                ui.set_min_width(180.0);
                for (h, name) in [(true, "This computer"), (false, x.title)] {
                    if ui.selectable_label(h == here, name).clicked() {
                        *act = Some(Act::Place(side, h));
                    }
                }
            });
            if small(ui, "The folder above (Backspace)", |p, c, l| {
                p.line(vec![c + vec2(-4.0, -1.0), c + vec2(0.0, -5.0), c + vec2(4.0, -1.0)], l);
                p.line_segment([c + vec2(0.0, -5.0), c + vec2(0.0, 5.0)], l);
            }) {
                self.active = side;
                *act = Some(Act::Up);
            }
            let s = &mut self.sides[side];
            let mut path = s.typed.clone().unwrap_or(s.path.clone());
            let hint = if s.loading { "Loading…" } else if here { "Drives" } else { "" };
            let w = ui.available_width() - 34.0;
            let e = ui.add(egui::TextEdit::singleline(&mut path).hint_text(hint).desired_width(w).margin(Margin::symmetric(8, 5)));
            if e.has_focus() || e.changed() {
                self.active = side;
                s.typed = Some(path.clone());
            }
            if e.lost_focus() {
                if ui.input(|i| i.key_pressed(Key::Enter)) && !path.trim().is_empty() {
                    *act = Some(Act::Go(side, path.trim().to_owned()));
                }
                s.typed = None;
            }
            if small(ui, "Look again (Ctrl+R)", |p, c, l| {
                let arc = (0..=20).map(|i| { let a = -0.6 + i as f32 * 0.26; c + vec2(a.cos(), a.sin()) * 5.0 }).collect::<Vec<_>>();
                let start = arc[0];
                p.line(arc, l);
                p.line(vec![start + vec2(-4.0, 0.5), start + vec2(0.6, 0.5), start + vec2(0.6, -4.0)], l);
            }) {
                *act = Some(Act::Refresh);
            }
        });
        let columns = Columns::new(ui.available_rect_before_wrap(), !here);
        self.titles(ui, &columns);
        let s = &mut self.sides[side];
        let foot = 24.0;
        if let Some(why) = &s.problem {
            ui.add_space(20.0);
            ui.vertical_centered(|ui| {
                ui.colored_label(pal().danger, why);
                if ui.button("Try again").clicked() {
                    *act = Some(Act::Go(side, s.path.clone()));
                }
            });
            return;
        }
        if s.path.is_empty() && s.all.is_empty() {
            ui.add_space(20.0);
            let text = if s.loading { "Loading…" } else { "Not connected" };
            ui.vertical_centered(|ui| ui.label(RichText::new(text).color(pal().muted)));
            return;
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        let height = ui.available_height() - foot;
        let mut area = egui::ScrollArea::vertical().id_salt("list").auto_shrink(false).max_height(height).min_scrolled_height(height);
        let page = ((height / ROW) as usize).max(1);
        ui.data_mut(|d| d.insert_temp(egui::Id::unique("files page"), page));
        if std::mem::take(&mut s.follow) {
            let top = s.cursor as f32 * ROW;
            area = area.vertical_scroll_offset(s.offset.clamp((top + ROW - height).max(0.0), top.max(0.0)));
        }
        let cut: HashSet<String> = COPIED.lock().unwrap().as_ref().filter(|c| c.cut && c.disk.same(&if here { Disk::Here } else { Disk::Server(self.server.clone()) }))
            .map(|c| c.paths.iter().map(|p| split(p)).filter(|p| p.0 == s.path).map(|p| p.1).collect()).unwrap_or_default();
        let rows = s.rows();
        let mut clicked = None;
        let shown = area.show_rows(ui, ROW, rows, |ui, range| {
            for row in range {
                let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click_and_drag());
                let s = &self.sides[side];
                let entry = s.entry(row);
                let marked = entry.is_some_and(|e| s.marked.contains(&e.name));
                let picked = row == s.cursor && s.picked();
                let p = ui.painter();
                if marked || picked && active {
                    p.rect_filled(rect, 6.0, pal().select);
                } else if picked || row == s.cursor && active {
                    p.rect_filled(rect, 6.0, pal().hover);
                } else if r.hovered() {
                    p.rect_filled(rect, 6.0, pal().card);
                }
                if row == s.cursor && active {
                    p.rect_stroke(rect, 6.0, Stroke::new(1.0, pal().accent), StrokeKind::Inside);
                }
                let faint = entry.is_some_and(|e| e.hidden || cut.contains(&e.name));
                draw_row(p, rect, &columns, entry, faint);
                if r.clicked() || r.double_clicked() || r.secondary_clicked() || r.drag_started() {
                    clicked = Some((row, r.double_clicked(), r.secondary_clicked(), r.drag_started()));
                }
                r.context_menu(|ui| self.menu(ui, side, act));
            }
        });
        self.sides[side].offset = shown.state.clamped_offset().y;
        ground.context_menu(|ui| self.menu(ui, side, act));
        if let Some((row, twice, right, drag)) = clicked {
            self.active = side;
            let m = ui.input(|i| i.modifiers);
            let s = &mut self.sides[side];
            s.click(row, m.shift && !drag, m.command && !right && !drag, right || drag);
            if twice {
                *act = Some(Act::Open);
            }
            if drag && s.entry(row).is_some() {
                self.drag = Some(side);
            }
        }
        let s = &self.sides[side];
        let (mut n, mut bytes) = (0, 0);
        let picked = s.entry(s.cursor).filter(|_| s.picked());
        for e in s.all.iter().filter(|e| s.marked.contains(&e.name)).chain(picked) {
            (n, bytes) = (n + 1, bytes + e.meta.size);
        }
        let text = if n > 0 {
            format!("{n} selected, {}", size(bytes))
        } else {
            let dirs = s.list.iter().filter(|i| s.all[**i].meta.dir).count();
            let count = |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
            format!("{}, {}", count(dirs, "folder"), count(s.list.len() - dirs, "file"))
        };
        let at = pos2(rect.left() + 14.0, rect.bottom() - 17.0);
        ui.painter().text(at, Align2::LEFT_CENTER, text, FontId::proportional(12.0), pal().muted);
        if s.loading {
            ui.painter().text(pos2(rect.right() - 14.0, at.y), Align2::RIGHT_CENTER, "Loading…", FontId::proportional(12.0), pal().muted);
        }
    }

    /// Titles of the columns; a click sorts by them.
    fn titles(&mut self, ui: &mut egui::Ui, c: &Columns) {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
        let mut sort = self.sort;
        let mut title = |column, text: &str, from: f32, to: f32, right: bool| {
            let cell = Rect::from_min_max(pos2(from, rect.top()), pos2(to, rect.bottom()));
            let r = ui.interact(cell, ui.scope_id().with(text), Sense::click());
            let on = self.sort.0 == column;
            let color = if r.hovered() || on { pal().text } else { pal().muted };
            let g = ui.painter().layout_no_wrap(text.to_owned(), FontId::proportional(12.0), color);
            let x = if right { to - g.size().x } else { from };
            let end = if right { x - 9.0 } else { x + g.size().x + 9.0 };
            ui.painter().galley(pos2(x, rect.center().y - g.size().y / 2.0), g, color);
            if on {
                let d = if self.sort.1 { -2.5 } else { 2.5 };
                let y = rect.center().y;
                ui.painter().line(vec![pos2(end - 3.5, y + d / 2.0), pos2(end, y - d / 2.0), pos2(end + 3.5, y + d / 2.0)], Stroke::new(1.3, color));
            }
            if r.clicked() {
                sort = (column, on && !self.sort.1);
            }
        };
        title(Column::Name, "Name", c.name.0, c.name.1, false);
        title(Column::Size, "Size", c.size - 60.0, c.size, true);
        if let Some(t) = c.time {
            title(Column::Time, "Changed", t, t + 90.0, false);
        }
        if let Some(r) = c.rights {
            title(Column::Rights, "Rights", r, r + 70.0, false);
        }
        if sort != self.sort {
            self.sort = sort;
            for s in &mut self.sides {
                let name = s.name_at(s.cursor);
                s.arrange(sort);
                s.cursor = name.and_then(|n| s.row_of(&n)).unwrap_or(0);
                (s.anchor, s.follow) = (s.cursor, true);
            }
        }
    }

    fn menu(&mut self, ui: &mut egui::Ui, side: usize, act: &mut Option<Act>) {
        ui.set_min_width(230.0);
        let s = &self.sides[side];
        let entry = s.entry(s.cursor);
        let some = !s.chosen().is_empty();
        let single = s.marked.len() < 2 && entry.is_some();
        let (dir, server) = (entry.is_some_and(|e| e.meta.dir), !s.here);
        let can_paste = pasteable().is_some();
        let other = self.sides[1 - side].path.clone();
        let mut item = |on: bool, text: &str, key: &str, a: Act| {
            if ui.add_enabled(on, egui::Button::new(text).shortcut_text(key)).clicked() {
                *act = Some(a);
            }
        };
        item(single, if dir || server { "Open" } else { "Open with Windows" }, "Enter", Act::Open);
        item(single && !dir, "View", "F3", Act::View);
        item(single && !dir, "Edit", "F4", Act::Edit);
        item(some && !other.is_empty(), "Copy to the other panel", "F5", Act::Copy);
        item(some && !other.is_empty(), "Move to the other panel", "F6", Act::Move);
        ui.separator();
        let mut item = |on: bool, text: &str, key: &str, a: Act| {
            if ui.add_enabled(on, egui::Button::new(text).shortcut_text(key)).clicked() {
                *act = Some(a);
            }
        };
        item(some, "Copy", "Ctrl+C", Act::ToClipboard(false));
        item(some, "Cut", "Ctrl+X", Act::ToClipboard(true));
        item(can_paste, "Paste", "Ctrl+V", Act::Paste);
        item(true, "Copy the path", "Ctrl+Shift+C", Act::CopyPath);
        ui.separator();
        let mut item = |on: bool, text: &str, key: &str, a: Act| {
            if ui.add_enabled(on, egui::Button::new(text).shortcut_text(key)).clicked() {
                *act = Some(a);
            }
        };
        item(single && some, "Rename…", "F2", Act::Rename);
        item(some, "Delete…", "F8", Act::Delete);
        if server {
            item(some, "Owner and rights…", "Ctrl+P", Act::Rights);
        }
        ui.separator();
        let mut item = |text: &str, key: &str, a: Act| {
            if ui.add(egui::Button::new(text).shortcut_text(key)).clicked() {
                *act = Some(a);
            }
        };
        item("New folder…", "F7", Act::NewFolder);
        item("New file…", "Shift+F4", Act::NewFile);
        item("Select all", "Ctrl+A", Act::MarkAll);
        if act.is_some() {
            self.active = side;
            ui.close();
        }
    }

    fn key_bar(&self, ui: &mut egui::Ui, rect: Rect, act: &mut Option<Act>) {
        let s = &self.sides[self.active];
        let (some, dir) = (!s.chosen().is_empty(), s.entry(s.cursor).is_some_and(|e| e.meta.dir));
        let keys = [
            ("F2", "Rename", Act::Rename, some && s.marked.len() < 2), ("F3", "View", Act::View, some && !dir && s.marked.len() < 2), ("F4", "Edit", Act::Edit, some && !dir && s.marked.len() < 2), ("F5", "Copy", Act::Copy, some),
            ("F6", "Move", Act::Move, some), ("F7", "New folder", Act::NewFolder, true), ("F8", "Delete", Act::Delete, some),
        ];
        let w = (rect.width() - 6.0 * (keys.len() - 1) as f32) / keys.len() as f32;
        for (i, (key, name, a, on)) in keys.into_iter().enumerate() {
            let r = Rect::from_min_size(rect.min + vec2(i as f32 * (w + 6.0), 0.0), vec2(w, rect.height()));
            let resp = ui.interact(r, ui.scope_id().with(key), if on { Sense::click() } else { Sense::hover() });
            let p = ui.painter();
            p.rect_filled(r, 10.0, if on && resp.hovered() { pal().hover } else { pal().glass });
            p.rect_stroke(r, 10.0, Stroke::new(1.0, pal().edge), StrokeKind::Inside);
            let dim = |c: Color32| if on { c } else { c.gamma_multiply(0.45) };
            let k = p.layout_no_wrap(key.into(), FontId::proportional(12.0), dim(pal().accent));
            let n = p.layout_no_wrap(name.into(), FontId::proportional(13.5), dim(pal().text));
            let x = r.center().x - (k.size().x + 7.0 + n.size().x) / 2.0;
            let next = x + k.size().x + 7.0;
            p.galley(pos2(x, r.center().y - k.size().y / 2.0), k, pal().accent);
            p.galley(pos2(next, r.center().y - n.size().y / 2.0), n, pal().text);
            if resp.clicked() {
                *act = Some(a);
            }
        }
    }

    /// Rows dragged to the other panel, and files dragged here from Explorer.
    fn dragging(&mut self, ui: &egui::Ui, x: &Surroundings<'_>, rects: [Rect; 2], act: &mut Option<Act>) {
        let ctx = ui.ctx();
        let (pos, released, cut) = ctx.input(|i| (i.pointer.latest_pos(), i.pointer.any_released(), i.modifiers.shift));
        let (coming, dropped) = ctx.input(|i| (!i.raw.hovered_files.is_empty(), i.raw.dropped_files.iter().map(|f| f.path().to_owned()).collect::<Vec<_>>()));
        // Windows doesn't tell where the pointer is, so it is the server if there is just one.
        let target = match self.sides.iter().filter(|s| !s.here).count() {
            1 => self.sides.iter().position(|s| !s.here).unwrap(),
            _ => self.active,
        };
        let glow = |side: usize| {
            let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("drop")));
            p.rect_stroke(rects[side], look::RADIUS, Stroke::new(2.0, pal().accent), StrokeKind::Inside);
            p
        };
        if coming {
            glow(target);
        }
        if !dropped.is_empty() && x.focused {
            *act = Some(Act::Dropped(target, dropped));
        }
        let Some(from) = self.drag else { return };
        let to = 1 - from;
        let over = pos.is_some_and(|p| rects[to].contains(p));
        if released || !ctx.input(|i| i.pointer.any_down()) {
            self.drag = None;
            if over && released {
                *act = Some(Act::Drop { from, cut });
            }
            return;
        }
        if let Some(pos) = pos {
            let chosen = self.sides[from].chosen();
            let what = if chosen.len() == 1 { split(&chosen[0]).1 } else { format!("{} items", chosen.len()) };
            let p = if over { glow(to) } else { ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("drop"))) };
            let g = p.layout_no_wrap(format!("{} {what}", if cut { "Move" } else { "Copy" }), FontId::proportional(13.0), pal().text);
            let r = Rect::from_min_size(pos + vec2(14.0, 10.0), g.size() + vec2(16.0, 10.0));
            p.rect_filled(r, 8.0, pal().menu);
            p.rect_stroke(r, 8.0, Stroke::new(1.0, pal().edge), StrokeKind::Inside);
            p.galley(r.min + vec2(8.0, 5.0), g, pal().text);
            ctx.set_cursor_icon(if over { egui::CursorIcon::Copy } else { egui::CursorIcon::Grabbing });
        }
    }

    fn keyboard(&mut self, ui: &mut egui::Ui) -> Option<Act> {
        let id = ui.scope_id().with("keys");
        let ctx = ui.ctx().clone();
        // Typing a path has the keyboard for itself.
        if ctx.memory(|m| m.focused().is_some_and(|f| f != id)) || self.sides.iter().any(|s| s.typed.is_some()) {
            return None;
        }
        ui.interact(Rect::NOTHING, id, Sense::focusable_noninteractive());
        ui.memory_mut(|m| {
            m.request_focus(id);
            m.set_focus_lock_filter(id, egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true });
        });
        let page = ctx.data(|d| d.get_temp::<usize>(egui::Id::unique("files page"))).unwrap_or(10) as isize;
        let (events, now) = ui.input(|i| (i.events.clone(), i.time));
        let mut act = None;
        for e in events {
            let side = self.active;
            let s = &mut self.sides[side];
            match e {
                egui::Event::Copy => act = Some(Act::ToClipboard(false)),
                egui::Event::Cut => act = Some(Act::ToClipboard(true)),
                egui::Event::Paste(_) => act = Some(Act::Paste),
                // Like in Explorer: jumps to the name that begins with these letters.
                egui::Event::Text(t) if t != " " || now - self.search.1 < 1.0 => {
                    if now - self.search.1 > 1.0 {
                        self.search.0.clear();
                    }
                    self.search.0 += &t.to_lowercase();
                    self.search.1 = now;
                    let first = s.list.iter().position(|i| s.all[*i].name.to_lowercase().starts_with(&self.search.0));
                    if let Some(i) = first {
                        s.click(i + s.up() as usize, false, false, false);
                        s.follow = true;
                    }
                }
                egui::Event::Key { key, pressed: true, modifiers: m, .. } => {
                    let step = match key {
                        Key::ArrowUp => -1,
                        Key::ArrowDown => 1,
                        Key::PageUp => -page,
                        Key::PageDown => page,
                        Key::Home => isize::MIN / 2,
                        Key::End => isize::MAX / 2,
                        _ => 0,
                    };
                    if step != 0 {
                        s.move_by(step, m.shift);
                        continue;
                    }
                    let typing = now - self.search.1 < 1.0 && !self.search.0.is_empty();
                    act = match key {
                        Key::Tab if !m.ctrl => {
                            self.active = 1 - side;
                            None
                        }
                        Key::Enter => Some(Act::Open),
                        Key::Backspace => Some(Act::Up),
                        Key::F2 => Some(Act::Rename),
                        Key::F4 if m.shift => Some(Act::NewFile),
                        Key::F3 => Some(Act::View),
                        Key::F4 if !m.alt => Some(Act::Edit),
                        Key::F5 => Some(Act::Copy),
                        Key::F6 => Some(Act::Move),
                        Key::F7 => Some(Act::NewFolder),
                        Key::F8 | Key::Delete => Some(Act::Delete),
                        Key::F10 => Some(Act::Terminal),
                        Key::R if m.command => Some(Act::Refresh),
                        Key::A if m.command => Some(Act::MarkAll),
                        Key::P if m.command => Some(Act::Rights),
                        Key::C if m.command && m.shift => Some(Act::CopyPath),
                        Key::Insert if m.command => Some(Act::ToClipboard(false)),
                        Key::Insert | Key::Space if !typing && !m.shift => {
                            s.toggle(s.cursor);
                            s.move_by(1, false);
                            None
                        }
                        Key::Escape => {
                            s.clear();
                            None
                        }
                        _ => continue,
                    };
                }
                _ => {}
            }
        }
        act
    }

    fn act(&mut self, ctx: &egui::Context, x: &Surroundings<'_>, a: Act) {
        let side = self.active;
        let chosen = self.sides[side].chosen();
        let entry = self.sides[side].entry(self.sides[side].cursor).cloned();
        let path = self.sides[side].path.clone();
        match a {
            Act::Go(side, path) => {
                let up = split(&self.sides[side].path);
                let select = (up.0 == path).then_some(up.1);
                self.visit(side, path, x.session, x.rt, select);
            }
            Act::Up => {
                if let Some(up) = parent(&path) {
                    // The cursor lands on the folder one comes from.
                    let name = split(&path).1;
                    let name = if up.is_empty() { path } else { name };
                    self.visit(side, up, x.session, x.rt, Some(name));
                }
            }
            Act::Open => match entry {
                None => self.act(ctx, x, Act::Up),
                Some(e) if e.meta.dir => self.visit(side, join(&path, &e.name), x.session, x.rt, None),
                Some(e) if self.sides[side].here && cfg!(windows) => {
                    let (path, shared, wake) = (join(&path, &e.name), x.session.shared.clone(), x.session.wake.clone());
                    // Windows may take its time.
                    std::thread::spawn(move || if let Err(e) = local::open(&path) {
                        shared.lock().unwrap().notice = Some((e.to_string(), true));
                        wake();
                    });
                }
                Some(_) => self.act(ctx, x, Act::Edit),
            },
            Act::View => if let Some(e) = entry.filter(|e| !e.meta.dir) {
                self.viewer = Some(Viewer::open(x.rt, x.session.wake.clone(), self.disk(side), join(&path, &e.name), 0, None));
            },
            Act::Edit => if let Some(e) = entry.filter(|e| !e.meta.dir) {
                self.editor = Some(Editor::open(x.rt, x.session.wake.clone(), self.disk(side), join(&path, &e.name), 0, None));
            },
            Act::Terminal => self.open = false,
            Act::LeaveRoot => {
                let (server, wake) = (self.server.clone(), x.session.wake.clone());
                x.rt.spawn(async move {
                    server.give_up_root().await;
                    wake();
                });
            }
            Act::Refresh => (0..2).for_each(|i| self.load(i, x.session, x.rt, None)),
            Act::MarkAll => {
                let s = &mut self.sides[side];
                s.marked = s.list.iter().map(|i| s.all[*i].name.clone()).collect();
            }
            Act::Place(side, here) => {
                let s = &mut self.sides[side];
                self.active = side;
                if s.here != here {
                    let path = std::mem::take(&mut s.other);
                    let path = if path.is_empty() && here { std::env::var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).unwrap_or_default() } else { path };
                    *s = Side { here, other: std::mem::take(&mut s.path), path: path.clone(), ..Default::default() };
                    self.visit(side, path, x.session, x.rt, None);
                }
            }
            Act::CopyPath => {
                let text = if chosen.is_empty() { path } else { chosen.join("\n") };
                ctx.copy_text(text);
            }
            Act::ToClipboard(cut) => if !chosen.is_empty() {
                self.to_clipboard(x, side, chosen, cut);
            },
            Act::Paste => match pasteable() {
                None => self.say(x, "There are no files on the clipboard".into(), false),
                Some((disk, paths, cut)) => {
                    if cut {
                        *COPIED.lock().unwrap() = None;
                    }
                    self.send(x, disk, paths, side, cut);
                }
            },
            Act::Drop { from, cut } => {
                let paths = self.sides[from].chosen();
                self.send(x, self.disk(from), paths, 1 - from, cut);
            }
            Act::Dropped(side, list) => {
                let paths = list.iter().filter_map(|p| p.to_str().map(str::to_owned)).collect();
                self.send(x, Disk::Here, paths, side, false);
            }
            _ if path.is_empty() => self.say(x, "Open a folder first".into(), true),
            Act::NewFolder => self.ask(Dialog::NewFolder(side, String::new())),
            Act::NewFile => self.ask(Dialog::NewFile(side, String::new())),
            Act::Rename => if let Some(e) = entry {
                self.ask(Dialog::Rename(side, e.name.clone(), e.name));
            },
            _ if chosen.is_empty() => {}
            Act::Delete => self.ask(Dialog::Delete(side, chosen)),
            Act::Copy | Act::Move => self.ask(Dialog::Send { from: side, cut: a == Act::Move, paths: chosen }),
            Act::Rights => if !self.sides[side].here {
                let all: Vec<_> = self.sides[side].all.iter().filter(|e| chosen.contains(&join(&path, &e.name))).collect();
                let mode = all.first().and_then(|e| e.meta.mode).unwrap_or(0o644);
                let folders = all.iter().any(|e| e.meta.dir);
                let (server, first, events, wake) = (self.server.clone(), chosen[0].clone(), self.events.clone(), x.session.wake.clone());
                x.rt.spawn(async move {
                    if let Ok(name) = server.command(&first, &format!("stat -c %U:%G -- {}", quote(&first))).await {
                        events.lock().unwrap().push(Event::Owner(name.trim().to_owned()));
                        wake();
                    }
                });
                self.ask(Dialog::Rights { paths: chosen, mode, owner: String::new(), old: (mode, String::new()), folders, inside: false });
            },
        }
    }

    fn ask(&mut self, d: Dialog) {
        self.dialog = Some(d);
        self.focus_dialog = true;
    }

    fn to_clipboard(&self, x: &Surroundings<'_>, side: usize, paths: Vec<String>, cut: bool) {
        let disk = self.disk(side);
        let n = paths.len();
        let mark = |number| *COPIED.lock().unwrap() = Some(Copied { disk: disk.clone(), paths: paths.clone(), cut, number });
        let items = if n == 1 { split(&paths[0]).1 } else { format!("{n} items") };
        match &disk {
            // Explorer would copy, not move, so this is only for the panels.
            _ if cut => {
                mark(clip::number());
                self.say(x, format!("Cut {items}. Paste it in a panel."), false);
            }
            Disk::Here => {
                let list: Vec<_> = paths.iter().map(Into::into).collect();
                match clip::offer_here(&list) {
                    Ok(()) => self.say(x, format!("Copied {items}"), false),
                    Err(e) => self.say(x, e.to_string(), true),
                }
                mark(clip::number());
            }
            Disk::Server(s) => {
                mark(clip::number());
                let job = session::offer(s.clone(), paths.clone(), x.session.shared.clone(), x.session.wake.clone());
                let mine = paths.clone();
                let job = async move {
                    let r = job.await;
                    // Still the last thing that was copied here.
                    if let Some(c) = &mut *COPIED.lock().unwrap() && c.paths == mine {
                        c.number = clip::number();
                    }
                    r
                };
                x.rt.spawn(session::report(job, x.session.shared.clone(), x.session.wake.clone()));
            }
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context, x: &Surroundings<'_>) {
        let focus = std::mem::take(&mut self.focus_dialog);
        let Some(d) = &mut self.dialog else { return };
        // Opened by Enter in this very frame it must not be answered by it.
        let enter = !focus && ctx.input(|i| i.key_pressed(Key::Enter));
        let (mut yes, mut no) = (false, false);
        let buttons = |ui: &mut egui::Ui, on: bool, text: &str, yes: &mut bool, no: &mut bool| {
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                *yes = ui.add_enabled(on, primary(text)).clicked() || on && enter;
                *no |= ui.add(secondary("Cancel")).clicked();
            });
        };
        let list = |ui: &mut egui::Ui, paths: &[String]| {
            for p in paths.iter().take(8) {
                ui.label(RichText::new(short(&split(p).1, 60)).monospace());
            }
            if paths.len() > 8 {
                ui.label(format!("and {} more", paths.len() - 8));
            }
        };
        let place = |s: &Side| format!("{} on {}", s.path, if s.here { "this computer" } else { x.title });
        match d {
            Dialog::NewFolder(side, name) | Dialog::NewFile(side, name) | Dialog::Rename(side, _, name) => {
                let s = &self.sides[*side];
                let wrong = name.is_empty() || name.contains('/') || [".", ".."].contains(&name.as_str()) || s.here && files::safe_name(name) != *name;
                let used = s.all.iter().any(|e| e.name == *name);
                let (title, button, old) = match &self.dialog {
                    Some(Dialog::NewFolder(..)) => ("New folder", "Create", None),
                    Some(Dialog::NewFile(..)) => ("New file", "Create", None),
                    Some(Dialog::Rename(_, old, _)) => ("Rename", "Rename", Some(old.clone())),
                    _ => return,
                };
                let at = place(s);
                let (Some(Dialog::NewFolder(_, name)) | Some(Dialog::NewFile(_, name)) | Some(Dialog::Rename(_, _, name))) = &mut self.dialog else { return };
                no |= x.look.modal(ctx, "name", title, |ui| {
                    ui.label(RichText::new(format!("in {at}")).color(pal().muted));
                    let mut out = egui::TextEdit::singleline(name).desired_width(360.0).margin(Margin::symmetric(8, 7)).show(ui);
                    if focus {
                        out.response.request_focus();
                        // The ending usually stays.
                        let n = name.rfind('.').filter(|i| *i > 0).map_or(name.len(), |i| i);
                        let range = egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(name[..n].chars().count()));
                        out.state.cursor.set_char_range(Some(range));
                        out.state.store(ui.ctx(), out.response.id);
                    }
                    if used && old.as_ref() != Some(name) {
                        ui.colored_label(pal().danger, "This name is taken");
                    }
                    buttons(ui, !wrong && !used, button, &mut yes, &mut no);
                });
            }
            Dialog::Delete(side, paths) => {
                let s = &self.sides[*side];
                no |= x.look.modal(ctx, "delete files", if paths.len() == 1 { "Delete this?" } else { "Delete these?" }, |ui| {
                    ui.label(RichText::new(format!("from {}", place(s))).color(pal().muted));
                    list(ui, paths);
                    ui.add_space(4.0);
                    let folders = s.all.iter().any(|e| e.meta.dir && paths.contains(&join(&s.path, &e.name)));
                    ui.label(match (s.here && cfg!(windows), folders) {
                        (true, _) => "It goes to the recycle bin.",
                        (_, true) => "Folders are deleted with everything inside. This can't be undone.",
                        _ => "This can't be undone.",
                    });
                    buttons(ui, true, "Delete", &mut yes, &mut no);
                });
            }
            Dialog::Send { from, cut, paths } => {
                let to = &self.sides[1 - *from];
                let verb = if *cut { "Move" } else { "Copy" };
                no |= x.look.modal(ctx, "send", &format!("{verb} {}", if paths.len() == 1 { "this?".into() } else { format!("{} items?", paths.len()) }), |ui| {
                    list(ui, paths);
                    ui.add_space(4.0);
                    ui.label(RichText::new(format!("to {}", place(to))).color(pal().muted));
                    buttons(ui, !to.path.is_empty(), verb, &mut yes, &mut no);
                });
            }
            Dialog::Rights { paths, mode, owner, old, folders, inside } => {
                no |= x.look.modal(ctx, "rights", "Owner and rights", |ui| {
                    list(ui, paths);
                    ui.add_space(8.0);
                    egui::Grid::new("mode").num_columns(4).spacing([18.0, 6.0]).show(ui, |ui| {
                        ui.label("");
                        for t in ["Read", "Write", "Run / enter"] {
                            ui.label(RichText::new(t).color(pal().muted));
                        }
                        ui.end_row();
                        for (who, shift) in [("Owner", 6), ("Group", 3), ("Others", 0)] {
                            ui.label(who);
                            for bit in [4, 2, 1] {
                                let mut on = *mode & bit << shift != 0;
                                if ui.checkbox(&mut on, "").changed() {
                                    *mode ^= bit << shift;
                                }
                            }
                            ui.end_row();
                        }
                    });
                    ui.label(RichText::new(format!("{:03o}   {}", mode, rights(*mode))).monospace());
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.label("Owner:group");
                        ui.add(egui::TextEdit::singleline(owner).hint_text("user:group").desired_width(200.0).margin(Margin::symmetric(8, 5)));
                    });
                    if *folders {
                        ui.checkbox(inside, "Also for everything inside the folders");
                    }
                    let fine = owner.is_empty() || owner.chars().all(|c| c.is_alphanumeric() || "._-:$@+\\".contains(c)) && !owner.starts_with('-');
                    buttons(ui, fine && (*mode != old.0 || *owner != old.1 || *inside), "Apply", &mut yes, &mut no);
                });
            }
        }
        if !(yes || no) {
            return;
        }
        let d = self.dialog.take();
        ctx.request_repaint();
        if no {
            return;
        }
        let disk = |i: usize| self.disk(i);
        match d {
            Some(Dialog::NewFolder(side, name)) => self.make(x, side, &name, true),
            Some(Dialog::NewFile(side, name)) => self.make(x, side, &name, false),
            Some(Dialog::Rename(side, old, new)) => {
                let (d, dir) = (disk(side), self.sides[side].path.clone());
                let (from, to) = (join(&dir, &old), join(&dir, &new));
                self.job(x, async move { d.rename(&from, &to).await.map(|()| String::new()) });
                self.expect(side, &new);
            }
            Some(Dialog::Delete(side, paths)) => {
                let (d, shared, wake) = (disk(side), x.session.shared.clone(), x.session.wake.clone());
                self.sides[side].clear();
                self.job(x, async move {
                    // Without a number: nobody knows how much is inside.
                    let progress = Arc::new(Progress::default());
                    shared.lock().unwrap().transfers.push(("Deleting…".into(), progress.clone()));
                    let busy = progress.begin("");
                    wake();
                    let r = d.remove(&paths, &progress).await;
                    drop(busy);
                    shared.lock().unwrap().transfers.retain(|t| !Arc::ptr_eq(&t.1, &progress));
                    r.map(|()| if paths.len() == 1 { format!("Deleted {}", paths[0]) } else { format!("Deleted {} items", paths.len()) })
                });
            }
            Some(Dialog::Send { from, cut, paths }) => {
                let d = disk(from);
                self.sides[from].clear();
                self.send(x, d, paths, 1 - from, cut);
            }
            Some(Dialog::Rights { paths, mode, owner, old, inside, .. }) => {
                let server = self.server.clone();
                let command = rights_command(&paths, (mode != old.0 || inside).then_some(mode), Some(owner).filter(|o| !o.is_empty() && (*o != old.1 || inside)).as_deref(), inside);
                self.job(x, async move { server.command(&paths[0], &command).await.map(|_| String::new()) });
            }
            None => {}
        }
    }

    fn make(&mut self, x: &Surroundings<'_>, side: usize, name: &str, folder: bool) {
        let (d, path) = (self.disk(side), join(&self.sides[side].path, name));
        self.job(x, async move { if folder { d.make_dir(&path).await } else { d.make_file(&path).await }.map(|()| String::new()) });
        self.expect(side, name);
    }

    /// Puts the cursor on a name that is about to appear.
    fn expect(&mut self, side: usize, name: &str) {
        let s = &mut self.sides[side];
        s.clear();
        s.all.push(Entry { name: name.into(), meta: Default::default(), link: None, hidden: false });
        s.arrange(self.sort);
        s.cursor = s.row_of(name).unwrap_or(0);
    }
}

/// Files for pasting: those copied in a panel if nothing came after them.
fn pasteable() -> Option<(Disk, Vec<String>, bool)> {
    if let Some(c) = &*COPIED.lock().unwrap() && c.number == clip::number() {
        return Some((c.disk.clone(), c.paths.clone(), c.cut));
    }
    let list: Vec<_> = clip::files().iter().filter_map(|p| p.to_str().map(str::to_owned)).collect();
    (!list.is_empty()).then_some((Disk::Here, list, false))
}

fn rights_command(paths: &[String], mode: Option<u32>, owner: Option<&str>, inside: bool) -> String {
    let list = paths.iter().map(|p| quote(p)).collect::<Vec<_>>().join(" ");
    let all = if inside { "-R " } else { "" };
    let mut out = vec![];
    // First the owner: changing it may take away special rights.
    if let Some(o) = owner {
        out.push(format!("chown {all}-- {} {list}", quote(o)));
    }
    if let Some(m) = mode {
        let who = |shift: u32| [(4, 'r'), (2, 'w'), (1, if inside { 'X' } else { 'x' })].into_iter().filter(|(b, _)| m & b << shift != 0).map(|b| b.1).collect::<String>();
        // Inside folders "run" is only for those files that could be run before.
        out.push(format!("chmod {all}-- u={},g={},o={} {list}", who(6), who(3), who(0)));
    }
    out.join(" && ")
}

impl Side {
    /// The first row leads to the folder above.
    fn up(&self) -> bool {
        parent(&self.path).is_some() && (!self.here || cfg!(windows) || self.path != "/")
    }

    fn rows(&self) -> usize {
        self.list.len() + self.up() as usize
    }

    fn entry(&self, row: usize) -> Option<&Entry> {
        self.list.get(row.checked_sub(self.up() as usize)?).map(|i| &self.all[*i])
    }

    fn name_at(&self, row: usize) -> Option<String> {
        self.entry(row).map(|e| e.name.clone())
    }

    fn row_of(&self, name: &str) -> Option<usize> {
        self.list.iter().position(|i| self.all[*i].name == name).map(|i| i + self.up() as usize)
    }

    /// Full paths of what is marked, otherwise of what the cursor is on.
    /// Never a whole drive: those can only be opened.
    fn chosen(&self) -> Vec<String> {
        if self.path.is_empty() {
            return vec![];
        }
        let marked: Vec<_> = self.list.iter().map(|i| &self.all[*i].name).filter(|n| self.marked.contains(*n)).map(|n| join(&self.path, n)).collect();
        if marked.is_empty() { self.name_at(self.cursor).map(|n| join(&self.path, &n)).into_iter().collect() } else { marked }
    }

    fn picked(&self) -> bool {
        self.picked && self.marked.is_empty() && self.entry(self.cursor).is_some()
    }

    /// Nothing is selected any more; the cursor stays.
    fn clear(&mut self) {
        self.marked.clear();
        self.picked = false;
    }

    /// `keep`: a click on something selected leaves the selection as it is,
    /// because it is about to be dragged or opens the menu.
    fn click(&mut self, row: usize, shift: bool, ctrl: bool, keep: bool) {
        if shift {
            self.range(row);
        } else if ctrl {
            if self.picked() {
                self.toggle(self.cursor);
            }
            self.picked = false;
            self.toggle(row);
            self.anchor = row;
        } else if !(keep && self.name_at(row).is_some_and(|n| self.marked.contains(&n))) {
            self.marked.clear();
            (self.anchor, self.picked) = (row, true);
        }
        self.cursor = row;
    }

    fn toggle(&mut self, row: usize) {
        if let Some(name) = self.name_at(row) && !self.marked.remove(&name) {
            self.marked.insert(name);
        }
    }

    /// Marks everything from the anchor up to this row.
    fn range(&mut self, row: usize) {
        let (a, b) = (self.anchor.min(row), self.anchor.max(row));
        self.marked = (a..=b).filter_map(|r| self.name_at(r)).collect();
        self.picked = false;
    }

    fn move_by(&mut self, step: isize, mark: bool) {
        let row = self.cursor.saturating_add_signed(step).min(self.rows().saturating_sub(1));
        if mark {
            self.range(row);
        } else {
            self.anchor = row;
            self.picked = self.marked.is_empty();
        }
        (self.cursor, self.follow) = (row, true);
    }

    fn arrange(&mut self, (column, down): (Column, bool)) {
        let all = &self.all;
        self.list = (0..all.len()).collect();
        self.list.sort_by_cached_key(|i| all[*i].name.to_lowercase());
        let by = |f: &dyn Fn(&Entry) -> i64, list: &mut Vec<usize>| list.sort_by_key(|i| f(&all[*i]));
        match column {
            Column::Name => {}
            Column::Size => by(&|e| e.meta.size as i64, &mut self.list),
            Column::Time => by(&|e| e.meta.time.unwrap_or(0), &mut self.list),
            Column::Rights => by(&|e| e.meta.mode.unwrap_or(0).into(), &mut self.list),
        }
        if down {
            self.list.reverse();
        }
        // Folders always come first.
        self.list.sort_by_key(|i| !all[*i].meta.dir);
    }
}

/// Where the columns of a panel are; the less important ones need room.
struct Columns {
    name: (f32, f32),
    /// The right end.
    size: f32,
    time: Option<f32>,
    rights: Option<f32>,
}

impl Columns {
    fn new(r: Rect, server: bool) -> Self {
        let mut right = r.right() - 12.0;
        let mut take = |min: f32, w: f32| (r.width() > min).then(|| { right -= w; right });
        let rights = if server { take(470.0, 76.0) } else { None };
        let time = take(340.0, 122.0);
        let size = right - if time.is_some() { 14.0 } else { 0.0 };
        Self { name: (r.left() + 30.0, size - 66.0), size, time, rights }
    }
}

fn draw_row(p: &egui::Painter, r: Rect, c: &Columns, e: Option<&Entry>, faint: bool) {
    let dim = |c: Color32| if faint { c.gamma_multiply(0.6) } else { c };
    let y = r.center().y;
    let text = |s: String, size: f32, color: Color32, width: f32| {
        let mut job = egui::text::LayoutJob::simple_singleline(s, FontId::proportional(size), color);
        job.wrap = egui::text::TextWrapping::truncate_at_width(width);
        p.layout_job(job)
    };
    let icon = pos2(r.left() + 16.0, y);
    let Some(e) = e else {
        p.line(vec![icon + vec2(-4.0, -1.0), icon + vec2(0.0, -5.0), icon + vec2(4.0, -1.0)], Stroke::new(1.5, pal().muted));
        p.line_segment([icon + vec2(0.0, -5.0), icon + vec2(0.0, 5.0)], Stroke::new(1.5, pal().muted));
        p.text(pos2(c.name.0, y), Align2::LEFT_CENTER, "..", FontId::proportional(14.0), pal().muted);
        return;
    };
    if e.meta.dir {
        let f = dim(Color32::from_rgb(0xec, 0xb8, 0x55));
        p.rect_filled(Rect::from_min_max(icon + vec2(-7.0, -5.5), icon + vec2(-1.0, 0.0)), 1.5, f);
        p.rect_filled(Rect::from_min_max(icon + vec2(-7.0, -3.5), icon + vec2(7.0, 5.5)), 2.0, f);
    } else {
        let line = Stroke::new(1.3, dim(pal().muted));
        let at = |x: f32, y: f32| icon + vec2(x, y);
        p.add(egui::Shape::closed_line(vec![at(-4.5, -6.0), at(1.5, -6.0), at(4.5, -3.0), at(4.5, 6.0), at(-4.5, 6.0)], line));
        p.line(vec![at(1.5, -6.0), at(1.5, -3.0), at(4.5, -3.0)], line);
    }
    let name = match &e.link {
        Some(to) => format!("{}  to  {to}", e.name),
        None => e.name.clone(),
    };
    let color = match () {
        _ if e.link.is_some() && !e.meta.dir && !e.meta.file => pal().danger,
        _ if !e.meta.dir && e.meta.mode.is_some_and(|m| m & 0o111 != 0) => pal().ok,
        _ => pal().text,
    };
    let g = text(name, 14.0, dim(color), c.name.1 - c.name.0);
    p.galley(pos2(c.name.0, y - g.size().y / 2.0), g, color);
    if !e.meta.dir {
        p.text(pos2(c.size, y), Align2::RIGHT_CENTER, size(e.meta.size), FontId::proportional(12.5), dim(pal().muted));
    }
    if let (Some(x), Some(t)) = (c.time, e.meta.time) {
        p.text(pos2(x, y), Align2::LEFT_CENTER, local_time(t), FontId::proportional(12.5), dim(pal().muted));
    }
    if let (Some(x), Some(m)) = (c.rights, e.meta.mode) {
        p.text(pos2(x, y), Align2::LEFT_CENTER, rights(m), FontId::monospace(11.5), dim(pal().muted));
    }
}

/// The background of a panel; the active one has a brighter edge.
fn pane(ui: &egui::Ui, r: Rect, x: &Surroundings<'_>, active: bool) {
    let p = ui.painter();
    // As opaque as the terminal: this is where one reads.
    let back = crate::view::background(x.theme).gamma_multiply(crate::view::THEMES[x.theme].opacity() * (1.0 - x.transparent));
    p.rect_filled(r, look::RADIUS, back);
    p.rect_stroke(r, look::RADIUS, Stroke::new(1.0, if active { pal().accent.gamma_multiply(0.7) } else { pal().edge }), StrokeKind::Inside);
}

fn small(ui: &mut egui::Ui, hint: &str, draw: impl FnOnce(&egui::Painter, Pos2, Stroke)) -> bool {
    let (r, resp) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(r, 8.0, pal().hover);
    }
    draw(ui.painter(), r.center(), Stroke::new(1.6, if resp.hovered() { pal().text } else { pal().muted }));
    resp.on_hover_text(hint).clicked()
}

fn screen(p: &egui::Painter, c: Pos2) {
    let line = Stroke::new(1.5, pal().text);
    p.rect_stroke(Rect::from_center_size(c - vec2(0.0, 1.5), vec2(14.0, 9.5)), 1.5, line, StrokeKind::Middle);
    p.line_segment([c + vec2(-3.5, 6.0), c + vec2(3.5, 6.0)], line);
}

fn short(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_owned() } else { s.chars().take(n - 1).chain(['…']).collect() }
}

fn size(b: u64) -> String {
    match b {
        0..1024 => format!("{b} B"),
        1024..1_048_576 => format!("{} KB", b.div_ceil(1024)),
        1_048_576..1_073_741_824 => format!("{:.1} MB", b as f64 / 1_048_576.0),
        _ => format!("{:.2} GB", b as f64 / 1_073_741_824.0),
    }
}

/// The keys that open the files from the terminal.
pub fn pressed(ctx: &egui::Context) -> bool {
    ctx.input_mut(|i| i.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::F))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn side(names: &[(&str, bool, u64)]) -> Side {
        let all = names.iter().map(|(n, dir, size)| Entry { name: n.to_string(), meta: files::Meta { dir: *dir, file: !dir, size: *size, ..Default::default() }, link: None, hidden: false }).collect();
        let mut s = Side { path: "/srv".into(), all, ..Default::default() };
        s.arrange((Column::Name, false));
        s
    }

    fn names(s: &Side) -> Vec<&str> {
        s.list.iter().map(|i| s.all[*i].name.as_str()).collect()
    }

    #[test]
    fn folders_come_first_in_any_order() {
        let mut s = side(&[("b", false, 1), ("Z", true, 0), ("A", false, 2), ("c", true, 0)]);
        assert_eq!(names(&s), ["c", "Z", "A", "b"]);
        s.arrange((Column::Size, true));
        assert_eq!(names(&s)[2..], ["A", "b"]);
        s.arrange((Column::Name, true));
        assert_eq!(names(&s), ["Z", "c", "b", "A"]);
    }

    #[test]
    fn choosing_rows() {
        let mut s = side(&[("a", false, 1), ("b", false, 1), ("c", false, 1)]);
        // The first row leads up and is never chosen.
        assert_eq!((s.rows(), s.chosen().len()), (4, 0));
        s.move_by(1, false);
        assert_eq!(s.chosen(), ["/srv/a"]);
        s.move_by(1, true);
        assert_eq!(s.chosen(), ["/srv/a", "/srv/b"]);
        s.move_by(-5, true);
        assert_eq!((s.cursor, s.chosen()), (0, vec!["/srv/a".to_owned()]));
        s.marked.clear();
        s.move_by(100, false);
        assert_eq!(s.chosen(), ["/srv/c"]);
    }

    #[test]
    fn clicks_select_like_in_explorer() {
        let mut s = side(&[("a", false, 1), ("b", false, 1), ("c", false, 1), ("d", false, 1)]);
        // The cursor of a folder just opened isn't a choice yet.
        s.cursor = 1;
        s.click(2, false, true, false);
        assert_eq!(s.chosen(), ["/srv/b"]);
        // The first one, chosen with a plain click, belongs to the selection.
        s.click(1, false, false, false);
        assert!(s.picked());
        s.click(3, false, true, false);
        s.click(4, false, true, false);
        assert_eq!(s.chosen(), ["/srv/a", "/srv/c", "/srv/d"]);
        s.click(3, false, true, false);
        assert_eq!(s.chosen(), ["/srv/a", "/srv/d"]);
        // Dragging or the menu keep the selection, unless it begins elsewhere.
        s.click(4, false, false, true);
        assert_eq!(s.chosen(), ["/srv/a", "/srv/d"]);
        s.click(2, false, false, true);
        assert_eq!(s.chosen(), ["/srv/b"]);
        s.click(4, true, false, false);
        assert_eq!(s.chosen(), ["/srv/b", "/srv/c", "/srv/d"]);
        // The arrows move the choice along; a second click with Ctrl takes it back.
        s.click(1, false, false, false);
        s.move_by(1, false);
        assert_eq!((s.picked(), s.chosen()), (true, vec!["/srv/b".to_owned()]));
        s.click(2, false, true, false);
        assert!(!s.picked() && s.marked.is_empty());
        s.click(3, false, true, false);
        assert_eq!(s.chosen(), ["/srv/c"]);
        // The way up is never part of it.
        s.click(0, false, false, false);
        s.click(1, false, true, false);
        assert_eq!(s.chosen(), ["/srv/a"]);
    }

    #[test]
    fn drives_are_only_opened() {
        let mut s = side(&[("C:\\", true, 0)]);
        s.path.clear();
        assert_eq!((s.rows(), s.name_at(0).as_deref(), s.chosen().len()), (1, Some("C:\\"), 0));
        s.toggle(0);
        assert!(s.chosen().is_empty());
    }

    #[test]
    fn commands_for_rights() {
        let p = ["/a b".to_owned()];
        assert_eq!(rights_command(&p, Some(0o750), None, false), "chmod -- u=rwx,g=rx,o= '/a b'");
        assert_eq!(rights_command(&p, Some(0o755), Some("www:www"), true), "chown -R -- 'www:www' '/a b' && chmod -R -- u=rwX,g=rX,o=rX '/a b'");
    }
}
