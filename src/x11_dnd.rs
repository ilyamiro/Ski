//! Dragging files out of the window on X11, the counterpart of the outgoing half of
//! wayland_dnd.rs. winit takes drops from other programs on X11 (they arrive as egui's
//! `dropped_files`), but it cannot start a drag, so a file let go over another program went
//! nowhere. This speaks the source side of XDND (freedesktop.org's drag-and-drop protocol) on a
//! connection of its own, so winit's event loop is left alone: while Ski's own drag is on, the
//! window under the pointer is asked whether it takes `text/uri-list`, and on release the files
//! are handed over through the `XdndSelection` selection. Over Ski's own window nothing changes:
//! the drag inside the window carries on as before. Outside it, a small window of ours follows the
//! pointer with the same picture of the files Wayland's compositor shows (wayland_dnd.rs draws it).

use std::ffi::CString;
use std::os::raw::{c_int, c_long, c_uchar, c_uint, c_ulong};
use std::path::PathBuf;
use std::ptr;
use std::sync::Once;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::time::{Duration, Instant};

use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
// x11-dl names XFixes' function table `Xlib` too
use x11_dl::xfixes::Xlib as XFixes;
use x11_dl::xlib::{self, Atom, Display, Window, Xlib};

use crate::wayland_dnd::{render_icon, IconStyle, ICON_SIZE};

/// Highest XDND version spoken; targets of an older one are spoken to in theirs.
const VERSION: c_long = 5;
/// How long a target may take, once the button is let go, to read the files and say it is done.
const FINISH_WAIT: Duration = Duration::from_secs(10);
/// Kinds of window shape (X SHAPE extension), as XFixes names them.
const SHAPE_BOUNDING: c_int = 0;
const SHAPE_INPUT: c_int = 2;

/// Our connection, for the error hook to know its errors by.
static CONNECTION: AtomicPtr<Display> = AtomicPtr::new(ptr::null_mut());

struct Atoms {
    aware: Atom,
    proxy: Atom,
    enter: Atom,
    position: Atom,
    status: Atom,
    leave: Atom,
    drop: Atom,
    finished: Atom,
    selection: Atom,
    action_copy: Atom,
    targets: Atom,
    uri_list: Atom,
    plain_utf8: Atom,
    utf8_string: Atom,
    plain: Atom,
}

/// The window taking part in the drag under the pointer.
struct Target {
    /// The window that announced `XdndAware`; messages name it.
    window: Window,
    /// Where messages are sent: the window itself or the proxy it names (`XdndProxy`).
    proxy: Window,
    version: c_long,
    accepted: bool,
    /// A position was sent and its status has not come back yet.
    waiting: bool,
    /// Root coordinates last sent.
    sent: Option<(c_int, c_int)>,
    /// Where the pointer is by now, sent once the target has answered.
    pos: (c_int, c_int),
}

/// The picture of the files that follows the pointer outside Ski's window.
struct DragImage {
    window: Window,
    colormap: xlib::Colormap,
    shown: bool,
}

struct Drag {
    image: Option<DragImage>,
    uris: String,
    text: String,
    target: Option<Target>,
    /// When the button was let go; the drag lasts until the target says it is finished.
    released: Option<Instant>,
    /// The drop was sent, which waits for the answer to the last position.
    dropped: bool,
}

pub struct X11Dnd {
    xlib: Xlib,
    /// Shapes the picture's window; without it no picture is shown.
    xfixes: Option<XFixes>,
    display: *mut Display,
    root: Window,
    /// Invisible window that owns the selection and receives the targets' replies.
    source: Window,
    /// Ski's own window, which handles drags over it itself.
    own: Window,
    atoms: Atoms,
    drag: Option<Drag>,
}

impl X11Dnd {
    /// `None` when the window is not an X11 one (Wayland has wayland_dnd.rs) or X is out of reach.
    pub fn new<W: HasWindowHandle + HasDisplayHandle>(window: &W) -> Option<Self> {
        let RawDisplayHandle::Xlib(_) = window.display_handle().ok()?.as_raw() else { return None };
        let RawWindowHandle::Xlib(own) = window.window_handle().ok()?.as_raw() else { return None };
        let xlib = Xlib::open().ok()?;
        // SAFETY: a connection of our own, opened on $DISPLAY like winit's and closed on drop; the
        // window made on it is ours too.
        unsafe {
            let display = (xlib.XOpenDisplay)(ptr::null());
            if display.is_null() {
                return None;
            }
            // A target may close at any moment; winit would take the error for one of its own calls' and panic
            static HOOK: Once = Once::new();
            HOOK.call_once(|| winit::platform::x11::register_xlib_error_hook(Box::new(|display, _| display == CONNECTION.load(Ordering::Relaxed).cast())));
            CONNECTION.store(display, Ordering::Relaxed);
            let root = (xlib.XDefaultRootWindow)(display);
            let source = (xlib.XCreateSimpleWindow)(display, root, -10, -10, 1, 1, 0, 0, 0);
            let intern = |name: &str| {
                let name = CString::new(name).unwrap();
                (xlib.XInternAtom)(display, name.as_ptr(), xlib::False)
            };
            let atoms = Atoms {
                aware: intern("XdndAware"),
                proxy: intern("XdndProxy"),
                enter: intern("XdndEnter"),
                position: intern("XdndPosition"),
                status: intern("XdndStatus"),
                leave: intern("XdndLeave"),
                drop: intern("XdndDrop"),
                finished: intern("XdndFinished"),
                selection: intern("XdndSelection"),
                action_copy: intern("XdndActionCopy"),
                targets: intern("TARGETS"),
                uri_list: intern("text/uri-list"),
                plain_utf8: intern("text/plain;charset=utf-8"),
                utf8_string: intern("UTF8_STRING"),
                plain: intern("text/plain"),
            };
            // Regions and window shapes are XFixes 2 and up, which the connection has to ask for
            let xfixes = XFixes::open().ok().filter(|x| {
                let (mut major, minor) = (5, 0);
                (x.XFixesQueryVersion)(display, &mut major, &minor) != 0 && major >= 2
            });
            Some(Self { xfixes, xlib, display, root, source, own: own.window, atoms, drag: None })
        }
    }

    /// Called on every frame of Ski's own drag of `paths`: follows the pointer over other windows.
    /// True while it is over another program's window that takes part in drags.
    pub fn update(&mut self, paths: &[PathBuf], style: &IconStyle) -> bool {
        // The last drop is still being read; this drag goes out once that is over
        if self.drag.as_ref().is_some_and(|d| d.released.is_some()) {
            return false;
        }
        if self.drag.is_none() {
            let uris = paths.iter().map(|p| format!("{}\r\n", crate::clipboard::percent_encode(p))).collect();
            let text = paths.iter().map(|p| format!("{}\n", p.display())).collect();
            // SAFETY: our own connection and window
            unsafe { (self.xlib.XSetSelectionOwner)(self.display, self.atoms.selection, self.source, xlib::CurrentTime) };
            let image = self.drag_image(paths.len(), style);
            self.drag = Some(Drag { image, uris, text, target: None, released: None, dropped: false });
        }
        let (inside, under) = self.window_under_pointer();
        self.move_image(!inside);
        let current = self.drag.as_ref().and_then(|d| d.target.as_ref()).map(|t| t.window);
        if under.map(|u| u.0) != current {
            if let Some(old) = self.drag.as_mut().and_then(|d| d.target.take()) {
                self.send((old.window, old.proxy), self.atoms.leave, [0; 4]);
            }
            if let Some((window, proxy, version, pos)) = under {
                let target = Target { window, proxy, version: version.min(VERSION), accepted: false, waiting: false, sent: None, pos };
                let types = [self.atoms.uri_list, self.atoms.plain_utf8, self.atoms.utf8_string];
                self.send((target.window, target.proxy), self.atoms.enter, [target.version << 24, types[0] as c_long, types[1] as c_long, types[2] as c_long]);
                self.drag.as_mut().unwrap().target = Some(target);
            }
        }
        if let Some((_, _, _, pos)) = under {
            self.drag.as_mut().unwrap().target.as_mut().unwrap().pos = pos;
            self.send_position();
        }
        self.flush();
        under.is_some()
    }

    /// The button was let go: drop on the window under the pointer if it said it takes the files.
    pub fn release(&mut self) {
        let Some(drag) = self.drag.as_mut().filter(|d| d.released.is_none()) else { return };
        drag.released = Some(Instant::now());
        self.move_image(false);
        self.finish_release();
    }

    /// The drag was called off (Escape): the target is told and nothing is dropped. Files already
    /// let go are left to their target.
    pub fn cancel(&mut self) {
        if self.drag.as_ref().is_none_or(|d| d.released.is_some()) {
            return;
        }
        if let Some(target) = self.drag.as_mut().and_then(|d| d.target.take()) {
            self.send((target.window, target.proxy), self.atoms.leave, [0; 4]);
        }
        self.end_drag();
        self.flush();
    }

    /// Forgets the drag and takes its picture away.
    fn end_drag(&mut self) {
        if let Some(image) = self.drag.take().and_then(|d| d.image) {
            // SAFETY: our own connection; the window and colormap were made for this drag
            unsafe {
                (self.xlib.XDestroyWindow)(self.display, image.window);
                (self.xlib.XFreeColormap)(self.display, image.colormap);
            }
        }
    }

    /// Answers the targets: their replies to positions, the end of a drop and requests for the
    /// files. Call on every frame; true while a drag is on, so frames keep coming until it ends.
    pub fn poll(&mut self) -> bool {
        // SAFETY: our own connection; the event union is read by the type the server gave it
        unsafe {
            while (self.xlib.XPending)(self.display) > 0 {
                let mut event: xlib::XEvent = std::mem::zeroed();
                (self.xlib.XNextEvent)(self.display, &mut event);
                match event.get_type() {
                    xlib::ClientMessage => self.client_message(&event.client_message),
                    xlib::SelectionRequest => self.selection_request(&event.selection_request),
                    _ => {}
                }
            }
        }
        if self.drag.as_ref().and_then(|d| d.released).is_some_and(|t| t.elapsed() > FINISH_WAIT) {
            if let Some(target) = self.drag.as_mut().filter(|d| !d.dropped).and_then(|d| d.target.take()) {
                self.send((target.window, target.proxy), self.atoms.leave, [0; 4]);
            }
            self.end_drag();
        }
        self.flush();
        self.drag.is_some()
    }

    fn client_message(&mut self, msg: &xlib::XClientMessageEvent) {
        let Some(drag) = &mut self.drag else { return };
        let from = msg.data.get_long(0) as Window;
        if msg.message_type == self.atoms.status {
            let Some(target) = drag.target.as_mut().filter(|t| t.window == from) else { return };
            target.waiting = false;
            target.accepted = msg.data.get_long(1) & 1 == 1;
            if drag.released.is_some() && !drag.dropped {
                self.finish_release();
            }
        } else if msg.message_type == self.atoms.finished && drag.dropped && drag.target.as_ref().is_some_and(|t| t.window == from) {
            self.end_drag();
        }
    }

    fn selection_request(&self, req: &xlib::XSelectionRequestEvent) {
        let a = &self.atoms;
        let mut property = req.property;
        // SAFETY: the requestor is a window the server just named; writing a property on it and
        // telling it so is what the selection protocol asks of the owner
        unsafe {
            match &self.drag {
                Some(_) if req.target == a.targets => {
                    let list = [a.targets, a.uri_list, a.plain_utf8, a.utf8_string, a.plain].map(|t| t as c_long);
                    (self.xlib.XChangeProperty)(self.display, req.requestor, property, xlib::XA_ATOM, 32, xlib::PropModeReplace, list.as_ptr().cast(), list.len() as c_int);
                }
                Some(drag) if [a.uri_list, a.plain_utf8, a.utf8_string, a.plain].contains(&req.target) => {
                    // shortcut: replies in one property, without INCR; enough for a few thousand paths, add INCR if longer lists must travel
                    let data = if req.target == a.uri_list { &drag.uris } else { &drag.text };
                    (self.xlib.XChangeProperty)(self.display, req.requestor, property, req.target, 8, xlib::PropModeReplace, data.as_ptr(), data.len() as c_int);
                }
                _ => property = 0,
            }
            let mut reply: xlib::XEvent = std::mem::zeroed();
            reply.selection = xlib::XSelectionEvent {
                type_: xlib::SelectionNotify,
                serial: 0,
                send_event: xlib::True,
                display: self.display,
                requestor: req.requestor,
                selection: req.selection,
                target: req.target,
                property,
                time: req.time,
            };
            (self.xlib.XSendEvent)(self.display, req.requestor, xlib::False, 0, &mut reply);
        }
    }

    /// Drops on the target once it has answered for the spot the button was let go at.
    fn finish_release(&mut self) {
        self.send_position();
        let Some(drag) = &mut self.drag else { return };
        if drag.target.as_ref().is_some_and(|t| t.waiting) {
            self.flush();
            return;
        }
        match drag.target.take() {
            Some(target) if target.accepted => {
                self.send((target.window, target.proxy), self.atoms.drop, [0, xlib::CurrentTime as c_long, 0, 0]);
                let drag = self.drag.as_mut().unwrap();
                drag.target = Some(target);
                drag.dropped = true;
            }
            Some(target) => {
                self.send((target.window, target.proxy), self.atoms.leave, [0; 4]);
                self.end_drag();
            }
            None => self.end_drag(),
        }
        self.flush();
    }

    /// Tells the target where the pointer is, once it has answered the last such message.
    fn send_position(&mut self) {
        let Some(target) = self.drag.as_mut().and_then(|d| d.target.as_mut()) else { return };
        let (x, y) = target.pos;
        if target.waiting || target.sent == Some((x, y)) {
            return;
        }
        target.waiting = true;
        target.sent = Some((x, y));
        let to = (target.window, target.proxy);
        let place = ((x as c_long) << 16) | (y as c_long & 0xFFFF);
        self.send(to, self.atoms.position, [0, place, xlib::CurrentTime as c_long, self.atoms.action_copy as c_long]);
    }

    /// Sends an XDND message about `window` to `to` (the window or its proxy); `data` fills the
    /// four words after the source window.
    fn send(&self, (window, to): (Window, Window), kind: Atom, data: [c_long; 4]) {
        // SAFETY: a client message to a window the server named; a vanished one only makes the
        // server report an error, which the hook set in `new` swallows
        unsafe {
            let mut event: xlib::XEvent = std::mem::zeroed();
            let mut msg = xlib::XClientMessageEvent {
                type_: xlib::ClientMessage,
                serial: 0,
                send_event: xlib::True,
                display: self.display,
                window,
                message_type: kind,
                format: 32,
                data: xlib::ClientMessageData::new(),
            };
            msg.data.set_long(0, self.source as c_long);
            for (i, word) in data.into_iter().enumerate() {
                msg.data.set_long(i + 1, word);
            }
            event.client_message = msg;
            (self.xlib.XSendEvent)(self.display, to, xlib::False, 0, &mut event);
        }
    }

    /// Whether the pointer is over Ski's own window, and the window under it that takes part in
    /// drags, with where to send its messages, its XDND version and the pointer's root coordinates
    /// (`None` over Ski's own window, over the desktop and over windows that take no drags).
    #[allow(clippy::type_complexity)]
    fn window_under_pointer(&self) -> (bool, Option<(Window, Window, c_long, (c_int, c_int))>) {
        // SAFETY: queries on our own connection; the out-parameters are plain values
        unsafe {
            let (mut root_ret, mut child) = (0, 0);
            let (mut rx, mut ry, mut wx, mut wy, mut mask): (c_int, c_int, c_int, c_int, c_uint) = (0, 0, 0, 0, 0);
            (self.xlib.XQueryPointer)(self.display, self.root, &mut root_ret, &mut child, &mut rx, &mut ry, &mut wx, &mut wy, &mut mask);
            // Window managers put each window inside a frame of theirs: go down to the one that is aware
            let mut window = child;
            while window != 0 {
                if window == self.own {
                    return (true, None);
                }
                if let Some(version) = self.property(window, self.atoms.aware).filter(|v| *v >= 3) {
                    let proxy = self.property(window, self.atoms.proxy).map(|p| p as Window).filter(|p| *p != 0).unwrap_or(window);
                    return (false, Some((window, proxy, version, (rx, ry))));
                }
                let (mut x, mut y, mut next) = (0, 0, 0);
                (self.xlib.XTranslateCoordinates)(self.display, self.root, window, rx, ry, &mut x, &mut y, &mut next);
                window = next;
            }
            (false, None)
        }
    }

    /// First 32-bit value of a window property, if it is set.
    fn property(&self, window: Window, name: Atom) -> Option<c_long> {
        // SAFETY: Xlib allocates the value and it is freed here once read
        unsafe {
            let (mut kind, mut format, mut count, mut after): (Atom, c_int, c_ulong, c_ulong) = (0, 0, 0, 0);
            let mut value: *mut c_uchar = ptr::null_mut();
            let status = (self.xlib.XGetWindowProperty)(self.display, window, name, 0, 1, xlib::False, xlib::AnyPropertyType as c_ulong, &mut kind, &mut format, &mut count, &mut after, &mut value);
            let read = (status == xlib::Success as c_int && !value.is_null() && format == 32 && count > 0).then(|| *(value as *const c_long));
            if !value.is_null() {
                (self.xlib.XFree)(value.cast());
            }
            read
        }
    }

    /// Makes the window for the picture of `count` files: 32-bit, so its corners can be see-through
    /// where a compositor blends it, and cut to the picture's shape where none does. `None` when
    /// the display has no such visual or XFixes is missing.
    fn drag_image(&self, count: usize, style: &IconStyle) -> Option<DragImage> {
        let xfixes = self.xfixes.as_ref()?;
        let size = (ICON_SIZE * style.scale) as usize;
        let pixels = render_icon(size, style.scale as f32, count, style);
        // SAFETY: all on our own connection; the image borrows `pixels` only for XPutImage, and its
        // data pointer is cleared before XDestroyImage so Xlib does not free the Vec
        unsafe {
            let screen = (self.xlib.XDefaultScreen)(self.display);
            let mut info: xlib::XVisualInfo = std::mem::zeroed();
            if (self.xlib.XMatchVisualInfo)(self.display, screen, 32, xlib::TrueColor, &mut info) == 0 {
                return None;
            }
            let colormap = (self.xlib.XCreateColormap)(self.display, self.root, info.visual, xlib::AllocNone);
            let mut attrs: xlib::XSetWindowAttributes = std::mem::zeroed();
            attrs.override_redirect = xlib::True;
            attrs.colormap = colormap;
            let mask = xlib::CWOverrideRedirect | xlib::CWColormap | xlib::CWBorderPixel;
            let side = size as c_uint;
            let window = (self.xlib.XCreateWindow)(self.display, self.root, 0, 0, side, side, 0, 32, xlib::InputOutput as c_uint, info.visual, mask, &mut attrs);

            // Opaque where the picture is at least half covered, for servers with no compositor
            let row = size.div_ceil(8);
            let mut bits = vec![0u8; row * size];
            for (i, px) in pixels.as_chunks::<4>().0.iter().enumerate() {
                if px[3] >= 128 {
                    bits[(i / size) * row + (i % size) / 8] |= 1 << (i % 8);
                }
            }
            let bitmap = (self.xlib.XCreateBitmapFromData)(self.display, window, bits.as_ptr().cast(), side, side);
            let region = (xfixes.XFixesCreateRegionFromBitmap)(self.display, bitmap);
            (xfixes.XFixesSetWindowShapeRegion)(self.display, window, SHAPE_BOUNDING, 0, 0, region);
            (xfixes.XFixesDestroyRegion)(self.display, region);
            (self.xlib.XFreePixmap)(self.display, bitmap);
            // Clicks and the search for the window under the pointer go through it
            let empty = (xfixes.XFixesCreateRegion)(self.display, ptr::null_mut(), 0);
            (xfixes.XFixesSetWindowShapeRegion)(self.display, window, SHAPE_INPUT, 0, 0, empty);
            (xfixes.XFixesDestroyRegion)(self.display, empty);

            // The picture becomes the window's background, which the server paints by itself
            let mut data = pixels;
            let image = (self.xlib.XCreateImage)(self.display, info.visual, 32, xlib::ZPixmap, 0, data.as_mut_ptr().cast(), side, side, 32, 0);
            if !image.is_null() {
                let pixmap = (self.xlib.XCreatePixmap)(self.display, window, side, side, 32);
                let gc = (self.xlib.XCreateGC)(self.display, pixmap, 0, ptr::null_mut());
                (self.xlib.XPutImage)(self.display, pixmap, gc, image, 0, 0, 0, 0, side, side);
                (self.xlib.XSetWindowBackgroundPixmap)(self.display, window, pixmap);
                (self.xlib.XFreeGC)(self.display, gc);
                (self.xlib.XFreePixmap)(self.display, pixmap);
                (*image).data = ptr::null_mut();
                (self.xlib.XDestroyImage)(image);
            }
            Some(DragImage { window, colormap, shown: false })
        }
    }

    /// Shows the picture beside the pointer, or hides it.
    fn move_image(&mut self, show: bool) {
        let Some(image) = self.drag.as_mut().and_then(|d| d.image.as_mut()) else { return };
        // SAFETY: our own connection and window
        unsafe {
            if show {
                let (mut root_ret, mut child) = (0, 0);
                let (mut rx, mut ry, mut wx, mut wy, mut mask): (c_int, c_int, c_int, c_int, c_uint) = (0, 0, 0, 0, 0);
                (self.xlib.XQueryPointer)(self.display, self.root, &mut root_ret, &mut child, &mut rx, &mut ry, &mut wx, &mut wy, &mut mask);
                // Just below and right of the pointer's tip, as the cursor keeps showing
                (self.xlib.XMoveWindow)(self.display, image.window, rx + 2, ry + 2);
                if !image.shown {
                    (self.xlib.XMapRaised)(self.display, image.window);
                    image.shown = true;
                }
            } else if image.shown {
                (self.xlib.XUnmapWindow)(self.display, image.window);
                image.shown = false;
            }
        }
    }

    fn flush(&self) {
        // SAFETY: our own connection
        unsafe { (self.xlib.XFlush)(self.display) };
    }
}

impl Drop for X11Dnd {
    fn drop(&mut self) {
        // SAFETY: the connection and window are ours and used by nothing else after this
        self.end_drag();
        unsafe {
            (self.xlib.XDestroyWindow)(self.display, self.source);
            (self.xlib.XCloseDisplay)(self.display);
            CONNECTION.store(ptr::null_mut(), Ordering::Relaxed);
        }
    }
}
