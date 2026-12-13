// SPDX-License-Identifier: MPL-2.0
use serde_json::{json, Value};
use tauri::{AppHandle, Manager};
use crate::state::request;

#[tauri::command]
pub(crate) async fn get_status() -> Result<Value, String> {
    Ok(request(json!({"command":"status"})).await.unwrap_or_else(|_| crate::state::stopped_status()))
}
#[tauri::command]
pub(crate) async fn get_dns_servers() -> Result<Value, String> { request(json!({"command":"dns-list"})).await }
#[tauri::command]
pub(crate) async fn get_telemetry() -> Result<Value, String> { request(json!({"command":"telemetry"})).await }
#[tauri::command]
pub(crate) async fn set_notifications(enabled: bool) -> Result<Value, String> {
    request(json!({"command":"notifications","enabled":enabled})).await
}
#[tauri::command]
pub(crate) async fn reconnect() -> Result<(), String> {
    request(json!({"command":"reconnect"})).await.map(|_| ())
}
#[tauri::command]
pub(crate) async fn set_paused(paused: bool) -> Result<(), String> {
    request(json!({"command":if paused {"pause"} else {"resume"}})).await.map(|_| ())
}
#[tauri::command]
pub(crate) async fn set_dns_servers(servers: Vec<String>) -> Result<(), String> {
    request(json!({"command":"dns-set","servers":servers})).await.map(|_| ())
}
#[tauri::command]
pub(crate) async fn reset_credentials() -> Result<(), String> {
    request(json!({"command":"clear"})).await.map(|_| ())
}
#[tauri::command]
pub(crate) async fn setup_credentials(account: String, password: String) -> Result<(), String> {
    request(json!({"command":"setup","account":account,"password":password})).await.map(|_| ())
}
#[tauri::command]
pub(crate) async fn set_autostart(enabled: bool) -> Result<Value, String> {
    request(json!({"command":"autostart-set","enabled":enabled})).await
}
#[tauri::command]
pub(crate) async fn is_autostart() -> Result<Value, String> {
    request(json!({"command":"autostart-status"})).await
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
