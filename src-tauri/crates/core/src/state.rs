// SPDX-License-Identifier: MPL-2.0

use anyhow::Result;
use serde::Serialize;
use std::{
    net::IpAddr,
    sync::{atomic::{AtomicBool, Ordering}, mpsc::{self, Receiver, RecvTimeoutError, Sender}, Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use std::path::PathBuf;
use crate::telemetry::Kind;
use crate::core::{cancel::Cancellation, config, credentials, dns, portal};

const WATCH_INTERVAL: Duration = Duration::from_secs(600);
const RETRY_INITIAL: Duration = Duration::from_secs(10);
const RETRY_MAX: Duration = Duration::from_secs(3600);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConnectionState {
    #[default]
    Initializing,
    NeedSetup,
    CredentialError,
    Checking,
    LoggingIn,
    Online,
    Offline,
    InvalidCredentials,
    Paused,
    Suspended,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub state: ConnectionState,
    pub account: String,
    pub last_check: String,
    pub last_login: String,
    pub message: String,
    pub paused: bool,
    pub sleeping: bool,
    #[serde(serialize_with = "serialize_schedule")]
    pub schedule: Option<Schedule>,
}

#[derive(Clone, Copy, Debug)]
pub struct Schedule {
    deadline: Instant,
    total: Duration,
    task: Task,
}

impl Schedule {
    fn remaining_ms(&self, now: Instant) -> u64 {
        self.deadline.saturating_duration_since(now).as_millis() as u64
    }
}

fn serialize_schedule<S: serde::Serializer>(schedule: &Option<Schedule>, serializer: S) -> std::result::Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Snapshot {
        kind: &'static str,
        remaining_ms: u64,
        total_ms: u64,
    }
    schedule.as_ref().map(|s| Snapshot {
        kind: match s.task { Task::Check => "check", Task::Retry | Task::Verify => "retry", Task::Login => "login" },
        remaining_ms: s.remaining_ms(Instant::now()),
        total_ms: s.total.as_millis() as u64,
    }).serialize(serializer)
}


pub type SharedStatus = Arc<Mutex<Status>>;
pub type Reply = Sender<std::result::Result<(), String>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Task {
    Check,
    Login,
    Retry,
    Verify,
}
#[derive(Clone, Copy)]
pub enum Outcome {
    Checked(portal::NetworkObservation),
    Authenticated(portal::LoginOutcome, portal::NetworkObservation),
    Failed,
}
pub enum Event {
    Reconnect,
    SetPaused(bool, Option<Reply>),
    Suspend,
    Wake,
    NetworkChanged,
    SetDnsServers(Vec<IpAddr>, Reply),
    GetDnsServers(Sender<Vec<IpAddr>>),
    Save(config::Credentials, Reply),
    Clear(Reply),
    Shutdown,
    Finished { generation: u64, task: Task, outcome: Outcome },
}

#[derive(Clone)]
pub struct Scheduler(Sender<Event>);
impl Scheduler {
    pub fn send(&self, event: Event) -> std::result::Result<(), String> {
        self.0.send(event).map_err(|_| "后台调度器不可用".into())
    }
}

// Orthogonal policy gates: a wake or topology change must never lift user pause
// or the credential-error latch. Explicit reconnect may retry a bad password.
#[derive(Default)]
struct Gate {
    paused: bool,
    sleeping: bool,
    invalid: bool,
}
impl Gate {
    fn automatic(&self, has_credentials: bool) -> bool {
        has_credentials && !self.paused && !self.sleeping && !self.invalid
    }
    fn manual(&self, has_credentials: bool) -> bool {
        has_credentials && !self.paused && !self.sleeping
    }
}
fn invalidate(generation: &mut u64, cancellation: &Option<Arc<Cancellation>>) {
    if let Some(flag) = cancellation { flag.cancel(); }
    *generation = generation.wrapping_add(1);
}
/// Host-specific presentation only. The scheduler owns network and credential state.
pub trait Observer: Send + 'static {
    fn status(&self, _status: &Status) {}
    fn state(&self, _status: &Status, _observation: Option<bool>, _authenticated: bool) {}
    fn context_changed(&self, _kind: Kind) {}
    fn credentials_changed(&self) {}
}

fn publish_gate(app: &dyn Observer, shared: &SharedStatus, status: &mut Status,
                gate: &Gate, idle: ConnectionState, has_credentials: bool) {
    status.paused = gate.paused;
    status.sleeping = gate.sleeping;
    let (state, message) = if gate.paused {
        (ConnectionState::Paused, "自动保活已暂停，不会主动注销网络")
    } else if gate.sleeping {
        (ConnectionState::Suspended, "系统休眠，等待唤醒")
    } else if gate.invalid {
        (ConnectionState::InvalidCredentials, "密码错误，请更新凭据或手动重连")
    } else if !has_credentials && idle == ConnectionState::CredentialError {
        (ConnectionState::CredentialError, "凭据存储异常，请检查设置")
    } else if !has_credentials {
        (ConnectionState::NeedSetup, "请设置账号密码")
    } else {
        (ConnectionState::Checking, "等待重新检查网络")
    };
    publish(app, shared, status, state, message);
}
fn now() -> String {
    crate::wall_clock::local_datetime(&jiff::Zoned::now())
}
fn publish(app: &dyn Observer, shared: &SharedStatus, status: &mut Status,
           state: ConnectionState, message: impl Into<String>) {
    publish_observed(app, shared, status, state, message, None, false);
}
fn publish_observed(app: &dyn Observer, shared: &SharedStatus, status: &mut Status,
                    state: ConnectionState, message: impl Into<String>, observation: Option<bool>, authenticated: bool) {
    status.state = state;
    status.message = message.into();
    if !matches!(state, ConnectionState::Online | ConnectionState::Offline) {
        status.schedule = None;
    }
    emit_status(app, shared, status);
    app.state(status, observation, authenticated);
}

fn emit_status(app: &dyn Observer, shared: &SharedStatus, status: &Status) {
    if let Ok(mut guard) = shared.lock() {
        *guard = status.clone();
    }
    app.status(status);
}

fn due(task: Task, delay: Duration) -> Option<(Instant, Task)> {
    Some((Instant::now() + delay, task))
}
fn next_event(rx: &Receiver<Event>, deadline: Option<Instant>) -> std::result::Result<Event, RecvTimeoutError> {
    match deadline {
        Some(at) => rx.recv_timeout(at.saturating_duration_since(Instant::now())),
        None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
    }
}

fn current_result(generation: u64, current: u64, pending: bool) -> bool {
    generation == current && !pending
}

// Check/Verify are observation-only; Retry preserves v0.5 recovery even
// when a portal response is unfamiliar. The campus HTTPS preflight in
// attempt_login remains mandatory before credentials can be submitted.
fn should_login(task: Task, observation: portal::NetworkObservation) -> bool {
    task == Task::Login || (task == Task::Retry && observation != portal::NetworkObservation::Online)
}

fn recovery_schedule(task: Task, outcome: Outcome, retry: Duration) -> (Task, Duration) {
    match outcome {
        Outcome::Authenticated(portal::LoginOutcome::Success, _) =>
            (Task::Verify, (retry * 2).min(RETRY_MAX)),
        Outcome::Checked(_) if task == Task::Check => (Task::Retry, retry),
        _ => (Task::Retry, (retry * 2).min(RETRY_MAX)),
    }
}

fn launch(
    tx: Sender<Event>,
    generation: u64,
    task: Task,
    value: config::Credentials,
    cancelled: Arc<Cancellation>,
    dns_servers: Vec<IpAddr>,
    resources: Arc<Mutex<portal::NetworkResources>>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let outcome = (|| -> Result<Outcome> {
            anyhow::ensure!(!cancelled.is_cancelled(), "任务已取消");
            let mut resources = resources.lock().map_err(|_| anyhow::anyhow!("网络资源不可用"))?;
            if task != Task::Login {
                let client = resources.probe()?;
                let observation = portal::check_network(&client, &cancelled);
                anyhow::ensure!(!cancelled.is_cancelled(), "任务已取消");
                if !should_login(task, observation) {
                    return Ok(Outcome::Checked(observation));
                }
            }
            let (result, observation) = match portal::attempt_login(
                &mut resources, &value, None, &cancelled, &dns_servers,
            ) {
                Ok(outcome) => outcome,
                Err(error) => {
                    resources.clear_failed_auth();
                    return Err(error);
                }
            };
            Ok(Outcome::Authenticated(result, observation))
        })().unwrap_or(Outcome::Failed);
        // Network errors may include sensitive URLs. Only send a classified result.
        let _ = tx.send(Event::Finished { generation, task, outcome });
    })
}

/// Start the native worker. The host owns the returned control handle and
/// may join the worker after sending Shutdown. No GUI event loop is required.
pub fn start_worker(dir: PathBuf, shared: SharedStatus, observer: impl Observer) -> Result<(Scheduler, thread::JoinHandle<()>)> {
    let lease = Arc::new(crate::ownership::ServiceLock::acquire(&dir)?);
    start_worker_locked(dir, shared, observer, lease)
}

/// The host retains a clone of the lease while the endpoint is live.
pub fn start_worker_locked(dir: PathBuf, shared: SharedStatus, observer: impl Observer,
    lease: Arc<crate::ownership::ServiceLock>) -> Result<(Scheduler, thread::JoinHandle<()>)> {
    let legacy = dir.join("config.enc");
    let dns_settings = dir.join("settings.json");
    let (tx, rx) = mpsc::channel();
    let scheduler = Scheduler(tx.clone());
    let worker = thread::spawn(move || {
        let _lease = lease;
        let app = observer;
        // The handle must live for the lifetime of the worker. No raw address
        // or interface metadata is copied to logs, IPC, or the network.
        let network_pending = Arc::new(AtomicBool::new(false));
        let callback_pending = network_pending.clone();
        let network_tx = tx.clone();
        let _watch = match netwatcher::watch_interfaces_with_callback(move |update| {
            if !update.is_initial && !callback_pending.swap(true, Ordering::AcqRel) {
                if network_tx.send(Event::NetworkChanged).is_err() {
                    callback_pending.store(false, Ordering::Release);
                }
            }
        }) {
            Ok(handle) => Some(handle),
            Err(_) => { crate::log("网络事件监听不可用，保留定时检查"); None }
        };
        let mut dns_servers = match dns::load_servers(&dns_settings) {
            Ok(servers) => servers,
            Err(_) => {
                crate::log("DNS 配置读取失败，暂时使用内置 DNS 服务器");
                dns::default_servers()
            }
        };
        let mut status = Status {
            account: "未配置".into(),
            last_login: "尚未登录".into(),
            ..Default::default()
        };
        let mut active = match credentials::load(&legacy) {
            Ok(value) => value,
            Err(error) => {
                publish(&app, &shared, &mut status, ConnectionState::CredentialError, error.to_string());
                None
            }
        };
        let mut gate = Gate::default();
        let mut idle = if status.state == ConnectionState::CredentialError {
            ConnectionState::CredentialError
        } else { ConnectionState::NeedSetup };
        let mut generation = 0_u64;
        let mut retry = RETRY_INITIAL;
        let mut running: Option<(u64, Task)> = None;
        let mut running_job: Option<thread::JoinHandle<()>> = None;
        let mut cancellation: Option<Arc<Cancellation>> = None;
        let mut resources = Arc::new(Mutex::new(portal::NetworkResources::default()));
        let mut next = None;
        if let Some(value) = &active {
            status.account = config::masked_account(&value.account);
            next = due(Task::Check, Duration::ZERO);
            publish(&app, &shared, &mut status, ConnectionState::Checking, "准备检查网络");
        } else if status.state != ConnectionState::CredentialError {
            publish(&app, &shared, &mut status, ConnectionState::NeedSetup, "请设置账号密码");
        }
        loop {
            // No timer or disk polling while idle; only one network job may run.
            let deadline = if running.is_none() { next.map(|(at, _)| at) } else { None };
            match next_event(&rx, deadline) {
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    let Some((_, task)) = next.take() else { continue; };
                    // Last gate check at dispatch: no timer or recovery event may bypass pause.
                    if !gate.manual(active.is_some()) || (gate.invalid && task != Task::Login) { continue; }
                    let Some(value) = active.clone() else { continue; };
                    running = Some((generation, task));
                    status.last_check = now();
                    let (state, message) = match task {
                        Task::Check => (ConnectionState::Checking, "正在检查网络"),
                        Task::Verify => (ConnectionState::Checking, "认证后复查网络，不重复登录"),
                        Task::Retry => (ConnectionState::LoggingIn, "正在检查网络，必要时重新认证"),
                        Task::Login => (ConnectionState::LoggingIn, "正在尝试登录"),
                    };
                    publish(&app, &shared, &mut status, state, message);
                    let cancelled = Arc::new(Cancellation::new());
                    cancellation = Some(cancelled.clone());
                    running_job = Some(launch(
                        tx.clone(), generation, task, value, cancelled,
                        dns_servers.clone(), resources.clone(),
                    ));
                }
                Ok(Event::Shutdown) => break,
                Ok(Event::Reconnect) => {
                    if !gate.manual(active.is_some()) {
                        continue;
                    }
                    if running != Some((generation, Task::Login)) {
                        // Only explicit reconnect is allowed to retry rejected credentials.
                        invalidate(&mut generation, &cancellation);
                        resources = Arc::new(Mutex::new(portal::NetworkResources::default()));
                        next = due(Task::Login, Duration::ZERO);
                        status.schedule = None;
                        emit_status(&app, &shared, &status);
                    }
                }
                Ok(Event::SetPaused(paused, reply)) => {
                    if gate.paused != paused {
                        gate.paused = paused;
                        invalidate(&mut generation, &cancellation);
                        resources = Arc::new(Mutex::new(portal::NetworkResources::default()));
                        next = None;
                        if !paused && gate.automatic(active.is_some()) {
                            retry = RETRY_INITIAL;
                            next = due(Task::Check, Duration::ZERO);
                        }
                        publish_gate(&app, &shared, &mut status, &gate, idle, active.is_some());
                    }
                    if let Some(reply) = reply { let _ = reply.send(Ok(())); }
                }
                Ok(Event::Suspend) => {
                    if gate.sleeping { continue; }
                    gate.sleeping = true;
                    invalidate(&mut generation, &cancellation);
                    resources = Arc::new(Mutex::new(portal::NetworkResources::default()));
                    next = None;
                    app.context_changed(Kind::SystemSuspended);
                    publish_gate(&app, &shared, &mut status, &gate, idle, active.is_some());
                }
                Ok(Event::Wake) => {
                    // Accept wake even when the platform missed the preceding suspend.
                    gate.sleeping = false;
                    invalidate(&mut generation, &cancellation);
                    resources = Arc::new(Mutex::new(portal::NetworkResources::default()));
                    next = None;
                    app.context_changed(Kind::SystemResumed);
                    if gate.automatic(active.is_some()) {
                        retry = RETRY_INITIAL;
                        next = due(Task::Check, Duration::ZERO);
                    }
                    publish_gate(&app, &shared, &mut status, &gate, idle, active.is_some());
                }
                Ok(Event::NetworkChanged) => {
                    network_pending.store(false, Ordering::Release);
                    resources = Arc::new(Mutex::new(portal::NetworkResources::default()));
                    if !gate.automatic(active.is_some()) { continue; }
                    // Coalesce changes while a replacement check is already queued.
                    if matches!(next, Some((at, Task::Check)) if at <= Instant::now()) { continue; }
                    invalidate(&mut generation, &cancellation);
                    retry = RETRY_INITIAL;
                    next = due(Task::Check, Duration::ZERO);
                    app.context_changed(Kind::NetworkChanged);
                    publish(&app, &shared, &mut status, ConnectionState::Checking, "网络接口变化，重新检查");
                }
                Ok(Event::GetDnsServers(reply)) => { let _ = reply.send(dns_servers.clone()); }
                Ok(Event::SetDnsServers(servers, reply)) => {
                    if servers == dns_servers { let _ = reply.send(Ok(())); continue; }
                    let result = dns::save_servers(&dns_settings, &servers)
                        .map_err(|error| error.to_string());
                    if result.is_ok() {
                        dns_servers = servers;
                        invalidate(&mut generation, &cancellation);
                        resources = Arc::new(Mutex::new(portal::NetworkResources::default()));
                        next = None;
                        status.schedule = None;
                        if gate.automatic(active.is_some()) {
                            retry = RETRY_INITIAL;
                            next = due(Task::Check, Duration::ZERO);
                            publish(
                                &app, &shared, &mut status,
                                ConnectionState::Checking,
                                "DNS 配置已保存，正在重新检查网络",
                            );
                        } else {
                            publish_gate(&app, &shared, &mut status, &gate, idle, active.is_some());
                        }
                    }
                    let _ = reply.send(result);
                }
                Ok(Event::Save(value, reply)) => {
                    // Invalidate results from prior credentials before touching storage.
                    invalidate(&mut generation, &cancellation);
                    resources = Arc::new(Mutex::new(portal::NetworkResources::default()));
                    gate.invalid = false;
                    app.credentials_changed();
                    active = None;
                    next = None;
                    retry = RETRY_INITIAL;
                    status.account = "未配置".into();
                    status.last_login = "尚未登录".into();
                    status.last_check.clear();
                    let result = credentials::save(&legacy, &value).map_err(|error| error.to_string());
                    match &result {
                        Ok(()) => {
                            status.account = config::masked_account(&value.account);
                            active = Some(value);
                            idle = ConnectionState::NeedSetup;
                            if gate.automatic(active.is_some()) {
                                next = due(Task::Login, Duration::ZERO);
                                publish(&app, &shared, &mut status, ConnectionState::Checking, "凭据已保存，等待认证");
                            } else {
                                publish_gate(&app, &shared, &mut status, &gate, idle, true);
                            }
                        }
                        Err(_) => {
                            idle = ConnectionState::CredentialError;
                            publish_gate(&app, &shared, &mut status, &gate, idle, false);
                        }
                    }
                    let _ = reply.send(result);
                }
                Ok(Event::Clear(reply)) => {
                    invalidate(&mut generation, &cancellation);
                    resources = Arc::new(Mutex::new(portal::NetworkResources::default()));
                    gate.invalid = false;
                    app.credentials_changed();
                    active = None;
                    next = None;
                    retry = RETRY_INITIAL;
                    status.account = "未配置".into();
                    status.last_login = "尚未登录".into();
                    status.last_check.clear();
                    let result = credentials::clear(&legacy).map_err(|error| error.to_string());
                    idle = if result.is_ok() { ConnectionState::NeedSetup } else { ConnectionState::CredentialError };
                    publish_gate(&app, &shared, &mut status, &gate, idle, false);
                    let _ = reply.send(result);
                }
                Ok(Event::Finished { generation: completed, task, outcome }) => {
                    if running != Some((completed, task)) { continue; }
                    running = None;
                    if let Some(job) = running_job.take() { let _ = job.join(); }
                    cancellation = None;
                    // A new credential or queued manual action supersedes an old result.
                    if !current_result(completed, generation, next.is_some()) || !gate.manual(active.is_some()) { continue; }
                    status.last_check = now();
                    use portal::{LoginOutcome, NetworkObservation};
                    let (observation, authenticated, rejected) = match outcome {
                        Outcome::Checked(observation) => (observation, false, false),
                        Outcome::Authenticated(result, observation) => (
                            observation, result == LoginOutcome::Success, result == LoginOutcome::BadPassword
                        ),
                        Outcome::Failed => (NetworkObservation::Unknown, false, false),
                    };
                    if rejected {
                        gate.invalid = true;
                        next = None;
                        publish(&app, &shared, &mut status, ConnectionState::InvalidCredentials, "密码错误，自动重试已停止，请更新凭据");
                        continue;
                    }
                    if authenticated {
                        gate.invalid = false;
                        status.last_login = now();
                    }
                    // A reachable probe alone does not validate a rejected password.
                    if gate.invalid {
                        publish_gate(&app, &shared, &mut status, &gate, idle, true);
                        continue;
                    }
                    if observation == NetworkObservation::Online {
                        retry = RETRY_INITIAL;
                        next = due(Task::Check, WATCH_INTERVAL);
                        status.schedule = next.map(|(deadline, task)| Schedule { deadline, task, total: WATCH_INTERVAL });
                        publish_observed(&app, &shared, &mut status, ConnectionState::Online,
                            "HTTPS 连通性检测通过，10 分钟后复查", Some(true), authenticated);
                    } else {
                        let (next_task, delay) = recovery_schedule(task, outcome, retry);
                        retry = delay;
                        next = due(next_task, retry);
                        status.schedule = next.map(|(deadline, task)| Schedule { deadline, task, total: retry });
                        let reason = if authenticated {
                            "认证已确认，尚未验证外网连通"
                        } else if observation == NetworkObservation::Captive {
                            "检测到校园认证页"
                        } else {
                            "网络连通性未确认"
                        };
                        publish_observed(&app, &shared, &mut status, ConnectionState::Offline,
                            format!("{reason}，{} 秒后重试", retry.as_secs()), observation.observed(), authenticated);
                    }
                }
            }
        }
        // Do not release ownership while a cancelled authentication is still
        // completing bounded network I/O.
        if let Some(flag) = cancellation { flag.cancel(); }
        if let Some(job) = running_job { let _ = job.join(); }
    });
    Ok((scheduler, worker))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_observer_receives_the_published_state_without_a_gui() {
        struct Recorder {
            shared: SharedStatus,
            events: Mutex<Vec<&'static str>>,
        }
        impl Observer for Recorder {
            fn status(&self, status: &Status) {
                assert_eq!(self.shared.lock().unwrap().state, status.state);
                self.events.lock().unwrap().push("status");
            }
            fn state(&self, status: &Status, observation: Option<bool>, authenticated: bool) {
                assert_eq!(status.state, ConnectionState::Online);
                assert_eq!(observation, Some(true));
                assert!(authenticated);
                self.events.lock().unwrap().push("state");
            }
        }
        let shared: SharedStatus = Arc::new(Mutex::new(Status::default()));
        let observer = Recorder { shared: shared.clone(), events: Mutex::new(Vec::new()) };
        let mut status = Status::default();
        publish_observed(&observer, &shared, &mut status,
            ConnectionState::Online, "test observation", Some(true), true);
        assert_eq!(*observer.events.lock().unwrap(), vec!["status", "state"]);
    }

    #[test]
    fn schedule_uses_actual_deadline_and_saturates() {
        let start = Instant::now();
        let schedule = Schedule { deadline: start + Duration::from_secs(10), total: Duration::from_secs(10), task: Task::Retry };
        assert_eq!(schedule.remaining_ms(start + Duration::from_secs(3)), 7000);
        assert_eq!(schedule.remaining_ms(start + Duration::from_secs(12)), 0);
        let status = Status { schedule: Some(schedule), ..Default::default() };
        let value = serde_json::to_value(&status).unwrap();
        assert_eq!(value["schedule"]["kind"], "retry");
        assert_eq!(value["schedule"]["totalMs"], 10000);
        assert!(value["schedule"]["remainingMs"].as_u64().unwrap() <= 10000);
        assert!(serde_json::to_value(Status::default()).unwrap()["schedule"].is_null());
    }

    #[test]
    fn command_interrupts_future_deadline() {
        let (tx, rx) = mpsc::channel();
        tx.send(Event::Reconnect).unwrap_or_else(|_| panic!("send failed"));
        assert!(matches!(next_event(&rx, Some(Instant::now() + WATCH_INTERVAL)), Ok(Event::Reconnect)));
    }
    #[test]
    fn old_generation_and_superseded_result_are_rejected() {
        assert!(!current_result(1, 2, false));
        assert!(!current_result(2, 2, true));
        assert!(current_result(2, 2, false));
    }
    #[test]
    fn pause_sleep_and_invalid_credentials_are_independent_gates() {
        let mut gate = Gate::default();
        assert!(gate.automatic(true));
        assert!(!gate.automatic(false));
        gate.paused = true;
        gate.sleeping = true;
        gate.sleeping = false; // wake does not resume user pause
        assert!(!gate.automatic(true));
        assert!(!gate.manual(true));
        gate.invalid = true;
        gate.paused = false;
        assert!(!gate.automatic(true));
        assert!(gate.manual(true));
        gate.sleeping = true;
        assert!(!gate.manual(true));
    }
    #[test]
    fn invalidate_cancels_inflight_and_rejects_old_result() {
        let flag = Arc::new(Cancellation::new());
        let mut generation = 1;
        invalidate(&mut generation, &Some(flag.clone()));
        assert!(flag.is_cancelled());
        assert!(!current_result(1, generation, false));
    }
    #[test]
    fn unknown_recovers_but_post_auth_verification_never_relogs() {
        use portal::{LoginOutcome, NetworkObservation::*};
        for observation in [Online, Captive, Unknown] {
            assert!(!should_login(Task::Check, observation));
            assert!(!should_login(Task::Verify, observation));
            assert!(should_login(Task::Login, observation));
            assert_eq!(should_login(Task::Retry, observation), observation != Online);
        }
        let (next, delay) = recovery_schedule(Task::Check, Outcome::Checked(Unknown), RETRY_INITIAL);
        assert_eq!((next, delay), (Task::Retry, RETRY_INITIAL));
        let (next, delay) = recovery_schedule(Task::Retry, Outcome::Authenticated(LoginOutcome::Success, Unknown), delay);
        assert_eq!((next, delay), (Task::Verify, RETRY_INITIAL * 2));
        let (next, delay) = recovery_schedule(Task::Verify, Outcome::Checked(Unknown), delay);
        assert_eq!((next, delay), (Task::Retry, RETRY_INITIAL * 4));
        assert_eq!(recovery_schedule(Task::Retry, Outcome::Failed, RETRY_MAX), (Task::Retry, RETRY_MAX));
    }
    #[test]
    fn no_deadline_waits_for_command() {
        let (tx, rx) = mpsc::channel();
        tx.send(Event::Reconnect).unwrap_or_else(|_| panic!("send failed"));
        assert!(matches!(next_event(&rx, None), Ok(Event::Reconnect)));
    }
}
