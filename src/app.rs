//! The window: tabs, the list of connections, dialogs and settings.
use crate::session::{Session, Status};
use crate::ssh::{Ask, Profile};
use crate::store::{self, Saved, Store};
use crate::view::{self, ViewState};
use eframe::egui::{self, Color32, CornerRadius, Key, Margin, RichText, Stroke, vec2};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::Duration;

const ACCENT: Color32 = Color32::from_rgb(0x4c, 0x9a, 0xf5);
const PANEL: Color32 = Color32::from_rgb(0x1b, 0x1f, 0x27);
const CARD: Color32 = Color32::from_rgb(0x24, 0x29, 0x33);
const HOVER: Color32 = Color32::from_rgb(0x2e, 0x35, 0x42);
const TEXT: Color32 = Color32::from_rgb(0xdd, 0xe2, 0xea);
const MUTED: Color32 = Color32::from_rgb(0x97, 0xa1, 0xb0);
const DANGER: Color32 = Color32::from_rgb(0xf0, 0x71, 0x7a);

struct Tab {
    id: u64,
    saved: Saved,
    session: Session,
    view: ViewState,
}

struct Editor {
    /// Position in the list; None for a new connection.
    index: Option<usize>,
    value: Saved,
    password: String,
    port: String,
}

pub struct App {
    rt: tokio::runtime::Handle,
    store: Store,
    /// Set when the settings file could not be read; saving is then disabled.
    broken: bool,
    tabs: Vec<Tab>,
    active: Option<u64>,
    next_id: u64,
    quick: String,
    quick_port: String,
    editor: Option<Editor>,
    delete: Option<usize>,
    settings: bool,
    answers: Vec<String>,
    error: Option<String>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, rt: tokio::runtime::Handle) -> Self {
        style(&cc.egui_ctx);
        fonts(&cc.egui_ctx);
        let (mut store, error) = match Store::load() {
            Ok(s) => (s, None),
            Err(e) => (Store::default(), Some(format!("Can't read the settings file, so changes won't be saved: {e}"))),
        };
        store.settings.theme = store.settings.theme.min(view::THEMES.len() - 1);
        Self {
            rt, store, broken: error.is_some(), tabs: vec![], active: None, next_id: 0, quick: String::new(), quick_port: "22".into(),
            editor: None, delete: None, settings: false, answers: vec![], error,
        }
    }

    fn save(&mut self) {
        if !self.broken && let Err(e) = self.store.save() {
            self.error = Some(format!("Can't save settings: {e}"));
        }
    }

    fn start(&self, ctx: &egui::Context, c: &Saved) -> Session {
        let path = |s: &str| (!s.trim().is_empty()).then(|| s.trim().into());
        let _ = std::fs::create_dir_all(store::dir());
        let profile = Profile {
            host: c.host.clone(),
            port: c.port,
            user: c.user.clone(),
            password: c.secret.as_deref().and_then(store::decrypt),
            key_file: path(&c.key_file),
            cert_file: path(&c.cert_file),
            use_agent: c.use_agent,
            x11_display: c.x11.then_some(self.store.settings.x11_display),
            known_hosts: store::dir().join("known_hosts"),
        };
        let ctx = ctx.clone();
        let set = &self.store.settings;
        Session::start(&self.rt, profile, set.scrollback, set.theme, Arc::new(move || ctx.request_repaint()))
    }

    fn connect(&mut self, ctx: &egui::Context, c: Saved) {
        let session = self.start(ctx, &c);
        self.next_id += 1;
        self.active = Some(self.next_id);
        self.tabs.push(Tab { id: self.next_id, saved: c, session, view: Default::default() });
    }

    fn close(&mut self, id: u64) {
        let Some(i) = self.tabs.iter().position(|t| t.id == id) else { return };
        self.tabs.remove(i);
        if self.active == Some(id) {
            self.active = self.tabs.get(i.min(self.tabs.len().saturating_sub(1))).map(|t| t.id);
        }
    }

    fn dialog_open(&self) -> bool {
        self.editor.is_some() || self.settings || self.delete.is_some() || self.active_tab().is_some_and(|t| {
            let s = t.session.shared.lock().unwrap();
            !s.asks.is_empty() || !s.replace.is_empty()
        })
    }

    fn active_tab(&self) -> Option<&Tab> {
        self.tabs.iter().find(|t| Some(t.id) == self.active)
    }

    fn tab_bar(&mut self, ui: &mut egui::Ui) {
        let mut close = None;
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if tab_button(ui, "Connections", None, self.active.is_none(), None) == Clicked::Open {
                self.active = None;
            }
            let right = 90.0;
            egui::ScrollArea::horizontal().max_width(ui.available_width() - right).show(ui, |ui| {
                for t in &self.tabs {
                    let s = t.session.shared.lock().unwrap();
                    let dot = match s.status {
                        Status::Connecting => Color32::from_rgb(0xe6, 0xc0, 0x7b),
                        Status::Open => Color32::from_rgb(0x7f, 0xc9, 0x6b),
                        Status::Closed(_) => MUTED,
                    };
                    match tab_button(ui, t.saved.title(), Some(dot), self.active == Some(t.id), Some(&s.title)) {
                        Clicked::Open => self.active = Some(t.id),
                        Clicked::Close => close = Some(t.id),
                        Clicked::No => {}
                    }
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(egui::Button::new(RichText::new("Settings").color(MUTED)).frame(false)).clicked() {
                    self.settings = true;
                }
            });
        });
        if let Some(id) = close {
            self.close(id);
        }
    }

    fn home(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let width = ui.available_width().min(680.0);
        ui.add_space(28.0);
        ui.vertical_centered(|ui| ui.allocate_ui(vec2(width, ui.available_height()), |ui| ui.vertical(|ui| {
            ui.horizontal(|ui| {
                let hint = "Host or search";
                let w = ui.available_width() - 120.0 - 90.0 - 70.0 - 3.0 * 8.0;
                let edit = ui.add(egui::TextEdit::singleline(&mut self.quick).hint_text(hint).desired_width(w).margin(Margin::symmetric(12, 9)));
                // Has to be read before the focus is taken back below.
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                if !enter && self.editor.is_none() && ctx.memory(|m| m.focused().is_none()) && !self.settings && self.delete.is_none() {
                    edit.request_focus();
                }
                let port_edit = ui.add(egui::TextEdit::singleline(&mut self.quick_port).hint_text("Port").desired_width(70.0).margin(Margin::symmetric(12, 9)));
                let target = self.quick_port.trim().parse().ok().filter(|p| *p > 0).and_then(|p| Saved::parse(&self.quick, p));
                let enter = enter || port_edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                let go = ui.add_enabled(target.is_some(), primary("Connect")).clicked() || enter;
                if go && let Some(mut c) = target {
                    // A saved entry with the same address or name wins.
                    let q = self.quick.trim().to_lowercase();
                    if let Some(s) = self.store.connections.iter().find(|s| s.title().to_lowercase() == q) {
                        c = s.clone();
                    }
                    self.quick.clear();
                    self.quick_port = "22".into();
                    self.connect(&ctx, c);
                }
                if ui.add(egui::Button::new("New…").min_size(vec2(90.0, 36.0))).clicked() {
                    let value = target_for_new(&self.quick, &self.quick_port);
                    self.edit(None, value);
                }
            });
            ui.add_space(18.0);
            let q = self.quick.trim().to_lowercase();
            let mut action = None;
            egui::ScrollArea::vertical().show(ui, |ui| {
                for (i, c) in self.store.connections.iter().enumerate() {
                    let at = if c.user.is_empty() { "" } else { "@" };
                    let address = format!("{}{at}{}:{}", c.user, c.host, c.port);
                    if !c.title().to_lowercase().contains(&q) && !address.to_lowercase().contains(&q) {
                        continue;
                    }
                    if let Some(a) = card(ui, i, c.title(), &address) {
                        action = Some((i, a));
                    }
                    ui.add_space(6.0);
                }
            });
            if self.store.connections.is_empty() {
                ui.label(RichText::new("No saved connections yet. Type an address above or press “New…”.").color(MUTED));
            }
            match action {
                Some((i, Card::Connect)) => self.connect(&ctx, self.store.connections[i].clone()),
                Some((i, Card::Edit)) => self.edit(Some(i), self.store.connections[i].clone()),
                Some((i, Card::Delete)) => self.delete = Some(i),
                None => {}
            }
        })));
    }

    fn edit(&mut self, index: Option<usize>, value: Saved) {
        self.editor = Some(Editor { index, port: value.port.to_string(), password: String::new(), value });
    }

    fn editor_dialog(&mut self, ctx: &egui::Context) {
        let Some(e) = &mut self.editor else { return };
        let (mut save, mut cancel) = (false, false);
        let r = modal(ctx, "editor", if e.index.is_some() { "Edit connection" } else { "New connection" }, |ui| {
            let field = |ui: &mut egui::Ui, label: &str, v: &mut String, hint: &str, secret: bool| {
                ui.label(RichText::new(label).color(MUTED));
                ui.add(egui::TextEdit::singleline(v).hint_text(hint).password(secret).desired_width(300.0).margin(Margin::symmetric(8, 6)));
                ui.end_row();
            };
            egui::Grid::new("fields").num_columns(2).spacing([14.0, 9.0]).show(ui, |ui| {
                field(ui, "Name", &mut e.value.name, "optional", false);
                field(ui, "Host", &mut e.value.host, "example.com or 192.168.0.10", false);
                field(ui, "Port", &mut e.port, "22", false);
                field(ui, "User", &mut e.value.user, "ask when connecting", false);
                let hint = if e.value.secret.is_some() { "saved; type a new one to replace it" } else { "ask when connecting" };
                field(ui, "Password", &mut e.password, hint, true);
                field(ui, "Key file", &mut e.value.key_file, "OpenSSH or .ppk", false);
                field(ui, "Certificate", &mut e.value.cert_file, "found next to the key by default", false);
            });
            ui.add_space(6.0);
            if e.value.secret.is_some() && ui.button("Remove saved password").clicked() {
                e.value.secret = None;
            }
            ui.checkbox(&mut e.value.use_agent, "Use SSH agent (OpenSSH, Pageant)");
            ui.checkbox(&mut e.value.x11, "Forward X11 (needs VcXsrv or another X server)");
            ui.add_space(12.0);
            let ok = !e.value.host.trim().is_empty() && e.port.trim().parse::<u16>().is_ok_and(|p| p > 0);
            ui.horizontal(|ui| {
                save = ui.add_enabled(ok, primary("Save")).clicked();
                cancel = ui.add(secondary("Cancel")).clicked();
            });
        });
        if save {
            let mut e = self.editor.take().unwrap();
            e.value.host = e.value.host.trim().to_owned();
            e.value.user = e.value.user.trim().to_owned();
            e.value.port = e.port.trim().parse().unwrap();
            if !e.password.is_empty() {
                e.value.secret = store::encrypt(&e.password);
                if e.value.secret.is_none() {
                    self.error = Some("Windows couldn't encrypt the password, so it wasn't saved".into());
                }
            }
            match e.index {
                Some(i) => self.store.connections[i] = e.value,
                None => self.store.connections.push(e.value),
            }
            self.save();
        } else if cancel || r {
            self.editor = None;
        }
    }

    fn delete_dialog(&mut self, ctx: &egui::Context) {
        let Some(i) = self.delete else { return };
        let (mut yes, mut no) = (false, false);
        let r = modal(ctx, "delete", "Delete connection?", |ui| {
            ui.label(self.store.connections[i].title());
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                yes = ui.add(egui::Button::new(RichText::new("Delete").color(DANGER)).min_size(vec2(110.0, 34.0))).clicked();
                no = ui.add(secondary("Cancel")).clicked();
            });
        });
        if yes {
            self.store.connections.remove(i);
            self.save();
        }
        if yes || no || r {
            self.delete = None;
        }
    }

    fn settings_dialog(&mut self, ctx: &egui::Context) {
        if !self.settings {
            return;
        }
        let before = self.store.settings.clone();
        let s = &mut self.store.settings;
        let mut done = false;
        let r = modal(ctx, "settings", "Settings", |ui| {
            egui::Grid::new("settings").num_columns(2).spacing([18.0, 10.0]).show(ui, |ui| {
                ui.label("Terminal colors");
                egui::ComboBox::from_id_salt("theme").width(200.0).selected_text(view::THEMES[s.theme].name).show_ui(ui, |ui| {
                    for (i, t) in view::THEMES.iter().enumerate() {
                        ui.selectable_value(&mut s.theme, i, t.name);
                    }
                });
                ui.end_row();
                ui.label("Font size");
                ui.add(egui::DragValue::new(&mut s.font_size).range(8.0..=32.0).speed(0.1).max_decimals(1));
                ui.end_row();
                ui.label("Scrollback lines");
                ui.add(egui::DragValue::new(&mut s.scrollback).range(0..=100_000).speed(50.0));
                ui.end_row();
                ui.label("X11 display number");
                ui.add(egui::DragValue::new(&mut s.x11_display).range(0..=99));
                ui.end_row();
            });
            ui.add_space(6.0);
            ui.checkbox(&mut s.copy_on_select, "Copy text as soon as it is selected");
            ui.checkbox(&mut s.right_click_paste, "Right click pastes text; Shift + right click opens the menu");
            ui.label(RichText::new("Scrollback changes apply to new connections.").color(MUTED).small());
            ui.add_space(12.0);
            ui.horizontal(|ui| done = ui.add(primary("Done")).clicked());
        });
        if before != self.store.settings && !ctx.input(|i| i.pointer.any_down()) || done || r {
            self.save();
        }
        if done || r {
            self.settings = false;
        }
    }

    /// Questions from the connection in the visible tab.
    fn question_dialog(&mut self, ctx: &egui::Context) {
        let Some(tab) = self.tabs.iter().find(|t| Some(t.id) == self.active) else { return };
        let mut shared = tab.session.shared.lock().unwrap();
        let answers = &mut self.answers;
        let (mut yes, mut no) = (false, false);
        if let Some(ask) = shared.asks.front() {
            match ask {
                Ask::HostKey { algorithm, fingerprint, changed, .. } => {
                    let title = if *changed { "The server key has changed!" } else { "New server" };
                    no |= modal(ctx, "hostkey", title, |ui| {
                        if *changed {
                            ui.colored_label(DANGER, "This address used a different key before. The server may have been reinstalled,\nor someone may be intercepting the connection. If unsure, don't connect.");
                        } else {
                            ui.label("This is your first connection here. Check the key fingerprint if you can.");
                        }
                        ui.add_space(6.0);
                        ui.label(RichText::new(format!("{algorithm}\n{fingerprint}")).monospace());
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            yes = ui.add(if *changed { secondary("Connect once") } else { primary("Trust") }).clicked();
                            no |= ui.add(secondary("Cancel")).clicked();
                        });
                    });
                }
                Ask::Secret { title, prompts, .. } => {
                    answers.resize(prompts.len(), String::new());
                    let title = match title.as_str() { "" => "Log in", t => t };
                    no |= modal(ctx, "secret", title, |ui| {
                        let enter = ui.input(|i| i.key_pressed(Key::Enter));
                        let last = prompts.len() - 1;
                        let mut next = false;
                        for (i, ((prompt, echo), a)) in prompts.iter().zip(answers.iter_mut()).enumerate() {
                            let label = match prompt.as_str() { "Passphrase" => "Key passphrase", p => p };
                            ui.label(RichText::new(label).color(MUTED));
                            let e = ui.add(egui::TextEdit::singleline(a).password(!echo).desired_width(320.0).margin(Margin::symmetric(8, 7)));
                            if next || (ctx.memory(|m| m.focused().is_none()) && !e.lost_focus()) {
                                e.request_focus();
                            }
                            // Enter goes to the next field and submits from the last one.
                            next = enter && e.lost_focus() && i < last;
                            yes |= enter && e.lost_focus() && i == last;
                        }
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            yes |= ui.add(primary("Log in")).clicked();
                            no |= ui.add(secondary("Cancel")).clicked();
                        });
                    });
                }
            }
            if yes || no {
                match shared.asks.pop_front() {
                    Some(Ask::HostKey { reply, .. }) => drop(reply.send(yes)),
                    // Dropping the reply means "cancelled".
                    Some(Ask::Secret { reply, .. }) if yes => drop(reply.send(std::mem::take(answers))),
                    _ => {}
                }
                answers.clear();
            }
        } else if let Some(q) = shared.replace.front() {
            no |= modal(ctx, "replace", "Replace files?", |ui| {
                ui.label(format!("Already in {}:", q.dir));
                for n in q.names.iter().take(8) {
                    ui.label(RichText::new(n).monospace());
                }
                if q.names.len() > 8 {
                    ui.label(format!("and {} more", q.names.len() - 8));
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    yes = ui.add(primary("Replace")).clicked();
                    no |= ui.add(secondary("Cancel")).clicked();
                });
            });
            if yes || no {
                let _ = shared.replace.pop_front().unwrap().reply.send(yes);
            }
        }
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let mut reconnect = false;
        let mut clear_error = false;
        if let Some(e) = &self.error {
            ui.horizontal(|ui| {
                ui.colored_label(DANGER, e);
                clear_error = ui.small_button("Hide").clicked();
            });
        }
        if let Some(t) = self.active_tab() {
            let mut s = t.session.shared.lock().unwrap();
            if let Status::Closed(why) = &s.status {
                ui.horizontal(|ui| {
                    ui.colored_label(DANGER, why);
                    reconnect = ui.button("Reconnect").clicked();
                });
            }
            let mut running = false;
            for (name, p) in s.transfers.iter().filter(|t| t.1.active()) {
                running = true;
                let (done, total) = (p.done.load(Relaxed), p.total.load(Relaxed));
                ui.horizontal(|ui| {
                    ui.label(name);
                    let bar = egui::ProgressBar::new(done as f32 / total as f32).desired_width(200.0);
                    ui.add(bar.text(format!("{} of {}", size(done), size(total))));
                    if ui.button("Cancel").clicked() {
                        p.cancel.store(true, Relaxed);
                    }
                });
            }
            if running {
                ui.ctx().request_repaint_after(Duration::from_millis(200));
            }
            let mut hide = false;
            if let Some((text, bad)) = &s.notice {
                ui.horizontal(|ui| {
                    ui.colored_label(if *bad { DANGER } else { MUTED }, text);
                    hide = ui.small_button("Hide").clicked();
                });
            }
            if hide {
                s.notice = None;
            }
        }
        if clear_error {
            self.error = None;
        }
        if reconnect {
            let (id, saved) = self.active_tab().map(|t| (t.id, t.saved.clone())).unwrap();
            let session = self.start(ui.ctx(), &saved);
            let tab = self.tabs.iter_mut().find(|t| t.id == id).unwrap();
            tab.session = session;
            tab.view = Default::default();
        }
    }

    fn has_status(&self) -> bool {
        self.error.is_some() || self.active_tab().is_some_and(|t| {
            let s = t.session.shared.lock().unwrap();
            matches!(s.status, Status::Closed(_)) || s.notice.is_some() || s.transfers.iter().any(|t| t.1.active())
        })
    }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw: &mut egui::RawInput) {
        if self.active.is_some() && !self.dialog_open() {
            return;
        }
        // Text fields expect clipboard events in place of the plain keys.
        for e in &mut raw.events {
            let egui::Event::Key { key, pressed: true, modifiers: m, .. } = e else { continue };
            let new = match key {
                Key::C if m.command_only() => egui::Event::Copy,
                Key::X if m.command_only() => egui::Event::Cut,
                Key::V if m.command_only() => egui::Event::Paste(crate::clip::text().unwrap_or_default()),
                Key::Insert if m.shift => egui::Event::Paste(crate::clip::text().unwrap_or_default()),
                _ => continue,
            };
            *e = new;
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let bar = egui::Frame::new().fill(PANEL).inner_margin(Margin::symmetric(8, 0));
        egui::Panel::top("tabs").frame(bar).exact_size(42.0).show_separator_line(false).show(ui, |ui| self.tab_bar(ui));
        if self.has_status() {
            let f = egui::Frame::new().fill(PANEL).inner_margin(Margin::symmetric(12, 7));
            egui::Panel::bottom("status").frame(f).show_separator_line(false).show(ui, |ui| self.status_bar(ui));
        }
        let focused = !self.dialog_open() && !egui::Popup::is_any_open(&ctx);
        let fill = if self.active.is_some() { view::background(self.store.settings.theme) } else { PANEL };
        egui::CentralPanel::no_frame().frame(egui::Frame::new().fill(fill)).show(ui, |ui| {
            match self.tabs.iter_mut().find(|t| Some(t.id) == self.active) {
                Some(t) => {
                    ui.push_id(t.id, |ui| view::show(ui, &t.session, &mut t.view, &self.store.settings, focused));
                }
                None => self.home(ui),
            }
        });
        self.editor_dialog(&ctx);
        self.delete_dialog(&ctx);
        self.settings_dialog(&ctx);
        self.question_dialog(&ctx);
        // A dialog or menu came or went: give or take the keyboard right away.
        if focused != (!self.dialog_open() && !egui::Popup::is_any_open(&ctx)) {
            ctx.request_repaint();
        }
    }
}

/// What is typed on the start page, as a base for a new saved connection.
fn target_for_new(host: &str, port: &str) -> Saved {
    Saved::parse(host, port.trim().parse().unwrap_or(22)).unwrap_or_default()
}

fn size(b: u64) -> String {
    match b {
        0..1_048_576 => format!("{} KB", b / 1024),
        1_048_576..1_073_741_824 => format!("{:.1} MB", b as f64 / 1_048_576.0),
        _ => format!("{:.2} GB", b as f64 / 1_073_741_824.0),
    }
}

fn primary(text: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(text).color(Color32::from_rgb(0x0b, 0x17, 0x28)).strong()).fill(ACCENT).min_size(vec2(120.0, 36.0))
}

fn secondary(text: &str) -> egui::Button<'_> {
    egui::Button::new(text).min_size(vec2(100.0, 36.0))
}

/// Shows a dialog; true when it was dismissed with Escape or a click outside.
fn modal(ctx: &egui::Context, id: &str, title: &str, content: impl FnOnce(&mut egui::Ui)) -> bool {
    let frame = egui::Frame::new().fill(PANEL).inner_margin(20).corner_radius(10).stroke(Stroke::new(1.0, HOVER));
    let r = egui::Modal::new(egui::Id::unique(id)).frame(frame).show(ctx, |ui| {
        ui.label(RichText::new(title).size(18.0).strong());
        ui.add_space(10.0);
        content(ui);
    });
    r.should_close()
}

#[derive(PartialEq)]
enum Clicked {
    No,
    Open,
    Close,
}

fn tab_button(ui: &mut egui::Ui, title: &str, dot: Option<Color32>, active: bool, hover: Option<&str>) -> Clicked {
    let short: String = if title.chars().count() > 24 { title.chars().take(23).chain(['…']).collect() } else { title.into() };
    let text = ui.painter().layout_no_wrap(short, egui::FontId::proportional(14.0), if active { TEXT } else { MUTED });
    let (left, right) = if dot.is_some() { (24.0, 30.0) } else { (14.0, 14.0) };
    let (rect, resp) = ui.allocate_exact_size(vec2(text.size().x + left + right, 32.0), egui::Sense::click());
    let fill = if active { CARD } else if resp.hovered() { HOVER } else { Color32::TRANSPARENT };
    ui.painter().rect_filled(rect, 7.0, fill);
    ui.painter().galley(egui::pos2(rect.left() + left, rect.center().y - text.size().y / 2.0), text, TEXT);
    let Some(dot) = dot else {
        return if resp.clicked() { Clicked::Open } else { Clicked::No };
    };
    ui.painter().circle_filled(egui::pos2(rect.left() + 13.0, rect.center().y), 3.5, dot);
    let x = egui::Rect::from_center_size(egui::pos2(rect.right() - 15.0, rect.center().y), vec2(20.0, 20.0));
    let close = ui.interact(x, resp.id.with("close"), egui::Sense::click());
    if close.hovered() {
        ui.painter().rect_filled(x, 5.0, HOVER);
    }
    if active || resp.hovered() || close.hovered() {
        let c = x.center();
        for d in [vec2(3.5, 3.5), vec2(3.5, -3.5)] {
            ui.painter().line_segment([c - d, c + d], Stroke::new(1.3, MUTED));
        }
    }
    let result = if close.clicked() || resp.middle_clicked() {
        Clicked::Close
    } else if resp.clicked() {
        Clicked::Open
    } else {
        Clicked::No
    };
    if let Some(h) = hover.filter(|h| !h.is_empty()) {
        resp.on_hover_text(h);
    }
    result
}

enum Card {
    Connect,
    Edit,
    Delete,
}

fn card(ui: &mut egui::Ui, i: usize, title: &str, address: &str) -> Option<Card> {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 58.0), egui::Sense::click());
    ui.painter().rect_filled(rect, 8.0, if resp.contains_pointer() { HOVER } else { CARD });
    let p = ui.painter().with_clip_rect(rect.with_max_x(rect.right() - 170.0));
    p.text(rect.min + vec2(16.0, 10.0), egui::Align2::LEFT_TOP, title, egui::FontId::proportional(15.5), TEXT);
    p.text(rect.min + vec2(16.0, 33.0), egui::Align2::LEFT_TOP, address, egui::FontId::proportional(12.5), MUTED);
    let mut action = resp.clicked().then_some(Card::Connect);
    let inner = egui::UiBuilder::new().id_salt(i).max_rect(rect.shrink(12.0)).layout(egui::Layout::right_to_left(egui::Align::Center));
    let mut ui = ui.new_child(inner);
    if ui.button("Delete").clicked() {
        action = Some(Card::Delete);
    }
    if ui.button("Edit").clicked() {
        action = Some(Card::Edit);
    }
    action
}

fn style(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|s| {
        s.spacing.button_padding = vec2(10.0, 6.0);
        s.spacing.item_spacing = vec2(8.0, 6.0);
        s.animation_time = 0.0;
        for (_, f) in s.text_styles.iter_mut() {
            if f.size == 12.5 || f.size == 13.0 {
                f.size = 14.0;
            }
        }
        let v = &mut s.visuals;
        v.override_text_color = Some(TEXT);
        v.panel_fill = PANEL;
        v.window_fill = PANEL;
        // Blinking would redraw the window for nothing.
        v.text_cursor.blink = false;
        v.extreme_bg_color = Color32::from_rgb(0x12, 0x15, 0x1b);
        v.selection.bg_fill = Color32::from_rgb(0x2b, 0x50, 0x80);
        v.window_stroke = Stroke::new(1.0, HOVER);
        for (w, fill) in [
            (&mut v.widgets.inactive, CARD),
            (&mut v.widgets.hovered, HOVER),
            (&mut v.widgets.active, HOVER),
            (&mut v.widgets.open, HOVER),
        ] {
            w.weak_bg_fill = fill;
            w.bg_fill = fill;
            w.bg_stroke = Stroke::new(1.0, HOVER);
            w.corner_radius = CornerRadius::same(7);
            w.expansion = 0.0;
        }
    });
}

/// System fonts look native and keep the program small.
fn fonts(ctx: &egui::Context) {
    let find = |names: &[&str]| {
        let dir = if cfg!(windows) {
            std::path::PathBuf::from(std::env::var_os("WINDIR").unwrap_or("C:\\Windows".into())).join("Fonts")
        } else {
            "/usr/share/fonts/truetype/dejavu".into()
        };
        names.iter().find_map(|n| std::fs::read(dir.join(n)).ok())
    };
    let mut f = egui::FontDefinitions::default();
    for (family, names) in [
        (egui::FontFamily::Monospace, &["CascadiaMono.ttf", "consola.ttf", "DejaVuSansMono.ttf"][..]),
        (egui::FontFamily::Proportional, &["segoeui.ttf", "DejaVuSans.ttf"][..]),
    ] {
        if let Some(bytes) = find(names) {
            let name = format!("system-{family}");
            f.font_data.insert(name.clone(), Arc::new(egui::FontData::from_owned(bytes)));
            f.families.get_mut(&family).unwrap().insert(0, name);
        }
    }
    ctx.set_fonts(f);
}
