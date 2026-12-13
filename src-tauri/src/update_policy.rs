// SPDX-License-Identifier: MPL-2.0
//! Single-source validation policy for the signed Scoop release manifest.
//!
//! This module is compiled by both the GUI and native CLI. Keep its accepted
//! schema aligned with scripts/scoop_manifest.py.

use serde_json::Value;

const ALLOWED_FIELDS: [&str; 9] = [
    "version",
    "description",
    "homepage",
    "license",
    "url",
    "hash",
    "bin",
    "shortcuts",
    "notes",
];

fn stable_version(value: &str) -> Option<(u64, u64, u64)> {
    let mut parts = value.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() || value != format!("{major}.{minor}.{patch}") {
        return None;
    }
    Some((major, minor, patch))
}

/// Validate the complete official Scoop manifest.
///
/// The expected version is supplied by the signed trusted comment in the CLI;
/// the GUI omits it while checking the latest release.
pub fn validate_scoop_manifest(
    value: &Value,
    expected_version: Option<&str>,
) -> Result<String, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "Scoop 发布清单必须是 JSON 对象".to_string())?;
    if object.len() != ALLOWED_FIELDS.len()
        || !object.keys().all(|key| ALLOWED_FIELDS.contains(&key.as_str()))
    {
        return Err("Scoop 发布清单字段不完整或包含未审核字段".into());
    }

    for field in ["description", "homepage", "license", "notes"] {
        if value
            .get(field)
            .and_then(Value::as_str)
            .map_or(true, |text| text.trim().is_empty())
        {
            return Err(format!("Scoop 发布清单字段无效：{field}"));
        }
    }

    let version = value
        .get("version")
        .and_then(Value::as_str)
        .ok_or_else(|| "Scoop 清单缺少版本".to_string())?;
    let parsed = stable_version(version)
        .ok_or_else(|| "Scoop 发布版本格式无效".to_string())?;
    let current = stable_version(env!("CARGO_PKG_VERSION"))
        .ok_or_else(|| "当前应用版本格式无效".to_string())?;
    if parsed < current {
        return Err("Scoop 发布版本低于当前版本，已拒绝降级".into());
    }
    if let Some(expected) = expected_version {
        if stable_version(expected).is_none() || version != expected {
            return Err("Scoop 清单版本与签名版本不匹配".into());
        }
    }

    let asset = format!("TYUT-Keepalive-GUI-v{version}-windows-x64.zip");
    let expected_url = format!(
        "https://github.com/NoRegret-L/tyut-keepalive/releases/download/v{version}/{asset}"
    );
    let supplied_url = value.get("url").and_then(Value::as_str).unwrap_or("");
    let loopback_test_url = if cfg!(feature = "scoop-e2e-test") {
        supplied_url
            .strip_prefix("http://127.0.0.1:")
            .and_then(|rest| rest.split_once('/'))
            .is_some_and(|(port, path)| {
                port.parse::<u16>().is_ok_and(|value| value != 0)
                    && path == format!("archive/{asset}")
            })
    } else {
        false
    };
    if supplied_url != expected_url && !loopback_test_url {
        return Err("Scoop 安装包地址不可信".into());
    }

    let hash = value
        .get("hash")
        .and_then(Value::as_str)
        .ok_or_else(|| "Scoop 清单缺少 SHA256".to_string())?;
    if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("Scoop 清单 SHA256 格式无效".into());
    }
    if value.get("bin").and_then(Value::as_str) != Some("tyut-keepalive-cli.exe") {
        return Err("Scoop CLI 入口不符合预期".into());
    }
    let expected_shortcuts = serde_json::json!([["tyut-keepalive.exe", "TYUT Keepalive"]]);
    if value.get("shortcuts") != Some(&expected_shortcuts) {
        return Err("Scoop 快捷方式不符合预期".into());
    }

    Ok(version.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(version: &str) -> Value {
        serde_json::json!({
            "version": version,
            "description": "TYUT campus network keepalive GUI and native Rust CLI",
            "homepage": "https://github.com/NoRegret-L/tyut-keepalive",
            "license": "MPL-2.0",
            "url": format!(
                "https://github.com/NoRegret-L/tyut-keepalive/releases/download/v{version}/TYUT-Keepalive-GUI-v{version}-windows-x64.zip"
            ),
            "hash": "a".repeat(64),
            "bin": "tyut-keepalive-cli.exe",
            "shortcuts": [["tyut-keepalive.exe", "TYUT Keepalive"]],
            "notes": "Requires WebView2 on Windows."
        })
    }

    fn next_patch_version() -> String {
        let (major, minor, patch) = stable_version(env!("CARGO_PKG_VERSION")).unwrap();
        format!("{major}.{minor}.{}", patch + 1)
    }

    fn previous_version() -> Option<String> {
        let (major, minor, patch) = stable_version(env!("CARGO_PKG_VERSION")).unwrap();
        if patch > 0 {
            Some(format!("{major}.{minor}.{}", patch - 1))
        } else if minor > 0 {
            Some(format!("{major}.{}.{}", minor - 1, u64::MAX))
        } else if major > 0 {
            Some(format!("{}.{}.{}", major - 1, u64::MAX, u64::MAX))
        } else {
            None
        }
    }

    #[test]
    fn accepts_only_official_or_explicitly_enabled_loopback_archive_urls() {
        let current = env!("CARGO_PKG_VERSION");
        let mut local = manifest(current);
        local["url"] = serde_json::json!(format!(
            "http://127.0.0.1:18765/archive/TYUT-Keepalive-GUI-v{current}-windows-x64.zip"
        ));
        if cfg!(feature = "scoop-e2e-test") {
            assert!(validate_scoop_manifest(&local, None).is_ok());
            local["url"] = serde_json::json!(format!(
                "http://127.0.0.2:18765/archive/TYUT-Keepalive-GUI-v{current}-windows-x64.zip"
            ));
            assert!(validate_scoop_manifest(&local, None).is_err());
            local["url"] = serde_json::json!(format!(
                "http://127.0.0.1:18765/other/TYUT-Keepalive-GUI-v{current}-windows-x64.zip"
            ));
            assert!(validate_scoop_manifest(&local, None).is_err());
        } else {
            assert!(validate_scoop_manifest(&local, None).is_err());
        }
        assert!(validate_scoop_manifest(&manifest(current), None).is_ok());
    }

    #[test]
    fn accepts_current_and_newer_versions() {
        let current = env!("CARGO_PKG_VERSION");
        assert_eq!(
            validate_scoop_manifest(&manifest(current), None).unwrap(),
            current
        );
        assert!(validate_scoop_manifest(&manifest(&next_patch_version()), None).is_ok());
    }

    #[test]
    fn rejects_downgrades_and_signed_version_mismatches() {
        if let Some(previous) = previous_version() {
            assert!(validate_scoop_manifest(&manifest(&previous), None).is_err());
        }
        let next = next_patch_version();
        assert!(validate_scoop_manifest(&manifest(&next), Some(env!("CARGO_PKG_VERSION"))).is_err());
        assert!(validate_scoop_manifest(&manifest(&next), Some(&next)).is_ok());
    }

    #[test]
    fn rejects_untrusted_install_inputs() {
        let current = env!("CARGO_PKG_VERSION");
        let mut bad = manifest(current);
        bad["url"] = serde_json::json!("https://example.org/evil.zip");
        assert!(validate_scoop_manifest(&bad, None).is_err());

        let mut bad = manifest(current);
        bad["hash"] = serde_json::json!("not-a-hash");
        assert!(validate_scoop_manifest(&bad, None).is_err());

        let mut bad = manifest(current);
        bad["bin"] = serde_json::json!("evil.exe");
        assert!(validate_scoop_manifest(&bad, None).is_err());

        let mut bad = manifest(current);
        bad["shortcuts"] = serde_json::json!([["evil.exe", "TYUT Keepalive"]]);
        assert!(validate_scoop_manifest(&bad, None).is_err());

        let mut bad = manifest(current);
        bad["pre_install"] = serde_json::json!(["Remove-Item -Recurse $env:USERPROFILE"]);
        assert!(validate_scoop_manifest(&bad, None).is_err());
    }

    #[test]
    fn rejects_incomplete_and_noncanonical_versions() {
        let current = env!("CARGO_PKG_VERSION");
        let mut bad = manifest(current);
        bad.as_object_mut().unwrap().remove("notes");
        assert!(validate_scoop_manifest(&bad, None).is_err());

        let (major, minor, patch) = stable_version(current).unwrap();
        bad = manifest(&format!("0{major}.{minor}.{patch}"));
        assert!(validate_scoop_manifest(&bad, None).is_err());
    }
}
