// SPDX-License-Identifier: MPL-2.0
use serde_json::Value;
use tyut_keepalive_ipc::Command;
use tauri::{AppHandle, Manager};
use crate::state::request;

#[tauri::command]
pub(crate) async fn get_status() -> Result<Value, String> {
    Ok(request(Command::Status).await.unwrap_or_else(|_| crate::state::stopped_status()))
}
#[tauri::command]
pub(crate) async fn get_dns_servers() -> Result<Value, String> { request(Command::DnsList).await }
#[tauri::command]
pub(crate) async fn get_telemetry() -> Result<Value, String> { request(Command::Telemetry).await }
#[tauri::command]
pub(crate) async fn set_notifications(enabled: bool) -> Result<Value, String> {
    request(Command::Notifications { enabled }).await
}
#[tauri::command]
pub(crate) async fn reconnect() -> Result<(), String> {
    request(Command::Reconnect).await.map(|_| ())
}
#[tauri::command]
pub(crate) async fn set_paused(paused: bool) -> Result<(), String> {
    request(if paused { Command::Pause } else { Command::Resume }).await.map(|_| ())
}
#[tauri::command]
pub(crate) async fn set_dns_servers(servers: Vec<String>) -> Result<(), String> {
    request(Command::DnsSet { servers }).await.map(|_| ())
}
#[tauri::command]
pub(crate) async fn reset_credentials() -> Result<(), String> {
    request(Command::Clear).await.map(|_| ())
}
#[tauri::command]
pub(crate) async fn setup_credentials(account: String, password: String) -> Result<(), String> {
    request(Command::Setup { account, password }).await.map(|_| ())
}
#[tauri::command]
pub(crate) async fn set_autostart(enabled: bool) -> Result<Value, String> {
    request(Command::AutostartSet { enabled }).await
}
#[tauri::command]
pub(crate) async fn is_autostart() -> Result<Value, String> {
    request(Command::AutostartStatus).await
}
#[tauri::command]
pub(crate) async fn quit(app: AppHandle) -> Result<(), String> { crate::state::quit(app).await }
#[tauri::command]
pub(crate) fn hide_window(app: AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        if crate::tray::is_tray_available() { let _ = window.hide(); }
        else { let _ = window.minimize(); }
    }
}
#[tauri::command]
pub(crate) async fn run_speed_test() -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(crate::speedtest::measure)
        .await
        .map_err(|_| "测速任务已退出".to_string())?
}
