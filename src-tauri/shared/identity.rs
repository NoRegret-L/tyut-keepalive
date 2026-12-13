// SPDX-License-Identifier: MPL-2.0
//! Shared identity; no dependency between core and IPC.
const PRODUCTION_ID: &str = "com.tyut.keepalive";
const TEST_ID: &str = "com.tyut.keepalive.test";
const PRODUCTION_NAME: &str = "TYUT Keepalive";
const TEST_NAME: &str = "TYUT Keepalive Test";

pub const TEST_BUILD: bool = cfg!(feature = "test-build");
pub const APP_IDENTIFIER: &str = if TEST_BUILD { TEST_ID } else { PRODUCTION_ID };
pub const APP_DISPLAY_NAME: &str = if TEST_BUILD { TEST_NAME } else { PRODUCTION_NAME };

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identities_match_both_bundle_configs() {
        for (source, identifier, name) in [
            (include_str!("../tauri.conf.json"), PRODUCTION_ID, PRODUCTION_NAME),
            (include_str!("../tauri.test.conf.json"), TEST_ID, TEST_NAME),
        ] {
            let config: serde_json::Value = serde_json::from_str(source).unwrap();
            assert_eq!(config["identifier"].as_str(), Some(identifier));
            assert_eq!(config["productName"].as_str(), Some(name));
        }
        assert_ne!(PRODUCTION_ID, TEST_ID);
    }
}
