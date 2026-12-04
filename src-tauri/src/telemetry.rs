// SPDX-License-Identifier: MPL-2.0

//! GUI presentation adapter; journal and counting policy live in the native core.
use crate::state::ConnectionState;
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_notification::NotificationExt;
pub(crate) use tyut_keepalive_core::telemetry::{Journal, Kind, Shared, Snapshot};

pub(crate) fn init(app: &AppHandle) -> anyhow::Result<()> {
    let dir = app.path().app_data_dir()?.join("telemetry");
    app.manage(Mutex::new(Journal::open(dir)));
    Ok(())
}
pub(crate) fn snapshot(state: &Shared) -> Result<Snapshot, String> {
    Ok(state.lock().map_err(|_| "运行记录暂不可用".to_string())?.snapshot())
}
pub(crate) fn set_enabled(state: &Shared, enabled: bool) -> Result<bool, String> {
    state.lock().map_err(|_| "通知设置暂不可用".to_string())?.set_enabled(enabled)
}
pub(crate) fn credentials_changed(app: &AppHandle) {
    if let Some(state) = app.try_state::<Shared>() {
        if let Ok(mut journal) = state.lock() { journal.reset_observation(); }
    }
}
pub(crate) fn context_changed(app: &AppHandle, kind: Kind) {
    if let Some(shared) = app.try_state::<Shared>() {
        if let Ok(mut journal) = shared.lock() {
            journal.context_changed(kind);
        }
    }
}
pub(crate) fn on_state(app: &AppHandle, state: ConnectionState, observation: Option<bool>, authenticated: bool) {
    let Some(shared) = app.try_state::<Shared>() else { return; };
    let notification = if let Ok(mut journal) = shared.lock() {
        journal.state(state, observation, authenticated)
    } else { None };
    let _ = app.emit("telemetry-changed", ());
    if let Some(kind) = notification {
        let body = match kind {
            Kind::ConnectionLost => "检测到连接中断，后台将尝试恢复。",
            Kind::ConnectionRestored => "已重新检测到网络连接。",
            Kind::InvalidCredentials => "校园网密码错误，请更新凭据。",
            Kind::CredentialError => "系统凭据存储异常，请检查应用设置。",
            _ => return,
        };
        // Notification failure never interrupts keepalive, and no credential data is sent.
        if app.notification().builder().title(crate::APP_DISPLAY_NAME).body(body).show().is_err() {
            crate::log("系统通知发送失败");
        }
    }
}

