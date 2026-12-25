// SPDX-License-Identifier: MPL-2.0

mod commands;
mod speedtest;
mod state;
mod tray;
#[cfg(windows)]
mod update_policy;
mod updates;
pub(crate) use tyut_keepalive_ipc::{log, APP_IDENTIFIER, APP_DISPLAY_NAME, TEST_BUILD};
use tauri::Manager;

fn identity_matches(identifier: &str) -> bool {
    identifier == APP_IDENTIFIER
}

#[cfg(test)]
mod tests {
    #[test]
    fn build_identity_matches_only_its_own_namespace() {
        assert!(super::identity_matches(super::APP_IDENTIFIER));
        if super::TEST_BUILD {
            assert!(!super::identity_matches("com.tyut.keepalive"));
        } else {
            assert!(!super::identity_matches("com.tyut.keepalive.test"));
        }
    }
}

pub fn run() {
    let from_autostart = std::env::args().any(|arg| arg == "--from-autostart");
    // Fail closed before any plugin accesses local data or registers an instance.
    // A test feature must never run with the production Tauri identifier, or vice versa.
    let context = tauri::generate_context!();
    assert!(identity_matches(&context.config().identifier), "build identity/config mismatch");
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.show();
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_notification::init())
        .manage(updates::UpdateState::default());
    // Do not even register the updater in a test build, regardless of future
    // changes to a public key in the base configuration.
    let app = if TEST_BUILD { app } else {
        app.plugin(tauri_plugin_updater::Builder::new().build())
    };
    let app = if TEST_BUILD {
        app.plugin(tauri_plugin_autostart::Builder::new()
            .app_name(APP_DISPLAY_NAME)
            .args(["--from-autostart"])
            .build())
    } else {
        // Preserve the existing production autostart name and migration.
        app.plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec!["--from-autostart"]),
        ))
    };
    let app = app.invoke_handler(tauri::generate_handler![
            commands::get_status,
            commands::get_dns_servers,
            commands::set_dns_servers,
            commands::get_telemetry,
            commands::set_notifications,
            commands::reconnect,
            commands::set_paused,
            commands::reset_credentials,
            commands::setup_credentials,
            commands::set_autostart,
            commands::is_autostart,
            commands::quit,
            updates::update_enabled,
            updates::check_update,
            updates::install_update,
            commands::hide_window,
            commands::run_speed_test,
        ])
        .setup(move |app| {
            if tray::create_tray(app.handle()).is_err() {
                log("系统托盘初始化失败，请检查桌面环境兼容性");
            }
            state::start_client(app.handle().clone());
            if !from_autostart || !tray::is_tray_available() {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.show();
                }
            }
            Ok(())
        })
        .build(context)
        .expect("Tauri 应用构建失败");

    app.run(|app_handle, event| {
        if let tauri::RunEvent::WindowEvent {
            label,
            event: tauri::WindowEvent::CloseRequested { api, .. },
            ..
        } = event
        {
            api.prevent_close();
            if label == "main" {
                if let Some(window) = app_handle.get_webview_window(&label) {
                    if tray::is_tray_available() {
                        let _ = window.hide();
                    } else {
                        let _ = window.minimize();
                    }
                }
            }
        }
    });
}
