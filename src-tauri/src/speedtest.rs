// SPDX-License-Identifier: MPL-2.0
//! Manual HTTP latency and bounded download measurement against a domestic mirror.
//! No upload and no file writes: only response headers and up to 20 MB of streamed bytes.

use reqwest::header::RANGE;
use serde_json::{json, Value};
use std::{
    io::Read,
    time::{Duration, Instant},
};

const TARGET_HOST: &str = "mirrors.tuna.tsinghua.edu.cn";
const DOWNLOAD_URL: &str =
    "https://mirrors.tuna.tsinghua.edu.cn/archlinux/iso/latest/archlinux-x86_64.iso";
const PROBE_COUNT: usize = 3;
const MAX_DOWNLOAD_BYTES: usize = 20 * 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);

fn client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .connect_timeout(CONNECT_TIMEOUT)
        .user_agent(concat!("TYUT-Keepalive/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|error| format!("无法初始化测速客户端：{error}"))
}

fn median(samples: &mut [f64]) -> f64 {
    samples.sort_by(|a, b| a.total_cmp(b));
    samples[samples.len() / 2]
}

fn mb_per_second(bytes: usize, elapsed_secs: f64) -> Option<f64> {
    if bytes == 0 || !elapsed_secs.is_finite() || elapsed_secs <= 0.0 {
        return None;
    }
    Some(bytes as f64 / (1024.0 * 1024.0) / elapsed_secs)
}

fn measure_latency(client: &reqwest::blocking::Client) -> Result<f64, String> {
    let mut samples = Vec::with_capacity(PROBE_COUNT);
    let mut last_error = String::new();
    for _ in 0..PROBE_COUNT {
        let started = Instant::now();
        match client.get(DOWNLOAD_URL).header(RANGE, "bytes=0-0").send() {
            // Only read the response headers; dropping the body avoids downloading the ISO.
            Ok(response) if response.status().is_success() => {
                samples.push(started.elapsed().as_secs_f64() * 1000.0);
            }
            Ok(response) => {
                last_error = format!("目标返回 HTTP {}", response.status().as_u16());
            }
            Err(error) => last_error = error.to_string(),
        }
    }
    if samples.is_empty() {
        return Err(if last_error.is_empty() {
            "无法连接测速目标".to_string()
        } else {
            last_error
        });
    }
    Ok(median(&mut samples))
}

fn measure_download(client: &reqwest::blocking::Client) -> Result<f64, String> {
    let started = Instant::now();
    let mut response = client
        .get(DOWNLOAD_URL)
        .header(RANGE, format!("bytes=0-{}", MAX_DOWNLOAD_BYTES - 1))
        .send()
        .map_err(|error| error.to_string())?;
    if !response.status().is_success() {
        return Err(format!("目标返回 HTTP {}", response.status().as_u16()));
    }
    let mut buffer = [0u8; 64 * 1024];
    let mut received = 0usize;
    while received < MAX_DOWNLOAD_BYTES {
        let want = (MAX_DOWNLOAD_BYTES - received).min(buffer.len());
        let length = response
            .read(&mut buffer[..want])
            .map_err(|error| error.to_string())?;
        if length == 0 {
            break;
        }
        received += length;
    }
    let elapsed = started.elapsed().as_secs_f64();
    mb_per_second(received, elapsed).ok_or_else(|| "未读取到测速数据".to_string())
}

pub(crate) fn measure() -> Result<Value, String> {
    let client = client()?;
    let latency = measure_latency(&client);
    let download = measure_download(&client);
    Ok(json!({
        "target": TARGET_HOST,
        "latencyMs": latency.as_ref().ok().map(|value| (value * 10.0).round() / 10.0),
        "latencyError": latency.err(),
        "downloadMbPerSec": download.as_ref().ok().map(|value| (value * 100.0).round() / 100.0),
        "downloadError": download.err(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn median_uses_middle_of_successful_probes() {
        let mut values = [12.4, 3.2, 7.8];
        assert_eq!(median(&mut values), 7.8);
        assert_eq!(median(&mut [9.0]), 9.0);
    }

    #[test]
    fn download_speed_rejects_empty_or_zero_duration() {
        assert_eq!(mb_per_second(0, 1.0), None);
        assert_eq!(mb_per_second(1024, 0.0), None);
        assert_eq!(mb_per_second(1024 * 1024, 0.5), Some(2.0));
    }
}
