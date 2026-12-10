use crate::{
    adapter::select,
    connections::Connections,
    core_log::{self, Source},
    failure::{Cause, Failure, Scope, Stage},
    http::{self, Verified},
    platform::{self, Network},
    profile::{Import, Rejection, parse},
    routing::Action,
    runtime::{Proxy, Runner, Session, Traffic},
    speed::{self, Candidate, Plan, Progress, ResultSet, ScanCounters, ScanTelemetry, Status},
    state::{self, Id, Intent, Measurement, Mode, Modes, Routing, Settings, State, Store},
    tun::{Launcher, Tun},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
    time::{Instant, sleep_until},
};
use uuid::Uuid;

#[derive(Debug, Deserialize)]
pub struct Request {
    pub id: u64,
    #[serde(flatten)]
    pub command: Command,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum Command {
    Snapshot,
    ScanRanks {
        operation: u64,
        network_generation: u64,
    },
    SessionTraffic {
        enabled: Option<bool>,
    },
    SubscribeCoreLogs {
        enabled: bool,
        #[serde(default)]
        after: u64,
    },
    Defaults,
    Select {
        profile: Option<Id>,
    },
    Connect {
        profile: Id,
        mode: Option<Mode>,
    },
    SetModes {
        proxy: Option<bool>,
        tun: Option<bool>,
    },
    AuthorizeTun,
    Disconnect,
    Verify,
    Speedtest {
        profiles: Vec<Id>,
        #[serde(default)]
        with_deadlines: bool,
        #[serde(default)]
        probe_only: bool,
    },
    ClearStats {
        profiles: Vec<Id>,
    },
    CreateGroup {
        name: String,
    },
    ReorderGroups {
        groups: Vec<Id>,
    },
    Paste {
        group: Id,
        text: String,
    },
    AddSubscription {
        url: String,
        group: Option<Id>,
    },
    Refresh {
        source: Id,
    },
    RemoveSource {
        source: Id,
    },
    SourceAutomatic {
        source: Id,
        enabled: bool,
    },
    SaveRouting {
        route: Option<Id>,
        name: String,
        text: String,
    },
    ApplyRouting {
        route: Id,
    },
    ApplySettings {
        settings: Settings,
    },
    SetUi {
        value: Value,
    },
    Share {
        group: Id,
    },
    Export {
        path: PathBuf,
    },
    PreviewImport {
        path: PathBuf,
    },
    Import {
        token: Id,
    },
    Cancel {
        operation: u64,
    },
    Quit,
}

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum Health {
    Checking,
    Connected { result: Verified },
    VerificationFailed { failure: Failure },
}

struct Active {
    epoch: u64,
    profile: Id,
    routing: Id,
    fixed_route: Option<Action>,
    session: Session,
    bypass_bound: bool,
    capture: Option<Capture>,
    health: Health,
    failures: usize,
    traffic: Arc<Traffic>,
    observation: Option<Arc<Connections>>,
}

impl Active {
    fn usable(&self) -> bool {
        !self.session.stopped()
            && self
                .capture
                .as_ref()
                .is_none_or(|capture| !capture.tun.stopped())
    }
}

struct Task {
    id: u64,
    handle: JoinHandle<()>,
}

impl Drop for Task {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

struct Transition {
    task: Task,
    intent: Intent,
    previous: Option<Intent>,
    routing: Id,
    announce: bool,
    capture_start: Option<watch::Receiver<Option<Failure>>>,
}

struct Capture {
    tun: Tun,
    relay: Proxy,
}

enum PreparedSession {
    New {
        session: Session,
        bypass_bound: bool,
    },
    Existing(u64),
}

struct Prepared {
    session: PreparedSession,
    capture: Option<Capture>,
}

enum FetchTarget {
    Add { url: String, group: Option<Id> },
    Refresh { source: Id },
}

enum Completion {
    AuthorizingTun(u64),
    ScanProgress(u64, u64, Progress),
    ScanMetrics(u64, u64, ScanCounters),
    ScanCompleted(u64, u64, ResultSet),
    Started(u64, Result<Prepared, Failure>),
    Exited(u64, Failure),
    Verified {
        check: u64,
        session: u64,
        network: u64,
        revision: u64,
        completed_at: Instant,
        result: Result<Verified, Failure>,
    },
    Fetched {
        operation: u64,
        epoch: Option<u64>,
        result: Result<(Import, Option<u64>), Failure>,
    },
    ArchivePreview(u64, Result<Box<State>>),
    Exported(u64, PathBuf, Result<tempfile::NamedTempFile>),
}

struct ActiveScan {
    task: Task,
    includes_pool: bool,
    started: Instant,
    with_deadlines: bool,
    probe_only: bool,
    outcomes: BTreeMap<Id, Status>,
    cleared: HashSet<Id>,
    telemetry: Arc<ScanTelemetry>,
    ranks: LiveRanks,
}

const RANK_INTERVAL: Duration = Duration::from_millis(100);
const RANK_CHUNK_SIZE: usize = 128;

#[derive(Clone, PartialEq, Serialize)]
struct Rank {
    profile: Id,
    place: f64,
    estimated_ms: f64,
    headers_us: u64,
    mbps: f64,
}

struct LiveRanks {
    rows: Vec<Rank>,
    revision: u64,
    due: Option<Instant>,
    pending: VecDeque<Value>,
}

impl LiveRanks {
    fn new(rows: Vec<Rank>) -> Self {
        Self {
            rows,
            revision: 0,
            due: None,
            pending: VecDeque::new(),
        }
    }

    fn checkpoint(&mut self, rows: Vec<Rank>) {
        self.due = None;
        self.pending.clear();
        if self.rows != rows {
            self.revision += 1;
            self.rows = rows;
        }
    }

    fn update(&mut self, next: Vec<Rank>, operation: u64, generation: u64) {
        self.due = None;
        let old: HashMap<_, _> = self.rows.iter().map(|rank| (&rank.profile, rank)).collect();
        let new: HashSet<_> = next.iter().map(|rank| &rank.profile).collect();
        let changes: Vec<_> = next
            .iter()
            .filter(|rank| old.get(&rank.profile).copied() != Some(*rank))
            .map(|rank| json!(rank))
            .chain(
                self.rows
                    .iter()
                    .filter(|rank| !new.contains(&rank.profile))
                    .map(|rank| json!({"profile":rank.profile})),
            )
            .collect();
        if !changes.is_empty() {
            self.revision += 1;
            for (part, chunk) in changes.chunks(RANK_CHUNK_SIZE).enumerate() {
                let offset = part * RANK_CHUNK_SIZE;
                self.pending.push_back(json!({
                    "event":"scan_ranks","operation":operation,"network_generation":generation,
                    "revision":self.revision,"offset":offset,
                    "last":offset + chunk.len() == changes.len(),"changes":chunk
                }));
            }
        }
        self.rows = next;
    }
}

pub struct Control {
    store: Store,
    runner: Runner,
    proxy_addr: SocketAddr,
    proxy: Option<Proxy>,
    tun: Launcher,
    network: Network,
    events: mpsc::Sender<Value>,
    log_subscription: watch::Sender<Option<u64>>,
    completed: mpsc::Sender<Completion>,
    rx: mpsc::Receiver<Completion>,
    serial: u64,
    active: Option<Active>,
    transition: Option<Transition>,
    exit_watch: Option<Task>,
    checking: Option<Task>,
    manual_check: bool,
    next_check: Option<Instant>,
    traffic_due: Option<Instant>,
    watch_session_traffic: bool,
    recover: Option<Instant>,
    recovery_attempts: usize,
    connection_error: Option<Failure>,
    authorization: Option<(Intent, Id)>,
    fetches: HashMap<u64, (FetchTarget, Task)>,
    attempted_refresh: HashMap<Id, i64>,
    archive: Option<Task>,
    scan: Option<ActiveScan>,
    preview: Option<(Id, State)>,
    health_by_profile: HashMap<Id, bool>,
    closing: usize,
    closing_tun: usize,
    cleanup: mpsc::UnboundedSender<bool>,
    cleaned: mpsc::UnboundedReceiver<bool>,
}

impl Control {
    pub fn new(
        store: Store,
        runner: Runner,
        proxy_addr: SocketAddr,
        network: Network,
        events: mpsc::Sender<Value>,
        log_subscription: watch::Sender<Option<u64>>,
    ) -> Self {
        let (completed, rx) = mpsc::channel(32);
        let (cleanup, cleaned) = mpsc::unbounded_channel();
        Self {
            store,
            runner,
            proxy_addr,
            proxy: None,
            tun: Launcher::default(),
            network,
            events,
            log_subscription,
            completed,
            rx,
            serial: 0,
            active: None,
            transition: None,
            exit_watch: None,
            checking: None,
            manual_check: false,
            next_check: None,
            traffic_due: None,
            watch_session_traffic: false,
            recover: Some(Instant::now()),
            recovery_attempts: 0,
            connection_error: None,
            authorization: None,
            fetches: HashMap::new(),
            attempted_refresh: HashMap::new(),
            archive: None,
            scan: None,
            preview: None,
            health_by_profile: HashMap::new(),
            closing: 0,
            closing_tun: 0,
            cleanup,
            cleaned,
        }
    }

    pub async fn run(
        mut self,
        mut commands: mpsc::Receiver<Request>,
        mut network: watch::Receiver<Network>,
    ) -> Result<()> {
        self.emit(json!({"event":"hello", "protocol":1, "proxy":null, "capabilities":["core_logs","connection_modes","session_traffic"]}))
            .await;
        if platform::autostart(self.store.state.settings.autostart).is_err() {
            self.emit(json!({"event":"diagnostic","failure":io_failure(Stage::Setup, "could not reconcile desktop autostart")})).await;
        }
        self.connection().await;
        loop {
            let auto = self.automatic_refresh();
            let rank_due = self.scan.as_ref().and_then(|scan| scan.ranks.due);
            let rank_pending = self
                .scan
                .as_ref()
                .is_some_and(|scan| !scan.ranks.pending.is_empty());
            let relay = self
                .active
                .as_ref()
                .and_then(|active| active.capture.as_ref())
                .map(|capture| &capture.relay);
            tokio::select! {
                biased;
                _ = self.events.closed() => break,
                request = commands.recv() => {
                    let Some(request) = request else { break };
                    let quit = matches!(request.command, Command::Quit);
                    let response = self.command(request.command).await;
                    let reply = match response {
                        Ok(data) => json!({"reply":request.id,"ok":true,"data":data}),
                        Err(error) => {
                            let mut failure = error.downcast_ref::<Failure>().cloned().unwrap_or_else(|| operation_failure(Stage::Validation, error.to_string()));
                            if let Some(syntax) = error.downcast_ref::<crate::routing::SyntaxError>() {
                                failure.line = Some(syntax.line);
                            }
                            json!({"reply":request.id,"ok":false,"failure":failure})
                        }
                    };
                    self.emit(reply).await;
                    if quit { break; }
                }
                updated = network.changed() => {
                    if updated.is_err() { break; }
                    let network = network.borrow_and_update().clone();
                    self.change_network(network).await;
                }
                _ = std::future::ready(()), if rank_pending => {
                    let event = self.scan.as_mut().unwrap().ranks.pending.pop_front().unwrap();
                    self.emit(event).await;
                }
                _ = deadline(rank_due) => self.update_scan_ranks(true),
                Some(completion) = self.rx.recv() => self.complete(completion).await,
                Some(tun) = self.cleaned.recv() => {
                    self.closing -= 1;
                    if tun {
                        self.closing_tun -= 1;
                    }
                    self.connection().await;
                }
                _ = deadline(self.next_check) => self.start_check().await,
                _ = deadline(self.traffic_due) => {
                    let _ = self.save_traffic();
                    self.traffic_due = Some(Instant::now() + Duration::from_secs(30));
                }
                _ = deadline(self.recover) => self.recover().await,
                _ = deadline(auto.as_ref().map(|(when, _)| *when)) => {
                    if let Some((_, source)) = auto {
                        let _ = self.start_fetch(FetchTarget::Refresh { source }).await;
                    }
                }
                _ = forward_user_traffic(self.proxy.as_ref(), relay, self.active.as_ref()) => {}
            }
        }
        let _ = self.stop_transition(false).await;
        self.checking.take();
        self.fetches.clear();
        self.archive.take();
        self.scan.take();
        let _ = self.save_traffic();
        self.drop_active();
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            for _ in 0..self.closing {
                let _ = self.cleaned.recv().await;
            }
        })
        .await;
        Ok(())
    }

    fn next_id(&mut self) -> u64 {
        self.serial += 1;
        self.serial
    }

    async fn emit(&self, value: Value) {
        let _ = self.events.send(value).await;
    }

    async fn changed(&self, domain: &str) {
        self.emit(
            json!({"event":"state_changed","revision":self.store.state.revision,"domain":domain}),
        )
        .await;
    }

    async fn outcome(&self, id: u64, result: Result<Value, Failure>) {
        let value = match result {
            Ok(data) => json!({"event":"operation","operation":id,"phase":"completed","data":data}),
            Err(failure) => {
                json!({"event":"operation","operation":id,"phase":if failure.cause == Cause::Cancelled { "cancelled" } else { "failed" },"failure":failure})
            }
        };
        self.emit(value).await;
    }

    fn connection_json(&self) -> Value {
        let active = self.active.as_ref().filter(|active| active.usable()).map(|active| {
            let until = self.next_check.map(|when| when.saturating_duration_since(Instant::now()).as_millis());
            let proxy = self.proxy.as_ref().map(|proxy| proxy.endpoint);
            let modes = Modes { proxy: proxy.is_some(), tun: active.capture.is_some() };
            json!({"session":active.epoch,"profile":active.profile,"core":active.session.core,"modes":modes,"proxy":proxy,
                "routing":active.routing,"health":active.health,"checking":self.checking.is_some(),"check_in_ms":until,
                "rx":active.traffic.rx.load(Ordering::Relaxed),"tx":active.traffic.tx.load(Ordering::Relaxed)})
        });
        let phase = if self.transition.is_some() {
            "starting"
        } else if active.is_some() {
            "active"
        } else if self.store.state.intent.requested && !self.network.online() {
            "waiting_for_network"
        } else if self.store.state.intent.requested {
            "recovering"
        } else {
            "disconnected"
        };
        json!({"intent":self.store.state.intent,"network":self.network,"pending":self.transition.as_ref().map(|pending| pending.task.id),
            "pending_intent":self.transition.as_ref().map(|pending| &pending.intent),
            "phase":phase,"active":active,"failure":self.connection_error,"cleanup":self.closing,
            "retry_in_ms":self.recover.map(|when| when.saturating_duration_since(Instant::now()).as_millis())})
    }

    fn session_traffic(&self) -> Value {
        let Some(active) = self.active.as_ref().filter(|active| active.usable()) else {
            return Value::Null;
        };
        let Some(observed) = &active.observation else {
            return Value::Null;
        };
        let ip = match &active.health {
            Health::Connected { result } => result.ip,
            _ => None,
        };
        let connections = observed.snapshot(active.fixed_route);
        let relay = observed.bytes();
        let proxy_bytes = (active.fixed_route == Some(Action::Proxy)).then_some(relay);
        json!({
            "session": active.epoch,
            "connections": connections,
            "scope": "relay_tcp_since_enabled",
            "relay": relay,
            "proxy": {
                "ip": ip,
                "rx": proxy_bytes.map(|bytes| bytes.rx),
                "tx": proxy_bytes.map(|bytes| bytes.tx),
                "peak_rx_mbps": null
            },
            "host": null
        })
    }

    async fn connection(&self) {
        self.emit(json!({"event":"connection","connection":self.connection_json()}))
            .await;
    }

    fn snapshot(&self) -> Value {
        let state = &self.store.state;
        let mut scan_outcomes = BTreeMap::new();
        let mut profile_counts = HashMap::new();
        let profiles: Vec<_> = state.profiles.iter().map(|entry| {
            *profile_counts.entry(entry.group.as_str()).or_insert(0usize) += 1;
            let adapter = select(&entry.profile, state.settings.preferred_core).ok();
            if let Some(outcome) = state.scan_outcomes.get(&entry.id) {
                let kind = outcome["outcome"].as_str();
                let key = &outcome["key"];
                if !matches!(kind, Some("probed" | "probe_failed"))
                    || (key["network"] == self.network.key.as_str()
                        && key["endpoint"] == state.settings.speed_endpoint.as_str()
                        && key["revision"] == entry.profile.measurement_revision(state.settings.background_balancing).as_str()
                        && adapter.as_ref().is_some_and(|choice| key["core"] == json!(choice.core)))
                {
                    scan_outcomes.insert(&entry.id, outcome);
                }
            }
            json!({
                "id":entry.id,"group":entry.group,"source":entry.source,"name":entry.profile.name,"protocol":entry.profile.protocol(),
                "missing":entry.missing_since_revision.is_some(),"rx":entry.rx,"tx":entry.tx,
                "adapter":adapter
            })
        }).collect();
        let groups: Vec<_> = state
            .groups
            .iter()
            .map(|group| {
                json!({"id":group.id,"name":group.name,"managed_by":group.managed_by,
                "profile_count":profile_counts.get(group.id.as_str()).copied().unwrap_or_default()})
            })
            .collect();
        let sources: Vec<_> = state.sources.iter().map(|source| {
            json!({"id":source.id,"group":source.group,"automatic":source.automatic,"last_refresh":source.last_refresh,
                "advertised_interval_secs":source.advertised_interval_secs})
        }).collect();
        let scan_ranks = self.scan.as_ref().map(|scan| &scan.ranks.rows);
        json!({"revision":state.revision,"connection":self.connection_json(),"settings":state.settings,"groups":groups,"sources":sources,
            "profiles":profiles,"routing":state.routing,"rules":state.rules,"scan_coverage":state.scan_coverage,"scan_outcomes":scan_outcomes,"ranks":self.ranks(None),
            "scan":self.scan.as_ref().map(|scan| scan.task.id),"scan_ranks":scan_ranks,
            "scan_cleared":self.scan.as_ref().map(|scan| &scan.cleared),
            "scan_rank_revision":self.scan.as_ref().map(|scan| scan.ranks.revision),
            "scan_metrics":self.scan.as_ref().map(|scan| scan.telemetry.counters()),
            "scan_with_deadlines":self.scan.as_ref().map(|scan| scan.with_deadlines),
            "scan_probe_only":self.scan.as_ref().map(|scan| scan.probe_only),
            "scan_elapsed_ms":self.scan.as_ref().map(|scan| scan.started.elapsed().as_millis()),
            "ui":state.ui,"user_agent":state.settings.identity.user_agent(http::happ_day())})
    }

    async fn command(&mut self, command: Command) -> Result<Value> {
        match command {
            Command::Snapshot => {
                self.update_scan_ranks(false);
                return Ok(self.snapshot());
            }
            Command::ScanRanks {
                operation,
                network_generation,
            } => {
                let scan = self.scan.as_ref().filter(|scan| {
                    scan.task.id == operation && network_generation == self.network.generation
                });
                return Ok(scan.map_or(Value::Null, |scan| {
                    json!({
                        "operation":operation,"network_generation":network_generation,
                        "revision":scan.ranks.revision,"ranks":scan.ranks.rows
                    })
                }));
            }
            Command::SessionTraffic { enabled } => {
                self.watch_session_traffic = enabled.unwrap_or(true);
                if let Some(active) = &mut self.active {
                    if self.watch_session_traffic {
                        active.observation.get_or_insert_with(Arc::default);
                    } else if let Some(observation) = active.observation.take() {
                        observation.pause();
                    }
                }
                return Ok(self.session_traffic());
            }

            Command::SubscribeCoreLogs { enabled, after } => {
                self.log_subscription.send_replace(enabled.then_some(after));
            }
            Command::Defaults => {
                let mut defaults = Settings::default();
                defaults.identity.hwid = self.store.state.settings.identity.hwid.clone();
                return Ok(serde_json::to_value(defaults)?);
            }
            Command::Select { profile } => {
                ensure!(
                    profile
                        .as_ref()
                        .is_none_or(|id| self.store.state.entry(id).is_some()),
                    "unknown profile"
                );
                ensure!(
                    !self.store.state.intent.requested,
                    "use connect to change the requested profile"
                );
                let mut state = self.store.state.clone();
                state.intent.selected = profile;
                let selection_changed = state.intent.selected != self.store.state.intent.selected;
                self.store.commit(state)?;
                if selection_changed && self.authorization.take().is_some() {
                    self.connection_error = None;
                }
                self.connection().await;
            }
            Command::Connect { profile, mode } => {
                ensure!(
                    self.store.state.entry(&profile).is_some(),
                    "unknown profile"
                );
                let modes = mode.map(Modes::from).unwrap_or(self.desired_intent().modes);
                ensure!(modes.enabled(), "enable Proxy or TUN before connecting");
                let intent = Intent {
                    selected: Some(profile),
                    requested: true,
                    modes,
                };
                let id = self
                    .connect(intent, self.store.state.routing.clone())
                    .await?;
                return Ok(json!({"operation":id}));
            }
            Command::SetModes { proxy, tun } => {
                ensure!(proxy.is_some() || tun.is_some(), "specify Proxy or TUN");
                let mut intent = self.desired_intent().clone();
                let modes = Modes {
                    proxy: proxy.unwrap_or(intent.modes.proxy),
                    tun: tun.unwrap_or(intent.modes.tun),
                };
                if modes == intent.modes {
                    return Ok(Value::Null);
                }
                intent.modes = modes;
                if !modes.enabled() || !intent.requested {
                    intent.requested = false;
                    self.disconnect(intent).await?;
                } else if self.active.is_none() && self.transition.is_none() {
                    let id = self
                        .connect(intent, self.store.state.routing.clone())
                        .await?;
                    return Ok(json!({"operation":id}));
                } else {
                    let routing = self.transition.as_ref().map_or_else(
                        || self.store.state.routing.clone(),
                        |pending| pending.routing.clone(),
                    );
                    self.validate_launch(&intent, &routing)?;
                    self.stop_transition(true).await?;
                    self.recovery_attempts = 0;
                    if self.active.as_ref().is_some_and(Active::usable)
                        && self.store.state.intent == intent
                        && self.store.state.routing == routing
                    {
                        self.connection_error = None;
                        self.connection().await;
                        return Ok(Value::Null);
                    }
                    let id = self.launch(intent, None, routing, true).await?;
                    return Ok(json!({"operation":id}));
                }
            }
            Command::AuthorizeTun => {
                let (intent, routing) = self
                    .authorization
                    .clone()
                    .context("no TUN authorization to retry")?;
                let id = self.connect(intent, routing).await?;
                return Ok(json!({"operation":id}));
            }
            Command::Disconnect => {
                let mut intent = self.store.state.intent.clone();
                intent.selected.clone_from(&self.desired_intent().selected);
                intent.requested = false;
                self.disconnect(intent).await?;
            }
            Command::Verify => {
                ensure!(
                    self.active.is_some() && self.network.online(),
                    "no active network session"
                );
                if self.checking.is_none() {
                    self.start_check().await;
                }
                let check = self.checking.as_ref().context("verification stopped")?.id;
                if !self.manual_check {
                    self.manual_check = true;
                    self.emit(json!({"event":"operation","operation":check,"phase":"verifying"}))
                        .await;
                }
                return Ok(json!({"operation":check}));
            }
            Command::Speedtest {
                profiles,
                with_deadlines,
                probe_only,
            } => {
                let operation = self
                    .start_scan(profiles, with_deadlines, probe_only)
                    .await?;
                return Ok(json!({"operation":operation}));
            }
            Command::ClearStats { profiles } => self.clear_stats(profiles).await?,
            Command::CreateGroup { name } => {
                ensure!(!name.trim().is_empty(), "expected a group name");
                let mut state = self.store.state.clone();
                let group = state.group(name);
                self.store.commit(state)?;
                self.changed("groups").await;
                return Ok(json!({"group":group}));
            }
            Command::ReorderGroups { groups } => {
                let mut state = self.store.state.clone();
                let mut indexed: HashMap<_, _> = state
                    .groups
                    .drain(..)
                    .map(|group| (group.id.clone(), group))
                    .collect();
                for id in groups {
                    state
                        .groups
                        .push(indexed.remove(&id).context("unknown or repeated group")?);
                }
                ensure!(indexed.is_empty(), "include every group");
                self.store.commit(state)?;
                self.changed("groups").await;
            }
            Command::Paste { group, text } => {
                ensure!(
                    self.store
                        .state
                        .groups
                        .iter()
                        .any(|entry| entry.id == group && entry.managed_by.is_none()),
                    "expected a manual group"
                );
                let (urls, links): (Vec<_>, Vec<_>) = text
                    .lines()
                    .map(str::trim)
                    .partition(|line| state::subscription_url(line).is_ok());
                let Import {
                    profiles, rejected, ..
                } = parse(links.join("\n").as_bytes());
                let mut state = self.store.state.clone();
                state.profiles.extend(
                    profiles
                        .into_iter()
                        .map(|profile| state::new_entry(group.clone(), None, profile)),
                );
                self.store.commit(state)?;
                self.changed("profiles").await;
                let mut operations = Vec::new();
                for url in urls {
                    if let Ok(id) = self
                        .start_fetch(FetchTarget::Add {
                            url: url.into(),
                            group: Some(group.clone()),
                        })
                        .await
                    {
                        operations.push(id);
                    } else {
                        return Ok(
                            json!({"rejected":rejected,"operations":operations,"remaining":"subscription fetch limit reached"}),
                        );
                    }
                }
                return Ok(json!({"rejected":rejected,"operations":operations}));
            }
            Command::AddSubscription { url, group } => {
                let id = self.start_fetch(FetchTarget::Add { url, group }).await?;
                return Ok(json!({"operation":id}));
            }
            Command::Refresh { source } => {
                let id = self.start_fetch(FetchTarget::Refresh { source }).await?;
                return Ok(json!({"operation":id}));
            }
            Command::RemoveSource { source } => self.remove_source(&source).await?,
            Command::SourceAutomatic { source, enabled } => {
                let mut state = self.store.state.clone();
                state
                    .sources
                    .iter_mut()
                    .find(|entry| entry.id == source)
                    .context("unknown source")?
                    .automatic = enabled;
                self.store.commit(state)?;
                self.changed("sources").await;
            }
            Command::SaveRouting { route, name, text } => {
                crate::routing::Policy::parse(&text)?;
                ensure!(!name.trim().is_empty(), "expected a routing name");
                let mut state = self.store.state.clone();
                let key = route.unwrap_or_else(state::new_id);
                if let Some(item) = state.rules.iter_mut().find(|item| item.id == key) {
                    ensure!(
                        state.routing != key
                            && !self
                                .transition
                                .as_ref()
                                .is_some_and(|pending| pending.routing == key),
                        "save edits to an applied policy under a new ID"
                    );
                    item.name = name;
                    item.text = text;
                } else {
                    ensure!(
                        !matches!(key.as_str(), "proxy_all" | "direct_all"),
                        "built-in policies are read-only"
                    );
                    state.rules.push(Routing {
                        id: key.clone(),
                        name,
                        text,
                    });
                }
                self.store.commit(state)?;
                self.changed("routing").await;
                return Ok(json!({"route":key}));
            }
            Command::ApplyRouting { route } => {
                self.store.state.policy(&route)?;
                let intent = self.desired_intent().clone();
                if intent.requested {
                    let id = self.connect(intent, route).await?;
                    return Ok(json!({"operation":id}));
                }
                let mut state = self.store.state.clone();
                state.routing.clone_from(&route);
                self.store.commit(state)?;
                if let Some((_, retry_route)) = &mut self.authorization {
                    *retry_route = route;
                }
                self.changed("routing").await;
            }
            Command::ApplySettings { settings } => {
                settings.validate()?;
                let mut state = self.store.state.clone();
                let verify_changed = serde_json::to_value(&settings.probes)?
                    != serde_json::to_value(&state.settings.probes)?;
                let balancing_changed =
                    settings.background_balancing != state.settings.background_balancing;
                let autostart_changed = settings.autostart != state.settings.autostart;
                if autostart_changed {
                    platform::autostart(settings.autostart).map_err(|_| {
                        io_failure(Stage::Setup, "could not update desktop autostart")
                    })?;
                }
                state.settings = settings;
                if let Err(error) = self.store.commit(state) {
                    if autostart_changed {
                        let _ = platform::autostart(self.store.state.settings.autostart);
                    }
                    return Err(error);
                }
                if balancing_changed {
                    self.health_by_profile.retain(|id, _| {
                        self.store
                            .state
                            .entry(id)
                            .is_some_and(|entry| !entry.profile.is_xray_pool())
                    });
                    if self.scan.as_ref().is_some_and(|scan| scan.includes_pool) {
                        self.stop_scan(Failure::cancelled()).await;
                    }
                    self.restart_pool_session().await?;
                }
                if verify_changed && self.active.is_some() {
                    self.stop_check(Failure::cancelled()).await;
                    self.active.as_mut().unwrap().health = Health::Checking;
                    self.start_check().await;
                }
                self.changed("settings").await;
            }
            Command::SetUi { value } => {
                let mut state = self.store.state.clone();
                if state.ui != value {
                    state.ui = value;
                    self.store.commit(state)?;
                }
                return Ok(json!({"ui":self.store.state.ui}));
            }
            Command::Share { group } => {
                let state = &self.store.state;
                ensure!(
                    state.groups.iter().any(|item| item.id == group),
                    "unknown group"
                );
                let urls: Vec<_> = state
                    .sources
                    .iter()
                    .filter(|item| item.group == group)
                    .map(|item| &item.url)
                    .collect();
                let profiles: Vec<_> = state
                    .profiles
                    .iter()
                    .filter(|entry| entry.group == group && entry.source.is_none())
                    .map(|entry| &entry.profile)
                    .collect();
                let links: Vec<_> = profiles
                    .iter()
                    .filter_map(|profile| profile.original_link.as_ref())
                    .collect();
                return Ok(
                    json!({"subscription_urls":urls,"manual_profiles":profiles,"profile_links":links}),
                );
            }
            Command::Export { path } => {
                let id = self.start_archive(path, false).await?;
                return Ok(json!({"operation":id}));
            }
            Command::PreviewImport { path } => {
                self.preview = None;
                let id = self.start_archive(path, true).await?;
                return Ok(json!({"operation":id}));
            }
            Command::Import { token } => {
                let (pending, state) = self.preview.take().context("preview an archive first")?;
                if token != pending {
                    self.preview = Some((pending, state));
                    anyhow::bail!("invalid import confirmation token");
                }
                self.import(state).await?;
            }
            Command::Cancel { operation } => self.cancel(operation).await?,
            Command::Quit => {}
        }
        Ok(Value::Null)
    }

    fn desired_intent(&self) -> &Intent {
        self.transition
            .as_ref()
            .map_or(&self.store.state.intent, |pending| &pending.intent)
    }

    async fn restart_pool_session(&mut self) -> Result<()> {
        let is_pool = |id: &str| {
            self.store
                .state
                .entry(id)
                .is_some_and(|entry| entry.profile.is_xray_pool())
        };
        let active_pool = self
            .active
            .as_ref()
            .is_some_and(|active| is_pool(&active.profile));
        let intent = self.desired_intent().clone();
        let pending_pool =
            self.transition.is_some() && intent.selected.as_deref().is_some_and(is_pool);
        if !active_pool && !pending_pool {
            return Ok(());
        }
        let routing = self.transition.as_ref().map_or_else(
            || self.store.state.routing.clone(),
            |pending| pending.routing.clone(),
        );
        let previous = self
            .transition
            .as_ref()
            .and_then(|pending| pending.previous.clone());
        self.stop_transition(false).await?;
        if active_pool {
            let _ = self.save_traffic();
            self.stop_check(Failure::cancelled()).await;
            self.drop_active();
        }
        if intent.requested {
            self.launch(intent, previous, routing, true).await?;
        } else {
            self.connection().await;
        }
        Ok(())
    }

    async fn connect(&mut self, intent: Intent, routing: Id) -> Result<u64> {
        self.validate_launch(&intent, &routing)?;
        let previous = if self.active.is_none() {
            let previous = self
                .transition
                .as_ref()
                .and_then(|pending| pending.previous.clone())
                .unwrap_or_else(|| self.store.state.intent.clone());
            if self.store.state.intent != intent {
                let mut state = self.store.state.clone();
                state.intent = intent.clone();
                self.store.commit(state)?;
            }
            Some(previous)
        } else {
            None
        };
        self.stop_transition(false).await?;
        self.recovery_attempts = 0;
        self.launch(intent, previous, routing, true).await
    }

    async fn disconnect(&mut self, intent: Intent) -> Result<()> {
        let mut state = self.store.state.clone();
        state.intent = intent;
        self.collect_traffic(&mut state);
        let previous = self
            .transition
            .as_ref()
            .and_then(|pending| pending.previous.as_ref());
        let removed = self.remove_departed_profiles(&mut state, previous);
        self.store.commit(state)?;
        self.stop_transition(false).await?;
        self.stop_check(Failure::cancelled()).await;
        self.drop_active();
        self.recover = None;
        self.connection_error = None;
        self.authorization = None;
        self.connection().await;
        if !removed.is_empty() {
            self.forget_removed_profiles(removed);
            self.changed("subscriptions").await;
        }
        Ok(())
    }

    fn remove_departed_profiles(
        &self,
        state: &mut State,
        previous: Option<&Intent>,
    ) -> HashSet<Id> {
        let mut departing = [
            self.active.as_ref().map(|active| &active.profile),
            Some(&self.store.state.intent)
                .filter(|intent| intent.requested)
                .and_then(|intent| intent.selected.as_ref()),
            previous
                .filter(|intent| intent.requested)
                .and_then(|intent| intent.selected.as_ref()),
        ];
        if state.intent.requested {
            for profile in &mut departing {
                if *profile == state.intent.selected.as_ref() {
                    *profile = None;
                }
            }
        }
        if departing.iter().all(Option::is_none) {
            return HashSet::new();
        }
        state.remove_profiles(|entry| {
            entry.missing_since_revision.is_some() && departing.contains(&Some(&entry.id))
        })
    }

    fn forget_removed_profiles(&mut self, removed: HashSet<Id>) {
        if removed.is_empty() {
            return;
        }
        self.health_by_profile
            .retain(|profile, _| !removed.contains(profile));
        if let Some(scan) = &mut self.scan {
            scan.outcomes
                .retain(|profile, _| !removed.contains(profile));
            scan.cleared.extend(removed);
            self.update_scan_ranks(true);
        }
    }

    async fn stop_transition(&mut self, restore: bool) -> Result<()> {
        if restore
            && let Some(pending) = &self.transition
            && let Some(previous) = &pending.previous
            && &self.store.state.intent != previous
        {
            let mut state = self.store.state.clone();
            state.intent = previous.clone();
            self.store.commit(state)?;
        }
        if let Some(pending) = self.transition.take() {
            let id = pending.task.id;
            let announce = pending.announce;
            drop(pending.task);
            if let Some(capture) = pending.capture_start {
                self.track_cleanup(capture, true);
            }
            if announce {
                self.outcome(id, Err(Failure::cancelled())).await;
            }
        }
        Ok(())
    }

    fn validate_launch(&self, intent: &Intent, routing: &str) -> Result<()> {
        ensure!(
            intent.modes.enabled(),
            "enable Proxy or TUN before connecting"
        );
        let profile = &self
            .store
            .state
            .entry(intent.selected.as_deref().context("no selected profile")?)
            .context("unknown profile")?
            .profile;
        select(profile, self.store.state.settings.preferred_core).map_err(anyhow::Error::msg)?;
        self.store.state.policy(routing)?;
        Ok(())
    }

    async fn launch(
        &mut self,
        intent: Intent,
        previous: Option<Intent>,
        routing: Id,
        announce: bool,
    ) -> Result<u64> {
        let profile = self
            .store
            .state
            .entry(intent.selected.as_deref().context("no selected profile")?)
            .context("unknown profile")?
            .profile
            .clone();
        let core = select(&profile, self.store.state.settings.preferred_core)
            .map_err(anyhow::Error::msg)?
            .core;
        let policy = self.store.state.policy(&routing)?;
        self.recover = None;
        self.connection_error = None;
        self.authorization = None;
        let id = self.next_id();
        let tx = self.completed.clone();
        let runner = self
            .runner
            .clone()
            .with_background_balancing(self.store.state.settings.background_balancing);
        let online = self.network.online();
        let interface = self.network.interface.clone();
        let bind_outbounds = intent.modes.tun
            || self.closing_tun != 0
            || self
                .active
                .as_ref()
                .is_some_and(|active| active.capture.is_some());
        let existing = self
            .active
            .as_ref()
            .filter(|active| {
                let current = Modes {
                    proxy: self.proxy.is_some(),
                    tun: active.capture.is_some(),
                };
                active.usable()
                    && Some(&active.profile) == intent.selected.as_ref()
                    && active.routing == routing
                    && current != intent.modes
                    && (!intent.modes.tun || active.bypass_bound)
            })
            .map(|active| active.epoch);
        let need_capture = intent.modes.tun
            && !self
                .active
                .as_ref()
                .and_then(|active| active.capture.as_ref())
                .is_some_and(|capture| !capture.tun.stopped());
        let (capture_end, capture_start) = if need_capture {
            let (sender, receiver) = watch::channel(None);
            (Some(sender), Some(receiver))
        } else {
            (None, None)
        };
        let proxy_port = self.proxy_addr.port();
        let tun = self.tun.clone();
        let log_context = core_log::Context {
            source: Source::Active,
            session: Some(id),
            operation: announce.then_some(id),
            profile: intent.selected.clone(),
        };
        let handle = tokio::spawn(async move {
            let result = async {
                if !online {
                    return Err(network_failure(false));
                }
                let session = if let Some(epoch) = existing {
                    PreparedSession::Existing(epoch)
                } else {
                    // Entering TUN from an unbound session needs a core with a physical bypass.
                    PreparedSession::New {
                        session: runner
                            .start(
                                &profile,
                                core,
                                &policy,
                                interface.as_deref().filter(|_| bind_outbounds),
                                log_context.clone(),
                            )
                            .await?,
                        bypass_bound: bind_outbounds,
                    }
                };
                let capture = if let Some(capture_end) = capture_end {
                    let relay = Proxy::relay(proxy_port).map_err(|_| {
                        io_failure(Stage::TunSetup, "could not open the internal TUN relay")
                    })?;
                    let tun = tun
                        .start(
                            relay.endpoint,
                            interface.expect("online interface"),
                            runner.logs(),
                            core_log::Context {
                                source: Source::Tun,
                                ..log_context
                            },
                            capture_end,
                            async || {
                                let _ = tx.send(Completion::AuthorizingTun(id)).await;
                            },
                        )
                        .await?;
                    Some(Capture { tun, relay })
                } else {
                    None
                };
                Ok(Prepared { session, capture })
            }
            .await;
            let _ = tx.send(Completion::Started(id, result)).await;
        });
        self.transition = Some(Transition {
            task: Task { id, handle },
            intent,
            previous,
            routing,
            announce,
            capture_start,
        });
        if announce {
            let phase = if existing.is_some() {
                "applying_modes"
            } else {
                "starting_core"
            };
            self.emit(json!({"event":"operation","operation":id,"phase":phase,"core":core,"tun":need_capture})).await;
        }
        self.connection().await;
        Ok(id)
    }

    async fn recover(&mut self) {
        self.recover = None;
        if self.store.state.intent.requested
            && self.active.is_none()
            && self.transition.is_none()
            && self.network.online()
            && let Err(error) = self
                .launch(
                    self.store.state.intent.clone(),
                    None,
                    self.store.state.routing.clone(),
                    false,
                )
                .await
        {
            self.schedule_recovery(operation_failure(Stage::Setup, error.to_string()));
            self.connection().await;
        }
    }

    fn schedule_recovery(&mut self, failure: Failure) {
        let awaiting_authorization = failure.cause == Cause::AuthorizationRequired;
        self.connection_error = Some(failure);
        self.recovery_attempts = self.recovery_attempts.saturating_add(1);
        self.recover =
            (self.store.state.intent.requested && self.network.online() && !awaiting_authorization)
                .then(|| Instant::now() + retry_delay(self.recovery_attempts));
    }

    fn collect_traffic(&self, state: &mut State) -> (u64, u64) {
        if let Some(active) = &self.active
            && let Some(entry) = state
                .profiles
                .iter_mut()
                .find(|entry| entry.id == active.profile)
        {
            let rx = active.traffic.rx.load(Ordering::Relaxed);
            let tx = active.traffic.tx.load(Ordering::Relaxed);
            entry.rx = entry.rx.saturating_add(rx);
            entry.tx = entry.tx.saturating_add(tx);
            return (rx, tx);
        }
        (0, 0)
    }

    fn save_traffic(&mut self) -> Result<()> {
        if let Some(active) = &self.active {
            let mut state = self.store.state.clone();
            let (rx, tx) = self.collect_traffic(&mut state);
            if rx != 0 || tx != 0 {
                self.store.commit(state)?;
                active.traffic.rx.fetch_sub(rx, Ordering::Relaxed);
                active.traffic.tx.fetch_sub(tx, Ordering::Relaxed);
            }
        }
        Ok(())
    }

    async fn stop_check(&mut self, cause: Failure) {
        if let Some(task) = self.checking.take()
            && self.manual_check
        {
            let id = task.id;
            drop(task);
            self.outcome(id, Err(cause)).await;
        }
        self.manual_check = false;
    }

    fn drop_active(&mut self) {
        self.proxy.take();
        self.exit_watch.take();
        self.checking.take();
        self.next_check = None;
        self.traffic_due = None;
        if let Some(mut active) = self.active.take() {
            if let Some(capture) = active.capture.take() {
                self.close_capture(capture);
            }
            let ended = active.session.death();
            drop(active);
            self.track_cleanup(ended, false);
        }
    }

    fn close_capture(&mut self, capture: Capture) {
        let ended = capture.tun.death();
        drop(capture);
        self.track_cleanup(ended, true);
    }

    fn track_cleanup(&mut self, mut ended: watch::Receiver<Option<Failure>>, tun: bool) {
        self.closing += 1;
        if tun {
            self.closing_tun += 1;
        }
        let tx = self.cleanup.clone();
        tokio::spawn(async move {
            let _ = ended.wait_for(Option::is_some).await;
            let _ = tx.send(tun);
        });
    }

    async fn change_network(&mut self, network: Network) {
        self.network = network;
        self.stop_check(network_failure(self.network.online()))
            .await;
        self.stop_scan(network_failure(self.network.online())).await;
        self.health_by_profile.clear();
        let _ = self.stop_transition(false).await;
        let _ = self.save_traffic();
        self.drop_active();
        self.recovery_attempts = 0;
        self.authorization = None;
        self.recover = self.network.online().then(Instant::now);
        self.connection_error = (!self.network.online() && self.store.state.intent.requested)
            .then(|| network_failure(false));
        self.connection().await;
    }

    async fn apply_session(
        &mut self,
        pending: &Transition,
        mut prepared: Prepared,
    ) -> Result<Value, Failure> {
        let modes = pending.intent.modes;
        let reuse = match &prepared.session {
            PreparedSession::Existing(epoch)
                if self
                    .active
                    .as_ref()
                    .is_some_and(|active| active.epoch == *epoch && !active.session.stopped()) =>
            {
                true
            }
            PreparedSession::New { session, .. } if !session.stopped() => false,
            _ => {
                if let Some(capture) = prepared.capture.take() {
                    self.close_capture(capture);
                }
                return Err(Failure::interrupted());
            }
        };
        let result = async {
            if modes.tun
                && !prepared
                    .capture
                    .as_ref()
                    .or_else(|| {
                        self.active
                            .as_ref()
                            .and_then(|active| active.capture.as_ref())
                    })
                    .is_some_and(|capture| !capture.tun.stopped())
            {
                return Err(Failure::interrupted());
            }
            let proxy = if modes.proxy && self.proxy.is_none() {
                Some(Proxy::bind(self.proxy_addr).await.map_err(|_| {
                    io_failure(Stage::Setup, "could not listen on the local proxy address")
                })?)
            } else {
                None
            };
            let mut state = self.store.state.clone();
            state.intent = pending.intent.clone();
            state.routing.clone_from(&pending.routing);
            if !reuse {
                self.collect_traffic(&mut state);
            }
            let removed = self.remove_departed_profiles(&mut state, pending.previous.as_ref());
            self.store
                .commit(state)
                .map_err(|_| io_failure(Stage::Publication, "could not save connection state"))?;
            Ok((proxy, removed))
        }
        .await;
        let (proxy, removed) = match result {
            Ok(proxy) => proxy,
            Err(error) => {
                if let Some(capture) = prepared.capture {
                    self.close_capture(capture);
                }
                return Err(error);
            }
        };
        let previous_proxy = self.proxy.take();
        let proxy = if modes.proxy {
            proxy.or(previous_proxy)
        } else {
            drop(previous_proxy);
            None
        };
        let capture = if modes.tun {
            prepared.capture.or_else(|| {
                self.active
                    .as_mut()
                    .and_then(|active| active.capture.take())
            })
        } else {
            None
        };
        if let PreparedSession::New {
            session,
            bypass_bound,
        } = prepared.session
        {
            self.stop_check(Failure::cancelled()).await;
            self.drop_active();
            self.active = Some(Active {
                epoch: pending.task.id,
                profile: pending
                    .intent
                    .selected
                    .clone()
                    .expect("started a selected profile"),
                routing: pending.routing.clone(),
                fixed_route: self
                    .store
                    .state
                    .policy(&pending.routing)
                    .ok()
                    .filter(|policy| policy.rules.is_empty())
                    .map(|policy| policy.fallback),
                session,
                bypass_bound,
                capture,
                health: Health::Checking,
                failures: 0,
                traffic: Arc::new(Traffic::default()),
                observation: self.watch_session_traffic.then(Arc::default),
            });
            self.traffic_due = Some(Instant::now() + Duration::from_secs(30));
        } else {
            let active = self.active.as_mut().expect("reusing active core");
            let old = std::mem::replace(&mut active.capture, capture);
            if let Some(capture) = old {
                self.close_capture(capture);
            }
        }
        self.proxy = proxy;
        self.forget_removed_profiles(removed);
        self.connection_error = None;
        self.recover = None;
        self.recovery_attempts = 0;
        self.watch_active();
        if reuse {
            self.connection().await;
        } else {
            self.start_check().await;
        }
        self.changed("connection").await;
        let epoch = self.active.as_ref().expect("applied session").epoch;
        Ok(json!({"session":epoch}))
    }

    fn watch_active(&mut self) {
        let id = self.next_id();
        let active = self.active.as_ref().expect("watching active session");
        let tx = self.completed.clone();
        let mut ended = active.session.death();
        let capture_ended = active.capture.as_ref().map(|capture| capture.tun.death());
        self.exit_watch = Some(Task {
            id,
            handle: tokio::spawn(async move {
                let result = tokio::select! {
                    result = ended.wait_for(Option::is_some) => result.ok().and_then(|value| value.clone()).unwrap_or_else(Failure::interrupted),
                    result = async {
                        if let Some(mut capture) = capture_ended {
                            capture.wait_for(Option::is_some).await.ok().and_then(|value|value.clone()).unwrap_or_else(Failure::interrupted)
                        } else { std::future::pending().await }
                    } => result,
                };
                let _ = tx.send(Completion::Exited(id, result)).await;
            }),
        });
    }

    async fn start_check(&mut self) {
        self.next_check = None;
        let Some(active) = self.active.as_ref().filter(|active| active.usable()) else {
            return;
        };
        let session = active.epoch;
        let addr = active.session.gateway;
        let probes = self.store.state.settings.probes.clone();
        let network = self.network.generation;
        let revision = self.store.state.revision;
        let check = self.next_id();
        let tx = self.completed.clone();
        self.checking = Some(Task {
            id: check,
            handle: tokio::spawn(async move {
                let result = http::verify(addr, &probes).await;
                let _ = tx
                    .send(Completion::Verified {
                        check,
                        session,
                        network,
                        revision,
                        completed_at: Instant::now(),
                        result,
                    })
                    .await;
            }),
        });
        self.connection().await;
    }

    async fn verification(
        &mut self,
        check: u64,
        session: u64,
        network: u64,
        revision: u64,
        completed_at: Instant,
        result: Result<Verified, Failure>,
    ) {
        let Some(active) = &mut self.active else {
            return;
        };
        if self.checking.as_ref().is_none_or(|task| task.id != check)
            || active.epoch != session
            || network != self.network.generation
            || !active.usable()
        {
            return;
        }
        self.checking.take();
        let id = active.profile.clone();
        let profile_failure = result
            .as_ref()
            .is_err_and(|failure| failure.scope == Scope::Profile);
        let passed = result.is_ok();
        let manual = std::mem::take(&mut self.manual_check);
        let outcome = manual.then(|| {
            result
                .as_ref()
                .map(|valid| json!(valid))
                .map_err(Clone::clone)
        });
        active.health = match result {
            Ok(result) => {
                active.failures = 0;
                Health::Connected { result }
            }
            Err(failure) => {
                active.failures = active.failures.saturating_add(1);
                Health::VerificationFailed { failure }
            }
        };
        if passed || profile_failure {
            self.health_by_profile.insert(id.clone(), passed);
        }
        self.next_check = Some(completed_at + retry_delay(active.failures));
        self.connection().await;
        if let Some(outcome) = outcome {
            self.outcome(check, outcome).await;
        }
        if profile_failure
            && self.transition.is_none()
            && self.store.state.intent.requested
            && self.store.state.intent.selected.as_ref() == Some(&id)
            && self.store.state.entry(&id).is_some_and(|entry| {
                !entry.failover_attempted
                    && entry
                        .missing_since_revision
                        .is_some_and(|missing| missing <= revision)
            })
        {
            self.failover(id).await;
        }
    }

    async fn failover(&mut self, id: Id) {
        use rand::seq::IndexedRandom;
        let state = &self.store.state;
        let modes = state.intent.modes;
        let mut choices: Vec<_> = state
            .profiles
            .iter()
            .filter(|entry| {
                entry.id != id
                    && entry.missing_since_revision.is_none()
                    && self.health_by_profile.get(&entry.id) != Some(&false)
                    && select(&entry.profile, state.settings.preferred_core)
                        .is_ok_and(|choice| self.runner.require(choice.core).is_ok())
            })
            .collect();
        let estimate = |id: &str| -> Option<_> {
            let entry = state.entry(id)?;
            let chosen = select(&entry.profile, state.settings.preferred_core)
                .ok()?
                .core;
            let revision = entry
                .profile
                .measurement_revision(state.settings.background_balancing);
            state
                .measurements
                .iter()
                .rev()
                .find(|sample| {
                    sample.profile == id
                        && sample.revision == revision
                        && sample.core == chosen
                        && sample.network == self.network.key
                        && sample.endpoint == state.settings.speed_endpoint
                })
                .map(crate::speed::estimate)
        };
        let best = choices.iter().filter_map(|entry| estimate(&entry.id)).min();
        if let Some(best) = best {
            choices.retain(|entry| estimate(&entry.id) == Some(best));
        }
        let replacement = choices
            .choose(&mut rand::rng())
            .map(|entry| (entry.id.clone(), entry.profile.name.clone()));
        let mut state = self.store.state.clone();
        let Some(entry) = state.profiles.iter_mut().find(|entry| entry.id == id) else {
            return;
        };
        entry.failover_attempted = true;
        let name = entry.profile.name.clone();
        if self.store.commit(state).is_err() {
            return;
        }
        self.emit(json!({"event":"notification","kind":"missing_profile_verification_failed","profile":id,"name":name,
            "replacement":replacement.as_ref().map(|(id,name)| json!({"id":id,"name":name}))})).await;
        if let Some((id, _)) = replacement {
            let intent = Intent {
                selected: Some(id),
                requested: true,
                modes,
            };
            let _ = self
                .launch(intent, None, self.store.state.routing.clone(), true)
                .await;
        }
    }

    async fn cancel_refresh(&mut self, source: &str) {
        if let Some(previous) = self.fetches.iter().find_map(|(id, (target, _))| {
            matches!(target,FetchTarget::Refresh { source:current } if current == source)
                .then_some(*id)
        }) {
            self.fetches.remove(&previous);
            self.outcome(previous, Err(Failure::cancelled())).await;
        }
    }

    async fn remove_source(&mut self, source: &str) -> Result<()> {
        let mut state = self.store.state.clone();
        let removed = state.remove_source(source)?;
        let affected = |intent: &Intent| {
            intent
                .selected
                .as_ref()
                .is_some_and(|id| removed.contains(id))
        };
        let selected_removed = affected(&self.store.state.intent);
        let active_removed = self
            .active
            .as_ref()
            .is_some_and(|active| removed.contains(&active.profile));
        let pending_removed = self
            .transition
            .as_ref()
            .is_some_and(|pending| affected(&pending.intent));
        let authorization_removed = self
            .authorization
            .as_ref()
            .is_some_and(|(intent, _)| affected(intent));
        self.store.commit(state)?;

        if active_removed || pending_removed {
            self.stop_transition(false).await?;
        } else if let Some(previous) = self
            .transition
            .as_mut()
            .and_then(|pending| pending.previous.as_mut())
        {
            previous.clear_removed_profile(&removed);
        }
        if active_removed {
            self.stop_check(Failure::cancelled()).await;
            self.drop_active();
        }
        if authorization_removed || active_removed {
            self.authorization = None;
        }
        if selected_removed || active_removed || authorization_removed {
            self.connection_error = None;
            self.recover = None;
            self.recovery_attempts = 0;
        }
        self.attempted_refresh.remove(source);
        self.forget_removed_profiles(removed);
        self.cancel_refresh(source).await;
        self.changed("subscriptions").await;
        if selected_removed || active_removed || pending_removed || authorization_removed {
            self.connection().await;
        }
        Ok(())
    }

    async fn start_fetch(&mut self, target: FetchTarget) -> Result<u64> {
        if let FetchTarget::Refresh { source } = &target {
            self.cancel_refresh(source).await;
        }
        ensure!(
            self.fetches.len() < 4,
            "four subscription operations are already running"
        );
        let url = match &target {
            FetchTarget::Add { url, group } => {
                state::subscription_url(url)?;
                ensure!(
                    group.as_ref().is_none_or(|id| self
                        .store
                        .state
                        .groups
                        .iter()
                        .any(|group| group.id == *id && group.managed_by.is_none())),
                    "expected a manual group"
                );
                url.clone()
            }
            FetchTarget::Refresh { source } => {
                let entry = self
                    .store
                    .state
                    .sources
                    .iter()
                    .find(|entry| entry.id == *source)
                    .context("unknown subscription source")?;
                self.attempted_refresh
                    .insert(source.clone(), chrono::Utc::now().timestamp());
                entry.url.clone()
            }
        };
        let epoch = self.active.as_ref().map(|active| active.epoch);
        let gateway = self
            .active
            .as_ref()
            .map(|active| (active.session.gateway, active.session.lifetime()));
        let operation = self.next_id();
        let identity = self.store.state.settings.identity.clone();
        let tx = self.completed.clone();
        let handle = tokio::spawn(async move {
            let route = gateway.as_ref().map(|(address, _)| *address);
            let fetch = async {
                let result = http::subscription(&url, route, &identity).await?;
                let parsed = tokio::task::spawn_blocking(move || parse(&result.bytes))
                    .await
                    .map_err(|_| io_failure(Stage::Validation, "subscription parser failed"))?;
                Ok((parsed, result.interval))
            };
            let result = if let Some((_, lifetime)) = gateway {
                tokio::select! { biased; _ = lifetime.cancelled() => Err(Failure::interrupted()), result = fetch => result }
            } else {
                fetch.await
            };
            let _ = tx
                .send(Completion::Fetched {
                    operation,
                    epoch,
                    result,
                })
                .await;
        });
        self.fetches.insert(
            operation,
            (
                target,
                Task {
                    id: operation,
                    handle,
                },
            ),
        );
        self.emit(
            json!({"event":"operation","operation":operation,"phase":"fetching","route":epoch}),
        )
        .await;
        Ok(operation)
    }

    fn automatic_refresh(&self) -> Option<(Instant, Id)> {
        let state = &self.store.state;
        if !self.network.online() || !state.settings.auto_refresh || self.fetches.len() >= 4 {
            return None;
        }
        let now = chrono::Utc::now().timestamp();
        state
            .sources
            .iter()
            .filter(|source| {
                source.automatic && !self.fetches.values().any(|(target,_)|
            matches!(target, FetchTarget::Refresh { source:id } if *id == source.id))
            })
            .map(|source| {
                let interval = if state.settings.honor_source_interval {
                    source
                        .advertised_interval_secs
                        .unwrap_or(state.settings.refresh_interval_secs)
                } else {
                    state.settings.refresh_interval_secs
                };
                let last = source
                    .last_refresh
                    .max(self.attempted_refresh.get(&source.id).copied());
                let due = last.map_or(now, |last| last.saturating_add(interval as i64));
                (
                    Instant::now() + Duration::from_secs(due.saturating_sub(now).max(0) as u64),
                    source.id.clone(),
                )
            })
            .min()
    }

    async fn publish_fetch(
        &mut self,
        target: FetchTarget,
        parsed: Import,
        interval: Option<u64>,
    ) -> Result<Value> {
        let mut state = self.store.state.clone();
        let source = match target {
            FetchTarget::Add { url, group } => state.add_source(url, group)?,
            FetchTarget::Refresh { source } => source,
        };
        let rejected: Vec<Rejection> =
            state.publish_source(&source, parsed, chrono::Utc::now().timestamp(), interval)?;
        self.store.commit(state)?;
        self.changed("subscriptions").await;
        Ok(json!({"source":source,"rejected":rejected}))
    }

    async fn start_scan(
        &mut self,
        profiles: Vec<Id>,
        with_deadlines: bool,
        probe_only: bool,
    ) -> Result<u64> {
        ensure!(!profiles.is_empty(), "select at least one profile");
        if !self.network.online() {
            return Err(network_failure(false).into());
        }
        let id = self.next_id();
        let state = &self.store.state;
        let entries: HashMap<_, _> = state
            .profiles
            .iter()
            .map(|entry| (&entry.id, entry))
            .collect();
        let histories: HashMap<_, _> = state
            .measurements
            .iter()
            .filter(|sample| {
                sample.network == self.network.key
                    && sample.endpoint == state.settings.speed_endpoint
            })
            .map(|sample| {
                (
                    (
                        sample.profile.as_str(),
                        sample.core,
                        sample.revision.as_str(),
                    ),
                    sample,
                )
            })
            .collect();
        let mut unique = HashSet::new();
        let mut candidates = Vec::new();
        for id in profiles {
            if !unique.insert(id.clone()) {
                continue;
            }
            let entry = entries.get(&id).context("unknown test profile")?;
            let core = select(&entry.profile, state.settings.preferred_core)
                .map_err(anyhow::Error::msg)?
                .core;
            let revision = entry
                .profile
                .measurement_revision(state.settings.background_balancing);
            let history = histories
                .get(&(id.as_str(), core, revision.as_str()))
                .map(|sample| (*sample).clone());
            candidates.push(Candidate {
                id,
                profile: entry.profile.clone(),
                core,
                history,
            });
        }
        let total = candidates.len();
        let includes_pool = candidates
            .iter()
            .any(|candidate| candidate.profile.is_xray_pool());
        let telemetry = ScanTelemetry::new(total);
        let plan = Plan {
            operation: id,
            runner: self
                .runner
                .clone()
                .with_background_balancing(state.settings.background_balancing),
            network: self.network.key.clone(),
            endpoint: state.settings.speed_endpoint.clone(),
            // Keep probe sockets on the host route even if TUN starts during the scan.
            interface: self.network.interface.clone(),
            with_deadlines,
            deadline_multipliers: state.settings.deadline_multipliers,
            probe_only,
            metered: self.network.metered,
            telemetry: telemetry.clone(),
        };
        self.stop_scan(Failure::cancelled()).await;
        let generation = self.network.generation;
        let tx = self.completed.clone();
        let metrics = telemetry.clone();
        let handle = tokio::spawn(async move {
            let (progress, mut lines) = mpsc::channel(16);
            let result = speed::scan(plan, candidates, progress);
            let mut last = None;
            let mut ticker = tokio::time::interval(Duration::from_millis(250));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            tokio::pin!(result);
            loop {
                tokio::select! {
                    Some(line) = lines.recv() => {
                        if tx.send(Completion::ScanProgress(id,generation,line)).await.is_err() { return; }
                    }
                    _ = ticker.tick() => {
                        let current = metrics.counters();
                        if Some(current) != last {
                            if tx.send(Completion::ScanMetrics(id,generation,current)).await.is_err() { return; }
                            last = Some(current);
                        }
                    }
                    result = &mut result => {
                        while let Ok(line) = lines.try_recv() {
                            if tx.send(Completion::ScanProgress(id,generation,line)).await.is_err() { return; }
                        }
                        let _ = tx.send(Completion::ScanMetrics(id,generation,metrics.counters())).await;
                        let _ = tx.send(Completion::ScanCompleted(id,generation,result)).await;
                        break;
                    }
                }
            }
        });
        self.scan = Some(ActiveScan {
            task: Task { id, handle },
            includes_pool,
            started: Instant::now(),
            with_deadlines,
            probe_only,
            outcomes: BTreeMap::new(),
            cleared: HashSet::new(),
            telemetry,
            ranks: LiveRanks::new(self.ranks(None)),
        });
        self.emit(json!({"event":"operation","operation":id,"phase":"scanning","total":total,"network_generation":generation,"with_deadlines":with_deadlines,"probe_only":probe_only})).await;
        Ok(id)
    }

    async fn clear_stats(&mut self, profiles: Vec<Id>) -> Result<()> {
        let profiles: HashSet<_> = profiles.into_iter().collect();
        ensure!(!profiles.is_empty(), "select at least one profile");
        let mut state = self.store.state.clone();
        let mut matched = false;
        for entry in &mut state.profiles {
            if profiles.contains(&entry.id) {
                matched = true;
                entry.rx = 0;
                entry.tx = 0;
            }
        }
        ensure!(matched, "no selected profiles remain");
        state
            .measurements
            .retain(|sample| !profiles.contains(&sample.profile));
        state
            .scan_outcomes
            .retain(|profile, _| !profiles.contains(profile));
        let active = self
            .active
            .as_mut()
            .filter(|active| profiles.contains(&active.profile));
        let traffic = active.as_ref().map(|active| {
            (
                active.traffic.rx.load(Ordering::Relaxed),
                active.traffic.tx.load(Ordering::Relaxed),
            )
        });
        self.store.commit(state)?;
        if let (Some(active), Some((rx, tx))) = (active, traffic) {
            active.traffic.rx.fetch_sub(rx, Ordering::Relaxed);
            active.traffic.tx.fetch_sub(tx, Ordering::Relaxed);
            if let Health::Connected { result } = &mut active.health {
                result.headers_us = None;
            }
        }
        if let Some(scan) = &mut self.scan {
            scan.outcomes
                .retain(|profile, _| !profiles.contains(profile));
            scan.cleared.extend(profiles);
            self.update_scan_ranks(true);
        }
        self.changed("measurements").await;
        Ok(())
    }

    async fn stop_scan(&mut self, failure: Failure) {
        if let Some(ActiveScan { task, .. }) = self.scan.take() {
            let id = task.id;
            drop(task);
            self.outcome(id, Err(failure)).await;
        }
    }

    async fn publish_scan(
        &mut self,
        id: u64,
        result: ResultSet,
        mut outcomes: BTreeMap<Id, Status>,
    ) {
        let mut state = self.store.state.clone();
        let profiles: HashSet<_> = state.profiles.iter().map(|entry| &entry.id).collect();
        outcomes.retain(|profile, _| profiles.contains(profile));
        let samples: HashMap<_, _> = result
            .samples
            .into_iter()
            .filter(|sample| profiles.contains(&sample.profile))
            .map(|sample| (sample.profile.clone(), sample))
            .collect();
        state.measurements.retain(|old| {
            !matches!(outcomes.get(&old.profile), Some(Status::Failed { key, .. }) if key.matches(old))
                && !samples.get(&old.profile).is_some_and(|sample| same_measurement_scope(old, sample))
        });
        state.measurements.extend(samples.into_values());
        let data = json!({"coverage":result.coverage});
        state.scan_coverage = Some(result.coverage);
        state.scan_outcomes = outcomes
            .into_iter()
            .map(|(profile, status)| {
                let value = json!(Progress {
                    profile: profile.clone(),
                    status
                });
                (profile, value)
            })
            .collect();
        let status = match self.store.commit(state) {
            Ok(()) => {
                if let Some(failure) = result.failure {
                    self.emit(json!({"event":"operation","operation":id,"phase":"failed","failure":failure,"data":data})).await;
                } else {
                    self.outcome(id, Ok(data)).await;
                }
                self.changed("measurements").await;
                return;
            }
            Err(_) => Err(io_failure(
                Stage::Publication,
                "could not publish scan results",
            )),
        };
        self.outcome(id, status).await;
    }

    fn update_scan_ranks(&mut self, publish_delta: bool) {
        if let Some(scan) = &self.scan {
            let next = self.ranks(Some(&scan.outcomes));
            let scan = self.scan.as_mut().unwrap();
            if publish_delta {
                scan.ranks
                    .update(next, scan.task.id, self.network.generation);
            } else {
                // A full snapshot supplies the checkpoint directly to this client.
                scan.ranks.checkpoint(next);
            }
        }
    }

    fn ranks(&self, live: Option<&BTreeMap<Id, Status>>) -> Vec<Rank> {
        let state = &self.store.state;
        let entries: HashMap<_, _> = state
            .profiles
            .iter()
            .map(|entry| (&entry.id, entry))
            .collect();
        let comparable = |sample: &&Measurement| {
            sample.network == self.network.key
                && sample.endpoint == state.settings.speed_endpoint
                && entries.get(&sample.profile).is_some_and(|entry| {
                    let actual = self
                        .active
                        .as_ref()
                        .filter(|active| active.profile == entry.id)
                        .map(|active| active.session.core);
                    let core = actual.or_else(|| {
                        select(&entry.profile, state.settings.preferred_core)
                            .ok()
                            .map(|choice| choice.core)
                    });
                    core == Some(sample.core)
                        && entry
                            .profile
                            .measurement_revision(state.settings.background_balancing)
                            == sample.revision
                })
        };
        let mut current: HashMap<_, _> = state
            .measurements
            .iter()
            .filter(comparable)
            .map(|sample| (&sample.profile, sample))
            .collect();
        for (profile, status) in live.into_iter().flatten() {
            match status {
                Status::Confirmed { measurement } if comparable(&measurement) => {
                    current.insert(profile, measurement);
                }
                Status::Failed { key, .. }
                    if current
                        .get(profile)
                        .is_some_and(|sample| key.matches(sample)) =>
                {
                    current.remove(profile);
                }
                _ => {}
            }
        }
        let mut samples: Vec<_> = state
            .profiles
            .iter()
            .filter_map(|entry| current.get(&entry.id).copied())
            .map(|sample| (speed::estimate(sample), sample))
            .collect();
        samples.sort_by_key(|(estimate, _)| *estimate);
        let mut ranks = Vec::new();
        let mut previous = 0;
        for group in samples.chunk_by(|(left, _), (right, _)| left == right) {
            let place = (2 * previous + group.len() + 1) as f64 / 2.0;
            for (estimate, sample) in group {
                ranks.push(Rank {
                    profile: sample.profile.clone(),
                    place,
                    estimated_ms: estimate.millis(),
                    headers_us: sample.headers_us,
                    mbps: 8.0 * sample.bytes as f64 / sample.body_us as f64,
                });
            }
            previous += group.len();
        }
        ranks
    }

    async fn start_archive(&mut self, path: PathBuf, preview: bool) -> Result<u64> {
        ensure!(
            self.archive.is_none(),
            "an archive operation is already running"
        );
        ensure!(path.is_absolute(), "use an absolute archive path");
        let id = self.next_id();
        let tx = self.completed.clone();
        if !preview {
            self.store.validate_archive_destination(&path)?;
            self.save_traffic()?;
        }
        let state = (!preview).then(|| self.store.state.clone());
        let handle = tokio::spawn(async move {
            let completion = if let Some(state) = state {
                let destination = path.clone();
                let result =
                    tokio::task::spawn_blocking(move || state::prepare_write(&destination, &state))
                        .await;
                Completion::Exported(
                    id,
                    path,
                    result
                        .context("could not prepare archive")
                        .and_then(|value| value),
                )
            } else {
                let result =
                    tokio::task::spawn_blocking(move || state::read_archive(&path).map(Box::new))
                        .await;
                Completion::ArchivePreview(
                    id,
                    result
                        .context("could not read archive")
                        .and_then(|value| value),
                )
            };
            let _ = tx.send(completion).await;
        });
        self.archive = Some(Task { id, handle });
        self.emit(json!({"event":"operation","operation":id,"phase":if preview {"reading_archive"} else {"writing_archive"}})).await;
        Ok(id)
    }

    async fn import(&mut self, state: State) -> Result<()> {
        let enabled = state.settings.autostart;
        self.store.commit(state)?;
        self.stop_transition(false).await?;
        self.stop_check(Failure::cancelled()).await;
        self.drop_active();
        let pending: Vec<_> = self.fetches.drain().map(|(id, _)| id).collect();
        for id in pending {
            self.outcome(id, Err(Failure::cancelled())).await;
        }
        self.archive.take();
        self.stop_scan(Failure::cancelled()).await;
        self.attempted_refresh.clear();
        self.health_by_profile.clear();
        self.recovery_attempts = 0;
        self.connection_error = None;
        self.authorization = None;
        self.recover = Some(Instant::now());
        if platform::autostart(enabled).is_err() {
            self.emit(json!({"event":"diagnostic","failure":io_failure(Stage::Setup,"could not restore desktop autostart")})).await;
        }
        self.changed("all").await;
        self.connection().await;
        Ok(())
    }

    async fn cancel(&mut self, operation: u64) -> Result<()> {
        if self
            .transition
            .as_ref()
            .is_some_and(|pending| pending.task.id == operation)
        {
            self.stop_transition(true).await?;
            if self.active.is_none() && self.store.state.intent.requested {
                self.recover = Some(Instant::now());
            }
            self.connection().await;
        } else if self.manual_check
            && self
                .checking
                .as_ref()
                .is_some_and(|task| task.id == operation)
        {
            self.stop_check(Failure::cancelled()).await;
            self.next_check = self
                .active
                .as_ref()
                .map(|active| Instant::now() + retry_delay(active.failures));
            self.connection().await;
        } else if self
            .scan
            .as_ref()
            .is_some_and(|scan| scan.task.id == operation)
        {
            self.stop_scan(Failure::cancelled()).await;
        } else if self.fetches.remove(&operation).is_some() {
            self.outcome(operation, Err(Failure::cancelled())).await;
        } else if self
            .archive
            .as_ref()
            .is_some_and(|task| task.id == operation)
        {
            self.archive.take();
            self.outcome(operation, Err(Failure::cancelled())).await;
        } else {
            anyhow::bail!("operation is no longer running");
        }
        Ok(())
    }

    async fn complete(&mut self, completion: Completion) {
        match completion {
            Completion::AuthorizingTun(id) => {
                if let Some(pending) = &mut self.transition
                    && pending.task.id == id
                {
                    pending.announce = true;
                    self.emit(
                        json!({"event":"operation","operation":id,"phase":"authorizing_tun"}),
                    )
                    .await;
                }
            }
            Completion::ScanProgress(id, generation, progress) => {
                if generation != self.network.generation {
                    return;
                }
                let Some(ActiveScan {
                    task,
                    outcomes,
                    cleared,
                    ranks,
                    ..
                }) = &mut self.scan
                else {
                    return;
                };
                if task.id != id || cleared.contains(&progress.profile) {
                    return;
                }
                let rank_changed = match &progress.status {
                    Status::Confirmed { .. } => true,
                    Status::Failed { key, .. } => self
                        .store
                        .state
                        .measurements
                        .iter()
                        .any(|sample| key.matches(sample)),
                    _ => false,
                };
                let event = json!({"event":"scan_progress","operation":id,"network_generation":generation,"result":progress});
                let previous = outcomes.insert(progress.profile, progress.status);
                if rank_changed
                    || matches!(
                        previous,
                        Some(Status::Confirmed { .. } | Status::Failed { .. })
                    )
                {
                    ranks
                        .due
                        .get_or_insert_with(|| Instant::now() + RANK_INTERVAL);
                }
                self.emit(event).await;
            }
            Completion::ScanMetrics(id, generation, counters) => {
                if generation == self.network.generation
                    && let Some(scan) = &self.scan
                    && scan.task.id == id
                {
                    let elapsed_ms = scan.started.elapsed().as_millis();
                    self.emit(json!({"event":"scan_metrics","operation":id,"network_generation":generation,
                        "elapsed_ms":elapsed_ms,"rank_revision":scan.ranks.revision,"metrics":counters})).await;
                }
            }
            Completion::ScanCompleted(id, generation, result) => {
                if generation != self.network.generation
                    || self.scan.as_ref().is_none_or(|scan| scan.task.id != id)
                {
                    return;
                }
                let ActiveScan {
                    outcomes, cleared, ..
                } = self.scan.take().unwrap();
                let mut result = result;
                result
                    .samples
                    .retain(|sample| !cleared.contains(&sample.profile));
                self.publish_scan(id, result, outcomes).await;
            }
            Completion::Started(id, result) => {
                if !self
                    .transition
                    .as_ref()
                    .is_some_and(|pending| pending.task.id == id)
                {
                    return;
                }
                let pending = self.transition.take().unwrap();
                let result = match result {
                    Ok(prepared) => self.apply_session(&pending, prepared).await,
                    Err(error) => Err(error),
                };
                if let Err(error) = &result {
                    if error.cause == Cause::AuthorizationRequired {
                        self.authorization = Some((pending.intent, pending.routing));
                        if let Some(previous) = pending.previous
                            && self.store.state.intent != previous
                        {
                            let mut state = self.store.state.clone();
                            state.intent = previous;
                            let _ = self.store.commit(state);
                        }
                    }
                    if self.active.is_some() {
                        self.connection_error = Some(error.clone());
                    } else {
                        self.schedule_recovery(error.clone());
                    }
                    self.connection().await;
                }
                if pending.announce {
                    self.outcome(id, result).await;
                }
            }
            Completion::Exited(id, failure) => {
                if self.exit_watch.as_ref().is_some_and(|watch| watch.id == id) {
                    let _ = self.save_traffic();
                    self.stop_check(failure.clone()).await;
                    self.drop_active();
                    self.schedule_recovery(failure);
                    self.connection().await;
                }
            }
            Completion::Verified {
                check,
                session,
                network,
                revision,
                completed_at,
                result,
            } => {
                self.verification(check, session, network, revision, completed_at, result)
                    .await
            }
            Completion::Fetched {
                operation,
                epoch,
                result,
            } => {
                let Some((target, _)) = self.fetches.remove(&operation) else {
                    return;
                };
                let result = if epoch.is_some()
                    && !self
                        .active
                        .as_ref()
                        .is_some_and(|active| Some(active.epoch) == epoch && active.usable())
                {
                    Err(Failure::interrupted())
                } else {
                    match result {
                        Ok((parsed, interval)) => self
                            .publish_fetch(target, parsed, interval)
                            .await
                            .map_err(|error| {
                                operation_failure(Stage::Publication, error.to_string())
                            }),
                        Err(error) => Err(error),
                    }
                };
                self.outcome(operation, result).await;
            }
            Completion::ArchivePreview(id, result) => {
                if !self.archive.as_ref().is_some_and(|task| task.id == id) {
                    return;
                }
                self.archive.take();
                let result = result.map(|state| {
                    let token = Uuid::new_v4().to_string();
                    let preview = json!({"token":token,"revision":state.revision,"schema":state.schema,
                        "groups":state.groups.len(),"sources":state.sources.len(),"profiles":state.profiles.len(),
                        "credentials":true,"intent":state.intent});
                    self.preview = Some((token,*state));
                    preview
                }).map_err(|error| operation_failure(Stage::Validation,error.to_string()));
                self.outcome(id, result).await;
            }
            Completion::Exported(id, path, result) => {
                if !self.archive.as_ref().is_some_and(|task| task.id == id) {
                    return;
                }
                self.archive.take();
                let result = result
                    .and_then(|file| state::publish(file, &path))
                    .map(|()| Value::Null)
                    .map_err(|_| io_failure(Stage::Publication, "could not write archive"));
                self.outcome(id, result).await;
            }
        }
    }
}

pub fn retry_delay(failures: usize) -> Duration {
    Duration::from_secs(if failures == 0 {
        30
    } else {
        [1, 1, 1, 2, 4, 8, 16, 30][(failures - 1).min(7)]
    })
}

async fn deadline(when: Option<Instant>) {
    if let Some(when) = when {
        sleep_until(when).await;
    } else {
        std::future::pending().await
    }
}

async fn forward_user_traffic(
    proxy: Option<&Proxy>,
    relay: Option<&Proxy>,
    active: Option<&Active>,
) {
    async fn accept(proxy: Option<&Proxy>) -> (&Proxy, tokio::net::TcpStream) {
        let Some(proxy) = proxy else {
            return std::future::pending().await;
        };
        loop {
            if let Ok(stream) = proxy.accept().await {
                return (proxy, stream);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    let (listener, stream) = tokio::select! {
        stream = accept(proxy) => stream,
        stream = accept(relay) => stream,
    };
    if let Some(active) = active {
        listener.forward(
            stream,
            &active.session,
            active.traffic.clone(),
            active.observation.clone(),
        );
    }
}

fn same_measurement_scope(left: &Measurement, right: &Measurement) -> bool {
    left.profile == right.profile
        && left.revision == right.revision
        && left.core == right.core
        && left.endpoint == right.endpoint
        && left.network == right.network
}

fn operation_failure(stage: Stage, message: impl Into<String>) -> Failure {
    Failure::new(Scope::Operation, stage, Cause::InvalidInput, message)
}

fn io_failure(stage: Stage, message: impl Into<String>) -> Failure {
    Failure::new(Scope::Client, stage, Cause::Io, message)
}

pub fn network_failure(changed: bool) -> Failure {
    let (cause, message) = if changed {
        (Cause::NetworkChanged, "host network path changed")
    } else {
        (
            Cause::HostNetworkUnavailable,
            "host network path is unavailable",
        )
    };
    Failure::new(Scope::Network, Stage::Setup, cause, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt, path::Path};
    use tokio::time::advance;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };

    #[tokio::test]
    async fn ending_a_requested_connection_removes_its_missing_profile() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("state");
        let mut store = Store::open(&path).unwrap();
        let mut state = store.state.clone();
        let source = state
            .add_source("https://example.test/subscription".into(), None)
            .unwrap();
        let group = state.sources[0].group.clone();
        let profile = parse(b"socks5://example.invalid:1080").profiles.remove(0);
        let mut entry = state::new_entry(group.clone(), Some(source.clone()), profile);
        entry.missing_since_revision = Some(1);
        let id = entry.id.clone();
        state.profiles.push(entry);
        let profile = parse(b"socks5://example.invalid:1081").profiles.remove(0);
        let replacement = state::new_entry(group, Some(source.clone()), profile);
        let replacement_id = replacement.id.clone();
        state.profiles.push(replacement);
        state.intent = Intent {
            selected: Some(id.clone()),
            requested: true,
            modes: Modes {
                proxy: true,
                tun: false,
            },
        };
        state.scan_outcomes.insert(id.clone(), Value::Null);
        store.commit(state).unwrap();
        let (events, mut output) = mpsc::channel(16);
        let (logs, _subscription) = watch::channel(None);
        let mut control = Control::new(
            store,
            Runner::new(temp.path().into()),
            "127.0.0.1:0".parse().unwrap(),
            Network::default(),
            events,
            logs,
        );

        let switching = control
            .command(Command::Connect {
                profile: replacement_id.clone(),
                mode: None,
            })
            .await
            .unwrap();
        control
            .cancel(switching["operation"].as_u64().unwrap())
            .await
            .unwrap();
        assert_eq!(control.store.state.intent.selected.as_ref(), Some(&id));
        assert!(control.store.state.entry(&id).is_some());

        control
            .command(Command::SetModes {
                proxy: Some(false),
                tun: None,
            })
            .await
            .unwrap();
        assert!(!control.store.state.intent.requested);
        assert!(control.store.state.intent.selected.is_none());
        assert!(control.store.state.entry(&id).is_none());
        assert!(control.store.state.entry(&replacement_id).is_some());
        assert!(!control.store.state.scan_outcomes.contains_key(&id));
        assert_eq!(control.store.state.sources[0].id, source);
        let mut changed = false;
        while let Ok(event) = output.try_recv() {
            changed |= event["domain"] == "subscriptions";
        }
        assert!(changed);
        drop(control);
        let reopened = Store::open(&path).unwrap();
        assert!(reopened.state.entry(&id).is_none());
        assert!(reopened.state.intent.selected.is_none());
    }

    #[test]
    fn live_rank_chunks_are_bounded_and_include_removals() {
        let rank = |i| Rank {
            profile: format!("profile-{i}"),
            place: i as f64 + 1.0,
            estimated_ms: 100.0,
            headers_us: 1000,
            mbps: 20.0,
        };
        let mut live = LiveRanks::new(vec![rank(0), rank(300)]);
        let next: Vec<_> = (0..256).map(rank).collect();
        live.update(next.clone(), 42, 3);
        assert!(live.rows == next);
        assert_eq!(live.revision, 1);
        assert_eq!(live.pending.len(), 2);
        for (i, event) in live.pending.iter().enumerate() {
            assert_eq!(event["operation"], 42);
            assert_eq!(event["network_generation"], 3);
            assert_eq!(event["revision"], 1);
            assert_eq!(event["offset"], 128 * i);
            assert_eq!(event["last"], i == 1);
            assert_eq!(event["changes"].as_array().unwrap().len(), 128);
        }
        assert_eq!(live.pending[0]["changes"][0]["profile"], "profile-1");
        assert_eq!(
            live.pending[1]["changes"][127],
            json!({"profile":"profile-300"})
        );
        live.pending.clear();
        live.update(next, 42, 3);
        assert_eq!(live.revision, 1);
        assert!(live.pending.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn live_rank_control_preserves_global_scope_and_commits_only_on_completion() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("state");
        let mut store = Store::open(&path).unwrap();
        let mut state = store.state.clone();
        let network = Network {
            key: "synthetic-network".into(),
            generation: 3,
            ..Network::default()
        };
        let mut samples = Vec::new();
        for (name, headers_us) in [("First", 10_000), ("Second", 10_000), ("Third", 40_000)] {
            let group = state.group(name.into());
            let profile = parse(b"socks5://example.invalid:1080").profiles.remove(0);
            let entry = state::new_entry(group, None, profile);
            let core = select(&entry.profile, state.settings.preferred_core)
                .unwrap()
                .core;
            samples.push(Measurement {
                profile: entry.id.clone(),
                revision: entry.profile.revision(),
                core,
                endpoint: state.settings.speed_endpoint.clone(),
                network: network.key.clone(),
                headers_us,
                body_us: 100_000,
                bytes: 100_000,
            });
            state.profiles.push(entry);
        }
        state
            .measurements
            .extend([samples[0].clone(), samples[2].clone()]);
        store.commit(state).unwrap();
        let (events, mut output) = mpsc::channel(16);
        let (logs, _subscription) = watch::channel(None);
        let proxy_addr = "127.0.0.1:0".parse().unwrap();
        let runner = Runner::new(temp.path().into());
        let mut control = Control::new(store, runner, proxy_addr, network, events, logs);
        let begin = |control: &mut Control, id| {
            control.scan = Some(ActiveScan {
                task: Task {
                    id,
                    handle: tokio::spawn(std::future::pending()),
                },
                includes_pool: false,
                started: Instant::now(),
                with_deadlines: false,
                probe_only: false,
                outcomes: BTreeMap::new(),
                cleared: HashSet::new(),
                telemetry: ScanTelemetry::new(1),
                ranks: LiveRanks::new(control.ranks(None)),
            });
        };
        let progress = |id, generation| {
            Completion::ScanProgress(
                id,
                generation,
                Progress {
                    profile: samples[1].profile.clone(),
                    status: Status::Confirmed {
                        measurement: samples[1].clone(),
                    },
                },
            )
        };

        begin(&mut control, 41);
        control.complete(progress(41, 2)).await;
        assert!(control.scan.as_ref().unwrap().ranks.due.is_none());
        assert!(output.try_recv().is_err());
        control.complete(progress(41, 3)).await;
        assert_eq!(output.try_recv().unwrap()["event"], "scan_progress");
        let due = control.scan.as_ref().unwrap().ranks.due.unwrap();
        advance(Duration::from_millis(55)).await;
        control.complete(progress(41, 3)).await;
        assert_eq!(control.scan.as_ref().unwrap().ranks.due, Some(due));
        assert_eq!(output.try_recv().unwrap()["event"], "scan_progress");
        deadline(Some(due)).await;
        control.update_scan_ranks(true);
        let scan = control.scan.as_ref().unwrap();
        assert_eq!(scan.ranks.pending.len(), 1);
        assert_eq!(
            scan.ranks
                .rows
                .iter()
                .map(|rank| rank.place)
                .collect::<Vec<_>>(),
            vec![1.5, 1.5, 3.0]
        );
        let checkpoint = |operation, network_generation| Command::ScanRanks {
            operation,
            network_generation,
        };
        let recovered = control.command(checkpoint(41, 3)).await.unwrap();
        assert_eq!(recovered["revision"], 1);
        assert_eq!(recovered["ranks"][0]["place"], 1.5);
        assert!(control.command(checkpoint(41, 2)).await.unwrap().is_null());
        assert_eq!(control.store.state.measurements.len(), 2);

        control
            .command(Command::Cancel { operation: 41 })
            .await
            .unwrap();
        assert_eq!(output.try_recv().unwrap()["phase"], "cancelled");
        assert!(control.command(checkpoint(41, 3)).await.unwrap().is_null());
        assert_eq!(control.ranks(None)[1].place, 2.0);
        begin(&mut control, 42);
        control.complete(progress(41, 3)).await;
        assert!(control.scan.as_ref().unwrap().outcomes.is_empty());
        control.complete(progress(42, 3)).await;
        assert_eq!(output.try_recv().unwrap()["operation"], 42);
        control
            .complete(Completion::ScanCompleted(
                42,
                3,
                ResultSet {
                    samples: vec![samples[1].clone()],
                    coverage: state::ScanCoverage {
                        total: 1,
                        attempted: 1,
                        confirmed: 1,
                        skipped: 0,
                        stop: "completed".into(),
                    },
                    failure: None,
                },
            ))
            .await;
        assert_eq!(output.try_recv().unwrap()["phase"], "completed");
        assert_eq!(output.try_recv().unwrap()["domain"], "measurements");
        assert!(control.command(checkpoint(42, 3)).await.unwrap().is_null());
        let geometry = json!({"width":1080,"height":680});
        let saved = control
            .command(Command::SetUi {
                value: geometry.clone(),
            })
            .await
            .unwrap();
        assert_eq!(saved["ui"], geometry);
        assert!(output.try_recv().is_err());
        assert_eq!(
            control.command(Command::Snapshot).await.unwrap()["ui"],
            geometry
        );
        begin(&mut control, 43);
        control.complete(progress(43, 3)).await;
        assert_eq!(output.try_recv().unwrap()["event"], "scan_progress");
        let cleared = samples[1].profile.clone();
        let mut state = control.store.state.clone();
        for entry in &mut state.profiles {
            entry.rx = 20;
            entry.tx = 80;
        }
        control.store.commit(state).unwrap();
        control
            .command(Command::ClearStats {
                profiles: vec![cleared.clone()],
            })
            .await
            .unwrap();
        assert_eq!(output.try_recv().unwrap()["domain"], "measurements");
        let snapshot = control.command(Command::Snapshot).await.unwrap();
        assert_eq!(snapshot["scan_cleared"], json!([cleared]));
        assert_eq!(snapshot["scan_ranks"].as_array().unwrap().len(), 2);
        control.complete(progress(43, 3)).await;
        assert!(output.try_recv().is_err());
        control
            .complete(Completion::ScanCompleted(
                43,
                3,
                ResultSet {
                    samples: vec![samples[1].clone()],
                    coverage: state::ScanCoverage {
                        total: 1,
                        attempted: 1,
                        confirmed: 1,
                        skipped: 0,
                        stop: "completed".into(),
                    },
                    failure: None,
                },
            ))
            .await;
        drop(control);
        let reopened = Store::open(&path).unwrap();
        assert_eq!(reopened.state.measurements.len(), 2);
        assert!(!reopened.state.scan_outcomes.contains_key(&cleared));
        assert_eq!(reopened.state.entry(&cleared).unwrap().rx, 0);
        assert_eq!(reopened.state.entry(&cleared).unwrap().tx, 0);
        assert_eq!(reopened.state.entry(&samples[0].profile).unwrap().rx, 20);
        assert_eq!(reopened.state.entry(&samples[0].profile).unwrap().tx, 80);
        assert_eq!(reopened.state.ui, geometry);
    }

    fn executable(path: &Path, script: &str) {
        fs::write(path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    async fn finish_transition(control: &mut Control) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while control.transition.is_some() {
                let result = control.rx.recv().await.unwrap();
                control.complete(result).await;
            }
        })
        .await
        .unwrap();
    }

    async fn socks_client(proxy: &Proxy, active: &Active) -> TcpStream {
        let mut client = TcpStream::connect(proxy.endpoint).await.unwrap();
        proxy.forward(
            proxy.accept().await.unwrap(),
            &active.session,
            active.traffic.clone(),
            None,
        );
        client.write_all(&[5, 1, 0]).await.unwrap();
        let mut reply = [0; 2];
        tokio::time::timeout(Duration::from_secs(2), client.read_exact(&mut reply))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply, [5, 0]);
        client
    }

    #[tokio::test]
    async fn changing_entrypoints_preserves_the_applied_session_on_failure_and_cancel() {
        let temp = tempfile::tempdir().unwrap();
        let mut store = Store::open(&temp.path().join("state")).unwrap();
        let mut state = store.state.clone();
        state.settings.probes[0].url = "https://127.0.0.1:1/".into();
        state.settings.probes.truncate(1);
        let group = state.group("Manual".into());
        let profile = parse(b"socks5://127.0.0.1:3000").profiles.remove(0);
        let entry = state::new_entry(group, None, profile);
        let profile = entry.id.clone();
        state.profiles.push(entry);
        state.intent.modes.proxy = true;
        store.commit(state).unwrap();

        executable(
            &temp.path().join("xray"),
            r#"#!/usr/bin/env python3
import json, select, socket, threading

def reply(stream):
    with stream:
        if stream.recv(3, socket.MSG_WAITALL) == b"\x05\x01\x00":
            stream.sendall(b"\x05\x00")
            while data := stream.recv(4096):
                stream.sendall(data)

listeners = []
for inbound in json.load(open("config.json"))["inbounds"]:
    listener = socket.create_server(("127.0.0.1", inbound["port"]))
    listeners.append(listener)
while True:
    for listener in select.select(listeners, [], [])[0]:
        threading.Thread(target=reply, args=(listener.accept()[0],), daemon=True).start()
"#,
        );
        let helper = temp.path().join("fake-helper");
        executable(&helper, "#!/bin/sh\nexit 126\n");
        let occupied = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = occupied.local_addr().unwrap();
        drop(occupied);
        let network = Network {
            interface: Some("lo".into()),
            ..Network::default()
        };
        let (events, _output) = mpsc::channel(128);
        let (logs, _subscription) = watch::channel(None);
        let runner = Runner::new(temp.path().into()).with_proxy_port(proxy_addr.port());
        let mut control = Control::new(store, runner, proxy_addr, network, events, logs);
        control.tun.helper = Some(helper.clone());

        control
            .command(Command::Connect {
                profile: profile.clone(),
                mode: None,
            })
            .await
            .unwrap();
        finish_transition(&mut control).await;
        let active = control.active.as_ref().unwrap();
        let original = active.epoch;
        let mut public = socks_client(control.proxy.as_ref().unwrap(), active).await;

        control
            .command(Command::SetModes {
                proxy: None,
                tun: Some(true),
            })
            .await
            .unwrap();
        assert_eq!(
            control.connection_json()["pending_intent"]["modes"],
            json!({"proxy":true,"tun":true})
        );
        assert_eq!(
            control.connection_json()["active"]["modes"],
            json!({"proxy":true,"tun":false})
        );
        finish_transition(&mut control).await;
        assert_eq!(
            control.connection_json()["failure"]["cause"],
            "authorization_required"
        );
        assert_eq!(control.active.as_ref().unwrap().epoch, original);
        assert_eq!(control.store.state.intent.modes, Mode::Proxy.into());

        let started = temp.path().join("helper-started");
        executable(
            &helper,
            &format!(
                "#!/bin/sh\nread -r setup\ntouch '{}'\ncat >/dev/null\n",
                started.display()
            ),
        );
        let operation = control.command(Command::AuthorizeTun).await.unwrap()["operation"]
            .as_u64()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !started.is_file() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        control
            .command(Command::Cancel { operation })
            .await
            .unwrap();
        assert!(control.transition.is_none());
        assert_eq!(control.active.as_ref().unwrap().epoch, original);
        assert_eq!(control.store.state.intent.modes, Mode::Proxy.into());
        public.write_all(b"still routed").await.unwrap();
        let mut echo = [0; 12];
        tokio::time::timeout(Duration::from_secs(2), public.read_exact(&mut echo))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&echo, b"still routed");

        let superseded = control
            .command(Command::SetModes {
                proxy: None,
                tun: Some(true),
            })
            .await
            .unwrap()["operation"]
            .as_u64()
            .unwrap();
        assert!(
            control
                .command(Command::SetModes {
                    proxy: None,
                    tun: Some(false)
                })
                .await
                .unwrap()
                .is_null()
        );
        control
            .complete(Completion::Started(superseded, Err(Failure::interrupted())))
            .await;
        assert_eq!(control.active.as_ref().unwrap().epoch, original);
        assert!(control.connection_error.is_none());

        executable(
            &helper,
            "#!/bin/sh\nread -r setup\nprintf 'ready\\n'\ncat >/dev/null\n",
        );
        let hold_test_traffic = control.runner.test_lease().await;
        let scan = control
            .start_scan(vec![profile.clone()], true, true)
            .await
            .unwrap();
        control
            .command(Command::SetModes {
                proxy: None,
                tun: Some(true),
            })
            .await
            .unwrap();
        finish_transition(&mut control).await;
        assert_eq!(control.scan.as_ref().unwrap().task.id, scan);
        control
            .command(Command::Cancel { operation: scan })
            .await
            .unwrap();
        drop(hold_test_traffic);
        let active = control.active.as_ref().unwrap();
        let both = active.epoch;
        let gateway = active.session.gateway;
        assert_eq!(
            control.connection_json()["active"]["modes"],
            json!({"proxy":true,"tun":true})
        );
        let relay = &active.capture.as_ref().unwrap().relay;
        assert_ne!(relay.endpoint, proxy_addr);
        let mut captured = socks_client(relay, active).await;
        let mut public = socks_client(control.proxy.as_ref().unwrap(), active).await;

        control
            .command(Command::SetModes {
                proxy: Some(false),
                tun: None,
            })
            .await
            .unwrap();
        finish_transition(&mut control).await;
        let active = control.active.as_ref().unwrap();
        assert_eq!(active.epoch, both);
        assert_eq!(active.session.gateway, gateway);
        assert!(control.connection_json()["active"]["proxy"].is_null());
        assert_eq!(
            control.connection_json()["active"]["modes"],
            json!({"proxy":false,"tun":true})
        );
        assert!(TcpStream::connect(proxy_addr).await.is_err());
        assert!(
            matches!(tokio::time::timeout(Duration::from_secs(2), public.read_u8()).await.unwrap(),
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof)
        );
        captured.write_u8(42).await.unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), captured.read_u8())
                .await
                .unwrap()
                .unwrap(),
            42
        );

        let occupied = TcpListener::bind(proxy_addr).await.unwrap();
        control
            .command(Command::SetModes {
                proxy: Some(true),
                tun: None,
            })
            .await
            .unwrap();
        finish_transition(&mut control).await;
        assert_eq!(control.active.as_ref().unwrap().epoch, both);
        assert_eq!(control.store.state.intent.modes, Mode::Tun.into());
        assert!(control.connection_json()["active"]["proxy"].is_null());
        drop(occupied);

        control
            .command(Command::SetModes {
                proxy: Some(true),
                tun: Some(false),
            })
            .await
            .unwrap();
        finish_transition(&mut control).await;
        assert_eq!(control.active.as_ref().unwrap().epoch, both);
        let _ = socks_client(
            control.proxy.as_ref().unwrap(),
            control.active.as_ref().unwrap(),
        )
        .await;
        control
            .command(Command::SetModes {
                proxy: Some(false),
                tun: None,
            })
            .await
            .unwrap();
        assert_eq!(
            control.store.state.intent,
            Intent {
                selected: Some(profile),
                ..Intent::default()
            }
        );
        assert!(control.active.is_none());
        assert!(control.recover.is_none());
        assert!(TcpStream::connect(proxy_addr).await.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn verification_delay_schedule_reaches_cap_and_restarts_after_success() {
        let expected = [1, 1, 1, 2, 4, 8, 16, 30, 30, 30, 30, 1];
        let failures = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 0, 1];
        for (failures, seconds) in failures.into_iter().zip(expected) {
            let time = Instant::now();
            let check = tokio::spawn(deadline(Some(time + retry_delay(failures))));
            advance(Duration::from_secs(seconds) - Duration::from_millis(1)).await;
            assert!(!check.is_finished());
            advance(Duration::from_millis(1)).await;
            check.await.unwrap();
            assert_eq!(time.elapsed(), Duration::from_secs(seconds));
        }
    }
}
