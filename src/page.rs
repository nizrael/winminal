//! Shows a text of any size: scrolling, selecting, colors. Only the rows on the
//! screen are drawn.
use crate::edit::Edit;
use crate::look::pal;
use crate::search::Search;
use crate::syntax::{self, Kind, Language, State};
use crate::text::{Text, cells};
use crate::view;
use eframe::egui::{self, Color32, FontId, Key, Modifiers, Pos2, Rect, Sense, Vec2, pos2, vec2};
use std::ops::Range;

/// Beyond this a line isn't colored by what is above it.
const COLORED: usize = 5_000_000;
/// Width of the scroll bars.
const BAR: f32 = 12.0;

pub struct Page {
    pub text: Text,
    /// Counts changes; the same number always means the same text.
    pub rev: u64,
    /// Only for editing.
    pub edit: Option<Edit>,
    pub language: Language,
    /// What is open at the beginning of each row; empty when that never matters.
    pub states: Vec<State>,
    /// The row at the top, and which of its parts when lines are wrapped.
    pub top: (usize, usize),
    /// How much of that one is out of view, in points.
    shift: f32,
    /// Scrolled to the right by this much.
    x: f32,
    /// Columns of the widest row so far.
    widest: usize,
    width: Option<usize>,
    pub wrap: bool,
    pub cursor: usize,
    pub anchor: usize,
    /// Column to keep when moving up and down.
    goal: Option<usize>,
    /// Bring this into view.
    show: Option<usize>,
    /// What was drawn last: top, row, part of the text.
    pub drawn: Vec<(f32, usize, Range<usize>)>,
    cell: Vec2,
    pub focus: bool,
}

pub struct Style {
    pub theme: usize,
    pub size: f32,
}

impl Page {
    pub fn new(text: Text, language: Language) -> Self {
        let mut states = vec![];
        if language.goes_on() && text.as_str().len() <= COLORED {
            let mut s = State::Normal;
            for i in 0..text.rows() {
                states.push(s);
                s = syntax::pieces(&text.as_str()[text.row(i)], &language, s).1;
            }
        }
        Self {
            text, rev: 0, edit: None, language, states, top: (0, 0), shift: 0.0, x: 0.0, widest: 0, width: None, wrap: false, cursor: 0, anchor: 0, goal: None, show: None,
            drawn: vec![], cell: vec2(8.0, 16.0), focus: true,
        }
    }

    pub fn selection(&self) -> Range<usize> {
        self.cursor.min(self.anchor)..self.cursor.max(self.anchor)
    }

    pub fn select(&mut self, r: Range<usize>) {
        (self.anchor, self.cursor, self.show, self.goal) = (r.start, r.end, Some(r.end), None);
    }

    pub fn go_to_line(&mut self, line: usize) {
        // Rows of long lines count too, so it's never before this one.
        let row = (line..self.text.rows()).find(|r| self.text.line(*r) == (line, true)).unwrap_or(0);
        let at = self.text.row(row).start;
        (self.top, self.anchor, self.cursor) = ((row, 0), at, at);
    }

    /// The first row on the screen.
    pub fn top(&self) -> usize {
        self.top.0
    }

    /// Whether a place is on the screen.
    pub fn sees(&self, at: usize) -> bool {
        self.drawn.iter().any(|d| d.2.start <= at && at <= d.2.end)
    }

    pub fn parts(&self, row: usize) -> Vec<Range<usize>> {
        self.text.wrap(row, self.width)
    }

    /// Row and part of a place.
    fn locate(&self, at: usize) -> (usize, usize) {
        let row = self.text.row_of(at);
        (row, self.parts(row).iter().rposition(|p| p.start <= at).unwrap_or(0))
    }

    /// Goes some lines of the screen up or down, as far as possible.
    fn step(&self, (mut row, mut part): (usize, usize), by: isize) -> (usize, usize) {
        let last = self.text.rows() - 1;
        if self.width.is_none() {
            return (row.saturating_add_signed(by).min(last), 0);
        }
        let mut left = by.unsigned_abs();
        let mut n = self.parts(row).len();
        part = part.min(n - 1);
        while left > 0 {
            left -= 1;
            if by > 0 {
                match (part + 1 < n, row < last) {
                    (true, _) => part += 1,
                    (_, true) => {
                        (row, part) = (row + 1, 0);
                        n = self.parts(row).len();
                    }
                    _ => break,
                }
            } else if part > 0 {
                part -= 1;
            } else if row > 0 {
                row -= 1;
                n = self.parts(row).len();
                part = n - 1;
            } else {
                break;
            }
        }
        (row, part)
    }

    fn end(&self) -> (usize, usize) {
        let last = self.text.rows() - 1;
        (last, self.parts(last).len() - 1)
    }

    fn scroll(&mut self, by: f32) {
        let h = self.cell.y;
        self.shift += by;
        let n = (self.shift / h).floor();
        self.shift -= n * h;
        if n != 0.0 {
            let to = self.step(self.top, n as isize);
            if to == (0, 0) && n < 0.0 && self.step(to, -n as isize) != self.top {
                // There was less left than asked for.
                self.shift = 0.0;
            }
            self.top = to;
        }
    }

    /// Never further than the last page.
    fn limit(&mut self, height: f32) {
        let rows = height / self.cell.y;
        if self.top.0 + rows as usize + 2 >= self.text.rows() {
            let last = self.step(self.end(), 1 - rows as isize);
            if self.top >= last {
                (self.top, self.shift) = (last, 0.0);
            }
        }
    }

    fn at(&self, pos: Pos2, left: f32) -> usize {
        let Some(d) = self.drawn.iter().rev().find(|d| d.0 <= pos.y).or(self.drawn.first()) else { return self.cursor };
        self.place(d.2.clone(), (pos.x - left) / self.cell.x)
    }

    /// The end of a part that goes on below is already the beginning of the next.
    fn last(&self, part: &Range<usize>) -> usize {
        let more = self.text.as_str().as_bytes().get(part.end).is_some_and(|b| *b != b'\n' && *b != b'\r');
        if more && !part.is_empty() { self.text.before(part.end) } else { part.end }
    }

    fn place(&self, part: Range<usize>, col: f32) -> usize {
        self.text.at(part.clone(), col).min(self.last(&part))
    }

    fn go(&mut self, to: usize, extend: bool) {
        self.cursor = to;
        if !extend {
            self.anchor = to;
        }
        self.show = Some(to);
    }

    fn vertical(&mut self, by: isize, extend: bool) {
        let (row, part) = self.locate(self.cursor);
        let col = self.goal.unwrap_or_else(|| self.text.column(self.parts(row)[part].clone(), self.cursor));
        let (r, p) = self.step((row, part), by);
        let to = if (r, p) == (row, part) {
            if by < 0 { 0 } else { self.text.as_str().len() }
        } else {
            self.place(self.parts(r)[p].clone(), col as f32)
        };
        self.go(to, extend);
        self.goal = Some(col);
    }

    /// The keys that move; true when it was one of them.
    fn motion(&mut self, key: Key, m: Modifiers, page: isize) -> bool {
        let (at, extend) = (self.cursor, m.shift);
        let to = match key {
            Key::ArrowUp => return { self.vertical(-1, extend); true },
            Key::ArrowDown => return { self.vertical(1, extend); true },
            Key::PageUp => return { self.vertical(-page, extend); true },
            Key::PageDown => return { self.vertical(page, extend); true },
            // Leaves the selection at its side.
            Key::ArrowLeft if !extend && !m.ctrl && !self.selection().is_empty() => self.selection().start,
            Key::ArrowRight if !extend && !m.ctrl && !self.selection().is_empty() => self.selection().end,
            Key::ArrowLeft if m.ctrl => self.text.word_before(at),
            Key::ArrowRight if m.ctrl => self.text.word_after(at),
            Key::ArrowLeft => self.text.before(at),
            Key::ArrowRight => self.text.after(at),
            Key::Home if m.ctrl => 0,
            Key::End if m.ctrl => self.text.as_str().len(),
            Key::Home | Key::End => {
                let (row, part) = self.locate(at);
                let p = self.parts(row)[part].clone();
                if key == Key::Home { p.start } else { self.last(&p) }
            }
            _ => return false,
        };
        self.goal = None;
        self.go(to, extend);
        true
    }

    pub fn copy(&self, ctx: &egui::Context) {
        let r = self.selection();
        if !r.is_empty() {
            ctx.copy_text(self.text.as_str()[r].to_owned());
        }
    }

    pub fn select_all(&mut self) {
        (self.anchor, self.cursor) = (0, self.text.as_str().len());
    }

    fn keyboard(&mut self, ui: &egui::Ui, height: f32) {
        let page = ((height / self.cell.y) as isize - 1).max(1);
        for e in ui.input(|i| i.events.clone()) {
            match e {
                egui::Event::Copy => self.copy(ui.ctx()),
                _ if self.edit.is_some() && self.editing(ui, &e, page) => {}
                egui::Event::Key { key: Key::A, pressed: true, modifiers: m, .. } if m.ctrl && !m.shift && !m.alt => self.select_all(),
                egui::Event::Key { key, pressed: true, modifiers: m, .. } if !m.alt && self.edit.is_none() => {
                    let h = self.cell.y;
                    // Without a cursor on the screen the keys move the text itself.
                    match key {
                        _ if m.shift => drop(self.motion(key, m, page)),
                        Key::ArrowUp => self.scroll(-h),
                        Key::ArrowDown => self.scroll(h),
                        Key::PageUp => self.scroll(-h * page as f32),
                        Key::PageDown | Key::Space => self.scroll(h * page as f32),
                        Key::ArrowLeft => self.x -= 8.0 * self.cell.x,
                        Key::ArrowRight => self.x += 8.0 * self.cell.x,
                        Key::Home => (self.top, self.shift, self.x) = ((0, 0), 0.0, 0.0),
                        Key::End => (self.top, self.shift, self.x) = (self.end(), 0.0, 0.0),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    /// What only an editor does with the keys; true when that's all.
    fn editing(&mut self, ui: &egui::Ui, e: &egui::Event, page: isize) -> bool {
        match e {
            egui::Event::Text(t) | egui::Event::Ime(egui::ImeEvent::Commit(t)) => self.insert(t),
            egui::Event::Paste(t) => self.insert(&t.replace("\r\n", "\n")),
            egui::Event::Cut => self.cut(ui.ctx()),
            egui::Event::Key { key, pressed: true, modifiers: m, .. } if !m.alt => match key {
                Key::Z if m.ctrl && !m.shift => self.undo(),
                Key::Z | Key::Y if m.ctrl => self.redo(),
                Key::Enter if !m.ctrl => self.enter(),
                Key::Tab if !m.ctrl => self.indent(m.shift),
                Key::Backspace => self.erase(if m.ctrl { self.text.word_before(self.cursor) } else { self.text.before(self.cursor) }),
                Key::Delete if !m.shift => self.erase(if m.ctrl { self.text.word_after(self.cursor) } else { self.text.after(self.cursor) }),
                _ => return self.motion(*key, *m, page),
            },
            _ => return false,
        }
        true
    }

    fn cut(&mut self, ctx: &egui::Context) {
        if !self.selection().is_empty() {
            self.copy(ctx);
            self.erase(self.cursor);
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, id: egui::Id, area: Rect, style: &Style, keys: bool, found: Option<&Search>) {
        let ctx = ui.ctx().clone();
        let font = FontId::monospace(style.size);
        let rev = self.rev;
        let probe = ui.painter().layout_no_wrap("M".repeat(64), font.clone(), Color32::WHITE);
        let ppp = ctx.pixels_per_point();
        self.cell = vec2(probe.size().x / 64.0, (probe.size().y * ppp).ceil() / ppp);
        ui.painter().rect_filled(area, 8.0, view::background(style.theme).gamma_multiply(view::THEMES[style.theme].opacity()));

        let gutter = self.cell.x * self.text.lines().max(1).to_string().len().max(3) as f32 + 18.0;
        let inside = Rect::from_min_max(area.min + vec2(gutter + 4.0, 4.0), area.max - vec2(BAR, 4.0));
        let fits = (inside.width() / self.cell.x).max(4.0) as usize;
        let width = self.wrap.then_some(fits);
        if width != self.width {
            // Stay at the same text.
            let at = self.parts(self.top.0).get(self.top.1).map_or(0, |p| p.start);
            self.width = width;
            self.top = self.locate(at);
        }
        let height = inside.height();

        let resp = ui.interact(area.with_max_x(area.right() - BAR), id, Sense::click_and_drag());
        // The keys belong to the text unless a field is in use.
        let free = keys && ctx.memory(|m| m.focused().is_none());
        if std::mem::take(&mut self.focus) || free || resp.clicked() || resp.drag_started() {
            resp.request_focus();
        }
        if keys && resp.has_focus() {
            let all = egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true };
            ctx.memory_mut(|m| m.set_focus_lock_filter(id, all));
            self.keyboard(ui, height);
        }
        self.mouse(ui, &resp, inside);
        self.menu(&resp);

        if let Some(at) = self.show.take() {
            let (row, part) = self.locate(at);
            let rows = (height / self.cell.y) as isize;
            if (row, part) <= self.top && (self.shift > 0.0 || (row, part) < self.top) || (row, part) >= self.step(self.top, rows - 1) {
                // One step at a time while moving, otherwise to the middle.
                let near = self.step((row, part), 1) == self.top || (row, part) == self.top || self.step((row, part), -2) <= self.step(self.top, rows - 1);
                let up = if !near { rows / 3 } else if (row, part) <= self.top { 0 } else { rows - 1 };
                (self.top, self.shift) = (self.step((row, part), -up), 0.0);
            }
            let x = self.text.column(self.parts(row)[part].clone(), at) as f32 * self.cell.x;
            if x < self.x || x > self.x + inside.width() - 2.0 * self.cell.x {
                self.x = x - inside.width() / 2.0;
            }
        }
        self.limit(height);
        self.bars(ui, id, area, inside, fits);
        // After a change the places found are somewhere else.
        let found = found.filter(|_| rev == self.rev);
        let active = resp.has_focus() && self.edit.is_some();
        self.paint(ui, area, inside, style, &font, gutter, found, active);
    }

    fn mouse(&mut self, ui: &egui::Ui, resp: &egui::Response, inside: Rect) {
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
            let d = ui.input(|i| i.smooth_scroll_delta());
            if d.y != 0.0 {
                self.scroll(-d.y);
            }
            self.x -= d.x;
        }
        let Some(pos) = resp.interact_pointer_pos() else { return };
        let left = inside.left() - self.x;
        let shift = ui.input(|i| i.modifiers.shift);
        let primary = egui::PointerButton::Primary;
        if resp.triple_clicked() {
            let row = self.text.row_of(self.at(pos, left));
            (self.anchor, self.cursor) = (self.text.row(row).start, if row + 1 < self.text.rows() { self.text.row(row + 1).start } else { self.text.as_str().len() });
        } else if resp.double_clicked() {
            let w = self.text.word(self.at(pos, left));
            (self.anchor, self.cursor) = (w.start, w.end);
        } else if resp.drag_started_by(primary) {
            // The drag is noticed a few pixels late; begin where the button went down.
            let from = ui.input(|i| i.pointer.press_origin()).unwrap_or(pos);
            if !shift {
                self.anchor = self.at(from, left);
            }
            self.cursor = self.at(pos, left);
        } else if resp.dragged_by(primary) {
            let out = if pos.y < inside.top() { pos.y - inside.top() } else { (pos.y - inside.bottom()).max(0.0) };
            let side = if pos.x < inside.left() { pos.x - inside.left() } else { (pos.x - inside.right()).max(0.0) };
            if out != 0.0 || side != 0.0 {
                let time = ui.input(|i| i.stable_dt).min(0.1);
                self.scroll(out * 12.0 * time);
                self.x += side * 8.0 * time;
                ui.ctx().request_repaint();
            }
            self.cursor = self.at(pos.clamp(inside.min, inside.max), left);
        } else if resp.clicked() {
            self.cursor = self.at(pos, left);
            if !shift {
                self.anchor = self.cursor;
            }
        } else {
            return;
        }
        self.goal = None;
    }

    fn menu(&mut self, resp: &egui::Response) {
        resp.context_menu(|ui| {
            ui.set_min_width(180.0);
            let some = !self.selection().is_empty();
            if self.edit.is_some() && ui.add_enabled(some, egui::Button::new("Cut").shortcut_text("Ctrl+X")).clicked() {
                self.cut(ui.ctx());
            }
            if ui.add_enabled(some, egui::Button::new("Copy").shortcut_text("Ctrl+C")).clicked() {
                self.copy(ui.ctx());
            }
            if self.edit.is_some() && ui.add(egui::Button::new("Paste").shortcut_text("Ctrl+V")).clicked() && let Some(t) = crate::clip::text() {
                self.insert(&t.replace("\r\n", "\n"));
            }
            if ui.add(egui::Button::new("Select all").shortcut_text("Ctrl+A")).clicked() {
                self.select_all();
            }
        });
    }

    fn bars(&mut self, ui: &mut egui::Ui, id: egui::Id, area: Rect, inside: Rect, fits: usize) {
        let shown = inside.height() / self.cell.y;
        let hidden = self.text.rows() as f32 - shown;
        let last = self.step(self.end(), 1 - shown as isize);
        if last > (0, 0) {
            let most = last.0.max(1) as f32;
            let part = if self.width.is_some() { self.top.1 as f32 / self.parts(self.top.0).len() as f32 } else { self.shift / self.cell.y };
            let at = if self.top >= last { 1.0 } else { ((self.top.0 as f32 + part) / most).min(1.0) };
            let track = Rect::from_min_max(pos2(area.right() - BAR, area.top() + 4.0), area.max - vec2(0.0, 4.0));
            if let Some(to) = bar(ui, id.with("down"), track, 1, shown / (shown + hidden.max(1.0)), at) {
                self.top = if to >= 1.0 { last } else { ((to * most) as usize, 0) };
                self.shift = 0.0;
            }
        }
        let most = if self.wrap { 0.0 } else { ((self.widest + 2) as f32 - fits as f32).max(0.0) * self.cell.x };
        self.x = self.x.clamp(0.0, most);
        if most > 0.0 {
            let track = Rect::from_min_max(pos2(inside.left(), area.bottom() - BAR), pos2(inside.right(), area.bottom()));
            if let Some(to) = bar(ui, id.with("across"), track, 0, fits as f32 / (self.widest + 2) as f32, self.x / most) {
                self.x = to * most;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint(&mut self, ui: &egui::Ui, area: Rect, inside: Rect, style: &Style, font: &FontId, gutter: f32, found: Option<&Search>, active: bool) {
        let theme = style.theme;
        let plain = view::palette(theme, usize::MAX);
        let muted = view::palette(theme, 8);
        let color = |k| match k {
            Kind::Plain => plain,
            Kind::Comment => muted,
            Kind::Text => view::palette(theme, 2),
            Kind::Number => view::palette(theme, 3),
            Kind::Word => view::palette(theme, 5),
            Kind::Key => view::palette(theme, 4),
            Kind::Mark => view::palette(theme, 6),
        };
        let numbers = ui.painter_at(area.shrink2(vec2(0.0, 2.0)));
        let p = numbers.with_clip_rect(Rect::from_min_max(pos2(area.left() + gutter, area.top() + 2.0), pos2(inside.right(), area.bottom() - 2.0)));
        let ppp = ui.ctx().pixels_per_point();
        let (cell, left) = (self.cell, ((inside.left() - self.x) * ppp).round() / ppp);
        let seen = (self.x / cell.x) as usize..((self.x + inside.width()) / cell.x) as usize + 2;
        let selected = self.selection();
        let s = self.text.as_str();
        let mut drawn = vec![];
        let mut widest = self.widest;
        let current = self.edit.as_ref().map(|_| self.text.line(self.text.row_of(self.cursor)).0);
        let mut y = ((inside.top() - self.shift) * ppp).round() / ppp;
        let (mut row, mut skip) = self.top;
        while row < self.text.rows() && y < area.bottom() {
            let all = self.text.row(row);
            let (pieces, _) = syntax::pieces(&s[all.clone()], &self.language, self.states.get(row).copied().unwrap_or_default());
            let (line, first) = self.text.line(row);
            for (i, part) in self.parts(row).into_iter().enumerate().skip(std::mem::take(&mut skip)) {
                if i == 0 && first {
                    numbers.text(pos2(area.left() + gutter - 10.0, y), egui::Align2::RIGHT_TOP, line + 1, font.clone(), if current == Some(line) { plain } else { muted });
                }
                // Where a range of the text is in this row.
                let across = |r: &Range<usize>| {
                    let (a, b) = (self.text.column(part.clone(), r.start), self.text.column(part.clone(), r.end));
                    Rect::from_min_max(pos2(left + a as f32 * cell.x, y), pos2(left + b as f32 * cell.x, y + cell.y))
                };
                let whole = part.end == all.end;
                if selected.start <= part.end && selected.end > part.start && !selected.is_empty() {
                    let mut r = across(&selected);
                    if selected.end > part.end && whole {
                        // The line end is selected too.
                        r.max.x += cell.x * 0.5;
                    }
                    p.rect_filled(r, 0.0, view::selection(theme));
                }
                if let Some(f) = found {
                    let mut i = f.from(part.start);
                    // One that began in the row above.
                    i -= usize::from(i > 0 && f.hit(i - 1).end > part.start);
                    while i < f.hits.len() && f.hit(i).start < part.end {
                        let h = f.hit(i);
                        p.rect_filled(across(&h), 2.0, pal().busy.gamma_multiply(if h == selected { 0.5 } else { 0.22 }));
                        i += 1;
                    }
                }
                // Neighbours of the same color are drawn as one piece of text.
                let mut run: Option<(usize, usize, Color32, String)> = None;
                let put = |r: Option<(usize, usize, Color32, String)>| if let Some((col, _, c, t)) = r {
                    p.text(pos2(left + col as f32 * cell.x, y), egui::Align2::LEFT_TOP, t, font.clone(), c);
                };
                let regular = |c: char| (' '..'\u{7f}').contains(&c) || ('\u{a1}'..'\u{250}').contains(&c) || ('\u{400}'..'\u{460}').contains(&c);
                let mut piece = pieces.partition_point(|p| p.0 <= part.start - all.start);
                let mut cols = 0;
                for c in cells(&s[part.clone()]) {
                    cols = c.col + c.width;
                    let at = part.start - all.start + c.at;
                    while pieces.get(piece).is_some_and(|p| p.0 <= at) {
                        piece += 1;
                    }
                    if c.col + c.width <= seen.start || c.col >= seen.end || c.c == '\t' || c.c == ' ' && run.is_none() {
                        continue;
                    }
                    let hidden = c.c.is_control();
                    let (sign, tone) = if hidden { ('·', muted) } else { (c.c, color(pieces.get(piece).map_or(Kind::Plain, |p| p.1))) };
                    match &mut run {
                        Some((_, end, t, text)) if (*end == c.col && regular(sign) || c.width == 0) && (*t == tone || sign == ' ') => {
                            text.push(sign);
                            *end += c.width;
                        }
                        _ => {
                            put(run.take());
                            // Anything unusual stays alone, so it can't shift the rest.
                            let end = if regular(sign) { c.col + 1 } else { usize::MAX };
                            run = Some((c.col, end, tone, sign.into()));
                        }
                    }
                }
                put(run);
                if active && part.start <= self.cursor && (self.cursor <= self.last(&part)) {
                    let x = across(&(self.cursor..self.cursor)).left();
                    let r = Rect::from_min_size(pos2((x * ppp).round() / ppp - 1.0, y), vec2(2.0, cell.y));
                    p.with_clip_rect(p.clip_rect().expand2(vec2(2.0, 0.0))).rect_filled(r, 0.0, view::cursor(theme));
                    // Where the windows of input methods and the emoji panel appear.
                    ui.ctx().output_mut(|o| o.ime = Some(egui::output::IMEOutput { purpose: egui::IMEPurpose::Normal, rect: area, cursor_rect: r, should_interrupt_composition: false }));
                }
                widest = widest.max(cols);
                drawn.push((y, row, part));
                y += cell.y;
                if y > area.bottom() {
                    break;
                }
            }
            row += 1;
        }
        self.drawn = drawn;
        if widest > self.widest {
            // The bar at the bottom has to follow.
            self.widest = widest;
            ui.ctx().request_repaint();
        }
    }
}

/// A scroll bar: how much is visible, and where. Returns where it was dragged to.
fn bar(ui: &mut egui::Ui, id: egui::Id, track: Rect, axis: usize, visible: f32, at: f32) -> Option<f32> {
    let resp = ui.interact(track, id, Sense::click_and_drag());
    let length = track.size()[axis];
    let knob = (length * visible).clamp(28.0_f32.min(length), length);
    let room = (length - knob).max(1.0);
    let mut to = None;
    if let Some(p) = resp.interact_pointer_pos() {
        let along = p[axis] - track.min[axis];
        let start = room * at;
        if resp.drag_started() || resp.is_pointer_button_down_on() && !resp.dragged() {
            // Hold it where it was taken; a click elsewhere brings it there.
            let hold = if (start..=start + knob).contains(&along) { along - start } else { knob / 2.0 };
            if ui.data(|d| d.get_temp::<f32>(id)).is_none() {
                ui.data_mut(|d| d.insert_temp(id, hold));
            }
        }
        let hold = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(knob / 2.0);
        to = Some(((along - hold) / room).clamp(0.0, 1.0));
    }
    if !resp.is_pointer_button_down_on() && !resp.dragged() {
        ui.data_mut(|d| d.remove::<f32>(id));
    }
    let mut r = track;
    let (from, thick) = (track.min[axis] + room * to.unwrap_or(at), if resp.hovered() || resp.dragged() { 7.0 } else { 4.0 });
    (r.min[axis], r.max[axis]) = (from, from + knob);
    let middle = track.center()[1 - axis];
    (r.min[1 - axis], r.max[1 - axis]) = (middle - thick / 2.0, middle + thick / 2.0);
    ui.painter().rect_filled(r, thick / 2.0, pal().muted.gamma_multiply(if resp.hovered() || resp.dragged() { 0.8 } else { 0.45 }));
    to.filter(|t| (t - at).abs() > 1e-6)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(text: &str, width: Option<usize>) -> Page {
        let mut p = Page::new(Text::new(text.into()), Language::default());
        (p.width, p.cell) = (width, vec2(10.0, 10.0));
        p
    }

    #[test]
    fn steps_through_wrapped_rows() {
        let p = page("aaaa bbbb cccc\nd\neeee ffff", Some(5));
        assert_eq!((p.step((0, 0), 2), p.step((0, 0), 3), p.step((0, 0), 4), p.step((0, 0), 99)), ((0, 2), (1, 0), (2, 0), (2, 1)));
        assert_eq!((p.step((2, 0), -1), p.step((2, 0), -2), p.step((2, 0), -9)), ((1, 0), (0, 2), (0, 0)));
        assert_eq!((p.locate(5), p.locate(14), p.locate(17)), ((0, 1), (0, 2), (2, 0)));
    }

    #[test]
    fn scrolls_only_as_far_as_there_is_text() {
        let mut p = page(&"x\n".repeat(99), None);
        p.scroll(25.0);
        assert_eq!((p.top, p.shift), ((2, 0), 5.0));
        p.scroll(-100.0);
        assert_eq!((p.top, p.shift), ((0, 0), 0.0));
        p.scroll(1e6);
        p.limit(200.0);
        assert_eq!((p.top, p.shift), ((80, 0), 0.0));
        let mut p = page("x\ny", None);
        p.scroll(15.0);
        p.limit(200.0);
        assert_eq!((p.top, p.shift), ((0, 0), 0.0));
    }

    #[test]
    fn keys_move_the_cursor() {
        let mut p = page("long line\nab\nlong line", None);
        let mut key = |k, m| { p.motion(k, m, 10); p.cursor };
        assert_eq!(key(Key::End, Modifiers::NONE), 9);
        assert_eq!((key(Key::ArrowDown, Modifiers::NONE), key(Key::ArrowDown, Modifiers::NONE)), (12, 22));
        assert_eq!((key(Key::ArrowLeft, Modifiers::CTRL), key(Key::Home, Modifiers::SHIFT), key(Key::PageUp, Modifiers::SHIFT)), (18, 13, 0));
        assert_eq!(p.selection(), 0..18);
    }
}
