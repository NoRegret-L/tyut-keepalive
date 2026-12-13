# Windows Scoop lifecycle E2E

The `.github/workflows/windows-scoop-lifecycle.yml` workflow exercises the shipped Windows GUI and Scoop package on a GitHub-hosted Windows runner.

## What it verifies

1. Builds the real MSI payload for the currently released version and installs that payload through an isolated Scoop root.
2. Drives the visible Tauri/WebView2 window with WebdriverIO and the external `tauri-driver`.
3. Enables Windows autostart in the GUI, discovers a signed update, and starts the real GUI update action.
4. Verifies that Scoop switches versions, the new GUI and Rust backend restart, autostart remains enabled, and the Scoop config bytes and official manifest URL are preserved.
5. Repeats the update with a correctly signed package whose GUI executable exits immediately. The update must fail its health check, reset Scoop to the previous version, restart the old GUI, and retain autostart and user configuration.

## Isolation and security

- Scoop, its config, update archives, manifests, and the HTTP server are confined to a temporary runner directory and loopback interface.
- A fresh Tauri signing key is generated for each run. It is never a repository secret and is never uploaded as an artifact.
- The `scoop-e2e-test` Cargo feature is opt-in. It redirects only the Windows Scoop manifest endpoints at compile time and permits only a signed archive URL of the form `http://127.0.0.1:<port>/archive/<expected-asset>`.
- Normal builds do not enable this feature; their official HTTPS endpoints and GitHub release URL validation remain unchanged.
- The test builds the actual MSI payload with updater artifact generation disabled. It does not publish a Release or touch the production signing key.
- WebDriver screenshots, logs, and a result summary are uploaded as a 14-day CI artifact. The temporary private key is excluded.

The workflow is path-filtered to Windows GUI, updater, packaging, and related CI changes. It does not add a test dependency to the shipped application.
