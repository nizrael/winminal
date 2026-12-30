//! The window: session icons, the list of connections, dialogs and settings.
use crate::forward::{self, Rule};
use crate::import::{self, Found};
use crate::load;
use crate::local::{self, Kind, Shell};
use crate::look::{self, Card, Clicked, Icon, Look, SessionIcon, pal, primary, secondary};
use crate::master::Vault;
use crate::panels::{self, Panels, Surroundings};
use crate::session::{Cmd, Load, Session, Status, Taken, Target};
use crate::ssh::{Ask, Profile, Screen};
use crate::store::{self, Saved, Store};
use crate::update::{self, State, Updater};
use crate::view::{self, ViewState};
use eframe::egui::{self, Margin, RichText, vec2};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, mpsc};
use std::time::Duration;
use zeroize::Zeroizing;

mod master;
use master::{MasterDialog, Purpose, Then};

struct Tab {
    id: u64,
    /// For a shell only its name.
    saved: Saved,
    shell: Option<Shell>,
    session: Session,
    view: ViewState,
    /// The file manager, once it has been opened.
    files: Option<Panels>,
}

struct Editor {
    /// Position in the list; None for a new connection.
    index: Option<usize>,
    value: Saved,
    password: Zeroizing<String>,
    port: String,
    /// The page with forwarded ports is open.
    ports: bool,
    /// Save as soon as the dialog is shown again.
    save: bool,
}

/// Why the settings were not saved.
struct NotSaved {
    text: String,
    /// Another window has changed them, and they were read anew.
    conflict: bool,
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
    /// Closing this session, or the window, would lose changes in the editor.
    unsaved: Option<Option<u64>>,
    /// The person has agreed to that.
    leave: bool,
    master: Option<MasterDialog>,
    vault: Vault,
    /// The settings file as this window has read or written it.
    on_disk: Option<Vec<u8>>,
    focused: bool,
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
        let (mut store, on_disk, error) = match Store::load() {
            Ok((s, b)) => (s, b, None),
            Err(e) => (Store::default(), None, Some(format!("Can't read the settings file, so changes won't be saved: {e}"))),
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
            editor: None, delete: None, unsaved: None, leave: false,
            master: None,
            vault: Vault::default(), on_disk, focused: true, settings: false, import: None, answers: vec![], error, hidden: false, updater, update: false,
            shells: local::find(), elevated: local::elevated(), only_shells: admin.is_some(), errors: mpsc::channel(),
            memory: if admin.is_none() { store::lock_sessions(restarted) } else { None }, remembered: Default::default(),
        };
        app.set_lock_time();
        app.bind_old_passwords();
        let ctx = cc.egui_ctx.clone();
        app.rt.spawn(app.vault.clone().watch(move || ctx.request_repaint()));
        // The first answer may take a moment.
        std::thread::spawn(crate::tpm::available);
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
        if let Err(e) = self.try_save() {
            self.error = Some(e.text);
        }
    }

    fn try_save(&mut self) -> Result<(), NotSaved> {
        if self.broken {
            return Ok(());
        }
        if store::on_disk() != self.on_disk {
            self.read_again();
            return Err(NotSaved { text: "Another window of Winminal has changed the settings, so this change wasn't saved. Please repeat it.".into(), conflict: true });
        }
        let bytes = self.store.save().map_err(|e| NotSaved { text: format!("Can't save settings: {e}"), conflict: false })?;
        self.on_disk = Some(bytes);
        Ok(())
    }

    /// Takes over what another window has changed.
    fn read_again(&mut self) {
        let Ok((store, bytes)) = Store::load() else { return };
        if store.master != self.store.master {
            self.vault.set(None);
        }
        let old = std::mem::replace(&mut self.store, store);
        self.on_disk = bytes;
        // Positions in the old list mean nothing now.
        (self.editor, self.delete) = (None, None);
        // The look is changed by the dialog or at the next start.
        self.store.settings.theme = old.settings.theme;
        self.store.settings.transparency = old.settings.transparency;
        self.set_lock_time();
        for t in self.tabs.iter_mut().filter(|t| t.shell.is_none()) {
            let known = self.store.connections.iter().find(|c| c.name == t.saved.name && c.same_target(&t.saved));
            t.saved.secret = known.and_then(|c| c.secret.clone());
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
            password: c.secret.as_deref().and_then(|s| store::decrypt(s, self.vault.key().as_ref(), &c.place())),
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
        self.tabs.push(Tab { id: self.next_id, saved, shell, session, view: Default::default(), files: None });
    }

    fn close(&mut self, id: u64) {
        let Some(i) = self.tabs.iter().position(|t| t.id == id) else { return };
        self.tabs.remove(i);
        if self.active == Some(id) {
            self.active = self.tabs.get(i.min(self.tabs.len().saturating_sub(1))).map(|t| t.id);
        }
    }

    fn dialog_open(&self) -> bool {
        self.editor.is_some() || self.settings || self.import.is_some() || self.update || self.delete.is_some() || self.master.is_some() || self.unsaved.is_some() || self.active_tab().is_some_and(|t| {
            if t.files.as_ref().is_some_and(Panels::dialog_open) {
                return true;
            }
            let s = t.session.shared.lock().unwrap();
            !s.asks.is_empty() || !s.replace.is_empty()
        })
    }

    fn active_tab(&self) -> Option<&Tab> {
        self.tabs.iter().find(|t| Some(t.id) == self.active)
    }

    fn side_bar(&mut self, ui: &mut egui::Ui) {
        let (mut close, mut files) = (None, false);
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
                        files: t.shell.is_none().then(|| t.files.as_ref().is_some_and(|f| f.open)),
                    };
                    match look::session_icon(ui, &icon) {
                        Clicked::Open => self.active = Some(t.id),
                        Clicked::Close => close = Some(t.id),
                        Clicked::Files => files = true,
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
        if files {
            self.toggle_files();
        }
        if let Some(id) = close {
            if self.tabs.iter().any(|t| t.id == id && t.files.as_ref().is_some_and(Panels::unsaved)) {
                self.unsaved = Some(Some(id));
            } else {
                self.close(id);
            }
        }
    }

    /// Between the terminal and the files of the visible session.
    fn toggle_files(&mut self) {
        let Some(t) = self.tabs.iter_mut().find(|t| Some(t.id) == self.active && t.shell.is_none()) else { return };
        t.files.get_or_insert_with(|| Panels::new(&t.session)).toggle(&t.session, &self.rt);
    }

    fn unsaved_dialog(&mut self, ctx: &egui::Context) {
        let changed = |t: &Tab| t.files.as_ref().is_some_and(Panels::unsaved);
        if ctx.input(|i| i.viewport().close_requested()) && !self.leave && self.tabs.iter().any(changed) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.unsaved = Some(None);
        }
        let Some(what) = self.unsaved else { return };
        let names: Vec<_> = self.tabs.iter().filter(|t| changed(t) && what.is_none_or(|id| id == t.id)).filter_map(|t| Some(format!("{} on {}", t.files.as_ref()?.editor.as_ref()?.path, t.saved.title()))).collect();
        let (mut yes, mut no) = (false, names.is_empty());
        no |= self.look.modal(ctx, "unsaved", "Close without saving?", |ui| {
            ui.label("These files have changes that are not saved:");
            for n in &names {
                ui.label(RichText::new(n).monospace());
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                yes = ui.add(secondary("Close anyway")).clicked();
                no |= ui.add(primary("Go back")).clicked();
            });
        });
        if yes {
            match what {
                Some(id) => self.close(id),
                None => {
                    self.leave = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
        if yes || no {
            self.unsaved = None;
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
        self.editor = Some(Editor { index, port: value.port.to_string(), password: Default::default(), ports: false, save: false, value });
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
                let r = ui.add(egui::TextEdit::singleline(v).hint_text(hint).password(secret).desired_width(300.0).margin(Margin::symmetric(8, 6)));
                if secret {
                    look::forget_typing(ctx, r.id);
                }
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
            let mut e = self.editor.take().unwrap();
            e.value.host = e.value.host.trim().to_owned();
            e.value.user = e.value.user.trim().to_owned();
            e.value.port = e.port.trim().parse().unwrap();
            let old = e.index.map(|i| self.store.connections[i].clone());
            if !self.save_password(&e.password, &mut e.value, old.as_ref()) {
                self.editor = Some(e);
                return;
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
                    } else if ui.button("Options…").clicked() {
                        master = MasterDialog::new(Purpose::Options);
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
        let (mut yes, mut no, mut skip) = (false, false, false);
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
                            if !echo {
                                look::forget_typing(ctx, e.id);
                            }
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
                Ask::Sudo { path, prompt, wrong, .. } => {
                    answers.resize(1, String::new());
                    no |= self.look.modal(ctx, "sudo", "Administrator rights needed", |ui| {
                        ui.set_max_width(380.0);
                        ui.label(format!("Your rights on {} are not enough for", tab.saved.title()));
                        ui.label(RichText::new(path).monospace());
                        ui.add_space(8.0);
                        ui.label(RichText::new(prompt.as_deref().unwrap_or("Your password for sudo")).color(pal().muted));
                        let e = ui.add(egui::TextEdit::singleline(&mut answers[0]).password(true).desired_width(360.0).margin(Margin::symmetric(8, 7)));
                        look::forget_typing(ctx, e.id);
                        let enter = e.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if !enter && ctx.memory(|m| m.focused().is_none()) {
                            e.request_focus();
                        }
                        if *wrong {
                            ui.colored_label(pal().danger, "sudo didn't accept this password");
                        }
                        ui.label(RichText::new("Used for whatever needs it, until 15 minutes pass without that.").color(pal().muted).size(12.0));
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            yes = ui.add(primary("Continue")).clicked() || enter;
                            no |= ui.add(secondary("Cancel")).clicked();
                        });
                    });
                }
            }
            if yes || no {
                match shared.asks.pop_front() {
                    Some(Ask::Sudo { reply, .. }) if yes => drop(reply.send(Zeroizing::new(std::mem::take(&mut answers[0])))),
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
                    skip = ui.add(secondary("Skip these")).clicked();
                    no |= ui.add(secondary("Cancel")).clicked();
                });
            });
            if yes || no || skip {
                let q = shared.replace.pop_front().unwrap();
                // Dropping the reply means "cancelled".
                if !no {
                    let _ = q.reply.send(if yes { Taken::Replace } else { Taken::Skip });
                }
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
                    if total > 0 {
                        let bar = egui::ProgressBar::new(done as f32 / total as f32).desired_width(200.0);
                        ui.add(bar.text(format!("{} of {}", size(done), size(total))));
                    }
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
            // Good news goes away by itself.
            if let Some((text, false)) = &s.notice {
                let (now, id) = (ui.input(|i| i.time), egui::Id::unique("notice"));
                let (_, since) = ui.data_mut(|d| {
                    let old = d.get_temp::<(String, f64)>(id).filter(|o| o.0 == *text).unwrap_or((text.clone(), now));
                    d.insert_temp(id, old.clone());
                    old
                });
                hide |= now - since > 6.0;
                ui.ctx().request_repaint_after(Duration::from_secs_f64((since + 6.1 - now).max(0.1)));
            } else {
                ui.data_mut(|d| d.remove::<(String, f64)>(egui::Id::unique("notice")));
            }
            if hide {
                s.notice = None;
                ui.data_mut(|d| d.remove::<(String, f64)>(egui::Id::unique("notice")));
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

    fn has_status(&self) -> bool {
        self.error.is_some() || self.active_tab().is_some_and(|t| {
            let s = t.session.shared.lock().unwrap();
            matches!(s.status, Status::Closed(_) | Status::Idle) || s.notice.is_some() || s.transfers.iter().any(|t| t.1.active())
        })
    }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw: &mut egui::RawInput) {
        if raw.events.iter().any(|e| !matches!(e, egui::Event::WindowFocused(_) | egui::Event::PointerGone)) {
            self.vault.touch();
        }
        if self.active_tab().is_some_and(|t| !t.files.as_ref().is_some_and(|f| f.open)) && !self.dialog_open() {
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
        let (hidden, focused) = ctx.input(|i| (i.viewport().minimized == Some(true), i.focused));
        // Another window may have been used meanwhile.
        if focused && !self.focused && !self.broken && !self.dialog_open() && store::on_disk() != self.on_disk {
            self.read_again();
        }
        self.focused = focused;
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
        if focused && self.active.is_some() && panels::pressed(&ctx) {
            self.toggle_files();
        }
        egui::CentralPanel::no_frame().frame(egui::Frame::new().inner_margin(gap)).show(ui, |ui| {
            match self.tabs.iter_mut().find(|t| Some(t.id) == self.active) {
                Some(t) => {
                    if let Some(f) = t.files.as_mut().filter(|f| f.open) {
                        let set = &self.store.settings;
                        let address = t.saved.address();
                        let x = Surroundings {
                            session: &t.session, rt: &self.rt, look: &self.look, title: t.saved.title(), address: &address,
                            theme: set.theme, font_size: set.font_size, transparent: set.transparency as f32 / 100.0, focused,
                        };
                        return drop(ui.push_id(t.id, |ui| f.show(ui, &x)));
                    }
                    let dropped: Vec<_> = ui.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_owned()).collect());
                    if !dropped.is_empty() && focused {
                        t.session.send(Cmd::Upload(dropped));
                    }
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
        self.unsaved_dialog(&ctx);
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
