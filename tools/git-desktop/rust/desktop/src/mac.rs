//! The few things only AppKit can tell or do. Every function here must run on the main thread.
#![allow(unused_unsafe)]

use objc2::{ClassType, MainThreadMarker};
use objc2_app_kit::{NSPasteboard, NSPasteboardNameDrag, NSScreen, NSWindow, NSWindowCollectionBehavior};
use objc2_foundation::{NSArray, NSURL};

/// File paths on the drag pasteboard (right after a drop) or the general one (a paste).
/// The webview hides the path of a dropped file; the pasteboard still has it.
pub fn pasteboard_paths(drag: bool) -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let pb = if drag { NSPasteboard::pasteboardWithName(NSPasteboardNameDrag) } else { NSPasteboard::generalPasteboard() };
        let classes = NSArray::from_slice(&[NSURL::class()]);
        if let Some(items) = pb.readObjectsForClasses_options(&classes, None) {
            for item in items.iter() {
                let Some(url) = item.downcast_ref::<NSURL>() else { continue };
                if !url.isFileURL() {
                    continue;
                }
                if let Some(path) = url.filePathURL().and_then(|u| u.path()) {
                    out.push(path.to_string());
                }
            }
        }
    }
    out
}

/// Geometry of the screen the notch island lives on, in points, top-left origin.
#[derive(Clone, Copy, Debug)]
pub struct NotchScreen {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    /// Height of the work area (screen minus menu bar and Dock).
    pub work_height: f64,
    /// Menu bar height; 0 when it auto-hides.
    pub bar: f64,
    pub has_notch: bool,
}

/// The built-in screen with a camera housing if there is one, else the main screen.
pub fn notch_screen() -> Option<NotchScreen> {
    let mtm = MainThreadMarker::new()?;
    let screens = NSScreen::screens(mtm);
    let primary_h = screens.iter().next()?.frame().size.height;
    let mut pick: Option<(bool, objc2::rc::Retained<NSScreen>)> = None;
    for sc in screens.iter() {
        let notch = unsafe { sc.safeAreaInsets() }.top > 0.0;
        if notch || pick.is_none() {
            let first = pick.is_none();
            if notch || first {
                pick = Some((notch, sc.clone()));
            }
            if notch {
                break;
            }
        }
    }
    let (has_notch, sc) = pick?;
    let f = sc.frame();
    let v = sc.visibleFrame();
    let top = f.origin.y + f.size.height;
    let bar = (top - (v.origin.y + v.size.height)).max(0.0);
    let inset = unsafe { sc.safeAreaInsets() }.top;
    Some(NotchScreen {
        x: f.origin.x,
        y: primary_h - top,
        width: f.size.width,
        work_height: v.size.height,
        bar: if has_notch { bar.max(inset) } else { bar },
        has_notch,
    })
}

/// Lift a window above the menu bar and keep it on every Space, full-screen ones included.
///
/// # Safety
/// `ns_window` must be a live `NSWindow*` (from `WebviewWindow::ns_window`).
pub unsafe fn make_overlay(ns_window: *mut std::ffi::c_void) {
    if ns_window.is_null() {
        return;
    }
    let w: &NSWindow = &*(ns_window as *const NSWindow);
    w.setLevel(1000); // NSScreenSaverWindowLevel
    w.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    w.setHasShadow(false);
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventCreate(source: *const std::ffi::c_void) -> *const std::ffi::c_void;
    fn CGEventGetLocation(event: *const std::ffi::c_void) -> objc2_foundation::NSPoint;
}
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(cf: *const std::ffi::c_void);
}

/// Where the pointer is, in points, top-left origin (the space of `NotchScreen`). Needs no
/// permission and, unlike the rest of this file, works on any thread.
pub fn pointer() -> Option<(f64, f64)> {
    unsafe {
        let e = CGEventCreate(std::ptr::null());
        if e.is_null() {
            return None;
        }
        let p = CGEventGetLocation(e);
        CFRelease(e);
        Some((p.x, p.y))
    }
}

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    fn EnableSecureEventInput() -> i32;
    fn DisableSecureEventInput() -> i32;
}

static SECURE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Secure Keyboard Entry: other input methods (GoTiengViet, OpenKey…) stop seeing keystrokes.
/// The OS counts enable / disable calls, so only real transitions are forwarded.
pub fn secure_input(on: bool) {
    if SECURE.swap(on, std::sync::atomic::Ordering::SeqCst) == on {
        return;
    }
    unsafe {
        if on {
            EnableSecureEventInput();
        } else {
            DisableSecureEventInput();
        }
    }
}

/// System Settings → "Double-click a window's title bar to": `Minimize`, `None`, or zoom.
pub fn double_click_action() -> String {
    crate::util::run_out("defaults", &["read", "-g", "AppleActionOnDoubleClick"]).unwrap_or_default()
}
