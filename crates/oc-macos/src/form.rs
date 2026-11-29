//! A small declarative settings window. The app describes the window as data
//! (`FormRow`s, like the menu model) and receives `(tag, value)` for every change;
//! this module only renders native AppKit controls and reports user input.
//!
//! Values reported: pop-up → selected index, segmented → selected segment,
//! slider → value, checkbox → 1/0, button → 0.

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{define_class, msg_send, sel, ClassType, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSButton, NSColor, NSControlStateValueOff, NSControlStateValueOn, NSFont,
    NSLayoutAttribute, NSPopUpButton, NSSegmentSwitchTracking, NSSegmentedControl, NSSlider, NSStackView, NSTextField,
    NSUserInterfaceLayoutOrientation, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{MainThreadMarker, NSArray, NSEdgeInsets, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};

pub enum Control {
    Label { text: String, bold: bool },
    Popup { items: Vec<String>, selected: usize, tag: u32 },
    Segmented { labels: Vec<String>, selected: usize, tag: u32 },
    Check { title: String, on: bool, tag: u32 },
    /// Snaps to `ticks` evenly spaced values between min and max.
    Slider { min: f64, max: f64, value: f64, ticks: usize, tag: u32 },
    Button { title: String, tag: u32 },
}

pub enum FormRow {
    Heading(String),
    /// Small secondary text.
    Note(String),
    /// Controls laid out horizontally.
    Row(Vec<Control>),
}

pub struct FormIvars {
    on_action: Box<dyn Fn(u32, f64)>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "OCFormController"]
    #[ivars = FormIvars]
    pub struct FormController;

    unsafe impl NSObjectProtocol for FormController {}

    impl FormController {
        #[unsafe(method(formAction:))]
        fn form_action(&self, sender: &AnyObject) {
            let is = |cls: &objc2::runtime::AnyClass| -> bool { unsafe { msg_send![sender, isKindOfClass: cls] } };
            let value: f64 = unsafe {
                if is(NSPopUpButton::class()) {
                    let i: isize = msg_send![sender, indexOfSelectedItem];
                    i as f64
                } else if is(NSSegmentedControl::class()) {
                    let i: isize = msg_send![sender, selectedSegment];
                    i as f64
                } else if is(NSSlider::class()) {
                    msg_send![sender, doubleValue]
                } else {
                    let s: isize = msg_send![sender, state];
                    s as f64
                }
            };
            let tag: isize = unsafe { msg_send![sender, tag] };
            (self.ivars().on_action)(tag as u32, value);
        }
    }
);

fn ns(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

pub struct FormWindow {
    mtm: MainThreadMarker,
    window: Retained<NSWindow>,
    controller: Retained<FormController>,
    placed: std::cell::Cell<bool>,
}

impl FormWindow {
    pub fn new(mtm: MainThreadMarker, title: &str, on_action: impl Fn(u32, f64) + 'static) -> Self {
        let controller = FormController::alloc(mtm).set_ivars(FormIvars { on_action: Box::new(on_action) });
        let controller: Retained<FormController> = unsafe { msg_send![super(controller), init] };
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(640.0, 400.0)),
                NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&ns(title));
        Self { mtm, window, controller, placed: std::cell::Cell::new(false) }
    }

    pub fn is_visible(&self) -> bool {
        self.window.isVisible()
    }

    /// Render `rows` and bring the window to the front.
    #[allow(deprecated)]
    pub fn show(&self, rows: &[FormRow]) {
        self.render(rows);
        if !self.placed.replace(true) {
            self.window.center();
        }
        NSApplication::sharedApplication(self.mtm).activateIgnoringOtherApps(true);
        self.window.makeKeyAndOrderFront(None);
    }

    /// Replace the window contents with `rows` (keeps the window where it is).
    pub fn render(&self, rows: &[FormRow]) {
        let mtm = self.mtm;
        let column = NSStackView::new(mtm);
        column.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
        column.setAlignment(NSLayoutAttribute::Leading);
        column.setSpacing(10.0);
        column.setEdgeInsets(NSEdgeInsets { top: 18.0, left: 22.0, bottom: 20.0, right: 22.0 });
        for row in rows {
            let view: Retained<NSView> = match row {
                FormRow::Heading(t) => {
                    let l = NSTextField::labelWithString(&ns(t), mtm);
                    l.setFont(Some(&NSFont::boldSystemFontOfSize(13.0)));
                    Retained::into_super(Retained::into_super(l))
                }
                FormRow::Note(t) => {
                    let l = NSTextField::labelWithString(&ns(t), mtm);
                    l.setTextColor(Some(&NSColor::secondaryLabelColor()));
                    l.setFont(Some(&NSFont::systemFontOfSize(11.0)));
                    Retained::into_super(Retained::into_super(l))
                }
                FormRow::Row(controls) => {
                    let line = NSStackView::new(mtm);
                    line.setOrientation(NSUserInterfaceLayoutOrientation::Horizontal);
                    line.setSpacing(10.0);
                    for c in controls {
                        line.addArrangedSubview(&self.control(c));
                    }
                    Retained::into_super(line)
                }
            };
            column.addArrangedSubview(&view);
        }
        self.window.setContentView(Some(&column));
        let size = column.fittingSize();
        self.window.setContentSize(size);
    }

    fn control(&self, c: &Control) -> Retained<NSView> {
        let mtm = self.mtm;
        let target: &AnyObject = &self.controller;
        let action: Sel = sel!(formAction:);
        unsafe {
            match c {
                Control::Label { text, bold } => {
                    let l = NSTextField::labelWithString(&ns(text), mtm);
                    if *bold {
                        l.setFont(Some(&NSFont::boldSystemFontOfSize(13.0)));
                    }
                    Retained::into_super(Retained::into_super(l))
                }
                Control::Popup { items, selected, tag } => {
                    let p = NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(mtm), NSRect::ZERO, false);
                    for it in items {
                        p.addItemWithTitle(&ns(it));
                    }
                    p.selectItemAtIndex(*selected as isize);
                    p.setTarget(Some(target));
                    p.setAction(Some(action));
                    p.setTag(*tag as isize);
                    Retained::into_super(Retained::into_super(Retained::into_super(p)))
                }
                Control::Segmented { labels, selected, tag } => {
                    let labels: Vec<Retained<NSString>> = labels.iter().map(|l| ns(l)).collect();
                    let s = NSSegmentedControl::segmentedControlWithLabels_trackingMode_target_action(
                        &NSArray::from_retained_slice(&labels),
                        NSSegmentSwitchTracking::SelectOne,
                        Some(target),
                        Some(action),
                        mtm,
                    );
                    s.setSelectedSegment(*selected as isize);
                    s.setTag(*tag as isize);
                    Retained::into_super(Retained::into_super(s))
                }
                Control::Check { title, on, tag } => {
                    let b = NSButton::checkboxWithTitle_target_action(&ns(title), Some(target), Some(action), mtm);
                    b.setState(if *on { NSControlStateValueOn } else { NSControlStateValueOff });
                    b.setTag(*tag as isize);
                    Retained::into_super(Retained::into_super(b))
                }
                Control::Slider { min, max, value, ticks, tag } => {
                    let s = NSSlider::sliderWithValue_minValue_maxValue_target_action(*value, *min, *max, Some(target), Some(action), mtm);
                    s.setNumberOfTickMarks(*ticks as isize);
                    s.setAllowsTickMarkValuesOnly(true);
                    s.setTag(*tag as isize);
                    Retained::into_super(Retained::into_super(s))
                }
                Control::Button { title, tag } => {
                    let b = NSButton::buttonWithTitle_target_action(&ns(title), Some(target), Some(action), mtm);
                    b.setTag(*tag as isize);
                    Retained::into_super(Retained::into_super(b))
                }
            }
        }
    }
}
