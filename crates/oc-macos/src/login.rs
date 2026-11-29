//! "Open at login" via SMAppService (macOS 13+). macOS shows the item under
//! System Settings › General › Login Items, where the user can also turn it off.

use objc2_service_management::{SMAppService, SMAppServiceStatus};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginItem {
    On,
    Off,
    /// Registered, but the user must allow it in System Settings › Login Items.
    NeedsApproval,
}

pub fn state() -> LoginItem {
    match unsafe { SMAppService::mainAppService().status() } {
        SMAppServiceStatus::Enabled => LoginItem::On,
        SMAppServiceStatus::RequiresApproval => LoginItem::NeedsApproval,
        _ => LoginItem::Off,
    }
}

pub fn set(enabled: bool) -> Result<LoginItem, String> {
    let svc = unsafe { SMAppService::mainAppService() };
    let res = unsafe { if enabled { svc.registerAndReturnError() } else { svc.unregisterAndReturnError() } };
    res.map_err(|e| e.localizedDescription().to_string())?;
    Ok(state())
}
