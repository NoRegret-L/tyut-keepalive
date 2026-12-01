// SPDX-License-Identifier: MPL-2.0
//! Network-to-signature integration test of the locked official updater.
//! Non-installable public test vectors from tauri-plugin-updater 2.14.1,
//! src/updater.rs offline_tests (Apache-2.0 OR MIT). No private key or Secret.
//! No valid payload is installed, no production app or update endpoint is started.
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::json;
use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    thread,
    time::{Duration, Instant},
};
use tauri_plugin_updater::{Error, UpdaterExt};

const KEY: &str = "untrusted comment: minisign public key: A49EF4746FA6E6D7\nRWTX5qZvdPSepDGWg2bz8n6ArQnBMwgQK1geVosorcbLzcunD+KJ+cYe";
const SIG: &str = "untrusted comment: signature from tauri secret key\nRUTX5qZvdPSepPF2zsjvP/L/TQtBLRnWRvaq+4omK1UEugtQp/USrGiI1v762sDy3id3aor7bRC9ETyeot6lMHHrWoZ5hjUM1Qc=\ntrusted comment: timestamp:1791649051\tfile:payload\tversion:2.0.0\nDDq2CLOEl5cQmC2eJRHlnZPVViOZsu1CjpPKQoei4A/XBfkDqGO0B+QMrcrHgEQ5qV3mne75tdFWhJpqUXh9AA==";
const OTHER_KEY: &str = "untrusted comment: minisign public key E7620F1842B4E81F\nRWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";
const LEGACY_SIG: &str = "untrusted comment: signature from minisign secret key\nRUQf6LRCGA9i559r3g7V1qNyJDApGip8MfqcadIgT9CuhV3EMhHoN1mGTkUidF/z7SrlQgXdy8ofjb7bNJJylDOocrCo8KLzZwo=\ntrusted comment: timestamp:1633700835\tfile:test\tprehashed\nwLMDjy9FLAuxZ3q4NlEvkgtyhrr0gtTu6KC4KBJdITbbOeAi1zBIYo0v4iTgt8jJpIidRJnp94ABQkJAgAooBQ==";
// Upper bound for test I/O only; no production timeout or retry changes.
const LIMIT: Duration = Duration::from_secs(10);

enum Expected {
    Valid,
    BadSignature,
    WrongVersion,
    MissingVersion,
    NoUpdate,
}

fn scenario(version: &str, key: &str, signature: &str, payload: &'static [u8], expected: Expected) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let item = json!({"url":format!("{origin}/package"),"signature":STANDARD.encode(signature)});
    let manifest = json!({
        "version":version,
        "platforms":{
            "windows-x86_64":item.clone(),
            "darwin-x86_64":item.clone(),
            "darwin-aarch64":item.clone(),
            "linux-x86_64":item
        }
    }).to_string().into_bytes();
    let count = if matches!(&expected, Expected::NoUpdate) { 1 } else { 2 };
    let server = thread::spawn(move || {
        for i in 0..count {
            let deadline = Instant::now() + LIMIT;
            let mut stream = loop {
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) => panic!("fixture accept: {e}"),
                }
            };
            // Accepted sockets may inherit the listener's nonblocking mode.
            // Normalize the stream before performing bounded blocking I/O.
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(LIMIT)).unwrap();
            stream.set_write_timeout(Some(LIMIT)).unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            let route = if i == 0 { "/latest.json" } else { "/package" };
            assert!(line.starts_with(&format!("GET {route} ")), "{line}");
            loop {
                line.clear();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" { break; }
            }
            drop(reader);
            let (kind, body) = if i == 0 {
                ("application/json", manifest.as_slice())
            } else {
                ("application/octet-stream", payload)
            };
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
            stream.write_all(body).unwrap();
        }
    });

    let mut context = tauri::test::mock_context(tauri::test::noop_assets());
    // The sole insecure endpoint is a loopback server in this test runtime.
    // Production config and policy are never modified.
    context.config_mut().plugins.0.insert("updater".into(), json!({
        "pubkey": STANDARD.encode(key),
        "endpoints": [format!("{origin}/latest.json")],
        "dangerousInsecureTransportProtocol": true,
        "requireSignedVersion": true,
        "allowDowngrades": false
    }));
    let app = tauri::test::mock_builder()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .build(context).unwrap();
    let updater = app.updater_builder().no_proxy().timeout(LIMIT).build().unwrap();
    tauri::async_runtime::block_on(async {
        let update = updater.check().await.unwrap();
        if matches!(&expected, Expected::NoUpdate) {
            assert!(update.is_none(), "downgrade or equal version offered");
            return;
        }
        let update = update.expect("new version not offered");
        assert_eq!(update.version, version);
        let result = update.download(|_, _| {}, || {}).await;
        match expected {
            Expected::Valid => {
                assert_eq!(result.unwrap(), payload);
                assert!(update.verify(payload).is_ok());
                // Exercise the install pre-verification guard with invalid bytes only.
                assert!(matches!(update.install(b"tampered"), Err(Error::Minisign(_))));
            }
            Expected::BadSignature => assert!(matches!(result, Err(Error::Minisign(_))), "bad signature not rejected: {result:?}"),
            Expected::WrongVersion => assert!(matches!(result, Err(Error::SignedVersionMismatch { .. })), "wrong signed version: {result:?}"),
            Expected::MissingVersion => assert!(matches!(result, Err(Error::MissingSignedVersion)), "missing signed version: {result:?}"),
            Expected::NoUpdate => unreachable!(),
        }
    });
    server.join().unwrap();
}

#[test]
fn signed_update_over_loopback_rejects_tamper_wrong_key_version_and_downgrade() {
    scenario("2.0.0", KEY, SIG, b"test", Expected::Valid);
    scenario("2.0.0", KEY, SIG, b"tampered", Expected::BadSignature);
    scenario("2.0.0", OTHER_KEY, SIG, b"test", Expected::BadSignature);
    scenario("3.0.0", KEY, SIG, b"test", Expected::WrongVersion);
    scenario("2.0.0", OTHER_KEY, LEGACY_SIG, b"test", Expected::MissingVersion);
    scenario("0.0.0", KEY, SIG, b"test", Expected::NoUpdate);
}
