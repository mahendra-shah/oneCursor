//! Menu-bar UI: an NSStatusItem whose menu is rebuilt from a model every time it
//! opens, plus small modal alerts. The app supplies the model and handles actions;
//! this module knows nothing about devices.

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSAlert, NSApplication, NSApplicationActivationPolicy, NSControlStateValueOff, NSControlStateValueOn, NSImage,
    NSMenu, NSMenuDelegate, NSMenuItem, NSStatusBar, NSStatusItem,
};
use objc2_foundation::{MainThreadMarker, NSObject, NSObjectProtocol, NSString};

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
        s.set_icon("cursorarrow.rays", "oneCursor");
        s
    }

    /// SF Symbol name for the status icon (falls back to a text glyph).
    pub fn set_icon(&self, symbol: &str, tooltip: &str) {
        let Some(button) = self.item.button(self.mtm) else { return };
        match NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns(symbol), Some(&ns(tooltip))) {
            Some(img) => {
                img.setTemplate(true);
                button.setImage(Some(&img));
            }
            None => button.setTitle(&ns("⌖")),
        }
        button.setToolTip(Some(&ns(tooltip)));
    }
}

/// Run the app as a menu-bar accessory (no Dock icon) until `quit()`.
pub fn run_application(mtm: MainThreadMarker) {
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    app.run();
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

pub fn info(mtm: MainThreadMarker, title: &str, message: &str) {
    ask(mtm, title, message, &["OK"]);
}
