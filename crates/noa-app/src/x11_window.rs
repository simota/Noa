use std::ffi::{CStr, c_char, c_int, c_long, c_uchar, c_ulong, c_void};

use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use winit::window::Window;

type InternAtom = unsafe extern "C" fn(*mut c_void, *const c_char, c_int) -> c_ulong;
type ChangeProperty = unsafe extern "C" fn(
    *mut c_void,
    c_ulong,
    c_ulong,
    c_ulong,
    c_int,
    c_int,
    *const c_uchar,
    c_int,
) -> c_int;
type LowerWindow = unsafe extern "C" fn(*mut c_void, c_ulong) -> c_int;
type Flush = unsafe extern "C" fn(*mut c_void) -> c_int;

const XA_CARDINAL: c_ulong = 6;
const PROP_MODE_REPLACE: c_int = 0;

struct X11Window {
    display: *mut c_void,
    window: c_ulong,
    intern_atom: InternAtom,
    change_property: ChangeProperty,
    lower_window: LowerWindow,
    flush: Flush,
}

impl X11Window {
    fn of(window: &Window) -> Option<Self> {
        let RawWindowHandle::Xlib(handle) = window.window_handle().ok()?.as_raw() else {
            return None;
        };
        let RawDisplayHandle::Xlib(display) = window.display_handle().ok()?.as_raw() else {
            return None;
        };
        // SAFETY: the library stays loaded, as nothing closes it, and each
        // symbol is given the signature Xlib.h declares for it.
        unsafe {
            let library = libc::dlopen(c"libX11.so.6".as_ptr(), libc::RTLD_LAZY);
            let symbol = |name: &CStr| {
                let found = (!library.is_null()).then(|| libc::dlsym(library, name.as_ptr()))?;
                (!found.is_null()).then_some(found)
            };
            Some(Self {
                display: display.display?.as_ptr(),
                window: handle.window,
                intern_atom: std::mem::transmute::<*mut c_void, InternAtom>(symbol(
                    c"XInternAtom",
                )?),
                change_property: std::mem::transmute::<*mut c_void, ChangeProperty>(symbol(
                    c"XChangeProperty",
                )?),
                lower_window: std::mem::transmute::<*mut c_void, LowerWindow>(symbol(
                    c"XLowerWindow",
                )?),
                flush: std::mem::transmute::<*mut c_void, Flush>(symbol(c"XFlush")?),
            })
        }
    }

    /// EWMH `_NET_WM_USER_TIME`: 0 on a window about to be mapped asks the
    /// window manager not to focus it.
    fn decline_focus(&self) {
        let never: c_long = 0;
        // SAFETY: winit keeps the display and the window alive while its
        // `Window` is borrowed; format 32 takes its data as longs.
        unsafe {
            let user_time = (self.intern_atom)(self.display, c"_NET_WM_USER_TIME".as_ptr(), 0);
            (self.change_property)(
                self.display,
                self.window,
                user_time,
                XA_CARDINAL,
                32,
                PROP_MODE_REPLACE,
                (&raw const never).cast(),
                1,
            );
            (self.flush)(self.display);
        }
    }

    fn lower(&self) {
        // SAFETY: as in `decline_focus`.
        unsafe {
            (self.lower_window)(self.display, self.window);
            (self.flush)(self.display);
        }
    }
}

pub(crate) fn show_behind(window: &Window) {
    let x11 = X11Window::of(window);
    if let Some(x11) = &x11 {
        x11.decline_focus();
    }
    window.set_visible(true);
    if let Some(x11) = &x11 {
        x11.lower();
    }
}
