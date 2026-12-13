// SPDX-License-Identifier: MPL-2.0
//! Verify signed standalone archives and Scoop manifests.
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use minisign_verify::{PublicKey, Signature};
use semver::Version;
use serde_json::Value;
use std::{fs::File, io::Read, path::Path};

struct VerifiedSignature {
    version: Version,
    trusted_comment: String,
}

fn verify_signature(file: &Path, sig_path: &Path) -> Result<VerifiedSignature> {
    let config: Value = serde_json::from_str(include_str!("../../../tauri.conf.json"))?;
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
        let length = input.read(&mut buffer)?;
        if length == 0 {
            break;
        }
        verifier.update(&buffer[..length]);
    }
    verifier.finalize()?;

    let trusted_comment = signature_text
        .lines()
        .find_map(|line| line.strip_prefix("trusted comment: "))
        .context("签名缺少可信注释")?
        .to_string();
    let versions = trusted_comment
        .split('\t')
        .filter_map(|field| field.strip_prefix("version:"))
        .collect::<Vec<_>>();
    ensure!(versions.len() == 1, "缺少唯一的签名版本");

    Ok(VerifiedSignature {
        version: Version::parse(versions[0])?,
        trusted_comment,
    })
}

#[cfg(windows)]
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
    let verified = verify_signature(file, sig_path)?;
    let current = Version::parse(env!("CARGO_PKG_VERSION"))?;
    if allow_equal {
        ensure!(verified.version >= current, "拒绝降级");
    } else {
        ensure!(verified.version > current, "拒绝降级或同版本更新");
    }
    if let Some(expected) = expected_version {
        ensure!(
            verified.version == Version::parse(expected)?,
            "签名版本与发布清单不匹配"
        );
    }
    ensure!(
        verified
            .trusted_comment
            .split('\t')
            .any(|field| field.strip_prefix("file:") == Some(expected_name)),
        "签名未绑定正确文件名"
    );
    Ok(verified.version.to_string())
}

pub fn verify(archive: &Path, sig_path: &Path) -> Result<String> {
    ensure!(!cfg!(feature = "test-build"), "测试版禁止正式更新");
    let verified = verify_signature(archive, sig_path)?;
    ensure!(
        verified.version > Version::parse(env!("CARGO_PKG_VERSION"))?,
        "拒绝降级或同版本更新"
    );

    let platform = if cfg!(windows) {
        "windows-x64.zip"
    } else if cfg!(target_os = "macos") {
        "macos-universal.tar.gz"
    } else {
        "linux-x64.tar.gz"
    };
    let expected = format!("TYUT-Keepalive-CLI-v{}-{platform}", verified.version);
    ensure!(
        archive.file_name().and_then(|name| name.to_str()) == Some(expected.as_str()),
        "归档平台或版本不匹配"
    );
    ensure!(
        verified
            .trusted_comment
            .split('\t')
            .any(|field| field.strip_prefix("file:") == Some(expected.as_str())),
        "签名未绑定正确归档文件名"
    );
    Ok(verified.version.to_string())
}

#[cfg(windows)]
pub fn verify_scoop_manifest(
    manifest_path: &Path,
    sig_path: &Path,
    expected_version: &str,
) -> Result<Value> {
    ensure!(
        !cfg!(feature = "test-build") || cfg!(feature = "scoop-e2e"),
        "测试版禁止正式更新"
    );
    verify_signed_file(
        manifest_path,
        sig_path,
        "tyut-keepalive.json",
        Some(expected_version),
        true,
    )?;
    let manifest: Value = serde_json::from_reader(File::open(manifest_path)?)?;
    crate::update_policy::validate_scoop_manifest(&manifest, Some(expected_version))
        .map_err(anyhow::Error::msg)?;
    Ok(manifest)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn rejects_tampered_scoop_manifest_signature_before_manifest_use() {
        let root = std::env::temp_dir().join(format!(
            "tyut-invalid-scoop-signature-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let manifest = root.join("tyut-keepalive.json");
        let signature = root.join("tyut-keepalive.json.sig");
        std::fs::write(&manifest, br#"{}"#).unwrap();
        std::fs::write(&signature, b"bm90IGEgc2lnbmF0dXJl").unwrap();

        let error = verify_scoop_manifest(&manifest, &signature, "0.9.3").unwrap_err();

        assert!(
            !format!("{error:#}").contains("Scoop 发布清单字段"),
            "the malformed signature must be rejected before manifest validation: {error:#}"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }
}

