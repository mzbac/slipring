//! Small always-on-top status pill, excluded from window capture where macOS honours that.

use crate::msg_send;
use crate::objc::{cls, nsstring, sel, AutoreleasePool, Id};
use std::ptr::null;

const NS_WINDOW_STYLE_NONACTIVATING_PANEL: usize = 1 << 7;
const NS_BACKING_STORE_BUFFERED: usize = 2;
const NS_STATUS_WINDOW_LEVEL: isize = 25;
const NS_WINDOW_SHARING_NONE: usize = 0;
const NS_TEXT_ALIGNMENT_CENTER: isize = 1;
// canJoinAllSpaces | stationary | fullScreenAuxiliary
const COLLECTION_BEHAVIOR: usize = 1 | (1 << 4) | (1 << 8);

const WIDTH: f64 = 300.0;
const HEIGHT: f64 = 30.0;

#[repr(C)]
#[derive(Copy, Clone)]
struct NSRect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

extern "C" {
    fn CFUserNotificationDisplayAlert(
        timeout: f64, flags: usize, icon: *const u8, sound: *const u8, localization: *const u8,
        header: Id, message: Id, default_button: Id, other_button: Id, third_button: *const u8, answer: *mut usize,
    ) -> i32;
}

/// Shows a question on screen and waits for the answer, for at most `seconds` unless that is 0.
/// Anything but a click on "Allow" is a no. Can be called on any thread.
pub fn ask(question: &str, detail: &str, seconds: f64) -> bool {
    const CAUTION: usize = 2;
    const OTHER_BUTTON: usize = 1;
    let _pool = AutoreleasePool::new();
    let mut answer = 0;
    // "Don't Allow" is the button that Return presses, in case you are typing when this appears.
    let failed = unsafe {
        CFUserNotificationDisplayAlert(
            seconds, CAUTION, null(), null(), null(),
            nsstring(question), nsstring(detail), nsstring("Don’t Allow"), nsstring("Allow"), null(), &mut answer,
        )
    };
    failed == 0 && answer & 3 == OTHER_BUTTON
}

/// Creates and shows the HUD, returning `(panel, label)`. Both live for the rest of the process.
///
/// # Safety
/// Must run on the main thread after `NSApplication` has been created.
pub unsafe fn create_stealth_hud() -> (Id, Id) {
    let screen: Id = msg_send![cls("NSScreen"), sel("mainScreen") => Id];
    let area = if screen.is_null() {
        NSRect { x: 0.0, y: 0.0, w: 1440.0, h: 900.0 }
    } else {
        msg_send![screen, sel("visibleFrame") => NSRect]
    };
    let frame = NSRect {
        x: area.x + (area.w - WIDTH) / 2.0,
        y: area.y + area.h - HEIGHT - 8.0,
        w: WIDTH,
        h: HEIGHT,
    };

    let panel: Id = msg_send![cls("NSPanel"), sel("alloc") => Id];
    let panel: Id = msg_send![
        panel, sel("initWithContentRect:styleMask:backing:defer:"),
        frame : NSRect, NS_WINDOW_STYLE_NONACTIVATING_PANEL : usize,
        NS_BACKING_STORE_BUFFERED : usize, false : bool => Id
    ];
    let clear: Id = msg_send![cls("NSColor"), sel("clearColor") => Id];
    let _: () = msg_send![panel, sel("setOpaque:"), false : bool => ()];
    let _: () = msg_send![panel, sel("setBackgroundColor:"), clear : Id => ()];
    let _: () = msg_send![panel, sel("setLevel:"), NS_STATUS_WINDOW_LEVEL : isize => ()];
    let _: () = msg_send![panel, sel("setHidesOnDeactivate:"), false : bool => ()];
    let _: () = msg_send![panel, sel("setIgnoresMouseEvents:"), true : bool => ()];
    let _: () = msg_send![panel, sel("setCollectionBehavior:"), COLLECTION_BEHAVIOR : usize => ()];
    let _: () = msg_send![panel, sel("setSharingType:"), NS_WINDOW_SHARING_NONE : usize => ()];

    let content: Id = msg_send![panel, sel("contentView") => Id];
    let _: () = msg_send![content, sel("setWantsLayer:"), true : bool => ()];
    let layer: Id = msg_send![content, sel("layer") => Id];
    let backdrop: Id = msg_send![
        cls("NSColor"), sel("colorWithWhite:alpha:"), 0.08f64 : f64, 0.82f64 : f64 => Id
    ];
    let backdrop: Id = msg_send![backdrop, sel("CGColor") => Id];
    let _: () = msg_send![layer, sel("setBackgroundColor:"), backdrop : Id => ()];
    let _: () = msg_send![layer, sel("setCornerRadius:"), (HEIGHT / 2.0) : f64 => ()];

    let label: Id = msg_send![cls("NSTextField"), sel("labelWithString:"), nsstring("") : Id => Id];
    let _: Id = msg_send![label, sel("retain") => Id];
    let font: Id = msg_send![cls("NSFont"), sel("boldSystemFontOfSize:"), 12.0f64 : f64 => Id];
    let white: Id = msg_send![cls("NSColor"), sel("whiteColor") => Id];
    let _: () = msg_send![label, sel("setFont:"), font : Id => ()];
    let _: () = msg_send![label, sel("setTextColor:"), white : Id => ()];
    let _: () = msg_send![label, sel("setAlignment:"), NS_TEXT_ALIGNMENT_CENTER : isize => ()];
    let label_frame = NSRect { x: 10.0, y: 7.0, w: WIDTH - 20.0, h: 16.0 };
    let _: () = msg_send![label, sel("setFrame:"), label_frame : NSRect => ()];
    let _: () = msg_send![content, sel("addSubview:"), label : Id => ()];

    let _: () = msg_send![panel, sel("orderFrontRegardless") => ()];
    (panel, label)
}
