// SPDX-License-Identifier: MPL-2.0

import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { normalizeTheme, readTheme, saveTheme, describeState, addHistory, HISTORY_LIMIT, keepaliveControls, filterHistory, diagnosticReport, countdownFrame, nextTaskFrame, shouldTickSchedule, speedTestView, updateProperty } from "../dist/ui-state.js";

test("theme supports three modes and handles corrupt preferences", () => {
  for (const theme of ["system", "light", "dark"]) assert.equal(normalizeTheme(theme), theme);
  for (const value of [null, undefined, "unknown", "__proto__"]) assert.equal(normalizeTheme(value), "system");
  const values = new Map();
  const storage = { getItem: key => values.get(key), setItem: (key, value) => values.set(key, value) };
  assert.equal(readTheme(storage), "system");
  assert.equal(saveTheme(storage, "dark"), true);
  assert.equal(readTheme(storage), "dark");
  assert.equal(readTheme(null), "system");
  assert.equal(saveTheme(null, "light"), false);
});
test("every backend connection state has a localized presentation", () => {
  for (const state of ["initializing", "need-setup", "credential-error", "checking", "logging-in", "online", "offline", "invalid-credentials"]) {
    assert.notEqual(describeState(state)[0], "未知状态");
  }
  assert.equal(describeState("online")[1], "success");
  assert.equal(describeState("invalid-credentials")[1], "danger");
  assert.equal(describeState("__proto__")[0], "未知状态");
});
test("UI history records actual transitions, deduplicates and bounds memory", () => {
  const timestamp = "2026-11-26T00:00:00Z";
  const event = { state: "online", message: "网络正常", account: "never copy account" };
  const first = addHistory([], event, timestamp);
  assert.equal(first.length, 1);
  assert.equal(Object.hasOwn(first[0], "account"), false);
  assert.equal(addHistory(first, event, timestamp), first);
  let history = first;
  for (let i = 0; i <= HISTORY_LIMIT; i++) history = addHistory(history, { state: "offline", message: String(i) }, timestamp);
  assert.equal(history.length, HISTORY_LIMIT);
  assert.equal(history[0].message, String(HISTORY_LIMIT));
});

test("pause and sleep block reconnect, explicit password retry remains available", () => {
  assert.equal(keepaliveControls(null).reconnect, false);
  assert.equal(keepaliveControls({state:"online",paused:true}).reconnect, false);
  assert.equal(keepaliveControls({state:"online",sleeping:true}).reconnect, false);
  assert.equal(keepaliveControls({state:"invalid-credentials"}).reconnect, true);
  assert.equal(keepaliveControls({state:"credential-error"}).reconnect, false);
  assert.equal(keepaliveControls({state:"online"}).reconnect, true);
  assert.equal(keepaliveControls({state:"paused",paused:true}).paused, true);
  assert.notEqual(describeState("suspended")[0], "未知状态");
});

test("log filters intersect and reset returns all rows", () => {
  const entries = [
    {kind:"connection-lost",tone:"warning",label:"连接中断",receivedAt:"2026-11-27"},
    {kind:"connection-restored",tone:"success",label:"连接恢复",receivedAt:"2026-11-28"},
  ];
  assert.equal(filterHistory(entries,"all","all","").length,2);
  assert.equal(filterHistory(entries,"all","connection-lost","2026-11-27").length,1);
  assert.equal(filterHistory(entries,"success","connection-lost","").length,0);
  assert.equal(filterHistory(entries,"all","all","不存在").length,0);
});
test("diagnostic allowlist excludes credentials, addresses, raw messages and unknown event data", () => {
  const secret = "DO_NOT_LEAK_192.168.1.1";
  const time = "2026-11-27T14:24:00+08:00";
  const status = {state:"online",paused:false,sleeping:false,account:secret,password:secret,message:secret,lastCheck:"2026-11-27 14:24:00",lastLogin:secret};
  const telemetry = {daily:{date:"2026-11-27",authConfirmed:2,interruptions:1},observedOnlineSeconds:30,notificationsEnabled:false,persistenceOk:true,rows:[{time,kind:"connection-restored",message:secret},{time:secret,kind:"online"},{time,kind:secret}],path:secret};
  const report = diagnosticReport(status,telemetry,"0.4.0",time);
  assert.equal(JSON.stringify(report).includes(secret),false);
  assert.equal(report.status.lastLogin,null);
  assert.equal(report.status.state,"online");
  assert.equal(report.telemetry.events.length,1);
  assert.equal(report.telemetry.events[0].kind,"connection-restored");
  assert.equal(report.telemetry.authConfirmed,2);
  assert.equal(report.appVersion,"0.4.0");
});
test("diagnostic handles unavailable and malformed data and bounds report length", () => {
  const time = "2026-11-27T14:24:00Z";
  const empty = diagnosticReport(null,null,"not a version",time);
  assert.equal(empty.status,null);
  assert.equal(empty.telemetry,null);
  assert.equal(empty.appVersion,null);
  const report = diagnosticReport({state:"__proto__",paused:"true"}, {daily:{authConfirmed:-1},rows:Array.from({length:220},()=>({kind:"online",time}))},"0.4.0",time);
  assert.equal(report.status.state,null);
  assert.equal(report.status.paused,null);
  assert.equal(report.telemetry.authConfirmed,null);
  assert.equal(report.telemetry.events.length,200);
});

test("countdown derives progress from scheduler snapshot, never from retry guesses", () => {
  const schedule = { kind: "check", totalMs: 600000, remainingMs: 42000 };
  assert.equal(countdownFrame(schedule, "check", 1000).label, "00:41");
  assert.equal(countdownFrame(schedule, "check", 1000).fraction, 41000 / 600000);
  assert.equal(countdownFrame(schedule, "retry", 0).active, false);
  assert.equal(countdownFrame(schedule, "check", 100000).seconds, 0);
  assert.equal(countdownFrame(null, "check", 0).label, "—");
  assert.equal(countdownFrame({kind:"retry",totalMs:10000,remainingMs:10000},"retry",0).fraction,1);
  assert.equal(countdownFrame({kind:"retry",totalMs:0,remainingMs:0},"retry",0).active,false);
});

test("one next-task display reflects backend schedule and hides idle progress", () => {
  for (const kind of ["check", "retry", "login"]) {
    const frame = nextTaskFrame({kind, totalMs:10000, remainingMs:5000},1000);
    assert.equal(frame.kind, kind);
    assert.equal(frame.label,"00:04");
    assert.equal(frame.fraction,.4);
    assert.equal(frame.active,true);
    assert.equal(shouldTickSchedule(frame,true,"overview"),true);
    assert.equal(shouldTickSchedule(frame,false,"overview"),false);
    assert.equal(shouldTickSchedule(frame,true,"logs"),false);
    const expired = nextTaskFrame({kind,totalMs:10000,remainingMs:5000},10000);
    assert.equal(expired.hint,"等待后台执行");
    assert.equal(shouldTickSchedule(expired,true,"overview"),false);
  }
  for (const schedule of [null, {kind:"unknown"}, {kind:"check",totalMs:0,remainingMs:0}]) {
    const frame = nextTaskFrame(schedule,0);
    assert.equal(frame.kind,"idle");
    assert.equal(frame.active,false);
    assert.equal(shouldTickSchedule(frame,true,"overview"),false);
  }
});
test("unchanged UI properties do not trigger DOM writes", () => {
  let writes = 0, value = "在线";
  const el = {get textContent(){return value},set textContent(next){writes++;value=next}};
  assert.equal(updateProperty(el,"textContent","在线"),false);
  assert.equal(updateProperty(el,"textContent","离线"),true);
  assert.equal(updateProperty(el,"textContent","离线"),false);
  assert.equal(writes,1);
});

test("About page presents a normal update action without migration UI", () => {
  const main = readFileSync(new URL("../dist/main.js", import.meta.url), "utf8");
  const html = readFileSync(new URL("../dist/index.html", import.meta.url), "utf8");
  assert.match(main, /"发现新版 v" \+ pendingUpdate\.version/);
  assert.match(main, /"将通过 Scoop 更新到 v" \+ version/);
  assert.doesNotMatch(main, /migrationRequired|迁移/);
  assert.match(html, /id="installUpdate" class="primary" type="button" disabled>更新应用/);
  assert.doesNotMatch(html, /迁移/);
});

test("overview speed test exposes only latency and download without upload", () => {
  const main = readFileSync(new URL("../dist/main.js", import.meta.url), "utf8");
  const html = readFileSync(new URL("../dist/index.html", import.meta.url), "utf8");
  assert.match(html, /id="startSpeedTest"/);
  assert.match(html, /<dt>HTTP 时延<\/dt><dd id="speedLatency">/);
  assert.match(html, /<dt>下载速度<\/dt><dd id="speedDownload">/);
  assert.doesNotMatch(html, /上传速度|上行速度/);
  assert.match(main, /invoke\("run_speed_test"\)/);
  assert.doesNotMatch(main, /uploadMbPerSec|上传速度/);
});


test("speed test presents successful, partial and failed measurements", () => {
  const target = "mirror.example";
  const latencyMs = 0;
  const downloadMbPerSec = 2.125;
  assert.deepEqual(speedTestView({ target, latencyMs, downloadMbPerSec }), {
    target, latency: "0.0 ms", download: "2.13 MB/s", hint: "已完成测速",
  });
  assert.deepEqual(speedTestView({ target, latencyMs, downloadError: "下载超时" }), {
    target, latency: "0.0 ms", download: "—", hint: "部分测速失败：下载超时",
  });
  assert.deepEqual(speedTestView({ target, downloadMbPerSec, latencyError: "探测超时" }), {
    target, latency: "—", download: "2.13 MB/s", hint: "部分测速失败：探测超时",
  });
  assert.deepEqual(speedTestView({ target, latencyError: "探测超时", downloadError: "下载超时" }), {
    target, latency: "—", download: "—", hint: "测速失败：探测超时；下载超时",
  });
});
