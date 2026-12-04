// SPDX-License-Identifier: MPL-2.0
//! Shared native Rust campus network core. No GUI or Tauri runtime.
pub mod core;
pub mod wall_clock;
pub mod state;
pub mod telemetry;
pub mod ownership;
pub use core::{config, dns};
pub const TEST_BUILD: bool = cfg!(feature = "test-build");
pub const APP_IDENTIFIER: &str = if TEST_BUILD {
    "com.tyut.keepalive.test"
} else {
    "com.tyut.keepalive"
};
pub const APP_DISPLAY_NAME: &str = if TEST_BUILD {
    "TYUT Keepalive Test"
} else {
    "TYUT Keepalive"
};

pub const PORTAL_URL: &str = "http://219.226.127.250";
pub const LOGIN_HOST: &str = "https://drcom.tyut.edu.cn:804";
pub const LOGIN_DOMAIN: &str = "drcom.tyut.edu.cn";
pub const TARGET: &str = "223.5.5.5";
pub const REFERER_URL: &str = "https://drcom.tyut.edu.cn:804/eportal/portal/index";
pub const USER_AGENT_VALUE: &str = "Mozilla/5.0 Chrome/146.0.0.0 Edg/146.0.0.0";
pub const LOGIN_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/146.0.0.0 Safari/537.36 Edg/146.0.0.0";

pub fn log(message: impl AsRef<str>) {
    eprintln!(
        "[{}] {}",
        wall_clock::local_datetime(&jiff::Zoned::now()),
        message.as_ref()
    );
}

