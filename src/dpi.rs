//! Moving the window between screens with different scaling.
//!
//! Windows says where the window has to go when its scaling changes, in a way
//! that keeps it under the mouse. winit puts it somewhere else, which can bring
//! it back to the first screen: the scaling changes again, and the window
//! shakes between the two. So while winit handles the change, its position is
//! replaced by the one from Windows.
use std::cell::Cell;
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

static WINIT: AtomicIsize = AtomicIsize::new(0);
thread_local!(static TARGET: Cell<Option<RECT>> = const { Cell::new(None) });

/// Has to be called once, on the thread of the window.
pub fn follow_windows(window: HWND) {
    unsafe {
        WINIT.store(GetWindowLongPtrW(window, GWLP_WNDPROC), Relaxed);
        SetWindowLongPtrW(window, GWLP_WNDPROC, procedure as *const () as isize);
    }
}

unsafe extern "system" fn procedure(window: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        let winit: WNDPROC = std::mem::transmute(WINIT.load(Relaxed));
        match msg {
            // Windows places maximized windows itself.
            WM_DPICHANGED if IsZoomed(window) == 0 => {
                // Moving the window can change the scaling again, inside this call.
                let outer = TARGET.replace(Some(*(l as *const RECT)));
                let r = CallWindowProcW(winit, window, msg, w, l);
                TARGET.set(outer);
                return r;
            }
            WM_WINDOWPOSCHANGING => {
                let pos = &mut *(l as *mut WINDOWPOS);
                if let Some(t) = TARGET.get()
                    && pos.flags & (SWP_NOMOVE | SWP_NOSIZE) == 0
                {
                    (pos.x, pos.y, pos.cx, pos.cy) = (t.left, t.top, t.right - t.left, t.bottom - t.top);
                }
            }
            _ => {}
        }
        CallWindowProcW(winit, window, msg, w, l)
    }
}
