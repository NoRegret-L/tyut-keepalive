// SPDX-License-Identifier: MPL-2.0
// This binary is copied into a disposable CI checkout, never shipped.
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use std::{fs, path::Path, time::Duration};
use tauri::{Manager, AppHandle};
use tauri_plugin_updater::UpdaterExt;

const IDENTIFIER: &str = "com.tyut.keepalive.updater.rehearsal";
const FIRST: &str = "1.0.0";
const SECOND: &str = "1.0.1";
const SENTINEL: &str = "isolated-user-data-created-by-1.0.0";

fn evidence(name: &str, contents: &str) -> std::io::Result<()> {
    let dir = Path::new(env!("TYUT_REHEARSAL_EVIDENCE"));
    let temp = dir.join(format!("{name}.tmp"));
    fs::write(&temp, contents)?;
    fs::rename(temp, dir.join(name))
}

async fn exercise(app: AppHandle) -> Result<(), Box<dyn std::error::Error>> {
    if app.config().identifier != IDENTIFIER {
        return Err("unexpected application identity".into());
    }
    let version = app.package_info().version.to_string();
    let data = app.path().app_local_data_dir()?;
    fs::create_dir_all(&data)?;
    let sentinel = data.join("upgrade-sentinel.txt");
    let exe = std::env::current_exe()?;
    if version == SECOND {
        if fs::read_to_string(&sentinel)? != SENTINEL {
            return Err("old version data was not preserved".into());
        }
        // The result is emitted by the new, installed process, not the build script.
        let report = serde_json::json!({
            "version": version,
            "identifier": IDENTIFIER,
            "data_preserved": true,
            "data_path": data,
            "executable": exe,
        });
        evidence("new-version.json", &report.to_string())?;
        app.exit(0);
        return Ok(());
    }
    if version != FIRST || sentinel.exists() {
        return Err("expected pristine old-version installation".into());
    }
    fs::write(&sentinel, SENTINEL)?;
    let updater = app.updater_builder().no_proxy().timeout(Duration::from_secs(120)).build()?;
    let update = updater.check().await?.ok_or("no newer version offered")?;
    if update.version != SECOND || update.download_url.scheme() != "http"
        || update.download_url.host_str() != Some("127.0.0.1")
        || update.download_url.path() != "/payload" {
        return Err("unexpected rehearsal version or URL".into());
    }
    evidence("old-version.json", &serde_json::json!({
        "version": version, "identifier": IDENTIFIER, "data_path": data, "executable": exe
    }).to_string())?;
    // Exactly the official verification + native install operation used by production.
    update.download_and_install(|_, _| {}, || {}).await?;
    #[cfg(not(target_os = "windows"))]
    app.restart();
    #[cfg(target_os = "windows")]
    Ok(())
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                if let Err(err) = exercise(handle.clone()).await {
                    let _ = evidence("error.txt", &err.to_string());
                    handle.exit(1);
                }
            });
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("rehearsal runtime failed");
}
