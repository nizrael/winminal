//! The window: session icons, the list of connections, dialogs and settings.
use crate::forward::{self, Rule};
use crate::import::{self, Found};
use crate::load;
use crate::local::{self, Kind, Shell};
use crate::look::{self, Card, Clicked, Icon, Look, SessionIcon, pal, primary, secondary};
use crate::master::{Key, Master};
use crate::session::{Load, Session, Status, Target};
use crate::ssh::{Ask, Profile, Screen};
use crate::store::{self, Saved, Store};
use crate::update::{self, State, Updater};
use crate::view::{self, ViewState};
use eframe::egui::{self, Margin, RichText, vec2};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, mpsc};
use std::time::Duration;
use zeroize::Zeroizing;

struct Tab {
    id: u64,
    /// For a shell only its name.
    saved: Saved,
    shell: Option<Shell>,
    session: Session,
    view: ViewState,
}

struct Editor {
    /// Position in the list; None for a new connection.
    index: Option<usize>,
    value: Saved,
    password: String,
    port: String,
    /// The page with forwarded ports is open.
    ports: bool,
    /// Save as soon as the dialog is shown again.
    save: bool,
}

/// What waits for the master password.
#[derive(Clone)]
enum Then {
    Connect(Saved),
    Reconnect(u64),
    SaveEditor,
}

enum Purpose {
    Unlock(Then),
    Set,
    Change,
    Remove,
    /// Deletes the saved passwords.
    Forget,
}

struct MasterDialog {
    what: Purpose,
    /// The master password; a new one and its repetition.
    old: Zeroizing<String>,
    new: [Zeroizing<String>; 2],
    error: Option<String>,
    /// For so many more frames it is put above the others: in the first one the
    /// click that opens it still brings its own dialog up.
    raise: u8,
}

impl MasterDialog {
    fn new(what: Purpose) -> Option<Self> {
        Some(Self { what, old: Default::default(), new: Default::default(), error: None, raise: 3 })
    }
}

pub struct App {
    look: Look,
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
    master: Option<MasterDialog>,
    /// Known once the master password was typed.
    key: Option<Key>,
    settings: bool,
    /// Connections of other programs, and which of them to take.
    import: Option<Vec<(Found, bool)>>,
    answers: Vec<String>,
    error: Option<String>,
    hidden: bool,
    updater: Updater,
    /// Whether the dialog about a new version is open.
    update: bool,
    shells: Vec<Shell>,
    elevated: bool,
    /// A window only for shells, opened with administrator rights by another
    /// one. It leaves the settings alone, which that one may change meanwhile.
    only_shells: bool,
    /// Held by the window that remembers its sessions; a second one doesn't.
    memory: Option<std::fs::File>,
    /// What was written last: the sessions and the visible one.
    remembered: (Vec<u64>, Option<u64>),
    /// Errors from other threads.
    errors: (mpsc::Sender<String>, mpsc::Receiver<String>),
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, rt: tokio::runtime::Handle, admin: Option<String>, restarted: bool) -> Self {
        let (mut store, error) = match Store::load() {
            Ok(s) => (s, None),
            Err(e) => (Store::default(), Some(format!("Can't read the settings file, so changes won't be saved: {e}"))),
        };
        store.settings.theme = store.settings.theme.min(view::THEMES.len() - 1);
        store.settings.transparency = store.settings.transparency.min(100);
        let look = Look::new(cc, store.settings.theme);
        look.set_transparent(store.settings.transparency > 0);
        let ctx = cc.egui_ctx.clone();
        let updater = Updater::new(rt.clone(), store.settings.check_updates && admin.is_none(), Arc::new(move || ctx.request_repaint()));
        let mut app = Self {
            look,
            rt, store, broken: error.is_some() || admin.is_some(), tabs: vec![], active: None, next_id: 0, quick: String::new(), quick_port: "22".into(),
            editor: None, delete: None,
            master: None,
            key: None, settings: false, import: None, answers: vec![], error, hidden: false, updater, update: false,
            shells: local::find(), elevated: local::elevated(), only_shells: admin.is_some(), errors: mpsc::channel(),
            memory: if admin.is_none() { store::lock_sessions(restarted) } else { None }, remembered: Default::default(),
        };
        if app.memory.is_some() {
            app.restore();
            store::restart_with_windows();
        }
        if let Some(name) = admin
            && let Some(s) = app.shells.iter().find(|s| s.name == name).cloned()
        {
            app.open_shell(&cc.egui_ctx, s);
        }
        app
    }

    fn save(&mut self) {
        if !self.broken && let Err(e) = self.store.save() {
            self.error = Some(format!("Can't save settings: {e}"));
        }
    }

    fn start(&self, ctx: &egui::Context, c: &Saved) -> Session {
        let path = |s: &str| (!s.trim().is_empty()).then(|| s.trim().into());
        let _ = std::fs::create_dir_all(store::dir());
        let set = &self.store.settings;
        let profile = Profile {
            host: c.host.clone(),
            port: c.port,
            user: c.user.clone(),
            password: c.secret.as_deref().and_then(|s| store::decrypt(s, self.key.as_ref())),
            key_file: path(&c.key_file),
            cert_file: path(&c.cert_file),
            use_agent: c.use_agent,
            x11: c.x11.then_some(if set.x11_own { Screen::Own(set.x11_display) } else { Screen::BuiltIn }),
            compress: c.compressed(),
            forwards: c.forwards.clone(),
            known_hosts: store::dir().join("known_hosts"),
        };
        self.run(ctx, profile)
    }

    fn run(&self, ctx: &egui::Context, target: impl Into<Target>) -> Session {
        let (ctx, set) = (ctx.clone(), &self.store.settings);
        Session::start(&self.rt, target, set.scrollback, set.theme, Arc::new(move || ctx.request_repaint()))
    }

    fn open_shell(&mut self, ctx: &egui::Context, s: Shell) {
        let session = self.run(ctx, s.clone());
        self.add_tab(Saved { name: s.name.clone(), ..Default::default() }, Some(s), session);
    }

    /// Lists the sessions of the last time. They are connected by hand.
    fn restore(&mut self) {
        let mut active = None;
        for o in store::load_sessions() {
            let shell = match &o.shell {
                Some(name) => match self.shells.iter().find(|s| s.name == *name) {
                    Some(s) => Some(s.clone()),
                    None => continue,
                },
                None => None,
            };
            // It may have been changed, and only the list knows the password.
            let known = self.store.connections.iter().find(|c| c.name == o.saved.name && c.same_target(&o.saved));
            let saved = known.cloned().unwrap_or(o.saved);
            let set = &self.store.settings;
            self.add_tab(saved, shell.clone(), Session::idle(shell.is_some(), set.scrollback, set.theme));
            if o.active {
                active = self.active;
            }
        }
        self.active = active;
        self.remembered = self.sessions_now();
    }

    fn sessions_now(&self) -> (Vec<u64>, Option<u64>) {
        (self.tabs.iter().map(|t| t.id).collect(), self.active)
    }

    /// Writes down the sessions as soon as something changes, so they survive
    /// whatever ends the program.
    fn remember(&mut self) {
        let now = self.sessions_now();
        if self.memory.is_none() || now == self.remembered {
            return;
        }
        let list = self.tabs.iter().map(|t| store::OpenSession {
            saved: Saved { secret: None, ..t.saved.clone() },
            shell: t.shell.as_ref().map(|s| s.name.clone()),
            active: self.active == Some(t.id),
        });
        if let Err(e) = store::save_sessions(&list.collect::<Vec<_>>()) {
            self.error = Some(format!("Can't remember the open sessions: {e}"));
        }
        self.remembered = now;
    }

    fn open_as_admin(&self, ctx: &egui::Context, name: String) {
        let (errors, ctx) = (self.errors.0.clone(), ctx.clone());
        // Waits for the answer to the question of Windows.
        std::thread::spawn(move || {
            if let Err(e) = local::open_as_admin(&name) {
                let _ = errors.send(e.to_string());
                ctx.request_repaint();
            }
        });
    }

    /// Asks for the master password if it is needed for this connection.
    fn locked(&mut self, c: &Saved, then: Then) -> bool {
        let locked = self.key.is_none() && self.store.master.is_some() && c.secret.as_deref().is_some_and(store::needs_master);
        if locked {
            self.master = MasterDialog::new(Purpose::Unlock(then));
        }
        locked
    }

    fn connect(&mut self, ctx: &egui::Context, c: Saved) {
        if !self.locked(&c, Then::Connect(c.clone())) {
            self.connect_now(ctx, c);
        }
    }

    fn connect_now(&mut self, ctx: &egui::Context, c: Saved) {
        let session = self.start(ctx, &c);
        self.add_tab(c, None, session);
    }

    fn add_tab(&mut self, saved: Saved, shell: Option<Shell>, session: Session) {
        self.next_id += 1;
        self.active = Some(self.next_id);
        self.tabs.push(Tab { id: self.next_id, saved, shell, session, view: Default::default() });
    }

    fn close(&mut self, id: u64) {
        let Some(i) = self.tabs.iter().position(|t| t.id == id) else { return };
        self.tabs.remove(i);
        if self.active == Some(id) {
            self.active = self.tabs.get(i.min(self.tabs.len().saturating_sub(1))).map(|t| t.id);
        }
    }

    fn dialog_open(&self) -> bool {
        self.editor.is_some() || self.settings || self.import.is_some() || self.update || self.delete.is_some() || self.master.is_some() || self.active_tab().is_some_and(|t| {
            let s = t.session.shared.lock().unwrap();
            !s.asks.is_empty() || !s.replace.is_empty()
        })
    }

    fn active_tab(&self) -> Option<&Tab> {
        self.tabs.iter().find(|t| Some(t.id) == self.active)
    }

    fn side_bar(&mut self, ui: &mut egui::Ui) {
        let mut close = None;
        ui.spacing_mut().item_spacing.y = 6.0;
        if look::icon_button(ui, Icon::Home, self.active.is_none(), if self.only_shells { "Shells" } else { "Connections" }) {
            self.active = None;
            // Something may have been installed meanwhile.
            self.shells = local::find();
        }
        let news = matches!(self.updater.state(), State::Found(_) | State::Loading(..) | State::Failed(..));
        let height = ui.available_height() - (46.0 + 6.0) * if news { 2.0 } else { 1.0 };
        egui::ScrollArea::vertical().max_height(height).auto_shrink([false; 2])
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(ui, |ui| {
                // Room for the cross at the corner of the first icon.
                ui.add_space(4.0);
                for (i, t) in self.tabs.iter().enumerate() {
                    let s = t.session.shared.lock().unwrap();
                    let (dot, state) = match &s.status {
                        Status::Connecting => (pal().busy, "Connecting"),
                        Status::Open if s.title.is_empty() => (pal().ok, if t.shell.is_some() { "Running" } else { "Connected" }),
                        Status::Open => (pal().ok, s.title.as_str()),
                        Status::Closed(why) => (pal().danger, why.as_str()),
                        Status::Idle => (pal().muted, "Not connected"),
                    };
                    let icon = SessionIcon {
                        title: t.saved.title(),
                        shell: t.shell.as_ref(),
                        number: 1 + self.tabs[..i].iter().filter(|o| o.saved.title() == t.saved.title()).count(),
                        address: &t.shell.as_ref().map_or_else(|| t.saved.address(), |s| s.program.display().to_string()),
                        state,
                        dot,
                        active: self.active == Some(t.id),
                    };
                    match look::session_icon(ui, &icon) {
                        Clicked::Open => self.active = Some(t.id),
                        Clicked::Close => close = Some(t.id),
                        Clicked::No => {}
                    }
                }
            });
        if news && look::icon_button(ui, Icon::Update, self.update, "New version") {
            self.update = true;
        }
        if !self.only_shells && look::icon_button(ui, Icon::Sliders, self.settings, "Settings") {
            self.settings = true;
        }
        if let Some(id) = close {
            self.close(id);
        }
    }

    fn home(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let width = ui.available_width().min(680.0);
        ui.add_space(24.0);
        ui.vertical_centered(|ui| ui.allocate_ui(vec2(width, ui.available_height()), |ui| ui.vertical(|ui| {
            if self.only_shells {
                ui.label(RichText::new("Shells with administrator rights").size(26.0).strong());
                ui.add_space(12.0);
                return self.shell_list(ui);
            }
            ui.label(RichText::new("Connections").size(26.0).strong());
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let hint = "Host or search";
                let w = ui.available_width() - 120.0 - 90.0 - 70.0 - 3.0 * 8.0;
                let edit = ui.add(egui::TextEdit::singleline(&mut self.quick).hint_text(hint).desired_width(w).margin(Margin::symmetric(12, 10)));
                // Has to be read before the focus is taken back below.
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if !enter && self.editor.is_none() && ctx.memory(|m| m.focused().is_none()) && !self.settings && self.import.is_none() && !self.update && self.delete.is_none() && self.master.is_none() {
                    edit.request_focus();
                }
                let port_edit = ui.add(egui::TextEdit::singleline(&mut self.quick_port).hint_text("Port").desired_width(70.0).margin(Margin::symmetric(12, 10)));
                let target = self.quick_port.trim().parse().ok().filter(|p| *p > 0).and_then(|p| Saved::parse(&self.quick, p));
                let enter = enter || port_edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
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
                if ui.add(egui::Button::new("New…").min_size(vec2(90.0, 38.0))).clicked() {
                    let value = target_for_new(&self.quick, &self.quick_port);
                    self.edit(None, value);
                }
            });
            ui.add_space(14.0);
            let q = self.quick.trim().to_lowercase();
            let mut action = None;
            egui::ScrollArea::vertical().show(ui, |ui| {
                if !self.shells.is_empty() {
                    self.shell_list(ui);
                    ui.add_space(10.0);
                }
                for (i, c) in self.store.connections.iter().enumerate() {
                    let address = c.address();
                    if !c.title().to_lowercase().contains(&q) && !address.to_lowercase().contains(&q) {
                        continue;
                    }
                    if let Some(a) = look::card(ui, i, c.title(), &address) {
                        action = Some((i, a));
                    }
                    ui.add_space(4.0);
                }
            });
            if self.store.connections.is_empty() {
                ui.label(RichText::new("No saved connections yet. Type an address above or press “New…”.").color(pal().muted));
            }
            match action {
                Some((i, Card::Connect)) => self.connect(&ctx, self.store.connections[i].clone()),
                Some((i, Card::Edit)) => self.edit(Some(i), self.store.connections[i].clone()),
                Some((i, Card::Delete)) => self.delete = Some(i),
                None => {}
            }
        })));
    }

    /// Cards for the shells of this computer.
    fn shell_list(&mut self, ui: &mut egui::Ui) {
        let (mut open, mut admin) = (None, None);
        let columns = if ui.available_width() < 480.0 { 1 } else { 2 };
        let width = (ui.available_width() - 8.0 * (columns - 1) as f32) / columns as f32;
        for row in self.shells.chunks(columns) {
            ui.horizontal(|ui| {
                for s in row {
                    match look::shell_card(ui, width, s, !self.elevated && s.kind != Kind::Wsl) {
                        (_, true) => admin = Some(s.name.clone()),
                        (true, _) => open = Some(s.clone()),
                        _ => {}
                    }
                }
            });
            ui.add_space(2.0);
        }
        if let Some(s) = open {
            self.open_shell(ui.ctx(), s);
        }
        if let Some(name) = admin {
            self.open_as_admin(ui.ctx(), name);
        }
    }

    fn edit(&mut self, index: Option<usize>, value: Saved) {
        self.editor = Some(Editor { index, port: value.port.to_string(), password: String::new(), ports: false, save: false, value });
    }

    fn editor_dialog(&mut self, ctx: &egui::Context) {
        let Some(e) = &mut self.editor else { return };
        if e.ports {
            if ports_page(&self.look, ctx, &mut e.value.forwards) {
                e.ports = false;
                e.value.forwards.retain(|r| !r.is_empty());
            }
            return;
        }
        let wrong = forward::problem(&e.value.forwards);
        let (mut save, mut cancel) = (false, false);
        let r = self.look.modal(ctx, "editor", if e.index.is_some() { "Edit connection" } else { "New connection" }, |ui| {
            let field = |ui: &mut egui::Ui, label: &str, v: &mut String, hint: &str, secret: bool| {
                ui.label(RichText::new(label).color(pal().muted));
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
                ui.label(RichText::new("Ports").color(pal().muted));
                let text = match (&wrong, e.value.forwards.len()) {
                    (Some(_), _) => RichText::new("Correct the forwarding…").color(pal().danger),
                    (_, 0) => "Forward…".into(),
                    (_, n) => format!("{n} forwarded…").into(),
                };
                e.ports = ui.button(text).clicked();
                ui.end_row();
            });
            ui.add_space(6.0);
            if e.value.secret.is_some() && ui.button("Remove saved password").clicked() {
                e.value.secret = None;
            }
            ui.checkbox(&mut e.value.use_agent, "Use SSH agent (OpenSSH, Pageant)");
            ui.checkbox(&mut e.value.x11, "Show windows of Linux programs here (X11)");
            let mut compress = e.value.compressed();
            if ui.checkbox(&mut compress, "Compress traffic").on_hover_text("Much faster windows of Linux programs, and everything over Wi-Fi or the internet.\nCopying big files over a fast wired network is quicker without it.").changed() {
                e.value.compress = Some(compress);
            }
            ui.add_space(12.0);
            let ok = !e.value.host.trim().is_empty() && e.port.trim().parse::<u16>().is_ok_and(|p| p > 0) && wrong.is_none();
            ui.horizontal(|ui| {
                save = ui.add_enabled(ok, primary("Save")).clicked();
                cancel = ui.add(secondary("Cancel")).clicked();
            });
        });
        if (save || std::mem::take(&mut e.save)) && wrong.is_none() {
            if !e.password.is_empty() && self.store.master.is_some() && self.key.is_none() {
                self.master = MasterDialog::new(Purpose::Unlock(Then::SaveEditor));
                return;
            }
            let mut e = self.editor.take().unwrap();
            e.value.host = e.value.host.trim().to_owned();
            e.value.user = e.value.user.trim().to_owned();
            e.value.port = e.port.trim().parse().unwrap();
            if !e.password.is_empty() {
                e.value.secret = store::encrypt(&e.password, self.key.as_ref());
                if e.value.secret.is_none() {
                    self.error = Some("Windows couldn't encrypt the password, so it wasn't saved".into());
                }
            }
            match e.index {
                Some(i) => {
                    let old = std::mem::replace(&mut self.store.connections[i], e.value);
                    self.follow(&old, i);
                }
                None => self.store.connections.push(e.value),
            }
            self.save();
        } else if cancel || r {
            self.editor = None;
        }
    }

    /// Sessions of a changed connection use the new values from the next login
    /// on, and the new ports right away.
    fn follow(&mut self, old: &Saved, index: usize) {
        let new = &self.store.connections[index];
        if !new.same_target(old) {
            return;
        }
        for t in self.tabs.iter_mut().filter(|t| t.shell.is_none() && t.saved.name == old.name && t.saved.same_target(old)) {
            t.saved = new.clone();
            t.session.forward(&new.forwards);
            // Makes `remember` write them again.
            self.remembered = Default::default();
        }
    }

    fn delete_dialog(&mut self, ctx: &egui::Context) {
        let Some(i) = self.delete else { return };
        let (mut yes, mut no) = (false, false);
        let r = self.look.modal(ctx, "delete", "Delete connection?", |ui| {
            ui.label(self.store.connections[i].title());
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                yes = ui.add(egui::Button::new(RichText::new("Delete").color(pal().danger)).min_size(vec2(110.0, 34.0))).clicked();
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
        let (mut done, mut import, mut news) = (false, false, false);
        let (has_master, mut master) = (self.store.master.is_some(), None);
        let updater = &self.updater;
        let r = self.look.modal(ctx, "settings", "Settings", |ui| {
            egui::Grid::new("settings").num_columns(2).spacing([18.0, 10.0]).show(ui, |ui| {
                ui.label("Theme");
                egui::ComboBox::from_id_salt("theme").width(200.0).selected_text(view::THEMES[s.theme].name).show_ui(ui, |ui| {
                    for (i, t) in view::THEMES.iter().enumerate() {
                        ui.selectable_value(&mut s.theme, i, t.name);
                    }
                });
                ui.end_row();
                ui.label("Transparency");
                ui.add(egui::Slider::new(&mut s.transparency, 0..=100).suffix("%"));
                ui.end_row();
                ui.label("Font size");
                ui.add(egui::DragValue::new(&mut s.font_size).range(8.0..=32.0).speed(0.1).max_decimals(1));
                ui.end_row();
                ui.label("Scrollback lines");
                ui.add(egui::DragValue::new(&mut s.scrollback).range(0..=100_000).speed(50.0));
                ui.end_row();
                ui.label("Master password");
                ui.horizontal(|ui| {
                    if !has_master {
                        if ui.button("Set…").on_hover_text("Saved passwords can then only be read after you have typed it, once after each start").clicked() {
                            master = MasterDialog::new(Purpose::Set);
                        }
                        ui.label(RichText::new("not set").color(pal().muted));
                    } else {
                        if ui.button("Change…").clicked() {
                            master = MasterDialog::new(Purpose::Change);
                        }
                        if ui.button("Remove…").clicked() {
                            master = MasterDialog::new(Purpose::Remove);
                        }
                    }
                });
                ui.end_row();
                ui.label("Linux windows (X11)");
                ui.horizontal(|ui| {
                    egui::ComboBox::from_id_salt("x11").width(200.0).selected_text(if s.x11_own { "Another X server" } else { "Built-in" }).show_ui(ui, |ui| {
                        ui.selectable_value(&mut s.x11_own, false, "Built-in");
                        ui.selectable_value(&mut s.x11_own, true, "Another X server");
                    });
                    if s.x11_own {
                        ui.add(egui::DragValue::new(&mut s.x11_display).range(0..=99).prefix(":"));
                    }
                });
                ui.end_row();
            });
            ui.add_space(6.0);
            ui.checkbox(&mut s.copy_on_select, "Copy text as soon as it is selected");
            ui.checkbox(&mut s.right_click_paste, "Right click pastes text; Shift + right click opens the menu");
            ui.checkbox(&mut s.server_load, "Show the load of the server below the terminal");
            ui.label(RichText::new("Scrollback changes apply to new connections.").color(pal().muted).small());
            ui.separator();
            ui.checkbox(&mut s.check_updates, "Check for updates at start and once a day");
            ui.horizontal(|ui| {
                let state = updater.state();
                let text = match &state {
                    State::Unknown(None) => String::new(),
                    State::Unknown(Some(e)) => e.chars().take(80).collect(),
                    State::Checking => "Checking…".into(),
                    State::Latest => "This is the latest version".into(),
                    State::Found(r) | State::Loading(r, _) | State::Failed(r, _) => format!("Version {} is available", r.version),
                    State::Installed => "Restarting…".into(),
                };
                match state {
                    State::Found(_) | State::Loading(..) | State::Failed(..) => news = ui.button("Show").clicked(),
                    State::Unknown(_) | State::Latest => {
                        if ui.button("Check now").clicked() {
                            updater.check();
                        }
                    }
                    _ => {}
                }
                ui.label(RichText::new(format!("Winminal {}", update::VERSION)));
                ui.add(egui::Label::new(RichText::new(text).color(pal().muted)).truncate());
            });
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                done = ui.add(primary("Done")).clicked();
                import = ui.add(secondary("Import from PuTTY or WinSCP…")).clicked();
            });
        });
        if before.theme != self.store.settings.theme {
            self.look.set_theme(ctx, self.store.settings.theme);
        }
        if before.theme != self.store.settings.theme || before.transparency != self.store.settings.transparency {
            self.look.set_transparent(self.store.settings.transparency > 0);
        }
        if before != self.store.settings && !ctx.input(|i| i.pointer.any_down()) || done || r || import || news {
            self.updater.auto.store(self.store.settings.check_updates, Relaxed);
            self.save();
        }
        self.update |= news;
        if master.is_some() {
            self.master = master;
        }
        if done || r || import || news {
            self.settings = false;
        }
        if import {
            let mut list: Vec<(Found, bool)> = vec![];
            for f in import::find() {
                let new = !self.store.connections.iter().chain(list.iter().map(|l| &l.0.saved)).any(|s| s.same_target(&f.saved));
                list.push((f, new));
            }
            self.import = Some(list);
        }
    }

    fn update_dialog(&mut self, ctx: &egui::Context) {
        let state = self.updater.state();
        if state == State::Installed {
            return ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if !self.update {
            return;
        }
        let (State::Found(release) | State::Loading(release, _) | State::Failed(release, _)) = &state else {
            self.update = false;
            return;
        };
        let (mut yes, mut no) = (false, false);
        let sessions = self.tabs.iter().filter(|t| t.session.shared.lock().unwrap().status == Status::Open).count();
        let r = self.look.modal(ctx, "update", &format!("Winminal {} is available", release.version), |ui| {
            ui.set_width(420.0);
            ui.label(RichText::new(format!("You have version {}.", update::VERSION)).color(pal().muted));
            if !release.notes.trim().is_empty() {
                ui.add_space(6.0);
                egui::ScrollArea::vertical().max_height(220.0).auto_shrink([false, true]).show(ui, |ui| ui.label(release.notes.trim()));
            }
            ui.add_space(6.0);
            match &state {
                State::Loading(_, bytes) => {
                    let (done, total) = (bytes.done.load(Relaxed), bytes.total.load(Relaxed));
                    ui.add(egui::ProgressBar::new(done as f32 / total.max(1) as f32).text(format!("{} of {}", size(done), size(total))));
                    ctx.request_repaint_after(Duration::from_millis(200));
                }
                State::Failed(_, e) => {
                    ui.colored_label(pal().danger, e.as_str());
                }
                _ => {}
            }
            if sessions > 0 {
                ui.colored_label(pal().busy, format!("Winminal will restart; open sessions: {sessions}. They will be listed again, to be connected by hand."));
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let loading = matches!(state, State::Loading(..));
                yes = ui.add_enabled(!loading, primary("Update and restart")).clicked();
                no = ui.add(secondary(if loading { "Hide" } else { "Later" })).clicked();
            });
        });
        if yes {
            self.updater.install();
        } else if no || r {
            self.update = false;
        }
    }

    fn import_dialog(&mut self, ctx: &egui::Context) {
        let Some(list) = &mut self.import else { return };
        let (mut yes, mut no) = (false, false);
        let r = self.look.modal(ctx, "import", "Import connections", |ui| {
            ui.set_min_width(440.0);
            if list.is_empty() {
                ui.label("No SSH connections of PuTTY or WinSCP were found on this computer.");
                ui.add_space(12.0);
                no = ui.add(secondary("Close")).clicked();
                return;
            }
            let count = list.iter().filter(|l| l.1).count();
            let mut all = count == list.len();
            if ui.checkbox(&mut all, "All").changed() {
                list.iter_mut().for_each(|l| l.1 = all);
            }
            ui.separator();
            let height = (ctx.content_rect().height() - 300.0).clamp(120.0, 420.0);
            egui::ScrollArea::vertical().max_height(height).auto_shrink([false, true]).show(ui, |ui| {
                for (f, on) in list.iter_mut() {
                    let title: String = f.saved.title().chars().take(40).collect();
                    let known = self.store.connections.iter().any(|s| s.same_target(&f.saved));
                    ui.checkbox(on, title);
                    let note = if known { "  ·  already here" } else { "" };
                    let address: String = f.saved.address().chars().take(60).collect();
                    ui.indent("address", |ui| ui.label(RichText::new(format!("{}  ·  {address}{note}", f.from)).color(pal().muted).size(12.5)));
                }
            });
            ui.add_space(6.0);
            ui.label(RichText::new("Passwords are not imported. Add them with “Edit”.").color(pal().muted));
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                yes = ui.add_enabled(count > 0, primary(&format!("Import {count}"))).clicked();
                no = ui.add(secondary("Cancel")).clicked();
            });
        });
        if yes {
            let list = self.import.take().unwrap_or_default();
            self.store.connections.extend(list.into_iter().filter(|l| l.1).map(|l| l.0.saved));
            self.save();
            // Shows the result.
            self.active = None;
        } else if no || r {
            self.import = None;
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
                // Shown as a notice, never queued.
                Ask::Note(_) => {}
                Ask::HostKey { algorithm, fingerprint, changed, .. } => {
                    let title = if *changed { "The server key has changed!" } else { "New server" };
                    no |= self.look.modal(ctx, "hostkey", title, |ui| {
                        if *changed {
                            ui.colored_label(pal().danger, "This address used a different key before. The server may have been reinstalled,\nor someone may be intercepting the connection. If unsure, don't connect.");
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
                    no |= self.look.modal(ctx, "secret", title, |ui| {
                        let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                        let last = prompts.len() - 1;
                        let mut next = false;
                        for (i, ((prompt, echo), a)) in prompts.iter().zip(answers.iter_mut()).enumerate() {
                            let label = match prompt.as_str() { "Passphrase" => "Key passphrase", p => p };
                            ui.label(RichText::new(label).color(pal().muted));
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
            no |= self.look.modal(ctx, "replace", "Replace files?", |ui| {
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
        // Text and buttons of one row are centered on the same line.
        ui.spacing_mut().interact_size.y = 30.0;
        let mut reconnect = false;
        let mut clear_error = false;
        if let Some(e) = &self.error {
            ui.horizontal(|ui| {
                ui.colored_label(pal().danger, e);
                clear_error = ui.small_button("Hide").clicked();
            });
        }
        if let Some(t) = self.active_tab() {
            let mut s = t.session.shared.lock().unwrap();
            if s.status == Status::Idle {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(if t.shell.is_some() { "Not running" } else { "Not connected" }).color(pal().muted));
                    reconnect = ui.button(if t.shell.is_some() { "Start" } else { "Connect" }).clicked();
                });
            }
            if let Status::Closed(why) = &s.status {
                ui.horizontal(|ui| {
                    ui.colored_label(pal().danger, why);
                    reconnect = ui.button(if t.shell.is_some() { "Start again" } else { "Reconnect" }).clicked();
                });
            }
            let mut running = false;
            for (name, p) in s.transfers.iter().filter(|t| t.1.active()) {
                running = true;
                // A file may have grown since it was copied to the clipboard.
                let total = p.total.load(Relaxed);
                let done = p.done.load(Relaxed).min(total);
                ui.horizontal(|ui| {
                    ui.label(name);
                    let bar = egui::ProgressBar::new(done as f32 / total.max(1) as f32).desired_width(200.0);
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
                    ui.colored_label(if *bad { pal().danger } else { pal().muted }, text);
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
        if reconnect && let Some((id, saved)) = self.active_tab().map(|t| (t.id, t.saved.clone()))
            && !self.locked(&saved, Then::Reconnect(id))
        {
            self.reconnect(ui.ctx(), id, saved);
        }
    }

    fn reconnect(&mut self, ctx: &egui::Context, id: u64, saved: Saved) {
        let Some(shell) = self.tabs.iter().find(|t| t.id == id).map(|t| t.shell.clone()) else { return };
        let session = match shell {
            Some(s) => self.run(ctx, s),
            None => self.start(ctx, &saved),
        };
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) {
            tab.session = session;
            tab.view = Default::default();
        }
    }

    fn go_on(&mut self, ctx: &egui::Context, then: Then, without_password: bool) {
        match then {
            Then::Connect(c) => {
                let secret = c.secret.clone();
                self.connect_now(ctx, Saved { secret: secret.filter(|_| !without_password), ..c.clone() });
                // For the next time.
                if let Some(t) = self.tabs.last_mut() {
                    t.saved = c;
                }
            }
            Then::Reconnect(id) => {
                if let Some(saved) = self.tabs.iter().find(|t| t.id == id).map(|t| t.saved.clone()) {
                    self.reconnect(ctx, id, if without_password { Saved { secret: None, ..saved } } else { saved });
                }
            }
            Then::SaveEditor => {
                if let Some(e) = &mut self.editor {
                    e.save = true;
                    ctx.request_repaint();
                }
            }
        }
    }

    /// Encrypts all saved passwords anew: with another master password, or
    /// without one. Changes nothing if anything goes wrong.
    fn encrypt_again(&mut self, new: Option<(Master, Key)>) -> Result<(), String> {
        let (master, key) = new.unzip();
        let again = |c: &Saved| match &c.secret {
            Some(s) => match store::decrypt(s, self.key.as_ref()) {
                Some(p) => store::encrypt(&Zeroizing::new(p), key.as_ref()).map(Some).ok_or("Windows couldn't encrypt the passwords, so nothing was changed"),
                // It was of no use before either.
                None => Ok(c.secret.clone()),
            },
            None => Ok(None),
        };
        let list = self.store.connections.iter().map(again).collect::<Result<Vec<_>, _>>()?;
        let tabs = self.tabs.iter().map(|t| again(&t.saved)).collect::<Result<Vec<_>, _>>()?;
        self.store.connections.iter_mut().zip(list).for_each(|(c, s)| c.secret = s);
        self.tabs.iter_mut().zip(tabs).for_each(|(t, s)| t.saved.secret = s);
        (self.store.master, self.key) = (master, key);
        self.save();
        Ok(())
    }

    fn forget_passwords(&mut self) {
        let all = self.store.connections.iter_mut().chain(self.tabs.iter_mut().map(|t| &mut t.saved));
        for c in all.filter(|c| c.secret.as_deref().is_some_and(store::needs_master)) {
            c.secret = None;
        }
        // The dialog may hold one as well.
        if let Some(e) = &mut self.editor {
            e.value.secret.take_if(|s| store::needs_master(s));
        }
        (self.store.master, self.key) = (None, None);
        self.save();
    }

    /// Does what the dialog is for, or opens it again with an error.
    fn master_done(&mut self, ctx: &egui::Context, mut d: MasterDialog) {
        if let Purpose::Unlock(_) | Purpose::Change | Purpose::Remove = d.what
            && let Some(m) = &self.store.master
        {
            match m.unlock(&d.old) {
                Ok(key) => self.key = Some(key),
                Err(e) => {
                    d.old = Default::default();
                    d.error = Some(e.into());
                    self.master = Some(d);
                    return;
                }
            }
        }
        let result = match &d.what {
            Purpose::Unlock(then) => {
                self.go_on(ctx, then.clone(), false);
                Ok(())
            }
            Purpose::Set | Purpose::Change => match Master::new(&d.new[0]) {
                Some(new) => self.encrypt_again(Some(new)),
                None => Err("Windows couldn't encrypt anything, so nothing was changed".into()),
            },
            Purpose::Remove => self.encrypt_again(None),
            Purpose::Forget => {
                self.forget_passwords();
                Ok(())
            }
        };
        if let Err(e) = result {
            d.error = Some(e);
            self.master = Some(d);
        }
    }

    fn master_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut d) = self.master.take() else { return };
        if d.raise > 0 {
            d.raise -= 1;
            look::raise(ctx, "master");
        }
        let count = self.store.connections.iter().filter(|c| c.secret.is_some()).count();
        let (title, text, go) = match d.what {
            Purpose::Unlock(_) => ("Master password", "It opens the saved passwords until the program is closed.".to_owned(), "Unlock"),
            Purpose::Set => ("Set a master password", "It will be asked for once after each start, when a saved password is needed.\nThere is no way to recover it. If you forget it, the saved passwords are lost.".into(), "Set"),
            Purpose::Change => ("Change the master password", String::new(), "Change"),
            Purpose::Remove => ("Remove the master password?", "Saved passwords will be encrypted only by Windows.".into(), "Remove"),
            Purpose::Forget => ("Delete saved passwords?", format!("Without the master password they can't be read. Deleted will be: {count}.\nThe connections stay, their passwords will be asked for. The master password is removed."), "Delete"),
        };
        let (mut yes, mut no, mut forgot, mut without) = (false, false, false, false);
        let r = self.look.modal(ctx, "master", title, |ui| {
            if !text.is_empty() {
                ui.label(RichText::new(text).color(pal().muted));
                ui.add_space(6.0);
            }
            let mut fields: Vec<(&str, &mut String)> = vec![];
            if matches!(d.what, Purpose::Unlock(_) | Purpose::Change | Purpose::Remove) {
                fields.push((if matches!(d.what, Purpose::Change) { "Current password" } else { "Master password" }, &mut d.old));
            }
            if matches!(d.what, Purpose::Set | Purpose::Change) {
                let [new, repeat] = &mut d.new;
                fields.extend([("New password", &mut **new), ("New password again", &mut **repeat)]);
            }
            let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
            let last = fields.len().saturating_sub(1);
            let mut next = false;
            let mut submit = false;
            for (i, (label, value)) in fields.into_iter().enumerate() {
                ui.label(RichText::new(label).color(pal().muted));
                let e = ui.add(egui::TextEdit::singleline(value).id_salt(("master", i)).password(true).desired_width(320.0).margin(Margin::symmetric(8, 7)));
                if next || i == 0 && ctx.memory(|m| m.focused().is_none()) && !e.lost_focus() {
                    e.request_focus();
                }
                next = enter && e.lost_focus() && i < last;
                submit |= enter && e.lost_focus() && i == last;
            }
            let ready = match d.what {
                Purpose::Unlock(_) | Purpose::Remove => !d.old.is_empty(),
                Purpose::Set => !d.new[0].is_empty() && d.new[0] == d.new[1],
                Purpose::Change => !d.old.is_empty() && !d.new[0].is_empty() && d.new[0] == d.new[1],
                Purpose::Forget => true,
            };
            if !d.new[1].is_empty() && d.new[0] != d.new[1] {
                ui.label(RichText::new("The new passwords differ").color(pal().muted));
            } else if let Some(e) = &d.error {
                ui.colored_label(pal().danger, e);
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                yes = if matches!(d.what, Purpose::Forget) {
                    ui.add(egui::Button::new(RichText::new(go).color(pal().danger)).min_size(vec2(110.0, 38.0))).clicked()
                } else {
                    ui.add_enabled(ready, primary(go)).clicked() || submit && ready
                };
                no = ui.add(secondary("Cancel")).clicked();
                if matches!(d.what, Purpose::Unlock(Then::Connect(_) | Then::Reconnect(_))) {
                    without = ui.add(secondary("Skip")).on_hover_text("Connect and type the password of the server").clicked();
                }
            });
            if !matches!(d.what, Purpose::Set | Purpose::Forget) {
                ui.add_space(4.0);
                forgot = ui.add(egui::Button::new(RichText::new("Forgot it?").color(pal().muted)).frame(false)).clicked();
            }
        });
        if yes {
            self.master_done(ctx, d);
        } else if forgot {
            self.master = MasterDialog::new(Purpose::Forget);
        } else if without && let Purpose::Unlock(then) = d.what {
            self.go_on(ctx, then, true);
        } else if !no && !r {
            self.master = Some(d);
        }
    }

    fn has_status(&self) -> bool {
        self.error.is_some() || self.active_tab().is_some_and(|t| {
            let s = t.session.shared.lock().unwrap();
            matches!(s.status, Status::Closed(_) | Status::Idle) || s.notice.is_some() || s.transfers.iter().any(|t| t.1.active())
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
                egui::Key::C if m.command_only() => egui::Event::Copy,
                egui::Key::X if m.command_only() => egui::Event::Cut,
                egui::Key::V if m.command_only() => egui::Event::Paste(crate::clip::text().unwrap_or_default()),
                egui::Key::Insert if m.shift => egui::Event::Paste(crate::clip::text().unwrap_or_default()),
                _ => continue,
            };
            *e = new;
        }
    }

    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        self.look.destroy(gl);
    }

    /// Whatever isn't painted shows the desktop.
    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    /// Also runs while the window is minimized, unlike `ui`.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Ok(e) = self.errors.1.try_recv() {
            self.error = Some(e);
        }
        let hidden = ctx.input(|i| i.viewport().minimized == Some(true));
        for t in &self.tabs {
            t.session.watch(self.store.settings.server_load && !hidden && self.active == Some(t.id));
        }
        if hidden && !self.hidden {
            look::release_memory();
        }
        self.hidden = hidden;
        self.remember();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.look.paint_backdrop(ui, self.store.settings.transparency as f32 / 100.0);
        #[cfg(windows)]
        egui::Panel::top("title").frame(egui::Frame::NONE).exact_size(crate::title::HEIGHT).resizable(false).show_separator_line(false)
            .show(ui, |ui| crate::title::show(ui, title(self.elevated)));
        let gap = look::GAP;
        let bar = look::glass().inner_margin(Margin::symmetric(0, 8)).outer_margin(Margin { right: 0, ..Margin::same(gap) });
        egui::Panel::left("sessions").frame(bar).exact_size(78.0).resizable(false).show_separator_line(false).show(ui, |ui| self.side_bar(ui));
        if let Some(t) = self.active_tab() {
            let s = t.session.shared.lock().unwrap();
            let stats = match &s.load {
                Load::Known(stats) => Some(&**stats),
                _ => None,
            };
            let ports = t.session.ports.lock().unwrap();
            let loads = self.store.settings.server_load && !matches!(s.load, Load::Unknown);
            if (loads || !ports.is_empty()) && !matches!(s.status, Status::Closed(_) | Status::Idle) {
                let f = look::glass().inner_margin(Margin::symmetric(14, 0)).outer_margin(Margin { top: 0, ..Margin::same(gap) });
                egui::Panel::bottom("load").frame(f).exact_size(32.0).resizable(false).show_separator_line(false).show(ui, |ui| load::bar(ui, loads.then_some(stats), &ports));
            }
        }
        if self.has_status() {
            let f = look::glass().inner_margin(Margin::symmetric(14, 8)).outer_margin(Margin { top: 0, ..Margin::same(gap) });
            egui::Panel::bottom("status").frame(f).show_separator_line(false).show(ui, |ui| self.status_bar(ui));
        }
        let focused = !self.dialog_open() && !egui::Popup::is_any_open(&ctx);
        egui::CentralPanel::no_frame().frame(egui::Frame::new().inner_margin(gap)).show(ui, |ui| {
            match self.tabs.iter_mut().find(|t| Some(t.id) == self.active) {
                Some(t) => {
                    let rect = ui.max_rect();
                    ui.push_id(t.id, |ui| view::show(ui, &t.session, &mut t.view, &self.store.settings, focused));
                    look::edge(ui.painter(), rect);
                }
                None => self.home(ui),
            }
        });
        self.editor_dialog(&ctx);
        self.delete_dialog(&ctx);
        self.settings_dialog(&ctx);
        self.import_dialog(&ctx);
        self.update_dialog(&ctx);
        self.question_dialog(&ctx);
        self.master_dialog(&ctx);
        // A dialog or menu came or went: give or take the keyboard right away.
        if focused != (!self.dialog_open() && !egui::Popup::is_any_open(&ctx)) {
            ctx.request_repaint();
        }
    }
}

/// The page of the editor with forwarded ports; true when it is done.
fn ports_page(look: &Look, ctx: &egui::Context, rules: &mut Vec<Rule>) -> bool {
    let mut done = false;
    let left = look.modal(ctx, "ports", "Port forwarding", |ui| {
        let mut remove = None;
        if !rules.is_empty() {
            egui::Grid::new("rules").num_columns(4).spacing([8.0, 8.0]).show(ui, |ui| {
                for title in ["Direction", "Port", "Connects to"] {
                    ui.label(RichText::new(title).color(pal().muted));
                }
                ui.end_row();
                for (i, r) in rules.iter_mut().enumerate() {
                    egui::ComboBox::from_id_salt(i).width(205.0).selected_text(r.kind.name()).show_ui(ui, |ui| {
                        for k in forward::Kind::ALL {
                            ui.selectable_value(&mut r.kind, k, k.name());
                        }
                    });
                    let proxy = r.kind == forward::Kind::Dynamic;
                    let edit = |v, hint, w| egui::TextEdit::singleline(v).hint_text(hint).desired_width(w).margin(Margin::symmetric(8, 6));
                    ui.add_sized([84.0, 28.0], edit(&mut r.listen, if proxy { "1080" } else { "8080" }, 84.0));
                    if proxy {
                        ui.label(RichText::new("any address").color(pal().muted));
                    } else {
                        ui.add_sized([170.0, 28.0], edit(&mut r.to, "localhost:80", 170.0));
                    }
                    if ui.button("Remove").clicked() {
                        remove = Some(i);
                    }
                    ui.end_row();
                }
            });
            ui.add_space(6.0);
        }
        if let Some(i) = remove {
            rules.remove(i);
        }
        if ui.button("Add a port").clicked() {
            rules.push(Rule::default());
        }
        ui.add_space(6.0);
        ui.label(RichText::new("This computer to server: the port opens here, the server makes the connection.\nServer to this computer: the port opens on the server, this computer connects.\nOnly the computer with the port can use it. Type *:8080 to let others in.").color(pal().muted).size(12.0));
        let wrong = forward::problem(rules);
        if let Some(w) = &wrong {
            ui.colored_label(pal().danger, w);
        }
        ui.add_space(12.0);
        ui.horizontal(|ui| done = ui.add_enabled(wrong.is_none(), primary("Done")).clicked());
    });
    done || left
}

pub fn title(elevated: bool) -> &'static str {
    if elevated { "Winminal (Administrator)" } else { "Winminal" }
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
