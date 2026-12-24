//! Screen readers (Narrator, NVDA, JAWS): the window's drawn controls and words as
//! UI Automation elements. A flat list under the window, in reading order, taken from
//! what was last painted (`window::seen`); text boxes are real controls and speak for
//! themselves. Everything runs on the window's thread.

#![allow(non_upper_case_globals)] // UI Automation's own names, in patterns

use crate::sheet::{HitKind, Role};
use crate::window::{self, Key, Seen};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, InvalidateRect};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, SAFEARRAY};
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayPutElement};
use windows::Win32::System::Variant::{VARIANT, VT_I4};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, OBJID_CLIENT};
use windows::core::{BOOL, BSTR, Error, HSTRING, IUnknown, Interface, Result, implement};

thread_local! {
    /// A screen reader has asked for this window.
    static ASKED: Cell<bool> = const { Cell::new(false) };
    static LAST: RefCell<Option<Rc<View>>> = const { RefCell::new(None) };
}

struct View {
    items: Vec<Seen>,
    scale: f32,
    focus: Option<usize>,
}

fn view() -> Rc<View> {
    if let Some(v) = LAST.with(|l| l.borrow().clone()) {
        return v;
    }
    let (mut items, scale, focus) = window::seen();
    let focus = focus.map(|i| items[i].key);
    // The real text boxes are found by Windows itself.
    items.retain(|s| !s.hit.as_ref().is_some_and(|h| h.role == Role::Text));
    let focus = focus.and_then(|k| items.iter().position(|s| s.key == k));
    let v = Rc::new(View { items, scale, focus });
    LAST.with(|l| *l.borrow_mut() = Some(v.clone()));
    v
}

/// Is anybody listening? (The words drawn are only collected then.)
pub(crate) fn listening() -> bool {
    ASKED.with(|a| a.get()) || unsafe { UiaClientsAreListening() }.as_bool()
}

pub(crate) fn get_object(h: HWND, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    if lp.0 as i32 != UiaRootObjectId {
        return None;
    }
    if !ASKED.with(|a| a.replace(true)) {
        LAST.with(|l| l.borrow_mut().take());
        unsafe {
            let _ = InvalidateRect(Some(h), None, false);
        }
    }
    Some(unsafe { UiaReturnRawElementProvider(h, wp, lp, &root(h)) })
}

fn root(h: HWND) -> IRawElementProviderSimple {
    Root { h }.into()
}

fn item(h: HWND, key: Key) -> IRawElementProviderSimple {
    Item { h, key }.into()
}

/// The window was painted again: tell listeners what is different.
pub(crate) fn repainted(h: HWND) {
    let before = LAST.with(|l| l.borrow_mut().take());
    let Some(before) = before else { return };
    let now = view();
    let same = before.items.len() == now.items.len() && before.items.iter().zip(&now.items).all(|(a, b)| a.key == b.key);
    unsafe {
        if !same {
            let mut id = [0i32; 1];
            let _ = UiaRaiseStructureChangedEvent(&root(h), StructureChangeType_ChildrenInvalidated, id.as_mut_ptr(), 0);
            return;
        }
        for (a, b) in before.items.iter().zip(&now.items) {
            let (ra, rb) = (a.hit.as_ref().map(|x| x.role), b.hit.as_ref().map(|x| x.role));
            match (ra, rb) {
                (Some(Role::Toggle(x)), Some(Role::Toggle(y))) if x != y => {
                    let _ = UiaRaiseAutomationPropertyChangedEvent(&item(h, b.key), UIA_ToggleToggleStatePropertyId, &VARIANT::from(i32::from(x)), &VARIANT::from(i32::from(y)));
                }
                (Some(Role::Choice(false)), Some(Role::Choice(true))) => {
                    let _ = UiaRaiseAutomationEvent(&item(h, b.key), UIA_SelectionItem_ElementSelectedEventId);
                }
                _ => {}
            }
            if a.text != b.text {
                let _ = UiaRaiseAutomationPropertyChangedEvent(&item(h, b.key), UIA_NamePropertyId, &VARIANT::from(BSTR::from(&a.text)), &VARIANT::from(BSTR::from(&b.text)));
            }
        }
    }
}

pub(crate) fn focus_changed(h: HWND) {
    if !listening() {
        return;
    }
    LAST.with(|l| l.borrow_mut().take());
    let v = view();
    if let Some(i) = v.focus {
        unsafe {
            let _ = UiaRaiseAutomationEvent(&item(h, v.items[i].key), UIA_AutomationFocusChangedEventId);
        }
    }
}

/// Say `text` now.
pub(crate) fn announce(h: HWND, text: &str) {
    if listening() {
        unsafe {
            let _ = UiaRaiseNotificationEvent(&root(h), NotificationKind_Other, NotificationProcessing_ImportantMostRecent, &BSTR::from(&*crate::gfx::brand(text)), &BSTR::from("oneCursor"));
        }
    }
}

pub(crate) fn gone(h: HWND) {
    LAST.with(|l| l.borrow_mut().take());
    if ASKED.with(|a| a.replace(false)) {
        unsafe {
            UiaReturnRawElementProvider(h, WPARAM(0), LPARAM(0), None);
        }
    }
}

/// What a text box is for.
pub(crate) fn name_edit(h: HWND, name: &str) {
    const PROPID_ACC_NAME: windows::core::GUID = windows::core::GUID::from_u128(0x608d3df8_8128_4aa7_a428_f55e49267291);
    unsafe {
        if let Ok(s) = CoCreateInstance::<_, IAccPropServices>(&CAccPropServices, None, CLSCTX_INPROC_SERVER) {
            let _ = s.SetHwndPropStr(h, OBJID_CLIENT.0 as u32, 0, PROPID_ACC_NAME, &HSTRING::from(name));
        }
    }
}

/// Nothing there: S_OK with a null result.
fn none<T>() -> Result<T> {
    Err(Error::empty())
}

fn ints(v: &[i32]) -> *mut SAFEARRAY {
    unsafe {
        let a = SafeArrayCreateVector(VT_I4, 0, v.len() as u32);
        for (i, x) in v.iter().enumerate() {
            let _ = SafeArrayPutElement(a, &(i as i32), x as *const i32 as _);
        }
        a
    }
}

fn origin(h: HWND) -> POINT {
    let mut p = POINT::default();
    unsafe {
        let _ = ClientToScreen(h, &mut p);
    }
    p
}

fn fragment(h: HWND, v: &View, i: Option<usize>) -> Result<IRawElementProviderFragment> {
    match i.and_then(|i| v.items.get(i)) {
        Some(s) => item(h, s.key).cast(),
        None => none(),
    }
}

#[implement(IRawElementProviderSimple, IRawElementProviderFragment, IRawElementProviderFragmentRoot)]
struct Root {
    h: HWND,
}

impl IRawElementProviderSimple_Impl for Root_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider | ProviderOptions_UseComThreading)
    }
    fn GetPatternProvider(&self, _: UIA_PATTERN_ID) -> Result<IUnknown> {
        none()
    }
    fn GetPropertyValue(&self, id: UIA_PROPERTY_ID) -> Result<VARIANT> {
        Ok(match id {
            UIA_NamePropertyId => VARIANT::from(BSTR::from(crate::gfx::APP_NAME)),
            UIA_ControlTypePropertyId => VARIANT::from(UIA_WindowControlTypeId.0),
            _ => VARIANT::default(),
        })
    }
    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        unsafe { UiaHostProviderFromHwnd(self.h) }
    }
}

impl IRawElementProviderFragment_Impl for Root_Impl {
    fn Navigate(&self, d: NavigateDirection) -> Result<IRawElementProviderFragment> {
        let v = view();
        match d {
            NavigateDirection_FirstChild => fragment(self.h, &v, Some(0)),
            NavigateDirection_LastChild => fragment(self.h, &v, v.items.len().checked_sub(1)),
            _ => none(),
        }
    }
    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }
    fn BoundingRectangle(&self) -> Result<UiaRect> {
        let (mut r, p) = (RECT::default(), origin(self.h));
        unsafe {
            let _ = GetClientRect(self.h, &mut r);
        }
        Ok(UiaRect { left: p.x as f64, top: p.y as f64, width: r.right as f64, height: r.bottom as f64 })
    }
    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }
    fn SetFocus(&self) -> Result<()> {
        Ok(())
    }
    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        root(self.h).cast()
    }
}

impl IRawElementProviderFragmentRoot_Impl for Root_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> Result<IRawElementProviderFragment> {
        let (v, p) = (view(), origin(self.h));
        let (x, y) = ((x as f32 - p.x as f32) / v.scale, (y as f32 - p.y as f32) / v.scale);
        fragment(self.h, &v, v.items.iter().position(|s| s.shown && s.r.contains(x, y)))
    }
    fn GetFocus(&self) -> Result<IRawElementProviderFragment> {
        let v = view();
        fragment(self.h, &v, v.focus)
    }
}

#[implement(IRawElementProviderSimple, IRawElementProviderFragment, IInvokeProvider, IToggleProvider, ISelectionItemProvider, IRangeValueProvider)]
struct Item {
    h: HWND,
    key: Key,
}

impl Item {
    fn at(&self) -> Option<(Rc<View>, usize)> {
        let v = view();
        let i = v.items.iter().position(|s| s.key == self.key)?;
        Some((v, i))
    }
    fn role(&self) -> Option<Role> {
        self.at().and_then(|(v, i)| v.items[i].hit.as_ref().map(|h| h.role))
    }
    /// (value, steps)
    fn slider(&self) -> (f64, f64) {
        match self.at().and_then(|(v, i)| v.items[i].hit.as_ref().map(|h| h.kind.clone())) {
            Some(HitKind::Slider { value, steps, .. }) => (value as f64, steps.saturating_sub(1) as f64),
            _ => (0.0, 0.0),
        }
    }
}

impl IRawElementProviderSimple_Impl for Item_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider | ProviderOptions_UseComThreading)
    }
    fn GetPatternProvider(&self, id: UIA_PATTERN_ID) -> Result<IUnknown> {
        let fits = match self.role() {
            Some(Role::Button | Role::List) => id == UIA_InvokePatternId,
            Some(Role::Toggle(_)) => id == UIA_TogglePatternId,
            Some(Role::Choice(_)) => id == UIA_SelectionItemPatternId,
            Some(Role::Slider) => id == UIA_RangeValuePatternId,
            _ => false,
        };
        if fits { item(self.h, self.key).cast() } else { none() }
    }
    fn GetPropertyValue(&self, id: UIA_PROPERTY_ID) -> Result<VARIANT> {
        let Some((v, i)) = self.at() else { return Ok(VARIANT::default()) };
        let s = &v.items[i];
        let role = s.hit.as_ref().map(|h| h.role);
        Ok(match id {
            UIA_NamePropertyId => VARIANT::from(BSTR::from(&s.text)),
            UIA_ControlTypePropertyId => VARIANT::from(
                match role {
                    Some(Role::Button) => UIA_ButtonControlTypeId,
                    Some(Role::Toggle(_)) => UIA_CheckBoxControlTypeId,
                    Some(Role::Choice(_)) => UIA_RadioButtonControlTypeId,
                    // It opens a menu of choices.
                    Some(Role::List) => UIA_ButtonControlTypeId,
                    Some(Role::Slider) => UIA_SliderControlTypeId,
                    Some(Role::Text) | None => UIA_TextControlTypeId,
                }
                .0,
            ),
            UIA_IsKeyboardFocusablePropertyId => VARIANT::from(role.is_some()),
            UIA_HasKeyboardFocusPropertyId => VARIANT::from(v.focus == Some(i)),
            UIA_IsEnabledPropertyId | UIA_IsControlElementPropertyId | UIA_IsContentElementPropertyId => VARIANT::from(true),
            UIA_IsOffscreenPropertyId => VARIANT::from(!s.shown),
            UIA_AutomationIdPropertyId => VARIANT::from(BSTR::from(format!("{:x}.{}", s.key.0, s.key.1))),
            _ => VARIANT::default(),
        })
    }
    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        none()
    }
}

impl IRawElementProviderFragment_Impl for Item_Impl {
    fn Navigate(&self, d: NavigateDirection) -> Result<IRawElementProviderFragment> {
        if d == NavigateDirection_Parent {
            return root(self.h).cast();
        }
        let Some((v, i)) = self.at() else { return none() };
        match d {
            NavigateDirection_NextSibling => fragment(self.h, &v, Some(i + 1)),
            NavigateDirection_PreviousSibling => fragment(self.h, &v, i.checked_sub(1)),
            _ => none(),
        }
    }
    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        Ok(ints(&[UiaAppendRuntimeId as i32, self.key.0 as i32, self.key.1 as i32]))
    }
    fn BoundingRectangle(&self) -> Result<UiaRect> {
        let Some((v, i)) = self.at() else { return Ok(UiaRect::default()) };
        let (r, p, k) = (v.items[i].r, origin(self.h), v.scale as f64);
        Ok(UiaRect { left: p.x as f64 + r.x as f64 * k, top: p.y as f64 + r.y as f64 * k, width: r.w as f64 * k, height: r.h as f64 * k })
    }
    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }
    fn SetFocus(&self) -> Result<()> {
        window::focus_key(self.key);
        Ok(())
    }
    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        root(self.h).cast()
    }
}

impl IInvokeProvider_Impl for Item_Impl {
    fn Invoke(&self) -> Result<()> {
        window::press_later(self.key);
        Ok(())
    }
}

impl IToggleProvider_Impl for Item_Impl {
    fn Toggle(&self) -> Result<()> {
        window::press_later(self.key);
        Ok(())
    }
    fn ToggleState(&self) -> Result<ToggleState> {
        Ok(if self.role() == Some(Role::Toggle(true)) { ToggleState_On } else { ToggleState_Off })
    }
}

impl ISelectionItemProvider_Impl for Item_Impl {
    fn Select(&self) -> Result<()> {
        window::press_later(self.key);
        Ok(())
    }
    fn AddToSelection(&self) -> Result<()> {
        self.Select()
    }
    fn RemoveFromSelection(&self) -> Result<()> {
        Ok(())
    }
    fn IsSelected(&self) -> Result<BOOL> {
        Ok((self.role() == Some(Role::Choice(true))).into())
    }
    fn SelectionContainer(&self) -> Result<IRawElementProviderSimple> {
        none()
    }
}

impl IRangeValueProvider_Impl for Item_Impl {
    fn SetValue(&self, v: f64) -> Result<()> {
        window::set_slider(self.key, v.round().max(0.0) as usize);
        Ok(())
    }
    fn Value(&self) -> Result<f64> {
        Ok(self.slider().0)
    }
    fn IsReadOnly(&self) -> Result<BOOL> {
        Ok(false.into())
    }
    fn Maximum(&self) -> Result<f64> {
        Ok(self.slider().1)
    }
    fn Minimum(&self) -> Result<f64> {
        Ok(0.0)
    }
    fn LargeChange(&self) -> Result<f64> {
        Ok(1.0)
    }
    fn SmallChange(&self) -> Result<f64> {
        Ok(1.0)
    }
}
