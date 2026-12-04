// SPDX-License-Identifier: MIT OR Apache-2.0
//! Native-only adaptation of the vendored power monitor error model.
//! Original license and upstream attribution: src-tauri/vendor/tauri-plugin-power-monitor.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("power monitoring is not supported on this platform")]
    UnsupportedPlatform,
    #[error("failed to query the system power state: {0}")]
    Query(String),
    #[error("failed to initialize the power event listeners: {0}")]
    ListenerInit(String),
}
impl Error {
    pub(crate) fn query<E: std::fmt::Display>(err: E) -> Self { Self::Query(err.to_string()) }
    pub(crate) fn listener<E: std::fmt::Display>(err: E) -> Self { Self::ListenerInit(err.to_string()) }
}
pub type Result<T> = std::result::Result<T, Error>;
