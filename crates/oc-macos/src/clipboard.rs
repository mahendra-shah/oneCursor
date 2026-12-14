//! This Mac's clipboard, read as plain text.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_foundation::NSString;

/// The text on the general pasteboard, if it holds any. Main thread.
pub fn text() -> Option<String> {
    // SAFETY: documented AppKit calls on the shared pasteboard; both return
    // autoreleased objects or nil.
    let s: Option<Retained<NSString>> = unsafe {
        let pb: Option<Retained<AnyObject>> = msg_send![class!(NSPasteboard), generalPasteboard];
        let kind = NSString::from_str("public.utf8-plain-text");
        msg_send![&*pb?, stringForType: &*kind]
    };
    s.map(|s| s.to_string()).filter(|s| !s.is_empty())
}
