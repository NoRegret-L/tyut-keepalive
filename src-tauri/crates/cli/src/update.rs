// SPDX-License-Identifier: MPL-2.0
//! Verify signed standalone archives and Scoop manifests with the same
//! compiled-in Minisign public key used by the GUI updater.
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use minisign_verify::{PublicKey, Signature};
use semver::Version;
use serde_json::Value;
use std::{fs::File, io::Read, path::Path};

fn verify_signed_file(
    file: &Path,
    sig_path: &Path,
    expected_name: &str,
    expected_version: Option<&str>,
    allow_equal: bool,
) -> Result<String> {
    ensure!(
        file.file_name().and_then(|name| name.to_str()) == Some(expected_name),
        "归档文件名不符合预期"
    );
    let config: Value =
        serde_json::from_str(include_str!("../../../tauri.conf.json"))?;
    let key_raw = STANDARD.decode(
        config["plugins"]["updater"]["pubkey"]
            .as_str()
            .context("公钥缺失")?,
    )?;
    let key = PublicKey::decode(std::str::from_utf8(&key_raw)?)?;
    let mut encoded = String::new();
    File::open(sig_path)?
        .take(16 * 1024 + 1)
        .read_to_string(&mut encoded)?;
    ensure!(encoded.len() <= 16 * 1024, "签名文件过大");
    let raw = STANDARD.decode(encoded.trim())?;
    let signature_text = std::str::from_utf8(&raw)?;
    let signature = Signature::decode(signature_text)?;
    let mut verifier = key.verify_stream(&signature)?;
    let mut input = File::open(file)?;
    let mut buffer = [0u8; 65536];
    loop {
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        verifier.update(&buffer[..n]);
    }
    verifier.finalize()?;
    let comment = signature_text
        .lines()
        .find_map(|line| line.strip_prefix("trusted comment: "))
        .context("签名缺少可信注释")?;
    let versions = comment
        .split('\t')
        .filter_map(|field| field.strip_prefix("version:"))
        .collect::<Vec<_>>();
    ensure!(versions.len() == 1, "缺少唯一的签名版本");
    let version = Version::parse(versions[0])?;
    let current = Version::parse(env!("CARGO_PKG_VERSION"))?;
    if allow_equal {
        ensure!(version >= current, "拒绝降级");
    } else {
        ensure!(version > current, "拒绝降级或同版本更新");
    }
    if let Some(expected) = expected_version {
        ensure!(version == Version::parse(expected)?, "签名版本与发布清单不匹配");
    }
    ensure!(
        comment
            .split('\t')
            .any(|field| field.strip_prefix("file:") == Some(expected_name)),
        "签名未绑定正确文件名"
    );
    Ok(version.to_string())
}

pub fn verify(archive: &Path, sig_path: &Path) -> Result<String> {
    ensure!(!cfg!(feature = "test-build"), "测试版禁止正式更新");
    let config: Value =
        serde_json::from_str(include_str!("../../../tauri.conf.json"))?;
    let key_raw = STANDARD.decode(
        config["plugins"]["updater"]["pubkey"]
            .as_str()
            .context("公钥缺失")?,
    )?;
    let key = PublicKey::decode(std::str::from_utf8(&key_raw)?)?;
    let mut encoded = String::new();
    File::open(sig_path)?
        .take(16 * 1024 + 1)
        .read_to_string(&mut encoded)?;
    ensure!(encoded.len() <= 16 * 1024, "签名文件过大");
    let raw = STANDARD.decode(encoded.trim())?;
    let signature_text = std::str::from_utf8(&raw)?;
    let signature = Signature::decode(signature_text)?;
    let mut verifier = key.verify_stream(&signature)?;
    let mut input = File::open(archive)?;
    let mut buffer = [0u8; 65536];
    loop {
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        verifier.update(&buffer[..n]);
    }
    verifier.finalize()?;
    let comment = signature_text
        .lines()
        .find_map(|line| line.strip_prefix("trusted comment: "))
        .context("签名缺少可信注释")?;
    let versions = comment
        .split('\t')
        .filter_map(|field| field.strip_prefix("version:"))
        .collect::<Vec<_>>();
    ensure!(versions.len() == 1, "缺少唯一的签名版本");
    let version = Version::parse(versions[0])?;
    ensure!(
        version > Version::parse(env!("CARGO_PKG_VERSION"))?,
        "拒绝降级或同版本更新"
    );
    let platform = if cfg!(windows) {
        "windows-x64.zip"
    } else if cfg!(target_os = "macos") {
        "macos-universal.tar.gz"
    } else {
        "linux-x64.tar.gz"
    };
    let expected = format!("TYUT-Keepalive-CLI-v{version}-{platform}");
    ensure!(
        archive.file_name().and_then(|name| name.to_str()) == Some(expected.as_str()),
        "归档平台或版本不匹配"
    );
    ensure!(
        comment
            .split('\t')
            .any(|field| field.strip_prefix("file:") == Some(expected.as_str())),
        "签名未绑定正确归档文件名"
    );
    Ok(version.to_string())
}

pub fn validate_scoop_manifest(manifest: &Value, expected_version: &str) -> Result<()> {
    let object = manifest.as_object().context("Scoop 清单必须是 JSON 对象")?;
    let allowed = ["version", "description", "homepage", "license", "url", "hash", "bin", "shortcuts", "notes"];
    ensure!(
        object.keys().all(|key| allowed.contains(&key.as_str())),
        "Scoop 清单包含未审核字段或安装脚本"
    );
    let version = Version::parse(
        manifest["version"]
            .as_str()
            .context("Scoop 清单缺少版本")?,
    )?;
    let current = Version::parse(env!("CARGO_PKG_VERSION"))?;
    ensure!(version >= current, "Scoop 清单拒绝降级");
    ensure!(
        version == Version::parse(expected_version)?,
        "Scoop 清单版本与请求不匹配"
    );
    let asset = format!("TYUT-Keepalive-GUI-v{version}-windows-x64.zip");
    let expected_url = format!(
        "https://github.com/NoRegret-L/tyut-keepalive/releases/download/v{version}/{asset}"
    );
    ensure!(
        manifest["url"].as_str() == Some(expected_url.as_str()),
        "Scoop 安装包地址不可信"
    );
    let hash = manifest["hash"].as_str().context("Scoop 清单缺少 SHA256")?;
    ensure!(
        hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "Scoop 清单 SHA256 格式无效"
    );
    ensure!(
        manifest["bin"].as_str() == Some("tyut-keepalive-cli.exe"),
        "Scoop CLI 入口不符合预期"
    );
    ensure!(
        manifest["shortcuts"][0][0].as_str() == Some("tyut-keepalive.exe")
            && manifest["shortcuts"][0][1].as_str() == Some("TYUT Keepalive"),
        "Scoop 快捷方式不符合预期"
    );
    Ok(())
}

pub fn verify_scoop_manifest(
    manifest_path: &Path,
    sig_path: &Path,
    expected_version: &str,
) -> Result<Value> {
    ensure!(!cfg!(feature = "test-build"), "测试版禁止正式更新");
    verify_signed_file(
        manifest_path,
        sig_path,
        "tyut-keepalive.json",
        Some(expected_version),
        true,
    )?;
    let manifest: Value = serde_json::from_reader(File::open(manifest_path)?)?;
    validate_scoop_manifest(&manifest, expected_version)?;
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoop_manifest_requires_exact_release_asset_and_sha256() {
        let version = env!("CARGO_PKG_VERSION");
        let manifest = serde_json::json!({
            "version": version,
            "url": format!(
                "https://github.com/NoRegret-L/tyut-keepalive/releases/download/v{version}/TYUT-Keepalive-GUI-v{version}-windows-x64.zip"
            ),
            "hash": "a".repeat(64),
            "bin": "tyut-keepalive-cli.exe",
            "shortcuts": [["tyut-keepalive.exe", "TYUT Keepalive"]]
        });
        assert!(validate_scoop_manifest(&manifest, version).is_ok());
        let mut bad = manifest.clone();
        bad["url"] = serde_json::json!("https://example.org/evil.zip");
        assert!(validate_scoop_manifest(&bad, version).is_err());
        let mut bad = manifest.clone();
        bad["hash"] = serde_json::json!("not-a-hash");
        assert!(validate_scoop_manifest(&bad, version).is_err());
        let mut bad = manifest.clone();
        bad["bin"] = serde_json::json!("evil.exe");
        assert!(validate_scoop_manifest(&bad, version).is_err());
        let mut bad = manifest.clone();
        bad["pre_install"] = serde_json::json!(["Write-Output 'not allowed'"]);
        assert!(validate_scoop_manifest(&bad, version).is_err());
    }
}
