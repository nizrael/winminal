//! Draws the terminal grid and turns keys and mouse into terminal input.
use crate::session::{Cmd, Proxy, Session, Status};
use crate::store::Settings;
use crate::clip;
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Term, TermMode, test::TermSize, viewport_to_point};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};
use eframe::egui::{self, Color32, FontId, Key, Modifiers, PointerButton, Pos2, Rect, Stroke, Vec2, pos2, vec2};
use std::path::PathBuf;

pub struct Theme {
    pub name: &'static str,
    fg: u32,
    bg: u32,
    cursor: u32,
    select: u32,
    ansi: [u32; 16],
    /// The first eight colors when used as a background. Programs such as
    /// Midnight Commander draw a cyan bar on a blue panel, so these two have to
    /// differ in brightness, and blue has to be dark enough for text on it.
    back: [u32; 8],
    /// How much of the window backdrop shines through.
    opacity: f32,
}

impl Theme {
    pub fn opacity(&self) -> f32 {
        self.opacity
    }
}

pub const THEMES: [Theme; 3] = [
    Theme {
        name: "Dark",
        fg: 0xc8cdd6, bg: 0x171a20, cursor: 0x7aa2d8, select: 0x2f4562,
        ansi: [
            0x3a404b, 0xd9777f, 0x98bb7c, 0xd3b67c, 0x7aa2d8, 0xb492c8, 0x74b3ba, 0xb6bcc7,
            0x737c8a, 0xe58f96, 0xafcf94, 0xe3cb98, 0x96b8e6, 0xc8aada, 0x90c8ce, 0xe6e9ee,
        ],
        back: [0x0f1115, 0x8c3b44, 0x47683f, 0x86692f, 0x22344f, 0x5f4573, 0x6fa3ab, 0xb6bcc7],
        opacity: 0.74,
    },
    Theme {
        name: "Classic (PuTTY)",
        fg: 0xbbbbbb, bg: 0x000000, cursor: 0x00ff00, select: 0x444444,
        ansi: [
            0x000000, 0xbb0000, 0x00bb00, 0xbbbb00, 0x4a6cff, 0xbb00bb, 0x00bbbb, 0xbbbbbb,
            0x555555, 0xff5555, 0x55ff55, 0xffff55, 0x7d92ff, 0xff55ff, 0x55ffff, 0xffffff,
        ],
        back: [0x000000, 0xbb0000, 0x00bb00, 0xbbbb00, 0x0000bb, 0xbb00bb, 0x00bbbb, 0xbbbbbb],
        opacity: 1.0,
    },
    Theme {
        name: "Light",
        fg: 0x2f3540, bg: 0xf7f8fa, cursor: 0x3b72b9, select: 0xc4dcfb,
        ansi: [
            0x2f3540, 0xb0404a, 0x3f7a45, 0x856214, 0x336bb0, 0x8250a3, 0x23757f, 0x6b7280,
            0x586070, 0xbf4d57, 0x4a864f, 0x94701f, 0x3f79c4, 0x915fb3, 0x2f838d, 0x808896,
        ],
        back: [0x2f3540, 0xc96a72, 0x8fc094, 0xe0c37c, 0xdbe6f4, 0xcdb2df, 0x5f9fc4, 0xe3e6eb],
        opacity: 1.0,
    },
];

fn rgb(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

pub fn background(theme: usize) -> Color32 {
    rgb(THEMES[theme].bg)
}

pub fn palette(theme: usize, i: usize) -> Color32 {
    let t = &THEMES[theme];
    match i {
        0..16 => rgb(t.ansi[i]),
        16..232 => {
            let level = |n: usize| if n == 0 { 0 } else { (55 + 40 * n) as u8 };
            let i = i - 16;
            Color32::from_rgb(level(i / 36), level(i / 6 % 6), level(i % 6))
        }
        232..256 => Color32::from_gray((8 + 10 * (i - 232)) as u8),
        _ if i == NamedColor::Background as usize => rgb(t.bg),
        _ if i == NamedColor::Cursor as usize => rgb(t.cursor),
        _ if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize).contains(&i) => {
            rgb(t.ansi[i - NamedColor::DimBlack as usize]).gamma_multiply(0.7)
        }
        _ => rgb(t.fg),
    }
}

pub fn palette_rgb(theme: usize, i: usize) -> Rgb {
    let c = palette(theme, i);
    Rgb { r: c.r(), g: c.g(), b: c.b() }
}

pub fn cursor(theme: usize) -> Color32 {
    rgb(THEMES[theme].cursor)
}

/// Behind selected text.
pub fn selection(theme: usize) -> Color32 {
    rgb(THEMES[theme].select)
}

/// WCAG contrast ratio, from 1 (same) to 21 (black on white).
pub fn contrast(a: Color32, b: Color32) -> f32 {
    let lum = |c: Color32| {
        let [r, g, b, _] = egui::Rgba::from(c).to_array();
        0.2126 * r + 0.7152 * g + 0.0722 * b
    };
    let (a, b) = (lum(a), lum(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Moves a text color towards black or white until it can be read on `bg`.
fn readable(fg: Color32, bg: Color32) -> Color32 {
    let ends = [Color32::BLACK, Color32::WHITE];
    // Keep light text light where that is possible.
    let lighter = contrast(fg, ends[0]) >= contrast(bg, ends[0]);
    let mut end = ends[lighter as usize];
    if contrast(end, bg) < 4.5 {
        end = ends[!lighter as usize];
    }
    (0..=10).map(|i| fg.lerp_to_gamma(end, i as f32 / 10.0)).find(|c| contrast(*c, bg) >= 4.5).unwrap_or(end)
}

/// What the view remembers between frames.
#[derive(Default)]
pub struct ViewState {
    scroll: f32,
    menu_files: Vec<PathBuf>,
    open_menu: bool,
    mouse_down: Option<u8>,
    last_cell: (usize, usize),
}

fn selected(term: &Term<Proxy>) -> Option<String> {
    term.selection_to_string().filter(|s| !s.trim().is_empty())
}

pub fn paste_text(s: &Session, text: &str) {
    // Escape could end the bracketed paste early and run the rest as commands.
    let text: String = text.replace("\r\n", "\r").replace('\n', "\r").chars().filter(|c| *c != '\x1b').collect();
    let mut term = s.term.lock();
    let bracketed = term.mode().contains(TermMode::BRACKETED_PASTE);
    term.scroll_display(Scroll::Bottom);
    drop(term);
    s.send(Cmd::Input(if bracketed { format!("\x1b[200~{text}\x1b[201~") } else { text }.into_bytes()));
}

/// Files when the clipboard has files, otherwise text.
fn paste(s: &Session) {
    let files = clip::files();
    if !files.is_empty() {
        s.send(Cmd::Upload(files));
    } else if let Some(t) = clip::text() {
        paste_text(s, &t);
    }
}

pub fn show(ui: &mut egui::Ui, s: &Session, st: &mut ViewState, set: &Settings, focused: bool) {
    let theme = set.theme;
    let font = FontId::monospace(set.font_size);
    let probe = ui.painter().layout_no_wrap("M".repeat(64), font.clone(), Color32::WHITE);
    let ppp = ui.ctx().pixels_per_point();
    let cell = vec2(probe.size().x / 64.0, (probe.size().y * ppp).ceil() / ppp);

    let (rect, resp) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
    let origin = rect.min + vec2(8.0, 6.0);
    let cols = (((rect.width() - 14.0) / cell.x) as usize).clamp(2, 1000);
    let rows = (((rect.height() - 8.0) / cell.y) as usize).clamp(1, 1000);
    {
        let mut size = s.size.lock().unwrap();
        if (size.num_cols as usize, size.num_lines as usize) != (cols, rows) {
            size.num_cols = cols as u16;
            size.num_lines = rows as u16;
            size.cell_width = (cell.x * ppp) as u16;
            size.cell_height = (cell.y * ppp) as u16;
            s.term.lock().resize(TermSize::new(cols, rows));
            s.send(Cmd::Resize(cols as u16, rows as u16));
        }
    }
    if focused {
        ui.memory_mut(|m| {
            m.request_focus(resp.id);
            let all = egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true };
            m.set_focus_lock_filter(resp.id, all);
        });
        keyboard(ui, s);
    }
    mouse(ui, s, st, set, &resp, origin, cell, (cols, rows));
    menu(s, st, &resp);
    paint(ui, &s.term.lock(), theme, THEMES[theme].opacity * (1.0 - set.transparency as f32 / 100.0), &font, rect, origin, cell, focused);
}

#[allow(clippy::too_many_arguments)]
fn paint(ui: &egui::Ui, term: &Term<Proxy>, theme: usize, opacity: f32, font: &FontId, rect: Rect, origin: Pos2, cell: Vec2, focused: bool) {
    let p = ui.painter_at(rect);
    p.rect_filled(rect, crate::look::RADIUS, background(theme).gamma_multiply(opacity));
    let content = term.renderable_content();
    let color = |c: Color| {
        let i = match c {
            Color::Spec(c) => return Color32::from_rgb(c.r, c.g, c.b),
            Color::Indexed(i) => i as usize,
            Color::Named(n) => n as usize,
        };
        content.colors[i].map_or_else(|| palette(theme, i), |c| Color32::from_rgb(c.r, c.g, c.b))
    };
    let offset = content.display_offset as i32;
    let at = |line: i32, col: usize| origin + vec2(col as f32 * cell.x, (line + offset) as f32 * cell.y);

    // Neighbouring cells that look the same are drawn as one piece of text.
    struct Run {
        text: String,
        line: i32,
        start: usize,
        end: usize,
        fg: Color32,
        flags: Flags,
    }
    let look = Flags::ALL_UNDERLINES | Flags::STRIKEOUT | Flags::ITALIC;
    let mut runs: Vec<Run> = vec![];
    let mut fills: Vec<(i32, usize, usize, Color32)> = vec![];
    // Most neighbours share their colors, so the last answer is usually right.
    let mut last = (Color32::TRANSPARENT, Color32::TRANSPARENT, Color32::TRANSPARENT);
    for item in content.display_iter {
        let (line, col) = (item.point.line.0, item.point.column.0);
        let flags = item.cell.flags;
        let mut fg = item.cell.fg;
        if let (true, Color::Named(n)) = (flags.contains(Flags::BOLD), fg)
            && (n as usize) < 8
        {
            fg = Color::Named(n.to_bright());
        }
        let back = |c: Color| match c {
            Color::Named(n) if (n as usize) < 8 && content.colors[n as usize].is_none() => rgb(THEMES[theme].back[n as usize]),
            Color::Indexed(i) if i < 8 && content.colors[i as usize].is_none() => rgb(THEMES[theme].back[i as usize]),
            c => color(c),
        };
        let (mut fg, mut bg) = (color(fg), back(item.cell.bg));
        if flags.contains(Flags::DIM) {
            fg = fg.gamma_multiply(0.7);
        }
        if flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        if content.selection.is_some_and(|r| r.contains(item.point)) {
            bg = rgb(THEMES[theme].select);
        }
        if bg != background(theme) {
            if (last.0, last.1) != (fg, bg) {
                last = (fg, bg, readable(fg, bg));
            }
            fg = last.2;
            match fills.last_mut() {
                Some(f) if f.0 == line && f.2 == col && f.3 == bg => f.2 += 1,
                _ => fills.push((line, col, col + 1, bg)),
            }
        }
        let c = item.cell.c;
        let blank = c == ' ' && !flags.intersects(look);
        if blank || flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER | Flags::HIDDEN) {
            continue;
        }
        let mut text = String::from(c);
        text.extend(item.cell.zerowidth().into_iter().flatten());
        // Fonts give Latin and Cyrillic letters the same width; anything else
        // is placed on its own so that it cannot shift the rest of the line.
        let regular = |c: char| (' '..'\u{250}').contains(&c) || ('\u{400}'..'\u{460}').contains(&c);
        let flags = flags & look;
        match runs.last_mut() {
            Some(r) if r.line == line && r.end == col && r.fg == fg && r.flags == flags
                && regular(c) && r.text.chars().next_back().is_some_and(regular) =>
            {
                r.text.push_str(&text);
                r.end += 1;
            }
            _ => runs.push(Run { text, line, start: col, end: col + 1, fg, flags }),
        }
    }
    for (line, a, b, c) in fills {
        let r = Rect::from_min_max(at(line, a), at(line, b) + vec2(0.0, cell.y));
        p.rect_filled(egui::emath::GuiRounding::round_to_pixels(r, ui.ctx().pixels_per_point()), 0.0, c);
    }
    for r in runs {
        let pos = at(r.line, r.start);
        let x = pos.x..=at(r.line, r.end).x;
        if r.flags.intersects(Flags::ALL_UNDERLINES) {
            p.hline(x.clone(), pos.y + cell.y - 1.5, Stroke::new(1.0, r.fg));
        }
        if r.flags.contains(Flags::STRIKEOUT) {
            p.hline(x, pos.y + cell.y * 0.55, Stroke::new(1.0, r.fg));
        }
        p.text(pos, egui::Align2::LEFT_TOP, r.text, font.clone(), r.fg);
    }

    let cur = content.cursor;
    let c = color(Color::Named(NamedColor::Cursor));
    let r = Rect::from_min_size(at(cur.point.line.0, cur.point.column.0), cell);
    match cur.shape {
        CursorShape::Hidden => {}
        _ if !focused => drop(p.rect_stroke(r, 0.0, Stroke::new(1.0, c), egui::StrokeKind::Inside)),
        CursorShape::Beam => drop(p.rect_filled(r.with_max_x(r.min.x + 2.0), 0.0, c)),
        CursorShape::Underline => drop(p.rect_filled(r.with_min_y(r.max.y - 2.0), 0.0, c)),
        _ => {
            p.rect_filled(r, 0.0, c);
            let under = &term.grid()[cur.point];
            if under.c != ' ' {
                p.text(r.min, egui::Align2::LEFT_TOP, under.c, font.clone(), background(theme));
            }
        }
    }

    let (hist, screen) = (term.history_size() as f32, term.screen_lines() as f32);
    if offset > 0 {
        let h = (rect.height() * screen / (hist + screen)).max(24.0);
        let y = rect.top() + (rect.height() - h) * (1.0 - offset as f32 / hist);
        let bar = Rect::from_min_size(pos2(rect.right() - 6.0, y), vec2(4.0, h));
        p.rect_filled(bar, 2.0, rgb(THEMES[theme].fg).gamma_multiply(0.4));
    }
}

fn keyboard(ui: &egui::Ui, s: &Session) {
    let events = ui.input(|i| i.events.clone());
    for e in events {
        let mode = *s.term.lock().mode();
        let bytes = match e {
            egui::Event::Text(t) | egui::Event::Ime(egui::ImeEvent::Commit(t)) => {
                if ui.input(|i| i.modifiers.alt) { format!("\x1b{t}").into_bytes() } else { t.into_bytes() }
            }
            egui::Event::Key { key, pressed: true, modifiers: m, .. } => match shortcut(s, key, m) {
                true => continue,
                false => key_bytes(key, m, mode),
            },
            egui::Event::WindowFocused(f) if mode.contains(TermMode::FOCUS_IN_OUT) => {
                if f { b"\x1b[I".to_vec() } else { b"\x1b[O".to_vec() }
            }
            _ => continue,
        };
        if !bytes.is_empty() {
            let mut t = s.term.lock();
            t.scroll_display(Scroll::Bottom);
            t.selection = None;
            drop(t);
            s.send(Cmd::Input(bytes));
        }
    }
}

fn shortcut(s: &Session, key: Key, m: Modifiers) -> bool {
    let ctrl_shift = m.ctrl && m.shift && !m.alt;
    match key {
        Key::V if ctrl_shift => paste(s),
        Key::Insert if m.shift && !m.ctrl => paste(s),
        Key::C if ctrl_shift => copy_as_file(s),
        Key::Insert if m.ctrl => copy_text(s),
        Key::PageUp if m.shift => s.term.lock().scroll_display(Scroll::PageUp),
        Key::PageDown if m.shift => s.term.lock().scroll_display(Scroll::PageDown),
        _ => return false,
    }
    true
}

fn copy_text(s: &Session) {
    if let Some(t) = selected(&s.term.lock()) {
        // Kept alive because on Linux the owner has to answer paste requests.
        thread_local!(static CLIP: std::cell::RefCell<Option<arboard::Clipboard>> = Default::default());
        CLIP.with_borrow_mut(|c| {
            if c.is_none() {
                *c = arboard::Clipboard::new().ok();
            }
            c.as_mut().map(|c| c.set_text(t))
        });
    }
}

fn copy_as_file(s: &Session) {
    if s.local {
        return copy_text(s);
    }
    let text = selected(&s.term.lock());
    if let Some(t) = text {
        s.send(Cmd::CopyRemote(t));
    }
}

pub fn key_bytes(key: Key, m: Modifiers, mode: TermMode) -> Vec<u8> {
    let code = 1 + m.shift as u8 + 2 * m.alt as u8 + 4 * m.ctrl as u8;
    let letter = |c: char| match code {
        1 if mode.contains(TermMode::APP_CURSOR) => format!("\x1bO{c}"),
        1 => format!("\x1b[{c}"),
        _ => format!("\x1b[1;{code}{c}"),
    };
    let tilde = |n: u8| if code == 1 { format!("\x1b[{n}~") } else { format!("\x1b[{n};{code}~") };
    let f = |c: char| if code == 1 { format!("\x1bO{c}") } else { format!("\x1b[1;{code}{c}") };
    let esc = |s: &str| if m.alt { format!("\x1b{s}") } else { s.to_owned() };
    match key {
        Key::Enter => esc("\r"),
        Key::Backspace => esc(if m.ctrl { "\x08" } else { "\x7f" }),
        Key::Tab if m.shift => "\x1b[Z".into(),
        Key::Tab if !m.ctrl => "\t".into(),
        Key::Escape => esc("\x1b"),
        Key::ArrowUp => letter('A'),
        Key::ArrowDown => letter('B'),
        Key::ArrowRight => letter('C'),
        Key::ArrowLeft => letter('D'),
        Key::Home => letter('H'),
        Key::End => letter('F'),
        Key::Insert => tilde(2),
        Key::Delete => tilde(3),
        Key::PageUp => tilde(5),
        Key::PageDown => tilde(6),
        Key::F1 => f('P'),
        Key::F2 => f('Q'),
        Key::F3 => f('R'),
        Key::F4 => f('S'),
        Key::F5 => tilde(15),
        Key::F6 => tilde(17),
        Key::F7 => tilde(18),
        Key::F8 => tilde(19),
        Key::F9 => tilde(20),
        Key::F10 => tilde(21),
        Key::F11 => tilde(23),
        Key::F12 => tilde(24),
        // With AltGr, which Windows reports as Ctrl+Alt, the text event follows.
        _ if m.ctrl && !m.alt => {
            let c = match key {
                Key::Space => 0,
                Key::OpenBracket => 0x1b,
                Key::Backslash => 0x1c,
                Key::CloseBracket => 0x1d,
                Key::Minus | Key::Slash => 0x1f,
                _ => match key.name().as_bytes() {
                    [c @ b'A'..=b'Z'] => c & 0x1f,
                    _ => return vec![],
                },
            };
            return vec![c];
        }
        _ => return vec![],
    }
    .into_bytes()
}

#[allow(clippy::too_many_arguments)]
fn mouse(ui: &egui::Ui, s: &Session, st: &mut ViewState, set: &Settings, resp: &egui::Response, origin: Pos2, cell: Vec2, (cols, rows): (usize, usize)) {
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
    }
    let Some(pos) = resp.interact_pointer_pos().or(resp.hover_pos()) else { return };
    let rel = pos - origin;
    let col = ((rel.x / cell.x).max(0.0) as usize).min(cols - 1);
    let row = ((rel.y / cell.y).max(0.0) as usize).min(rows - 1);
    let side = if (rel.x / cell.x).fract() < 0.5 { Side::Left } else { Side::Right };
    let m = ui.input(|i| i.modifiers);
    let mode = *s.term.lock().mode();
    let report = mode.intersects(TermMode::MOUSE_MODE) && !m.shift;
    let send = |button: u8, press: bool| {
        let button = button + 8 * m.alt as u8 + 16 * m.ctrl as u8;
        let b = if mode.contains(TermMode::SGR_MOUSE) {
            format!("\x1b[<{button};{};{}{}", col + 1, row + 1, if press { 'M' } else { 'm' }).into_bytes()
        } else if col < 223 && row < 223 {
            vec![0x1b, b'[', b'M', 32 + if press { button } else { 3 }, 33 + col as u8, 33 + row as u8]
        } else {
            return;
        };
        s.send(Cmd::Input(b));
    };

    if resp.hovered() {
        st.scroll += ui.input(|i| i.smooth_scroll_delta().y) / cell.y;
        let lines = st.scroll.trunc() as i32;
        st.scroll -= lines as f32;
        if lines != 0 {
            if report {
                (0..lines.abs()).for_each(|_| send(if lines > 0 { 64 } else { 65 }, true));
            } else if mode.contains(TermMode::ALT_SCREEN) {
                let key = if lines > 0 { Key::ArrowUp } else { Key::ArrowDown };
                s.send(Cmd::Input(key_bytes(key, Modifiers::NONE, mode).repeat(lines.unsigned_abs() as usize)));
            } else {
                s.term.lock().scroll_display(Scroll::Delta(lines));
            }
        }
    }

    let buttons = [(PointerButton::Primary, 0u8), (PointerButton::Middle, 1), (PointerButton::Secondary, 2)];
    if report || st.mouse_down.is_some() {
        for (b, code) in buttons {
            if resp.contains_pointer() && ui.input(|i| i.pointer.button_pressed(b)) && report {
                send(code, true);
                st.mouse_down = Some(code);
            } else if st.mouse_down == Some(code) && ui.input(|i| i.pointer.button_released(b)) {
                send(code, false);
                st.mouse_down = None;
            }
        }
        if (col, row) != st.last_cell {
            match st.mouse_down {
                Some(b) if mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) => send(32 + b, true),
                None if mode.contains(TermMode::MOUSE_MOTION) => send(35, true),
                _ => {}
            }
        }
        st.last_cell = (col, row);
        return;
    }

    let mut term = s.term.lock();
    let point = viewport_to_point(term.grid().display_offset(), Point::new(row, Column(col)));
    if resp.triple_clicked() {
        term.selection = Some(Selection::new(SelectionType::Lines, point, side));
    } else if resp.double_clicked() {
        term.selection = Some(Selection::new(SelectionType::Semantic, point, side));
    } else if resp.drag_started_by(PointerButton::Primary) {
        // The drag is noticed a few pixels late; begin where the button went down.
        let from = ui.input(|i| i.pointer.press_origin()).unwrap_or(pos) - origin;
        let c = ((from.x / cell.x).max(0.0) as usize).min(cols - 1);
        let r = ((from.y / cell.y).max(0.0) as usize).min(rows - 1);
        let sd = if (from.x / cell.x).fract() < 0.5 { Side::Left } else { Side::Right };
        let start = viewport_to_point(term.grid().display_offset(), Point::new(r, Column(c)));
        let kind = if m.alt { SelectionType::Block } else { SelectionType::Simple };
        let mut sel = Selection::new(kind, start, sd);
        sel.update(point, side);
        term.selection = Some(sel);
    } else if resp.dragged_by(PointerButton::Primary) {
        if let Some(sel) = &mut term.selection {
            sel.update(point, side);
        }
    } else if resp.clicked() {
        term.selection = None;
    }
    drop(term);
    if set.copy_on_select && (resp.drag_stopped_by(PointerButton::Primary) || resp.double_clicked() || resp.triple_clicked()) {
        copy_text(s);
    }
    let quick_paste = resp.middle_clicked() || (resp.secondary_clicked() && !m.shift && set.right_click_paste);
    if quick_paste || resp.secondary_clicked() {
        st.menu_files = clip::files();
        // A stray click must not upload files, so those go through the menu.
        if !quick_paste || !st.menu_files.is_empty() {
            st.open_menu = true;
        } else if let Some(t) = clip::text() {
            paste_text(s, &t);
        }
    }
}

fn menu(s: &Session, st: &mut ViewState, resp: &egui::Response) {
    let open = std::mem::take(&mut st.open_menu).then_some(egui::SetOpenCommand::Bool(true));
    egui::Popup::context_menu(resp).open_memory(open).show(|ui| {
        ui.set_min_width(230.0);
        let open = s.shared.lock().unwrap().status == Status::Open;
        let sel = selected(&s.term.lock());
        let button = |ui: &mut egui::Ui, on: bool, text: String, key: &str| {
            ui.add_enabled(on, egui::Button::new(text).shortcut_text(key)).clicked()
        };
        if button(ui, sel.is_some(), "Copy text".into(), "Ctrl+Insert") {
            copy_text(s);
        }
        let name = sel.as_deref().map(str::trim).filter(|t| !t.contains('\n'));
        let label = match name {
            Some(n) if n.chars().count() > 28 => format!("Copy file “{}…”", n.chars().take(27).collect::<String>()),
            Some(n) => format!("Copy file “{n}”"),
            None => "Copy file".into(),
        };
        if !s.local && button(ui, open && name.is_some(), label, "Ctrl+Shift+C") {
            copy_as_file(s);
        }
        ui.separator();
        let label = match st.menu_files.as_slice() {
            [] => "Paste".to_owned(),
            [_] if s.local => "Paste the path of the file".to_owned(),
            f if s.local => format!("Paste paths of {} files", f.len()),
            [f] => format!("Paste file “{}”", f.file_name().unwrap_or_default().to_string_lossy()),
            f => format!("Paste {} files", f.len()),
        };
        if button(ui, open, label, "Ctrl+Shift+V") {
            paste(s);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn themes_are_readable() {
        for t in &THEMES {
            // Midnight Commander: the cursor bar has to stand out from the panel.
            let bar = contrast(rgb(t.back[6]), rgb(t.back[4]));
            assert!(bar >= 2.2, "{}: bar {bar}", t.name);
            for bg in t.back {
                for fg in t.ansi {
                    let c = contrast(readable(rgb(fg), rgb(bg)), rgb(bg));
                    assert!(c >= 4.5, "{}: {fg:06x} on {bg:06x} is {c}", t.name);
                }
            }
        }
    }

    #[test]
    fn keys() {
        let k = |key, m| String::from_utf8(key_bytes(key, m, TermMode::empty())).unwrap();
        assert_eq!(k(Key::C, Modifiers::CTRL), "\x03");
        assert_eq!(k(Key::ArrowUp, Modifiers::NONE), "\x1b[A");
        assert_eq!(k(Key::ArrowLeft, Modifiers::CTRL), "\x1b[1;5D");
        assert_eq!(k(Key::F5, Modifiers::SHIFT), "\x1b[15;2~");
        assert_eq!(k(Key::A, Modifiers::NONE), "");
        assert_eq!(key_bytes(Key::ArrowUp, Modifiers::NONE, TermMode::APP_CURSOR), b"\x1bOA");
    }
}
