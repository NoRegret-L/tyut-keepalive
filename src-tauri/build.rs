// SPDX-License-Identifier: MPL-2.0

fn main() {
    tauri_build::try_build(
        tauri_build::Attributes::new().app_manifest(
            tauri_build::AppManifest::new().commands(&[
                "get_status",
                "get_dns_servers",
                "set_dns_servers",
                "get_telemetry",
                "set_notifications",
                "reconnect",
                "set_paused",
                "reset_credentials",
                "setup_credentials",
                "set_autostart",
                "is_autostart",
                "quit",
                "hide_window",
                "update_enabled",
                "check_update",
                "install_update",
                "run_speed_test",
            ]),
        ),
    ).expect("Tauri security manifest generation failed");

    // Tauri mock runtime links TaskDialogIndirect from Common Controls v6.
    // Cargo integration tests do not inherit the main executable manifest.
    // https://github.com/tauri-apps/tauri/issues/13419
    // Scope linker arguments to test targets only (not shipping binaries).
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        let manifest = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap())
            .join("tests/windows-test.manifest");
        println!("cargo:rerun-if-changed={}", manifest.display());
        println!("cargo:rustc-link-arg-tests=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-tests=/MANIFESTINPUT:{}", manifest.display());
    }
}
