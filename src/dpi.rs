//! Moving the window between screens with different scaling.
//!
//! Windows changes the scaling as soon as most of the window is on the other
//! screen. The window then changes its size around the mouse, and if it is held
//! by its right half, most of it can be back on the first screen: the scaling
//! changes again, and the window shakes between the two. So while it is being
//! dragged the scaling stays as it is, and is changed once on release.
//!
//! That happens only after Windows is done with the drag, and never while the
//! window is minimized.
//!
//! The taskbar sometimes doesn't notice that the window is on another screen, and
//! the window then gets minimized to the wrong one. So its button is made anew,
//! but only right before minimizing, because the button blinks.
use std::cell::Cell;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy)]
struct State {
    winit: WNDPROC,
    /// The scaling that winit knows about.
    dpi: u32,
    dragging: bool,
    /// The scaling to switch to later, and the window size at that time.
    pending: Option<(u32, i32, i32)>,
    /// The screen on which the taskbar shows the window.
    screen: isize,
    /// Where the window has to go while winit handles a change. By itself winit
    /// computes another place than the one from Windows.
    target: Option<RECT>,
}

/// Sent to ourselves to switch to the pending scaling.
const SWITCH: u32 = WM_APP + 0x57;
/// Timer after which the window is minimized: the taskbar needs a moment to place
/// the new button, to which the window then flies.
const MINIMIZE: usize = 0x57;

thread_local!(static STATE: Cell<State> = const {
    Cell::new(State { winit: None, dpi: 96, dragging: false, pending: None, screen: 0, target: None })
});

fn update(f: impl FnOnce(&mut State)) {
    let mut s = STATE.get();
    f(&mut s);
    STATE.set(s);
}

/// Has to be called once, on the thread of the window.
pub fn follow_windows(window: HWND) {
    unsafe {
        let winit: WNDPROC = std::mem::transmute(GetWindowLongPtrW(window, GWLP_WNDPROC));
        update(|s| (s.winit, s.dpi, s.screen) = (winit, GetDpiForWindow(window), screen_of(window)));
        SetWindowLongPtrW(window, GWLP_WNDPROC, procedure as *const () as isize);
        set_icons(window, GetDpiForWindow(window));
    }
}

unsafe extern "system" fn procedure(window: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let winit = STATE.get().winit;
    #[cfg(feature = "window-log")]
    log(window, msg, w, l);
    let next = || unsafe { CallWindowProcW(winit, window, msg, w, l) };
    if let Some(r) = crate::title::handle(window, msg, w, l, next) {
        return r;
    }
    unsafe {
        if msg == WM_SIZE && w as u32 == SIZE_MINIMIZED {
            KillTimer(window, MINIMIZE);
        }
        match msg {
            WM_ENTERSIZEMOVE => update(|s| s.dragging = true),
            WM_EXITSIZEMOVE => {
                let r = CallWindowProcW(winit, window, msg, w, l);
                update(|s| s.dragging = false);
                if STATE.get().pending.is_some() {
                    PostMessageW(window, SWITCH, 0, 0);
                }
                return r;
            }
            // Restored after its screen has changed.
            WM_SIZE if w as u32 != SIZE_MINIMIZED && !STATE.get().dragging && STATE.get().pending.is_some() => {
                PostMessageW(window, SWITCH, 0, 0);
            }
            SWITCH => {
                let s = STATE.get();
                if let Some(p) = s.pending
                    && !s.dragging
                    && IsIconic(window) == 0
                {
                    update(|s| s.pending = None);
                    switch(window, p);
                }
                return 0;
            }
            WM_DPICHANGED => {
                let dpi = w as u32 & 0xffff;
                if STATE.get().dragging || IsIconic(window) != 0 {
                    let (width, height) = size(&rect_of(window));
                    update(|s| s.pending = Some((dpi, width, height)));
                    return 0;
                }
                // Windows places maximized windows itself.
                return change(window, dpi, *(l as *const RECT), IsZoomed(window) == 0);
            }
            WM_SYSCOMMAND if w as u32 & 0xfff0 == SC_MINIMIZE && IsIconic(window) == 0 && screen_of(window) != STATE.get().screen => {
                update(|s| s.screen = screen_of(window));
                renew_button(window);
                if SetTimer(window, MINIMIZE, 150, None) != 0 {
                    return 0;
                }
            }
            WM_TIMER if w == MINIMIZE => {
                KillTimer(window, MINIMIZE);
                PostMessageW(window, WM_SYSCOMMAND, SC_MINIMIZE as WPARAM, 0);
                return 0;
            }
            WM_WINDOWPOSCHANGING => {
                let pos = &mut *(l as *mut WINDOWPOS);
                if let Some(t) = STATE.get().target
                    && pos.flags & (SWP_NOMOVE | SWP_NOSIZE) == 0
                {
                    (pos.x, pos.y) = (t.left, t.top);
                    (pos.cx, pos.cy) = size(&t);
                }
            }
            _ => {}
        }
        CallWindowProcW(winit, window, msg, w, l)
    }
}

/// Lets winit handle a change of scaling, but puts the window at `rect`.
unsafe fn change(window: HWND, dpi: u32, rect: RECT, place: bool) -> LRESULT {
    let before = STATE.get();
    update(|s| (s.dpi, s.target) = (dpi, place.then_some(rect)));
    let both = (dpi | dpi << 16) as WPARAM;
    let r = unsafe { CallWindowProcW(before.winit, window, WM_DPICHANGED, both, &raw const rect as LPARAM) };
    update(|s| s.target = before.target);
    set_icons(window, dpi);
    r
}

unsafe fn switch(window: HWND, (dpi, width, height): (u32, i32, i32)) {
    let old = STATE.get().dpi;
    if dpi == old {
        return;
    }
    let now = rect_of(window);
    // Another size means that Windows has snapped or maximized the window.
    let free = unsafe { IsZoomed(window) } == 0 && size(&now) == (width, height);
    let mut rect = now;
    if free {
        unsafe {
            let mut mouse = POINT { x: 0, y: 0 };
            GetCursorPos(&mut mouse);
            let screen = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..std::mem::zeroed() };
            GetMonitorInfoW(screen, &mut info);
            let there = |r: &RECT| MonitorFromRect(r, MONITOR_DEFAULTTONEAREST) == screen;
            rect = settle(scaled(now, dpi as f64 / old as f64, mouse), &info.rcMonitor, there);
        }
    }
    unsafe { change(window, dpi, rect, true) };
}

/// For finding out what Windows does with the window; not in releases.
#[cfg(feature = "window-log")]
fn log(window: HWND, msg: u32, w: WPARAM, l: LPARAM) {
    use std::io::Write;
    let name = match msg {
        WM_ENTERSIZEMOVE => "enter-move",
        WM_EXITSIZEMOVE => "exit-move",
        WM_DPICHANGED => "dpi-changed",
        WM_WINDOWPOSCHANGED => "pos-changed",
        WM_SIZE => "size",
        WM_SYSCOMMAND => "command",
        WM_ACTIVATE => "activate",
        SWITCH => "switch",
        WM_TIMER if w == MINIMIZE => "minimize",
        WM_MOVE if !STATE.get().dragging => "move",
        _ => return,
    };
    let show = |r: &RECT| format!("{},{} {}x{}", r.left, r.top, r.right - r.left, r.bottom - r.top);
    unsafe {
        let mut place = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..std::mem::zeroed() };
        GetWindowPlacement(window, &mut place);
        let screen = |flag| MonitorFromWindow(window, flag) as usize;
        let detail = match msg {
            WM_DPICHANGED => format!("to {} at {}", w & 0xffff, show(&*(l as *const RECT))),
            WM_WINDOWPOSCHANGED => format!("flags {:#x}", (*(l as *const WINDOWPOS)).flags),
            _ => format!("{w:#x}"),
        };
        let s = STATE.get();
        let line = format!(
            "{:?} {name} {detail} | rect {} normal {} iconic {} dpi {} ours {} pending {:?} screen {:x} {:x}\n",
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() % 10_000_000,
            show(&rect_of(window)), show(&place.rcNormalPosition), IsIconic(window), GetDpiForWindow(window), s.dpi, s.pending,
            screen(MONITOR_DEFAULTTONULL), screen(MONITOR_DEFAULTTONEAREST),
        );
        let file = std::fs::OpenOptions::new().create(true).append(true).open(crate::store::dir().join("window.log"));
        let _ = file.and_then(|mut f| f.write_all(line.as_bytes()));
    }
}

/// Takes the icons from the .exe in the exact size for the screen.
fn set_icons(window: HWND, dpi: u32) {
    for (kind, metric) in [(ICON_SMALL, SM_CXSMICON), (ICON_BIG, SM_CXICON)] {
        unsafe {
            let n = GetSystemMetricsForDpi(metric, dpi);
            // The number is from build.rs.
            let icon = LoadImageW(GetModuleHandleW(std::ptr::null()), 1 as _, IMAGE_ICON, n, n, 0);
            if !icon.is_null() {
                let old = SendMessageW(window, WM_SETICON, kind as WPARAM, icon as LPARAM);
                if old != 0 {
                    DestroyIcon(old as _);
                }
            }
        }
    }
}

fn screen_of(window: HWND) -> isize {
    unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) as isize }
}

/// Takes the window off the taskbar and puts it there again.
fn renew_button(window: HWND) {
    use std::ffi::c_void;
    use windows_sys::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows_sys::core::{GUID, HRESULT};
    type Method = unsafe extern "system" fn(*mut c_void, HWND) -> HRESULT;
    /// ITaskbarList
    #[repr(C)]
    struct Methods {
        query_interface: usize,
        add_ref: usize,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
        init: unsafe extern "system" fn(*mut c_void) -> HRESULT,
        add: Method,
        delete: Method,
        activate: Method,
    }
    const CLASS: GUID = GUID::from_u128(0x56fdf344_fd6d_11d0_958a_006097c9a090);
    const INTERFACE: GUID = GUID::from_u128(0x56fdf342_fd6d_11d0_958a_006097c9a090);
    unsafe {
        let mut list: *mut c_void = std::ptr::null_mut();
        if CoCreateInstance(&CLASS, std::ptr::null_mut(), CLSCTX_INPROC_SERVER, &INTERFACE, &mut list) < 0 || list.is_null() {
            return;
        }
        let m = &**(list as *mut *const Methods);
        if (m.init)(list) >= 0 {
            (m.delete)(list, window);
            (m.add)(list, window);
            if GetForegroundWindow() == window {
                (m.activate)(list, window);
            }
        }
        (m.release)(list);
    }
}

fn rect_of(window: HWND) -> RECT {
    let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    unsafe { GetWindowRect(window, &mut r) };
    r
}

fn size(r: &RECT) -> (i32, i32) {
    (r.right - r.left, r.bottom - r.top)
}

/// Resizes the window so that the same spot of it stays under the mouse.
fn scaled(r: RECT, k: f64, mouse: POINT) -> RECT {
    let at = |v: i32, m: i32| m + ((v - m) as f64 * k).round() as i32;
    RECT { left: at(r.left, mouse.x), top: at(r.top, mouse.y), right: at(r.right, mouse.x), bottom: at(r.bottom, mouse.y) }
}

/// Moves the window towards the middle of the screen until it belongs there,
/// otherwise the scaling would change back.
fn settle(mut r: RECT, screen: &RECT, there: impl Fn(&RECT) -> bool) -> RECT {
    for _ in 0..1000 {
        if there(&r) {
            break;
        }
        let dx = ((screen.left + screen.right) - (r.left + r.right)).signum() * 8;
        let dy = ((screen.top + screen.bottom) - (r.top + r.bottom)).signum() * 8;
        // Sideways if the window is beside the screen, otherwise up or down.
        let beside = r.left < screen.left || r.right > screen.right;
        let (dx, dy) = if beside { (dx, 0) } else { (0, dy) };
        r = RECT { left: r.left + dx, right: r.right + dx, top: r.top + dy, bottom: r.bottom + dy };
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAPTOP: RECT = RECT { left: 0, top: 0, right: 1920, bottom: 1200 };
    const MONITOR: RECT = RECT { left: 1920, top: -200, right: 4480, bottom: 1240 };

    fn overlap(a: &RECT, b: &RECT) -> i64 {
        let w = (a.right.min(b.right) - a.left.max(b.left)).max(0) as i64;
        w * (a.bottom.min(b.bottom) - a.top.max(b.top)).max(0) as i64
    }

    /// Wherever the window is held and dropped, one change of scaling is enough.
    #[test]
    fn scaling_never_changes_back() {
        let mut jumped_back = 0;
        for left in (1000..1920).step_by(7) {
            for hold in (0..=1000).step_by(50) {
                let r = RECT { left, top: 100, right: left + 1000, bottom: 740 };
                let mouse = POINT { x: left + hold, y: 110 };
                let right = overlap(&r, &MONITOR) > overlap(&r, &LAPTOP);
                let (to, from, k) = if right { (MONITOR, LAPTOP, 1.25) } else { (LAPTOP, MONITOR, 0.8) };
                let there = |r: &RECT| overlap(r, &to) > overlap(r, &from);
                let s = scaled(r, k, mouse);
                jumped_back += !there(&s) as u32;
                let end = settle(s, &to, there);
                assert!(there(&end), "left {left}, hold {hold}");
                assert_eq!(size(&end), size(&s));
            }
        }
        // The very cases that made the window shake.
        assert!(jumped_back > 0);
    }
}
