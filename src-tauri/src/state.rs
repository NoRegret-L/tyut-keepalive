// SPDX-License-Identifier: MPL-2.0
//! GUI client only: no credentials, journal, network or scheduler ownership.
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_notification::NotificationExt;
use tyut_keepalive_ipc as ipc;

pub(crate) async fn request(value: Value) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || ipc::call(value).map_err(|e| e.to_string()))
        .await.map_err(|_| "后台通信任务已退出".to_string())?
}
pub(crate) fn stopped_status() -> Value {
    json!({"state":"credential-error","account":"未读取","lastCheck":"","lastLogin":"",
        "message":"后台 CLI 未运行或不可用。请重新打开 GUI 或运行 CLI start。",
        "paused":false,"sleeping":false,"schedule":null})
}
fn stable(status: &Value) -> Value {
    let mut value = status.clone();
    if let Some(schedule) = value["schedule"].as_object_mut() { schedule.remove("remainingMs"); }
    value
}
fn notify(app: &AppHandle, kind: &str) {
    let body = match kind {
        "connection-lost" => "检测到连接中断，后台将尝试恢复。",
        "connection-restored" => "已重新检测到网络连接。",
        "invalid-credentials" => "校园网密码错误，请更新凭据。",
        "credential-error" => "系统凭据存储异常，请检查应用设置。",
        _ => return,
    };
    if app.notification().builder().title(crate::APP_DISPLAY_NAME).body(body).show().is_err() {
        crate::log("系统通知发送失败");
    }
}
fn migrate_legacy_autostart(app: &AppHandle) {
    use tauri_plugin_autostart::ManagerExt;
    let old = app.autolaunch();
    if old.is_enabled().unwrap_or(false) {
        // Only remove the old GUI entry after the CLI entry is confirmed.
        if ipc::call(json!({"command":"autostart-set","enabled":true})).ok() == Some(json!(true)) {
            if old.disable().is_err() { crate::log("旧 GUI 自启项迁移未完成，请检查系统设置"); }
        } else { crate::log("CLI 自启迁移失败，保留旧 GUI 自启项"); }
    }
}
pub(crate) fn start_client(app: AppHandle) {
    if ipc::bundled_cli().and_then(|path| ipc::ensure_running(&path)).is_ok() {
        migrate_legacy_autostart(&app);
    } else { crate::log("CLI 启动失败"); }
    std::thread::spawn(move || {
        let mut previous: Option<Value> = None;
        let mut last_epoch = String::new();
        let mut last_notification = 0;
        loop {
            let status = ipc::status().unwrap_or_else(|_| stopped_status());
            let epoch = status["serviceEpoch"].as_str().unwrap_or("");
            let seq = status["notificationSeq"].as_u64().unwrap_or(0);
            if !epoch.is_empty() && epoch == last_epoch && seq > last_notification {
                if let Some(kind) = status["notification"].as_str() { notify(&app, kind); }
            }
            last_epoch = epoch.to_string();
            last_notification = seq;
            let current = stable(&status);
            if previous.as_ref() != Some(&current) {
                let _ = app.emit("status", status.clone());
                let _ = app.emit("telemetry-changed", ());
                crate::tray::update(&app, &status);
                previous = Some(current);
            }
            // Poll only the small status snapshot, never spawn a process for refresh.
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    });
}
pub(crate) async fn quit(app: AppHandle) -> Result<(), String> {
    request(json!({"command":"shutdown"})).await?;
    app.exit(0);
    Ok(())
}
