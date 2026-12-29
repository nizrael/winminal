//! The master password in the window: its dialog, and what it does to the
//! saved passwords.
use super::App;
use crate::look::{self, pal, primary, secondary};
use crate::master::{self, Key, Master};
use crate::store::{self, Saved};
use crate::tpm;
use eframe::egui::{self, Margin, RichText, vec2};
use std::sync::mpsc;
use std::time::Duration;
use zeroize::Zeroizing;

/// What waits for the master password.
#[derive(Clone)]
pub enum Then {
    Connect(Saved),
    Reconnect(u64),
    SaveEditor,
}

pub enum Purpose {
    Unlock(Then),
    Options,
    Set,
    Change,
    Remove,
    /// Deletes the saved passwords.
    Forget,
}

/// The key of the old master password and the new one.
type Outcome = Result<(Option<Key>, Option<(Master, Key)>), String>;

pub struct MasterDialog {
    what: Purpose,
    /// The master password; a new one and its repetition.
    old: Zeroizing<String>,
    new: [Zeroizing<String>; 2],
    tpm: bool,
    error: Option<String>,
    /// For so many more frames it is put above the others: in the first one the
    /// click that opens it still brings its own dialog up.
    raise: u8,
    /// Making the key takes a while and happens in the background.
    work: Option<mpsc::Receiver<Outcome>>,
}

impl MasterDialog {
    pub fn new(what: Purpose) -> Option<Self> {
        Some(Self { what, old: Default::default(), new: Default::default(), tpm: false, error: None, raise: 3, work: None })
    }
}

/// Choices for the time without use, in minutes; 0 is never.
const TIMES: [u16; 7] = [5, 15, 30, 60, 240, 480, 0];

fn time(minutes: u16) -> String {
    match minutes {
        0 => "never".into(),
        60 => "1 hour".into(),
        m if m % 60 == 0 => format!("{} hours", m / 60),
        m => format!("{m} minutes"),
    }
}

impl App {
    /// Has to be called when the setting has changed.
    pub(super) fn set_lock_time(&self) {
        let m = self.store.settings.lock_after;
        self.vault.set_limit((m > 0).then(|| Duration::from_secs(m as u64 * 60)));
    }

    fn needs_unlock(&self, secret: Option<&str>) -> bool {
        self.store.master.is_some() && secret.is_some_and(store::needs_master) && !self.vault.is_open()
    }

    /// Asks for the master password if it is needed for this connection.
    pub(super) fn locked(&mut self, c: &Saved, then: Then) -> bool {
        let locked = self.needs_unlock(c.secret.as_deref());
        if locked {
            self.master = MasterDialog::new(Purpose::Unlock(then));
        }
        locked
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

    /// Puts the password from the editor into the connection; false if it has to
    /// wait for the master password. `old` is the connection as it was.
    pub(super) fn save_password(&mut self, typed: &str, value: &mut Saved, old: Option<&Saved>) -> bool {
        let moved = old.filter(|o| o.place() != value.place());
        if typed.is_empty() && (moved.is_none() || value.secret.is_none()) {
            return true;
        }
        let new = if typed.is_empty() { self.needs_unlock(value.secret.as_deref()) } else { self.store.master.is_some() && !self.vault.is_open() };
        if new {
            self.master = MasterDialog::new(Purpose::Unlock(Then::SaveEditor));
            return false;
        }
        let key = self.vault.key();
        // A saved password belongs to the address, so it has to move along.
        let kept = moved.and_then(|o| store::decrypt(value.secret.as_deref()?, key.as_ref(), &o.place()));
        let password = if typed.is_empty() { kept } else { Some(Zeroizing::new(typed.to_owned())) };
        value.secret = password.and_then(|p| store::encrypt(&p, key.as_ref(), &value.place()));
        if value.secret.is_none() {
            self.error = Some("Windows couldn't encrypt the password, so it wasn't saved".into());
        }
        true
    }

    /// Encrypts all saved passwords anew: with another master password, or
    /// without one. Changes nothing if anything goes wrong.
    fn encrypt_again(&mut self, old: Option<&Key>, master: Option<Master>, key: Option<Key>) -> Result<(), String> {
        let again = |c: &Saved| match &c.secret {
            Some(s) => match store::decrypt(s, old, &c.place()) {
                Some(p) => store::encrypt(&p, key.as_ref(), &c.place()).map(Some).ok_or("Windows couldn't encrypt the passwords, so nothing was changed"),
                // It was of no use before either.
                None => Ok(c.secret.clone()),
            },
            None => Ok(None),
        };
        let list = self.store.connections.iter().map(again).collect::<Result<Vec<_>, _>>()?;
        let tabs = self.tabs.iter().map(|t| again(&t.saved)).collect::<Result<Vec<_>, _>>()?;
        let swap = |app: &mut Self, list: Vec<Option<String>>, tabs: Vec<Option<String>>, master| {
            let l: Vec<_> = app.store.connections.iter_mut().zip(list).map(|(c, s)| std::mem::replace(&mut c.secret, s)).collect();
            let t: Vec<_> = app.tabs.iter_mut().zip(tabs).map(|(t, s)| std::mem::replace(&mut t.saved.secret, s)).collect();
            (l, t, std::mem::replace(&mut app.store.master, master))
        };
        let before = swap(self, list, tabs, master);
        if let Err(e) = self.try_save() {
            // After a conflict the list is another one, and right already.
            if self.store.connections.len() == before.0.len() && !e.conflict {
                swap(self, before.0, before.1, before.2);
            }
            return Err(e.text);
        }
        self.vault.set(key);
        Ok(())
    }

    /// Passwords saved by versions before 0.1.5 don't belong to an address yet.
    /// And none may stay without the master password once there is one.
    pub(super) fn bind_old_passwords(&mut self) {
        let key = self.vault.key();
        let master = self.store.master.is_some();
        let old = |c: &Saved| c.secret.as_deref().is_some_and(|s| (store::is_old(s) || master && !store::needs_master(s)) && store::decrypt(s, key.as_ref(), &c.place()).is_some());
        // Those of the other kind, if any, stay as they are.
        if self.broken || !self.store.connections.iter().any(old) || key.is_none() && master {
            return;
        }
        if let Err(e) = self.encrypt_again(key.as_ref(), self.store.master.clone(), key.clone()) {
            self.error = Some(e);
        }
    }

    fn forget_passwords(&mut self) -> Result<(), String> {
        let before = self.store.clone();
        for c in self.store.connections.iter_mut().filter(|c| c.secret.as_deref().is_some_and(store::needs_master)) {
            c.secret = None;
        }
        let master = self.store.master.take();
        if let Err(e) = self.try_save() {
            if !e.conflict {
                self.store = before;
            }
            return Err(e.text);
        }
        for t in self.tabs.iter_mut() {
            t.saved.secret.take_if(|s| store::needs_master(s));
        }
        // The dialog may hold one as well.
        if let Some(e) = &mut self.editor {
            e.value.secret.take_if(|s| store::needs_master(s));
        }
        self.vault.set(None);
        delete_tpm_key(master);
        Ok(())
    }

    /// Starts what the dialog is for.
    fn master_start(&mut self, ctx: &egui::Context, d: &mut MasterDialog) {
        if let Purpose::Forget = d.what {
            let (tx, rx) = mpsc::channel();
            let _ = tx.send(Ok((None, None)));
            d.work = Some(rx);
            return;
        }
        let check = self.store.master.clone().filter(|_| !matches!(d.what, Purpose::Set));
        let new = matches!(d.what, Purpose::Set | Purpose::Change).then(|| d.new[0].clone());
        let (old, tpm, ctx) = (d.old.clone(), d.tpm, ctx.clone());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let work = || {
                let key = check.map(|m| m.unlock(&old)).transpose()?;
                Ok((key, new.map(|p| Master::new(&p, tpm)).transpose()?))
            };
            let _ = tx.send(work());
            ctx.request_repaint();
        });
        d.work = Some(rx);
    }

    /// Does what the dialog is for, now that the keys are there.
    fn master_done(&mut self, ctx: &egui::Context, what: &Purpose, outcome: Outcome) -> Result<(), String> {
        let (old, new) = outcome?;
        match what {
            Purpose::Unlock(then) => {
                self.vault.set(old);
                self.bind_old_passwords();
                // The connection may have been read before.
                let mut then = then.clone();
                if let Then::Connect(c) = &mut then
                    && let Some(s) = self.store.connections.iter().find(|s| s.name == c.name && s.same_target(c))
                {
                    *c = s.clone();
                }
                self.go_on(ctx, then, false);
                Ok(())
            }
            Purpose::Set | Purpose::Change | Purpose::Remove => {
                let before = self.store.master.clone();
                let (master, key) = new.unzip();
                let made = master.clone();
                match self.encrypt_again(old.as_ref(), master, key) {
                    Ok(()) => delete_tpm_key(before),
                    Err(e) => {
                        delete_tpm_key(made);
                        return Err(e);
                    }
                }
                Ok(())
            }
            Purpose::Forget => self.forget_passwords(),
            Purpose::Options => Ok(()),
        }
    }

    pub(super) fn master_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut d) = self.master.take() else { return };
        if d.raise > 0 {
            d.raise -= 1;
            look::raise(ctx, "master");
        }
        if let Some(work) = &d.work {
            let outcome = match work.try_recv() {
                Ok(o) => Some(o),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(Err("Something went wrong".into())),
            };
            if let Some(o) = outcome {
                d.work = None;
                match self.master_done(ctx, &d.what, o) {
                    // Another connection may have asked meanwhile.
                    Ok(()) => return,
                    Err(e) => {
                        (d.old, d.new, d.error) = (Default::default(), Default::default(), Some(e));
                    }
                }
            }
        }
        if let Purpose::Options = d.what {
            return self.master_options(ctx, d);
        }
        let count = self.store.connections.iter().filter(|c| c.secret.is_some()).count();
        let (title, text, go) = match d.what {
            Purpose::Unlock(_) => ("Master password", "It opens the saved passwords.".to_owned(), "Unlock"),
            Purpose::Set => ("Set a master password", "It is asked for after each start and after a time without use, when a saved\npassword is needed. If you forget it, the saved passwords are lost.".into(), "Set"),
            Purpose::Change => ("Change the master password", String::new(), "Change"),
            Purpose::Remove => ("Remove the master password?", "Saved passwords will be encrypted only by Windows.".into(), "Remove"),
            _ => ("Delete saved passwords?", format!("Without the master password they can't be read. Deleted will be: {count}.\nThe connections stay, their passwords will be asked for. The master password is removed."), "Delete"),
        };
        let making = matches!(d.what, Purpose::Set | Purpose::Change);
        let busy = d.work.is_some();
        let (mut yes, mut no, mut forgot, mut without) = (false, false, false, false);
        let r = self.look.modal(ctx, "master", title, |ui| {
            if !text.is_empty() {
                ui.label(RichText::new(text).color(pal().muted));
                ui.add_space(6.0);
            }
            let mut fields: Vec<(&str, &mut String)> = vec![];
            if matches!(d.what, Purpose::Unlock(_) | Purpose::Change | Purpose::Remove) {
                fields.push((if making { "Current password" } else { "Master password" }, &mut d.old));
            }
            if making {
                let [new, repeat] = &mut d.new;
                fields.extend([("New password", &mut **new), ("New password again", &mut **repeat)]);
            }
            let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
            let last = fields.len().saturating_sub(1);
            let mut next = false;
            let mut submit = false;
            for (i, (label, value)) in fields.into_iter().enumerate() {
                ui.label(RichText::new(label).color(pal().muted));
                let e = ui.add_enabled(!busy, egui::TextEdit::singleline(value).id_salt(("master", i)).password(true).desired_width(320.0).margin(Margin::symmetric(8, 7)));
                look::forget_typing(ctx, e.id);
                if next || i == 0 && !busy && ctx.memory(|m| m.focused().is_none()) && !e.lost_focus() {
                    e.request_focus();
                }
                next = enter && e.lost_focus() && i < last;
                submit |= enter && e.lost_focus() && i == last;
            }
            let weak = making && master::weak(&d.new[0]);
            if making && tpm::available() {
                ui.add_space(4.0);
                ui.add_enabled_ui(!busy, |ui| ui.checkbox(&mut d.tpm, "Protect with the TPM of this computer as well").on_hover_text("Then nobody can guess the master password on another computer, whatever was copied from this one.\nThe saved passwords are lost if the TPM is cleared or the mainboard is replaced."));
            }
            let ready = !busy && match d.what {
                Purpose::Unlock(_) | Purpose::Remove => !d.old.is_empty(),
                Purpose::Set => !weak && d.new[0] == d.new[1],
                Purpose::Change => !d.old.is_empty() && !weak && d.new[0] == d.new[1],
                _ => true,
            };
            if busy {
                ui.label(RichText::new(if making && d.tpm { "Working, the TPM may take a few seconds…" } else { "Working…" }).color(pal().muted));
            } else if let Some(e) = d.error.as_ref().filter(|_| d.new[0].is_empty()) {
                ui.add(egui::Label::new(RichText::new(e).color(pal().danger)).wrap());
            } else if weak {
                let color = if d.new[0].is_empty() { pal().muted } else { pal().danger };
                ui.label(RichText::new(if d.new[0].is_empty() { "At least 12 characters, for example four random words" } else { "Too easy to guess. Use 12 characters or more, for example four random words" }).color(color));
            } else if making && d.new[0] != d.new[1] {
                ui.label(RichText::new("Type the new password twice").color(pal().muted));
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                yes = if matches!(d.what, Purpose::Forget) {
                    ui.add_enabled(!busy, egui::Button::new(RichText::new(go).color(pal().danger)).min_size(vec2(110.0, 38.0))).clicked()
                } else {
                    ui.add_enabled(ready, primary(go)).clicked() || submit && ready
                };
                no = ui.add_enabled(!busy, secondary("Cancel")).clicked();
                if matches!(d.what, Purpose::Unlock(Then::Connect(_) | Then::Reconnect(_))) {
                    without = ui.add_enabled(!busy, secondary("Skip")).on_hover_text("Connect and type the password of the server").clicked();
                }
            });
            if !matches!(d.what, Purpose::Set | Purpose::Forget) {
                ui.add_space(4.0);
                forgot = ui.add_enabled(!busy, egui::Button::new(RichText::new("Forgot it?").color(pal().muted)).frame(false)).clicked();
            }
        });
        if yes {
            d.error = None;
            self.master_start(ctx, &mut d);
            ctx.request_repaint();
            self.master = Some(d);
        } else if forgot {
            self.master = MasterDialog::new(Purpose::Forget);
        } else if without && let Purpose::Unlock(then) = d.what {
            self.go_on(ctx, then, true);
        } else if busy || !no && !r {
            self.master = Some(d);
        }
    }

    fn master_options(&mut self, ctx: &egui::Context, d: MasterDialog) {
        let open = self.vault.is_open();
        let tpm = self.store.master.as_ref().is_some_and(|m| m.tpm.is_some());
        let before = self.store.settings.lock_after;
        let after = &mut self.store.settings.lock_after;
        let (mut lock, mut done, mut next) = (false, false, None);
        let r = self.look.modal(ctx, "master", "Master password", |ui| {
            egui::Grid::new("master options").num_columns(2).spacing([18.0, 10.0]).show(ui, |ui| {
                ui.label("Saved passwords");
                ui.horizontal(|ui| {
                    ui.label(if open { "open" } else { "locked, the master password will be asked for" });
                    lock = open && ui.button("Lock now").on_hover_text("Forgets the master password at once, for example before you leave the computer.\nIt is asked for again when a saved password is needed.").clicked();
                });
                ui.end_row();
                ui.label("Lock without use after");
                egui::ComboBox::from_id_salt("lock").width(150.0).selected_text(time(*after)).show_ui(ui, |ui| {
                    for t in TIMES {
                        ui.selectable_value(after, t, time(t));
                    }
                });
                ui.end_row();
                ui.label("TPM");
                ui.label(if tpm { "used" } else if tpm::available() { "not used, see Change" } else { "no TPM 2.0 found" });
                ui.end_row();
            });
            ui.label(RichText::new("Open sessions go on when the passwords are locked.").color(pal().muted).size(12.0));
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                done = ui.add(primary("Done")).clicked();
                for (text, what) in [("Change…", Purpose::Change), ("Remove…", Purpose::Remove)] {
                    if ui.add(secondary(text)).clicked() {
                        next = Some(what);
                    }
                }
            });
        });
        if lock {
            self.vault.set(None);
        }
        if before != self.store.settings.lock_after {
            self.set_lock_time();
            self.save();
        }
        if let Some(what) = next {
            self.master = MasterDialog::new(what).map(|d| MasterDialog { tpm, ..d });
        } else if !done && !r {
            self.master = Some(d);
        }
    }
}

fn delete_tpm_key(m: Option<Master>) {
    if let Some(t) = m.and_then(|m| m.tpm) {
        std::thread::spawn(move || tpm::delete(&t));
    }
}
