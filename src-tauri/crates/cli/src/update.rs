// SPDX-License-Identifier: MPL-2.0
//! Verify signed standalone CLI packages and archives with the GUI trusted public key.
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use minisign_verify::{PublicKey, Signature};
use semver::Version;
use std::{fs::File, io::Read, path::Path};

pub fn verify(archive: &Path, sig_path: &Path) -> Result<String> {
    ensure!(!cfg!(feature = "test-build"), "测试版禁止正式更新");
    let config: serde_json::Value = serde_json::from_str(include_str!("../../../tauri.conf.json"))?;
    let key_raw = STANDARD.decode(config["plugins"]["updater"]["pubkey"].as_str().context("公钥缺失")?)?;
    let key = PublicKey::decode(std::str::from_utf8(&key_raw)?)?;
    let mut encoded = String::new();
    File::open(sig_path)?.take(16 * 1024 + 1).read_to_string(&mut encoded)?;
    ensure!(encoded.len() <= 16 * 1024, "签名文件过大");
    let raw = STANDARD.decode(encoded.trim())?;
    let signature_text = std::str::from_utf8(&raw)?;
    let signature = Signature::decode(signature_text)?;
    let mut verifier = key.verify_stream(&signature)?;
    let mut input = File::open(archive)?;
    let mut buffer = [0u8; 65536];
    loop {
        let n = input.read(&mut buffer)?;
        if n == 0 { break; }
        verifier.update(&buffer[..n]);
    }
    verifier.finalize()?;
    let comment = signature_text.lines().find_map(|line| line.strip_prefix("trusted comment: ")).context("签名缺少可信注释")?;
    let versions = comment.split('\t').filter_map(|field| field.strip_prefix("version:")).collect::<Vec<_>>();
    ensure!(versions.len() == 1, "缺少唯一的签名版本");
    let version = Version::parse(versions[0])?;
    ensure!(version > Version::parse(env!("CARGO_PKG_VERSION"))?, "拒绝降级或同版本更新");
    let platform = if cfg!(windows) { "windows" } else if cfg!(target_os = "macos") { "macos" } else { "linux" };
    let actual = archive.file_name().and_then(|n| n.to_str()).context("归档文件名无效")?;
    let expected = expected_archive_name(&version, platform, actual)?;
    ensure!(comment.split('\t').any(|field| field.strip_prefix("file:") == Some(expected.as_str())), "签名未绑定正确归档文件名");
    Ok(version.to_string())
}

fn expected_archive_name(version: &Version, platform: &str, actual: &str) -> Result<String> {
    let suffixes: &[&str] = match platform {
        "windows" => &["windows-x64.zip"],
        "macos" => &["macos-universal.tar.gz"],
        "linux" => &["linux-x64.tar.gz", "linux-x64.deb"],
        _ => &[],
    };
    let candidates = suffixes.iter()
        .map(|suffix| format!("TYUT-Keepalive-CLI-v{version}-{suffix}"))
        .collect::<Vec<_>>();
    ensure!(candidates.iter().any(|candidate| candidate.as_str() == actual), "归档平台或版本不匹配");
    Ok(actual.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_linux_deb_update() {
        let version = Version::new(0, 9, 0);
        assert_eq!(
            expected_archive_name(&version, "linux", "TYUT-Keepalive-CLI-v0.9.0-linux-x64.deb").unwrap(),
            "TYUT-Keepalive-CLI-v0.9.0-linux-x64.deb"
        );
    }

    #[test]
    fn keeps_linux_tarball_update_compatible() {
        let version = Version::new(0, 9, 0);
        assert!(expected_archive_name(&version, "linux", "TYUT-Keepalive-CLI-v0.9.0-linux-x64.tar.gz").is_ok());
    }

    #[test]
    fn rejects_wrong_linux_package_name() {
        let version = Version::new(0, 9, 0);
        assert!(expected_archive_name(&version, "linux", "TYUT-Keepalive-v0.9.0-linux-x64.deb").is_err());
    }

    #[test]
    fn keeps_windows_and_macos_archive_names_unchanged() {
        let version = Version::new(0, 9, 0);
        assert!(expected_archive_name(&version, "windows", "TYUT-Keepalive-CLI-v0.9.0-windows-x64.zip").is_ok());
        assert!(expected_archive_name(&version, "macos", "TYUT-Keepalive-CLI-v0.9.0-macos-universal.tar.gz").is_ok());
    }
}
