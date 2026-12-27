// SPDX-License-Identifier: MPL-2.0
//! Manual HTTP timing and bounded download against a single mirror.

use reqwest::{header::RANGE, Client, Url};
use serde::Serialize;
use std::time::{Duration, Instant};

const DOWNLOAD_URL: &str =
    "https://mirrors.tuna.tsinghua.edu.cn/archlinux/iso/latest/archlinux-x86_64.iso";
const PROBE_COUNT: u32 = 3;
const BYTES_PER_MB: usize = 1_000_000;
const MAX_DOWNLOAD_BYTES: usize = 20 * BYTES_PER_MB;
const TEST_BUDGET: Duration = Duration::from_secs(20);
const PROBE_BUDGET: Duration = Duration::from_secs(8);

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SpeedTestResult {
    target: String,
    latency_ms: Option<f64>,
    latency_error: Option<String>,
    download_mb_per_sec: Option<f64>,
    download_error: Option<String>,
}

fn median(samples: &mut [f64]) -> Option<f64> {
    if samples.is_empty() {
        return None;
    }
    samples.sort_by(f64::total_cmp);
    let upper = samples.len() / 2;
    let lower = (samples.len() - 1) / 2;
    Some((samples[lower] + samples[upper]) / 2.0)
}

fn mb_per_second(bytes: usize, elapsed: Duration) -> Option<f64> {
    (bytes > 0 && !elapsed.is_zero())
        .then(|| bytes as f64 / BYTES_PER_MB as f64 / elapsed.as_secs_f64())
}

fn remaining(deadline: Instant) -> Result<Duration, String> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|duration| !duration.is_zero())
        .ok_or_else(|| "测速超时".into())
}

async fn measure_latency(client: &Client, url: &Url, deadline: Instant) -> Result<f64, String> {
    let mut samples = Vec::with_capacity(PROBE_COUNT as usize);
    let mut last_error = "测速超时".to_string();
    for probes_left in (1..=PROBE_COUNT).rev() {
        // Share the remaining probe time among the remaining attempts.
        let Ok(budget) = remaining(deadline) else { break };
        let started = Instant::now();
        match client
            .get(url.clone())
            .header(RANGE, "bytes=0-0")
            .timeout(budget / probes_left)
            .send()
            .await
        {
            Ok(response) if response.status().is_success() => {
                samples.push(started.elapsed().as_secs_f64() * 1000.0);
            }
            Ok(response) => last_error = format!("目标返回 HTTP {}", response.status().as_u16()),
            Err(error) => last_error = error.to_string(),
        }
    }
    median(&mut samples).ok_or(last_error)
}

async fn download_bytes(
    client: &Client,
    url: &Url,
    limit: usize,
    deadline: Instant,
) -> Result<usize, String> {
    let mut response = client
        .get(url.clone())
        .header(RANGE, format!("bytes=0-{}", limit - 1))
        .timeout(remaining(deadline)?)
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if !response.status().is_success() {
        return Err(format!("目标返回 HTTP {}", response.status().as_u16()));
    }

    let mut received = 0;
    while received < limit {
        let Some(chunk) = response.chunk().await.map_err(|error| error.to_string())? else {
            break;
        };
        received += chunk.len().min(limit - received);
    }
    Ok(received)
}

async fn measure_target(client: &Client, url: &Url, started: Instant) -> SpeedTestResult {
    // Reserve download time when every probe fails. Download gets all unused time.
    let latency = measure_latency(client, url, started + PROBE_BUDGET).await;
    let download_started = Instant::now();
    let download = download_bytes(client, url, MAX_DOWNLOAD_BYTES, started + TEST_BUDGET)
        .await
        .and_then(|bytes| {
            mb_per_second(bytes, download_started.elapsed())
                .ok_or_else(|| "未读取到测速数据".to_string())
        });
    SpeedTestResult {
        target: url.host_str().unwrap_or_default().into(),
        latency_ms: latency.as_ref().ok().copied(),
        latency_error: latency.err(),
        download_mb_per_sec: download.as_ref().ok().copied(),
        download_error: download.err(),
    }
}

pub(crate) async fn measure() -> Result<SpeedTestResult, String> {
    let started = Instant::now();
    let url = Url::parse(DOWNLOAD_URL).map_err(|error| error.to_string())?;
    let client = Client::builder()
        .user_agent(concat!("TYUT-Keepalive/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|error| format!("无法初始化测速客户端：{error}"))?;
    Ok(measure_target(&client, &url, started).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
    };

    fn fixture(responses: Vec<(String, &'static str)>) -> (Url, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        listener.set_nonblocking(true).unwrap();
        let server = thread::spawn(move || {
            for (range, response) in responses {
                let deadline = Instant::now() + TEST_BUDGET;
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(error)
                            if error.kind() == std::io::ErrorKind::WouldBlock
                                && Instant::now() < deadline =>
                        {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => panic!("fixture accept: {error}"),
                    }
                };
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(TEST_BUDGET)).unwrap();
                stream.set_write_timeout(Some(TEST_BUDGET)).unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut line = String::new();
                let mut found = false;
                loop {
                    line.clear();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                    found |= line.trim_end().eq_ignore_ascii_case(&format!("range: {range}"));
                }
                assert!(found, "missing expected Range: {range}");
                stream.write_all(response.as_bytes()).unwrap();
            }
        });
        (url, server)
    }

    #[test]
    fn median_handles_zero_one_two_and_three_successes() {
        assert_eq!(median(&mut []), None);
        assert_eq!(median(&mut [9.0]), Some(9.0));
        assert_eq!(median(&mut [11.0, 3.0]), Some(7.0));
        assert_eq!(median(&mut [12.4, 3.2, 7.8]), Some(7.8));
    }

    #[test]
    fn speed_uses_decimal_mb_and_rejects_empty_measurements() {
        assert_eq!(mb_per_second(0, Duration::from_secs(1)), None);
        assert_eq!(mb_per_second(1, Duration::ZERO), None);
        assert_eq!(mb_per_second(1_000_000, Duration::from_millis(500)), Some(2.0));
    }

    #[test]
    fn download_honors_limit_when_server_ignores_range() {
        let (url, server) = fixture(vec![(
            "bytes=0-2".into(),
            "HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\n12345678",
        )]);
        let client = Client::builder().no_proxy().build().unwrap();
        let bytes = tauri::async_runtime::block_on(download_bytes(
            &client, &url, 3, Instant::now() + TEST_BUDGET,
        ));
        assert_eq!(bytes, Ok(3));
        server.join().unwrap();
    }

    #[test]
    fn expired_deadline_does_not_attempt_download() {
        let client = Client::builder().no_proxy().build().unwrap();
        let url = Url::parse("http://127.0.0.1:1").unwrap();
        let result = tauri::async_runtime::block_on(download_bytes(&client, &url, 3, Instant::now()));
        assert_eq!(result, Err("测速超时".into()));
    }

    #[test]
    fn measurement_preserves_either_success_and_reports_total_failure() {
        const OK: &str = "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/8\r\nContent-Length: 1\r\nConnection: close\r\n\r\na";
        const DOWN: &str = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let client = Client::builder().no_proxy().build().unwrap();
        const BODY: &str = "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-7/8\r\nContent-Length: 8\r\nConnection: close\r\n\r\n12345678";
        for (probes, reply, has_latency, has_download) in [
            ([DOWN, OK, OK], DOWN, true, false),
            ([DOWN; 3], BODY, false, true),
            ([DOWN; 3], DOWN, false, false),
        ] {
            let mut responses: Vec<_> = probes
                .into_iter()
                .map(|reply| ("bytes=0-0".into(), reply))
                .collect();
            responses.push((format!("bytes=0-{}", MAX_DOWNLOAD_BYTES - 1), reply));
            let (url, server) = fixture(responses);
            let result = tauri::async_runtime::block_on(measure_target(&client, &url, Instant::now()));
            assert_eq!(result.latency_ms.is_some(), has_latency);
            assert_eq!(result.latency_error.is_some(), !has_latency);
            assert_eq!(result.download_mb_per_sec.is_some(), has_download);
            assert_eq!(
                result.download_error.as_deref(),
                (!has_download).then_some("目标返回 HTTP 503"),
            );
            server.join().unwrap();
        }
    }
}
