//! The title bar. Windows draws its own either as full glass or in a plain
//! color, so ours is a part of the window's content and follows the
//! transparency. Windows still does everything else with it: moving, snapping,
//! the layouts at the maximize button, the menu.
use crate::look::pal;
use eframe::egui::{self, Align2, Color32, FontId, Rect, Stroke, StrokeKind, pos2, vec2};
use std::cell::{Cell, RefCell};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT, TrackMouseEvent};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const HEIGHT: f32 = 32.0;
const BUTTON: f32 = 46.0;
/// From left to right, as Windows calls these places.
const BUTTONS: [u32; 3] = [HTMINBUTTON, HTMAXBUTTON, HTCLOSE];

#[derive(Clone, Copy, Default)]
struct State {
    /// Pixels for one point of the drawing.
    scale: f32,
    /// The button under the mouse, 0 for none.
    hover: u32,
    pressed: u32,
}

thread_local! {
    static STATE: Cell<State> = Cell::default();
    /// The icon and its size in pixels.
    static ICON: RefCell<Option<(i32, egui::TextureHandle)>> = const { RefCell::new(None) };
    static WINDOW: RefCell<Option<egui::Context>> = const { RefCell::new(None) };
}

/// Takes the room of the title bar for the content. Messages of the window have
/// to go through `handle` by now.
pub fn take_over(window: HWND, ctx: &egui::Context) {
    WINDOW.set(Some(ctx.clone()));
    STATE.set(State { scale: unsafe { GetDpiForWindow(window) } as f32 / 96.0, ..Default::default() });
    let flags = SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
    unsafe { SetWindowPos(window, std::ptr::null_mut(), 0, 0, 0, 0, flags) };
}

/// Thickness of the frame that resizes the window.
fn frame(window: HWND) -> i32 {
    unsafe {
        let dpi = GetDpiForWindow(window);
        GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
    }
}

/// What is at this place of the content, `None` below the title bar. Sizes are
/// in pixels, `edge` is the height of the resizing frame.
fn place(x: f32, y: f32, width: f32, scale: f32, edge: f32) -> Option<u32> {
    let from_right = (width - x) / (BUTTON * scale);
    if y >= HEIGHT * scale {
        None
    } else if y < edge {
        Some(HTTOP)
    } else if (0.0..3.0).contains(&from_right) {
        Some(BUTTONS[2 - from_right as usize])
    } else if x < 36.0 * scale {
        Some(HTSYSMENU)
    } else {
        Some(HTCAPTION)
    }
}

fn update(hover: u32, pressed: u32) {
    let old = STATE.get();
    if (old.hover, old.pressed) != (hover, pressed) {
        STATE.set(State { hover, pressed, ..old });
        WINDOW.with_borrow(|c| c.iter().for_each(|c| c.request_repaint()));
    }
}

/// Handles a message if it is about the title bar. `next` does what would
/// happen without us.
pub fn handle(window: HWND, msg: u32, w: WPARAM, l: LPARAM, next: impl FnOnce() -> LRESULT) -> Option<LRESULT> {
    let s = STATE.get();
    if s.scale == 0.0 {
        return None;
    }
    let button = if BUTTONS.contains(&(w as u32)) { w as u32 } else { 0 };
    unsafe {
        match msg {
            WM_NCCALCSIZE if w != 0 => {
                let area = &raw mut (*(l as *mut NCCALCSIZE_PARAMS)).rgrc[0];
                let top = (*area).top;
                let r = next();
                // The frame of a maximized window is outside of the screen.
                (*area).top = top + if IsZoomed(window) != 0 { frame(window) } else { 0 };
                Some(r)
            }
            WM_NCHITTEST => {
                let r = next();
                if r != HTCLIENT as LRESULT {
                    return Some(r);
                }
                let mut p = POINT { x: l as i16 as i32, y: (l >> 16) as i16 as i32 };
                ScreenToClient(window, &mut p);
                let mut area = std::mem::zeroed();
                GetClientRect(window, &mut area);
                let edge = if IsZoomed(window) != 0 { 0 } else { frame(window) };
                Some(place(p.x as f32, p.y as f32, area.right as f32, s.scale, edge as f32).unwrap_or(HTCLIENT) as LRESULT)
            }
            WM_NCMOUSEMOVE => {
                let mut track = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE | TME_NONCLIENT, hwndTrack: window, dwHoverTime: 0 };
                TrackMouseEvent(&mut track);
                update(button, if s.pressed == button { button } else { 0 });
                None
            }
            WM_NCMOUSELEAVE | WM_MOUSEMOVE | WM_MOUSELEAVE => {
                update(0, 0);
                None
            }
            // Windows would draw old buttons of its own.
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if button != 0 => {
                update(button, button);
                Some(0)
            }
            WM_NCLBUTTONUP if button != 0 => {
                // It may be gone from under the mouse in a moment.
                update(0, 0);
                if s.pressed == button {
                    let command = match button {
                        HTMINBUTTON => SC_MINIMIZE,
                        HTMAXBUTTON if IsZoomed(window) != 0 => SC_RESTORE,
                        HTMAXBUTTON => SC_MAXIMIZE,
                        _ => SC_CLOSE,
                    };
                    PostMessageW(window, WM_SYSCOMMAND, command as WPARAM, 0);
                }
                Some(0)
            }
            _ => None,
        }
    }
}

/// The icon of the .exe, exactly as big as it will be shown.
fn icon(n: i32) -> Option<egui::ColorImage> {
    let mut pixels = vec![0u8; (n * n * 4) as usize];
    let copied = unsafe {
        let icon = LoadImageW(GetModuleHandleW(std::ptr::null()), 1 as _, IMAGE_ICON, n, n, 0);
        let mut parts: ICONINFO = std::mem::zeroed();
        if icon.is_null() || GetIconInfo(icon, &mut parts) == 0 {
            return None;
        }
        let mut format: BITMAPINFO = std::mem::zeroed();
        // Upside down is the usual way, a negative height turns it.
        format.bmiHeader = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: n, biHeight: -n, biPlanes: 1, biBitCount: 32, ..format.bmiHeader };
        let screen = GetDC(std::ptr::null_mut());
        let lines = GetDIBits(screen, parts.hbmColor, 0, n as u32, pixels.as_mut_ptr().cast(), &mut format, DIB_RGB_COLORS);
        ReleaseDC(std::ptr::null_mut(), screen);
        DeleteObject(parts.hbmColor);
        DeleteObject(parts.hbmMask);
        DestroyIcon(icon);
        lines == n
    };
    pixels.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.swap(0, 2));
    copied.then(|| egui::ColorImage::from_rgba_unmultiplied([n as usize; 2], &pixels))
}

pub fn show(ui: &mut egui::Ui, title: &str) {
    let ctx = ui.ctx().clone();
    let scale = ctx.pixels_per_point();
    let s = State { scale, ..STATE.get() };
    STATE.set(s);
    let (focused, maximized) = ctx.input(|i| (i.focused, i.viewport().maximized == Some(true)));
    let r = ui.max_rect();
    let p = ui.painter();
    let text = if focused { pal().text } else { pal().muted };
    let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    let y = r.center().y;
    let n = (16.0 * scale).round() as i32;
    ICON.with_borrow_mut(|i| {
        if i.as_ref().is_none_or(|i| i.0 != n) {
            *i = icon(n).map(|image| (n, ctx.load_texture("icon", image, egui::TextureOptions::NEAREST)));
        }
        if let Some((_, texture)) = i {
            let corner = pos2(12.0, (HEIGHT - 16.0) / 2.0) * scale;
            let area = Rect::from_min_size(r.min + vec2(corner.x.round(), corner.y.round()) / scale, egui::Vec2::splat(n as f32 / scale));
            p.image(texture.id(), area, whole, Color32::WHITE);
        }
    });
    p.text(pos2(r.left() + 36.0, y), Align2::LEFT_CENTER, title, FontId::proportional(12.5), text);
    // Thin lines are only sharp in the middle of a pixel.
    let sharp = |v: f32| ((v * scale).floor() + 0.5) / scale;
    let line = |color| Stroke::new(1.0 / scale * scale.round().max(1.0), color);
    for (i, b) in BUTTONS.into_iter().enumerate() {
        let left = r.right() - BUTTON * (3 - i) as f32;
        let area = Rect::from_min_size(pos2(left, r.top()), vec2(BUTTON, r.height()));
        let mut color = text;
        if s.hover == b {
            let dim = if s.pressed == b { 0.7 } else { 1.0 };
            color = if b == HTCLOSE { Color32::WHITE } else { pal().text };
            let fill = if b == HTCLOSE { Color32::from_rgb(0xc4, 0x2b, 0x1c) } else { pal().track };
            p.rect_filled(area, 0.0, fill.gamma_multiply(dim));
        }
        let (x0, y0) = (sharp(area.center().x - 5.0), sharp(area.center().y - 5.0));
        let square = |dx: f32, dy: f32, n: f32| Rect::from_min_size(pos2(sharp(x0 + dx), sharp(y0 + dy)), vec2(n, n));
        match b {
            HTMINBUTTON => drop(p.hline(x0..=x0 + 10.0, sharp(area.center().y), line(color))),
            HTMAXBUTTON if maximized => {
                let back = square(2.0, 0.0, 8.0);
                p.line(vec![back.left_top() + vec2(0.0, 2.0), back.left_top(), back.right_top(), back.right_bottom(), back.right_bottom() - vec2(2.0, 0.0)], line(color));
                p.rect_stroke(square(0.0, 2.0, 8.0), 1.0, line(color), StrokeKind::Middle);
            }
            HTMAXBUTTON => drop(p.rect_stroke(square(0.0, 0.0, 10.0), 1.0, line(color), StrokeKind::Middle)),
            _ => {
                p.line_segment([pos2(x0, y0), pos2(x0 + 10.0, y0 + 10.0)], line(color));
                p.line_segment([pos2(x0 + 10.0, y0), pos2(x0, y0 + 10.0)], line(color));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_places_of_the_title_bar() {
        // 1000 points wide at 125%.
        let at = |x: f32, y: f32| place(x * 1.25, y * 1.25, 1250.0, 1.25, 8.0);
        assert_eq!(at(500.0, 2.0), Some(HTTOP));
        assert_eq!(at(500.0, 20.0), Some(HTCAPTION));
        assert_eq!(at(10.0, 20.0), Some(HTSYSMENU));
        assert_eq!([999.0, 940.0, 870.0].map(|x| at(x, 20.0)), [Some(HTCLOSE), Some(HTMAXBUTTON), Some(HTMINBUTTON)]);
        assert_eq!(at(861.0, 20.0), Some(HTCAPTION));
        assert_eq!(at(500.0, 33.0), None);
        // In the very corner of a maximized window.
        assert_eq!(place(1249.0, 0.0, 1250.0, 1.25, 0.0), Some(HTCLOSE));
    }
}
