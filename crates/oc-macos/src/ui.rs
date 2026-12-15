//! Menu-bar UI: an NSStatusItem whose menu is rebuilt from a model every time it
//! opens, plus small modal alerts. The app supplies the model and handles actions;
//! this module knows nothing about devices.

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSAlert, NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate, NSControlStateValueOff, NSControlStateValueOn,
    NSMenu, NSMenuDelegate, NSMenuItem, NSStatusBar, NSStatusItem,
};
use objc2_foundation::{
    MainThreadMarker, NSAppleEventManager, NSDistributedNotificationCenter, NSNotification, NSObject, NSObjectProtocol,
    NSProcessInfo, NSString,
};

/// One menu row.
pub enum MenuEntry {
    /// Greyed-out label.
    Title(String),
    Separator,
    Item { title: String, tag: u32, checked: bool, enabled: bool },
    Submenu { title: String, entries: Vec<MenuEntry> },
}

impl MenuEntry {
    pub fn item(title: impl Into<String>, tag: u32) -> Self {
        MenuEntry::Item { title: title.into(), tag, checked: false, enabled: true }
    }
    pub fn check(title: impl Into<String>, tag: u32, checked: bool) -> Self {
        MenuEntry::Item { title: title.into(), tag, checked, enabled: true }
    }
}

pub struct MenuIvars {
    build: Box<dyn Fn() -> Vec<MenuEntry>>,
    on_action: Box<dyn Fn(u32)>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "OCMenuController"]
    #[ivars = MenuIvars]
    pub struct MenuController;

    unsafe impl NSObjectProtocol for MenuController {}

    unsafe impl NSMenuDelegate for MenuController {
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            menu.removeAllItems();
            let entries = (self.ivars().build)();
            self.fill(menu, &entries);
        }
    }

    impl MenuController {
        #[unsafe(method(menuAction:))]
        fn menu_action(&self, sender: &NSMenuItem) {
            (self.ivars().on_action)(sender.tag() as u32);
        }
    }
);

fn ns(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

impl MenuController {
    fn new_item(&self, title: &str, action: Option<Sel>) -> Retained<NSMenuItem> {
        unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(self.mtm()), &ns(title), action, &ns("")) }
    }

    fn fill(&self, menu: &NSMenu, entries: &[MenuEntry]) {
        let mtm = self.mtm();
        for e in entries {
            match e {
                MenuEntry::Title(t) => {
                    let it = self.new_item(t, None);
                    it.setEnabled(false);
                    menu.addItem(&it);
                }
                MenuEntry::Separator => menu.addItem(&NSMenuItem::separatorItem(mtm)),
                MenuEntry::Item { title, tag, checked, enabled } => {
                    let it = self.new_item(title, Some(sel!(menuAction:)));
                    let target: &AnyObject = self;
                    unsafe { it.setTarget(Some(target)) };
                    it.setTag(*tag as isize);
                    it.setState(if *checked { NSControlStateValueOn } else { NSControlStateValueOff });
                    it.setEnabled(*enabled);
                    menu.addItem(&it);
                }
                MenuEntry::Submenu { title, entries } => {
                    let it = self.new_item(title, None);
                    let sub = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns(title));
                    sub.setAutoenablesItems(false);
                    self.fill(&sub, entries);
                    it.setSubmenu(Some(&sub));
                    menu.addItem(&it);
                }
            }
        }
    }
}

/// The status-bar icon and its menu.
pub struct StatusMenu {
    mtm: MainThreadMarker,
    item: Retained<NSStatusItem>,
    _menu: Retained<NSMenu>,
    _controller: Retained<MenuController>,
}

impl StatusMenu {
    pub fn new(
        mtm: MainThreadMarker,
        build: impl Fn() -> Vec<MenuEntry> + 'static,
        on_action: impl Fn(u32) + 'static,
    ) -> Self {
        let controller = MenuController::alloc(mtm).set_ivars(MenuIvars { build: Box::new(build), on_action: Box::new(on_action) });
        let controller: Retained<MenuController> = unsafe { msg_send![super(controller), init] };
        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns("oneCursor"));
        menu.setAutoenablesItems(false);
        menu.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(-1.0); // NSVariableStatusItemLength
        item.setMenu(Some(&menu));
        let s = Self { mtm, item, _menu: menu, _controller: controller };
        s.set_status(crate::logo::Status::Idle, "oneCursor");
        s
    }

    /// The menu-bar icon: the oneCursor mark in the given state.
    pub fn set_status(&self, state: crate::logo::Status, tooltip: &str) {
        let Some(button) = self.item.button(self.mtm) else {
            return;
        };
        button.setImage(Some(&crate::logo::status_image(state)));
        button.setToolTip(Some(&ns(tooltip)));
    }
}

/// Distributed notification a second launch posts to ask the running copy to show itself.
const SHOW_NOTIFICATION: &str = "dev.onecursor.oneCursor.show";

pub struct AppIvars {
    on_launch: Box<dyn Fn(bool)>,
    on_open: Box<dyn Fn()>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "OCAppDelegate"]
    #[ivars = AppIvars]
    pub struct AppDelegate;

    unsafe impl NSObjectProtocol for AppDelegate {}

    unsafe impl NSApplicationDelegate for AppDelegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _n: &NSNotification) {
            (self.ivars().on_launch)(launched_at_login());
        }

        /// Finder / Spotlight / Dock "open" on the app while it is already running.
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn should_handle_reopen(&self, _app: &NSApplication, _visible: bool) -> bool {
            (self.ivars().on_open)();
            true
        }
    }

    impl AppDelegate {
        #[unsafe(method(showRequested:))]
        fn show_requested(&self, _n: &NSNotification) {
            (self.ivars().on_open)();
        }
    }
);

/// Run the app as a menu-bar accessory (no Dock icon) until `quit()`.
pub fn run_application(mtm: MainThreadMarker) {
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    app.run();
}

/// Like `run_application`, plus: `on_launch(at_login)` runs once the app has
/// finished launching, and `on_open` whenever the user opens the app again while it
/// is running (double-click in Finder, Spotlight, `open`), or a second copy calls
/// `ask_running_copy_to_show`.
pub fn run_application_with_open(mtm: MainThreadMarker, on_launch: impl Fn(bool) + 'static, on_open: impl Fn() + 'static) {
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let delegate = AppDelegate::alloc(mtm).set_ivars(AppIvars { on_launch: Box::new(on_launch), on_open: Box::new(on_open) });
    let delegate: Retained<AppDelegate> = unsafe { msg_send![super(delegate), init] };
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    // SAFETY: the delegate outlives the run loop (dropped after `run` returns) and
    // implements `showRequested:` taking one NSNotification.
    unsafe {
        NSDistributedNotificationCenter::defaultCenter().addObserver_selector_name_object(
            &delegate,
            sel!(showRequested:),
            Some(&ns(SHOW_NOTIFICATION)),
            None,
        );
    }
    app.run();
    drop(delegate); // the app holds its delegate weakly; keep it alive for the whole run
}

/// True when macOS started the app as a login item: the launch Apple event says so
/// ('lgit'), or — for login items that don't mark it — the Mac booted moments ago.
fn launched_at_login() -> bool {
    const KEY_AE_PROP_DATA: u32 = u32::from_be_bytes(*b"prdt");
    const LAUNCHED_AS_LOGIN_ITEM: u32 = u32::from_be_bytes(*b"lgit");
    let marked = NSAppleEventManager::sharedAppleEventManager().currentAppleEvent().is_some_and(|e| {
        let d: Option<Retained<objc2_foundation::NSAppleEventDescriptor>> =
            unsafe { msg_send![&*e, paramDescriptorForKeyword: KEY_AE_PROP_DATA] };
        d.is_some_and(|d| d.enumCodeValue() == LAUNCHED_AS_LOGIN_ITEM)
    });
    marked || (crate::login::state() != crate::login::LoginItem::Off && NSProcessInfo::processInfo().systemUptime() < 180.0)
}

/// Called by a second launch that is about to exit: the running copy shows its window.
pub fn ask_running_copy_to_show() {
    // SAFETY: a nil object and userInfo are allowed; the name is a valid NSString.
    unsafe {
        NSDistributedNotificationCenter::defaultCenter().postNotificationName_object_userInfo_deliverImmediately(
            &ns(SHOW_NOTIFICATION),
            None,
            None,
            true,
        );
    }
}

pub fn quit(mtm: MainThreadMarker) {
    NSApplication::sharedApplication(mtm).terminate(None);
}

/// Modal question; returns the index of the clicked button.
#[allow(deprecated)]
pub fn ask(mtm: MainThreadMarker, title: &str, message: &str, buttons: &[&str]) -> usize {
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&ns(title));
    alert.setInformativeText(&ns(message));
    for b in buttons {
        alert.addButtonWithTitle(&ns(b));
    }
    let r = alert.runModal();
    (r - 1000).max(0) as usize // NSAlertFirstButtonReturn = 1000
}

/// Modal question with a text field: the text, or `None` when cancelled.
#[allow(deprecated)]
pub fn prompt(mtm: MainThreadMarker, title: &str, message: &str, default: &str, ok: &str) -> Option<String> {
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&ns(title));
    alert.setInformativeText(&ns(message));
    alert.addButtonWithTitle(&ns(ok));
    alert.addButtonWithTitle(&ns("Cancel"));
    let field = objc2_app_kit::NSTextField::new(mtm);
    field.setFrame(objc2_foundation::NSRect::new(objc2_foundation::NSPoint::new(0.0, 0.0), objc2_foundation::NSSize::new(240.0, 24.0)));
    field.setStringValue(&ns(default));
    alert.setAccessoryView(Some(&field));
    alert.window().setInitialFirstResponder(Some(&field));
    let r = alert.runModal();
    (r == 1000).then(|| field.stringValue().to_string()).filter(|s| !s.trim().is_empty())
}

pub fn info(mtm: MainThreadMarker, title: &str, message: &str) {
    ask(mtm, title, message, &["OK"]);
}

// ───────────── Emoji ─────────────

/// Open the system's Emoji & Symbols viewer; what's picked is typed into the focused field.
pub fn character_palette(mtm: MainThreadMarker) {
    let app = NSApplication::sharedApplication(mtm);
    // SAFETY: standard NSApplication action; a nil sender is allowed.
    let _: () = unsafe { msg_send![&*app, orderFrontCharacterPalette: None::<&AnyObject>] };
}
