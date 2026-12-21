mod paste;
mod undo;
use paste::ManualGroup;

use crate::{
    adapter::{Core, select, select_with_profile},
    connections::Connections,
    core_log::{self, Source},
    failure::{Cause, Failure, Scope, Stage},
    http::{self, Verified},
    platform::Network,
    profile::{Import, parse},
    refresh::ChunkedLoader,
    routing::{self, Action, Document, Matcher, RulesetRef, Rulesets},
    ruleset,
    runtime::{ConfiguredCore, CoreRequest, Proxy, Runner, Session, Traffic},
    speed::{
        self, Candidate, History, Plan, Progress, Rank, ResultSet, ScanCounters, ScanTelemetry,
        Status,
    },
    state::{self, Id, Intent, Mode, Modes, Routing, Settings, State, Store},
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
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub const MAX_REQUEST_BYTES: usize = 32 * 1024 * 1024;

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
    SettingsContext,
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
    Undo,
    ReorderGroups {
        groups: Vec<Id>,
    },
    InspectPaste {
        text: String,
    },
    ImportText {
        text: String,
        name: Option<String>,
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
    RemoveSources {
        sources: HashSet<Id>,
    },
    SourceUrls {
        sources: Vec<Id>,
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
    RemoveRouting {
        route: Id,
    },
    ApplyRouting {
        route: Id,
    },
    InspectRulesets {
        route: Option<Id>,
        text: String,
    },
    RefreshRulesets {
        text: String,
    },
    ApplySettings {
        settings: Settings,
    },
    SetUi {
        value: Value,
    },
    ProfileUrl {
        profile: Id,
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

impl Health {
    fn indicator(&self) -> &'static str {
        match self {
            Self::Checking => "checking",
            Self::Connected { .. } => "connected",
            Self::VerificationFailed { failure }
                if matches!(
                    failure.scope,
                    Scope::Client | Scope::Network | Scope::Service
                ) =>
            {
                "unavailable"
            }
            Self::VerificationFailed { .. } => "verification_failed",
        }
    }
}

fn profile_failure_key(outcome: &Value) -> Option<&Value> {
    match outcome["outcome"].as_str() {
        Some("probe_failed" | "failed") if outcome["failure"]["scope"] == "profile" => {
            outcome.get("key")
        }
        Some("deferred" | "screening") => outcome.get("last_failure_key"),
        _ => None,
    }
}

struct Verification {
    core: Core,
    revision: String,
    passed: bool,
    completed_at: Instant,
}

struct Active {
    epoch: u64,
    profile: Id,
    profile_revision: String,
    routing: RoutingTarget,
    rulesets: Rulesets,
    fixed_route: Option<Action>,
    session: Session,
    bypass_bound: bool,
    capture: Option<Capture>,
    health: Health,
    failures: usize,
    traffic: Arc<Traffic>,
    observation: Option<Observation>,
}

struct TrafficDelta {
    traffic: Arc<Traffic>,
    rx: u64,
    tx: u64,
}

impl TrafficDelta {
    fn read(traffic: &Arc<Traffic>) -> Self {
        Self {
            traffic: traffic.clone(),
            rx: traffic.rx.load(Ordering::Relaxed),
            tx: traffic.tx.load(Ordering::Relaxed),
        }
    }

    fn subtract(self) {
        self.traffic.rx.fetch_sub(self.rx, Ordering::Relaxed);
        self.traffic.tx.fetch_sub(self.tx, Ordering::Relaxed);
    }
}

struct Observation {
    connections: Arc<Connections>,
    routing_revision: u64,
}

impl Observation {
    fn new(session: &Session) -> Self {
        Self {
            connections: Arc::default(),
            routing_revision: session.routing_revision(),
        }
    }
}

impl Active {
    fn gateway(&self) -> http::Gateway {
        (self.session.gateway, self.session.gateway_lifetime())
    }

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

#[derive(Clone, PartialEq, Eq)]
struct RoutingTarget {
    route: Id,
    block_quic: bool,
}

struct Transition {
    task: Task,
    intent: Intent,
    previous: Option<Intent>,
    routing: RoutingTarget,
    remove_routing: Option<Id>,
    core: Core,
    announce: bool,
    routing_only: bool,
    refreshing_rulesets: bool,
    capture_start: Option<watch::Receiver<Option<Failure>>>,
    routing_cleanup: Option<RoutingCleanup>,
}

struct RoutingCleanup {
    cancel: CancellationToken,
    done: watch::Receiver<Option<Failure>>,
}

enum SessionChange {
    Connection,
    Routing,
    Refresh(u64, Rulesets),
}

struct Capture {
    tun: Tun,
    relay: Proxy,
}

struct Prepared {
    profile: Id,
    profile_revision: String,
    session: ConfiguredCore,
    capture: Option<Capture>,
    rulesets: Rulesets,
    ruleset_updates: Rulesets,
    fixed_route: Option<Action>,
}

enum FetchTarget {
    Add { url: String, group: Option<Id> },
    Refresh { source: Id },
}

#[derive(Clone, Eq, Hash, PartialEq)]
enum RefreshSource {
    Subscription(Id),
    Ruleset(String),
}

struct RulesetRefresh {
    task: Task,
    result: Option<Result<Rulesets, Failure>>,
}

enum Completion {
    TunProgress(u64, crate::tun::Phase),
    PreparingSession {
        operation: u64,
        phase: &'static str,
        core: Core,
        tun: bool,
    },
    Rulesets(u64, Result<Rulesets, Failure>, Vec<Failure>),
    Fetching(u64),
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
    uses_balancing_setting: bool,
    started: Instant,
    with_deadlines: bool,
    probe_only: bool,
    outcomes: BTreeMap<Id, Progress>,
    cleared: HashSet<Id>,
    telemetry: Arc<ScanTelemetry>,
    ranks: LiveRanks,
}

const RANK_INTERVAL: Duration = Duration::from_millis(100);
const RANK_CHUNK_SIZE: usize = 128;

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
    history: undo::History,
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
    previous_traffic: Vec<(Id, Arc<Traffic>)>,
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
    loader: Arc<ChunkedLoader>,
    fetches: HashMap<u64, (FetchTarget, Task)>,
    attempted_refresh: HashMap<RefreshSource, i64>,
    ruleset_sources: BTreeMap<String, RulesetRef>,
    ruleset_refresh: Option<RulesetRefresh>,
    archive: Option<Task>,
    scan: Option<ActiveScan>,
    preview: Option<(Id, State)>,
    health_by_profile: HashMap<Id, Verification>,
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
        let ruleset_sources = saved_ruleset_sources(&store.state);
        Self {
            history: undo::History::default(),
            loader: Arc::new(ChunkedLoader::new(store.state.settings.refresh_parallelism)),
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
            previous_traffic: Vec::new(),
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
            ruleset_sources,
            ruleset_refresh: None,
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
        self.emit(json!({
            "event":"hello", "protocol":1, "proxy":null, "max_request_bytes":MAX_REQUEST_BYTES,
            "capabilities":["core_logs","connection_modes","session_traffic","speedtest","defaults","settings_context"],
            "catalog":{
                "cores":Core::ALL.map(Core::description),
                "routes":routing::BUILTINS,
                "new_route_text":format!("{}\n", routing::DIRECT),
                "routing_help":routing::COPY_HELP,
            }
        }))
            .await;
        if self
            .store
            .set_autostart(self.store.state.settings.autostart)
            .is_err()
        {
            self.emit(json!({"event":"diagnostic","failure":io_failure(Stage::Setup, "could not reconcile desktop autostart")})).await;
        }
        self.connection().await;
        loop {
            let auto = self.next_refresh();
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
                _ = std::future::ready(()), if self.transition.is_none()
                    && self.ruleset_refresh.as_ref().is_some_and(|refresh| refresh.result.is_some()) => {
                    let mut refresh = self.ruleset_refresh.take().expect("ready ruleset refresh");
                    self.finish_ruleset_refresh(refresh.task.id, refresh.result.take().expect("ready result")).await;
                }
                _ = deadline(auto) => self.refresh_due_sources().await,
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

    fn operation_failure(id: u64, failure: Failure) -> Value {
        let phase = if failure.cause == Cause::Cancelled {
            "cancelled"
        } else {
            "failed"
        };
        json!({"event":"operation","operation":id,"phase":phase,"failure":failure})
    }

    async fn outcome(&self, id: u64, result: Result<Value, Failure>) {
        let value = match result {
            Ok(data) => json!({"event":"operation","operation":id,"phase":"completed","data":data}),
            Err(failure) => Self::operation_failure(id, failure),
        };
        self.emit(value).await;
    }

    async fn starting(&self, id: u64, phase: &str, core: Core, tun: bool) {
        self.emit(json!({"event":"operation","operation":id,"phase":phase,"core":core,"tun":tun}))
            .await;
    }

    fn connection_json(&self) -> Value {
        let usable = self.active.as_ref().filter(|active| active.usable());
        let active = usable.map(|active| {
            let until = self.next_check.map(|when| when.saturating_duration_since(Instant::now()).as_millis());
            let proxy = self.proxy.as_ref().map(|proxy| proxy.endpoint);
            let modes = Modes { proxy: proxy.is_some(), tun: active.capture.is_some() };
            json!({"session":active.epoch,"profile":active.profile,"core":active.session.core,"modes":modes,"proxy":proxy,
                "routing":active.routing.route,"health":active.health,"checking":self.checking.is_some(),"check_in_ms":until,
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
        let intent = &self.store.state.intent;
        let desired = self.desired_intent();
        let indicator = match usable {
            Some(active) => {
                Some(json!({"profile":active.profile,"state":active.health.indicator()}))
            }
            None if phase == "waiting_for_network" => intent
                .selected
                .as_ref()
                .map(|id| json!({"profile":id,"state":"verification_failed"})),
            None => None,
        };
        json!({"intent":intent,"network":self.network,"pending":self.transition.as_ref().map(|pending| pending.task.id),
            "can_connect":desired.modes.enabled(),
            "can_disconnect":intent.requested || desired.requested || usable.is_some(),
            "indicator":indicator,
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
        let revision = active.session.routing_revision();
        let route = active
            .fixed_route
            .filter(|_| revision == observed.routing_revision && revision % 2 == 0);
        let connections = observed.connections.snapshot(route);
        let relay = observed.connections.bytes();
        let proxy_bytes = (route == Some(Action::Proxy)).then_some(relay);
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

    fn matches_measurement(&self, entry: &state::Entry, core: Core, key: &Value) -> bool {
        let settings = &self.store.state.settings;
        key["profile"] == entry.id
            && key["network"] == self.network.key
            && key["endpoint"] == settings.speed_endpoint
            && key["core"] == json!(core)
            && key["revision"]
                == entry
                    .profile
                    .measurement_revision(settings.background_balancing)
    }

    fn current_outcome(&self, entry: &state::Entry, core: Option<Core>) -> Option<&Value> {
        let outcome = self.store.state.scan_outcomes.get(&entry.id)?;
        let key = outcome.get("key").or_else(|| outcome.get("measurement"))?;
        self.matches_measurement(entry, core?, key)
            .then_some(outcome)
    }

    fn known_failure(&self, entry: &state::Entry, core: Core) -> bool {
        if let Some(check) = self.health_by_profile.get(&entry.id)
            && check.core == core
            && check.revision == entry.profile.revision()
        {
            return !check.passed;
        }
        self.store
            .state
            .scan_outcomes
            .get(&entry.id)
            .and_then(profile_failure_key)
            .is_some_and(|key| self.matches_measurement(entry, core, key))
    }

    fn snapshot(&self) -> Value {
        let state = &self.store.state;
        let mut scan_outcomes = BTreeMap::new();
        let mut profile_counts = HashMap::new();
        let profiles: Vec<_> = state.profiles.iter().map(|entry| {
            *profile_counts.entry(entry.group.as_str()).or_insert(0usize) += 1;
            let portable = entry.profile.portable();
            let portable = portable.as_deref().map_err(|&error| error);
            let adapter = select_with_profile(&entry.profile, portable, state.settings.preferred_core).ok();
            if let Some(outcome) = self.current_outcome(entry, adapter.as_ref().map(|choice| choice.core)) {
                scan_outcomes.insert(&entry.id, outcome);
            }
            json!({
                "id":entry.id,"group":entry.group,"source":entry.source,"name":entry.profile.name,"protocol":entry.profile.protocol(),
                "missing":entry.missing_since_revision.is_some(),"rx":entry.rx,"tx":entry.tx,
                "has_profile_url":entry.profile.has_connection_url(portable),"adapter":adapter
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
                        active
                            .observation
                            .get_or_insert_with(|| Observation::new(&active.session));
                    } else if let Some(observation) = active.observation.take() {
                        observation.connections.pause();
                    }
                }
                return Ok(self.session_traffic());
            }

            Command::SubscribeCoreLogs { enabled, after } => {
                self.log_subscription.send_replace(enabled.then_some(after));
            }
            Command::Defaults | Command::SettingsContext => {
                let mut defaults = Settings::default();
                defaults.identity.hwid = self.store.state.settings.identity.hwid.clone();
                if matches!(command, Command::SettingsContext) {
                    return Ok(json!({
                        "defaults":defaults,
                        "max_refresh_parallelism":Settings::MAX_REFRESH_PARALLELISM,
                        "happ_user_agent":defaults.identity.user_agent(http::happ_day()),
                    }));
                }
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
                let id = self.connect(intent, self.desired_routing()).await?;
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
                    let id = self.connect(intent, self.desired_routing()).await?;
                    return Ok(json!({"operation":id}));
                } else {
                    let routing = self.desired_routing();
                    self.validate_launch(&intent, &routing.route)?;
                    self.stop_transition(true).await?;
                    self.recovery_attempts = 0;
                    if self.active.as_ref().is_some_and(Active::usable)
                        && self.store.state.intent == intent
                        && self.committed_routing() == routing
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
                let (intent, route) = self
                    .authorization
                    .clone()
                    .context("no TUN authorization to retry")?;
                let id = self
                    .connect(
                        intent,
                        RoutingTarget {
                            route,
                            ..self.committed_routing()
                        },
                    )
                    .await?;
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
                self.history.added(undo::Addition {
                    group: Some(group.clone()),
                    ..Default::default()
                });
                self.changed("groups").await;
                return Ok(json!({"group":group}));
            }
            Command::Undo => return Ok(json!({"undone":self.undo().await?})),
            Command::ReorderGroups { groups } => {
                let previous: Vec<_> = self
                    .store
                    .state
                    .groups
                    .iter()
                    .map(|g| g.id.clone())
                    .collect();
                if previous == groups {
                    return Ok(Value::Null);
                }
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
                self.history.reordered(previous);
                self.changed("groups").await;
            }
            Command::InspectPaste { text } => {
                return Ok(json!({"subscriptions":paste::subscription_count(&text)}));
            }
            Command::ImportText { text, name } => {
                let target = name.map(ManualGroup::New);
                return self.paste(&text, target).await;
            }
            Command::Paste { group, text } => {
                return self.paste(&text, Some(ManualGroup::Existing(group))).await;
            }
            Command::AddSubscription { url, group } => {
                let id = self.start_fetch(FetchTarget::Add { url, group }).await?;
                self.history.added(undo::Addition {
                    pending: HashSet::from([id]),
                    ..Default::default()
                });
                return Ok(json!({"operation":id}));
            }
            Command::Refresh { source } => {
                let id = self.start_fetch(FetchTarget::Refresh { source }).await?;
                return Ok(json!({"operation":id}));
            }
            Command::RemoveSource { source } => {
                self.remove_sources(HashSet::from([source])).await?
            }
            Command::RemoveSources { sources } => self.remove_sources(sources).await?,
            Command::SourceUrls { sources } => {
                let urls: HashMap<_, _> = self
                    .store
                    .state
                    .sources
                    .iter()
                    .map(|source| (&source.id, &source.url))
                    .collect();
                let ordered = sources
                    .iter()
                    .map(|id| urls.get(id).context("unknown subscription source"))
                    .collect::<Result<Vec<_>>>()?;
                return Ok(json!({"subscription_urls":ordered}));
            }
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
                Document::parse(&text)?;
                let name = name.trim().to_owned();
                ensure!(!name.is_empty(), "expected a routing name");
                let normalized = name.to_lowercase();
                let mut state = self.store.state.clone();
                ensure!(
                    !routing::BUILTINS
                        .iter()
                        .any(|rule| rule.name.to_lowercase() == normalized)
                        && !state.rules.iter().any(|item| {
                            Some(&item.id) != route.as_ref()
                                && item.name.trim().to_lowercase() == normalized
                        }),
                    "a routing profile with this name already exists"
                );
                let key = if let Some(key) = route {
                    ensure!(
                        routing::builtin(&key).is_none(),
                        "built-in policies are read-only"
                    );
                    let item = state
                        .rules
                        .iter_mut()
                        .find(|item| item.id == key)
                        .context("unknown routing profile")?;
                    ensure!(
                        state.routing != key
                            && !self
                                .transition
                                .as_ref()
                                .is_some_and(|pending| pending.routing.route == key),
                        "save edits to an applied policy under a new ID"
                    );
                    item.name = name;
                    item.text = text;
                    key
                } else {
                    let key = state::new_id();
                    state.rules.push(Routing {
                        id: key.clone(),
                        name,
                        text,
                    });
                    key
                };
                self.store.commit(state)?;
                self.ruleset_sources = saved_ruleset_sources(&self.store.state);
                self.changed("routing").await;
                return Ok(json!({"route":key}));
            }
            Command::RemoveRouting { route } => {
                if let Some(operation) = self.remove_routing(route).await? {
                    return Ok(json!({"operation":operation}));
                }
            }
            Command::ApplyRouting { route } => {
                let routing = RoutingTarget {
                    route,
                    ..self.desired_routing()
                };
                if let Some(operation) = self.apply_routing(routing).await? {
                    return Ok(json!({"operation":operation}));
                }
            }
            Command::InspectRulesets { route, text } => {
                let document = Document::parse(&text)?;
                let applied = self
                    .active
                    .as_ref()
                    .filter(|active| Some(&active.routing.route) == route.as_ref());
                let rulesets: Vec<_> = document
                    .sources()
                    .map(|source| {
                        let cached = applied
                            .and_then(|active| active.rulesets.get(source.key()))
                            .or_else(|| self.store.state.rulesets.get(source.key()));
                        json!({"line":source.line,"rules":cached.map(|entry|
                        entry.rules.iter().map(Matcher::to_rule).collect::<Vec<_>>().join("\n"))})
                    })
                    .collect();
                return Ok(json!({"rulesets":rulesets}));
            }
            Command::RefreshRulesets { text } => {
                let document = Document::parse(&text)?;
                let sources: Vec<_> = document.sources().cloned().collect();
                ensure!(
                    !sources.is_empty(),
                    "the routing profile contains no ruleset links"
                );
                if self
                    .transition
                    .as_ref()
                    .is_some_and(|pending| pending.refreshing_rulesets)
                {
                    self.stop_transition(false).await?;
                    self.connection().await;
                }
                let id = self.start_ruleset_refresh(sources, false).await;
                return Ok(json!({"operation":id}));
            }
            Command::ApplySettings { settings } => {
                settings.validate()?;
                let mut state = self.store.state.clone();
                let mut routing = self.desired_routing();
                let stage_quic = (self.active.is_some() || self.transition.is_some())
                    && settings.block_quic != routing.block_quic;
                routing.block_quic = settings.block_quic;
                let verify_changed = settings.probes != state.settings.probes;
                let balancing_changed =
                    settings.background_balancing != state.settings.background_balancing;
                let autostart_changed = settings.autostart != state.settings.autostart;
                let preferred_changed = settings.preferred_core != state.settings.preferred_core;
                if autostart_changed {
                    self.store.set_autostart(settings.autostart).map_err(|_| {
                        io_failure(Stage::Setup, "could not update desktop autostart")
                    })?;
                }
                state.settings = settings;
                if self.active.is_some() || self.transition.is_some() {
                    state.settings.block_quic = self.store.state.settings.block_quic;
                }
                if let Err(error) = self.store.commit(state) {
                    if autostart_changed {
                        let _ = self
                            .store
                            .set_autostart(self.store.state.settings.autostart);
                    }
                    return Err(error);
                }
                self.loader
                    .set_limit(self.store.state.settings.refresh_parallelism);
                let mut operation = None;
                if balancing_changed {
                    self.health_by_profile.retain(|id, _| {
                        self.store
                            .state
                            .entry(id)
                            .is_some_and(|entry| !entry.profile.supports_background_balancing())
                    });
                    if self
                        .scan
                        .as_ref()
                        .is_some_and(|scan| scan.uses_balancing_setting)
                    {
                        self.stop_scan(Failure::cancelled()).await;
                    }
                    operation = self.restart_balancing_session(&routing).await?;
                }
                if stage_quic && operation.is_none() {
                    operation = self.apply_routing(routing).await?;
                }
                if preferred_changed && operation.is_none() {
                    operation = self.apply_preferred_core().await?;
                }
                if verify_changed && self.active.is_some() {
                    self.stop_check(Failure::cancelled()).await;
                    self.active.as_mut().unwrap().health = Health::Checking;
                    self.start_check().await;
                }
                self.changed("settings").await;
                if let Some(operation) = operation {
                    return Ok(json!({"operation":operation}));
                }
            }
            Command::SetUi { value } => {
                let mut state = self.store.state.clone();
                if state.ui != value {
                    state.ui = value;
                    self.store.commit(state)?;
                }
                return Ok(json!({"ui":self.store.state.ui}));
            }
            Command::ProfileUrl { profile } => {
                let entry = self
                    .store
                    .state
                    .entry(&profile)
                    .context("unknown profile")?;
                let url = entry
                    .profile
                    .connection_url()
                    .context("this connection cannot be represented by a profile URL")?;
                return Ok(json!({"url":url}));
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
                    .filter_map(|profile| profile.connection_url())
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

    fn committed_routing(&self) -> RoutingTarget {
        RoutingTarget {
            route: self.store.state.routing.clone(),
            block_quic: self.store.state.settings.block_quic,
        }
    }

    fn desired_routing(&self) -> RoutingTarget {
        self.transition.as_ref().map_or_else(
            || self.committed_routing(),
            |pending| pending.routing.clone(),
        )
    }

    async fn apply_preferred_core(&mut self) -> Result<Option<u64>> {
        let intent = self.desired_intent().clone();
        if !intent.requested || !self.network.online() {
            return Ok(None);
        }
        let profile = self
            .store
            .state
            .entry(intent.selected.as_deref().context("no selected profile")?)
            .context("unknown profile")?;
        let desired = select(&profile.profile, self.store.state.settings.preferred_core)
            .map_err(anyhow::Error::msg)?
            .core;
        let applying = self
            .transition
            .as_ref()
            .map(|pending| pending.core)
            .or_else(|| {
                self.active
                    .as_ref()
                    .filter(|active| active.usable())
                    .map(|active| active.session.core)
            });
        if applying == Some(desired) {
            return Ok(None);
        }
        self.connect(intent, self.desired_routing()).await.map(Some)
    }

    async fn restart_balancing_session(&mut self, routing: &RoutingTarget) -> Result<Option<u64>> {
        let is_pool = |id: &str| {
            self.store
                .state
                .entry(id)
                .is_some_and(|entry| entry.profile.supports_background_balancing())
        };
        let active_pool = self
            .active
            .as_ref()
            .is_some_and(|active| is_pool(&active.profile));
        let intent = self.desired_intent().clone();
        let pending_pool =
            self.transition.is_some() && intent.selected.as_deref().is_some_and(is_pool);
        if !active_pool && !pending_pool {
            return Ok(None);
        }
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
            return self
                .launch(intent, previous, routing.clone(), true)
                .await
                .map(Some);
        }
        self.connection().await;
        Ok(None)
    }

    async fn connect(&mut self, intent: Intent, routing: RoutingTarget) -> Result<u64> {
        self.validate_launch(&intent, &routing.route)?;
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
        let removed = state.remove_inactive_missing_profiles();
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

    fn forget_removed_profiles(&mut self, removed: HashSet<Id>) {
        if removed.is_empty() {
            return;
        }
        self.health_by_profile
            .retain(|profile, _| !removed.contains(profile));
        self.previous_traffic
            .retain(|(profile, _)| !removed.contains(profile));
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
            if let Some(cleanup) = pending.routing_cleanup {
                cleanup.cancel.cancel();
                if cleanup.done.has_changed().is_ok() {
                    self.track_cleanup(cleanup.done, false);
                }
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
        self.store.state.routing_document(routing)?;
        Ok(())
    }

    async fn apply_routing(&mut self, routing: RoutingTarget) -> Result<Option<u64>> {
        self.store.state.routing_document(&routing.route)?;
        let intent = self.desired_intent().clone();
        if intent.requested {
            let id = if self.active.as_ref().is_some_and(Active::usable)
                && self
                    .transition
                    .as_ref()
                    .is_none_or(|pending| pending.routing_only)
            {
                self.stop_transition(false).await?;
                self.launch_with_rulesets(intent, None, routing, true, SessionChange::Routing)
                    .await?
            } else {
                self.connect(intent, routing).await?
            };
            return Ok(Some(id));
        }
        let mut state = self.store.state.clone();
        state.routing.clone_from(&routing.route);
        state.settings.block_quic = routing.block_quic;
        self.store.commit(state)?;
        if let Some((_, retry_route)) = &mut self.authorization {
            *retry_route = routing.route;
        }
        self.changed("routing").await;
        Ok(None)
    }

    async fn remove_routing(&mut self, route: Id) -> Result<Option<u64>> {
        ensure!(
            routing::builtin(&route).is_none(),
            "built-in policies are read-only"
        );
        ensure!(
            self.store.state.rules.iter().any(|item| item.id == route),
            "unknown routing profile"
        );
        if let Some(pending) = &self.transition
            && pending.remove_routing.as_ref() == Some(&route)
        {
            return Ok(Some(pending.task.id));
        }

        let selected = self.store.state.routing == route;
        if selected && self.active.as_ref().is_some_and(Active::usable) {
            let operation = self
                .apply_routing(RoutingTarget {
                    route: routing::DEFAULT_ROUTE.into(),
                    ..self.desired_routing()
                })
                .await?
                .expect("an active connection applies routing through a transition");
            self.transition
                .as_mut()
                .expect("pending routing transition")
                .remove_routing = Some(route);
            return Ok(Some(operation));
        }

        let pending = self
            .transition
            .as_ref()
            .filter(|pending| pending.routing.route == route);
        let cancel_pending = pending.is_some();
        let mut state = self.store.state.clone();
        if let Some(previous) = pending.and_then(|pending| pending.previous.as_ref()) {
            state.intent.clone_from(previous);
        }
        if selected {
            state.routing = routing::DEFAULT_ROUTE.into();
        }
        state.rules.retain(|item| item.id != route);
        self.store.commit(state)?;
        self.ruleset_sources = saved_ruleset_sources(&self.store.state);
        if let Some((_, retry_route)) = &mut self.authorization
            && retry_route == &route
        {
            retry_route.clone_from(&self.store.state.routing);
        }
        if cancel_pending {
            self.stop_transition(false).await?;
            if self.store.state.intent.requested && self.active.is_none() && self.network.online() {
                self.recover = Some(Instant::now());
            }
            self.connection().await;
        }
        self.changed("routing").await;
        Ok(None)
    }

    async fn launch(
        &mut self,
        intent: Intent,
        previous: Option<Intent>,
        routing: RoutingTarget,
        announce: bool,
    ) -> Result<u64> {
        self.launch_with_rulesets(
            intent,
            previous,
            routing,
            announce,
            SessionChange::Connection,
        )
        .await
    }

    async fn launch_with_rulesets(
        &mut self,
        intent: Intent,
        previous: Option<Intent>,
        routing: RoutingTarget,
        announce: bool,
        change: SessionChange,
    ) -> Result<u64> {
        let block_quic = routing.block_quic;
        let routing_only = !matches!(change, SessionChange::Connection);
        let running = self.active.as_ref().filter(|active| active.usable());
        let profile_id = running
            .filter(|_| routing_only)
            .map(|active| &active.profile)
            .or(intent.selected.as_ref())
            .context("no selected profile")?
            .clone();
        let profile = self
            .store
            .state
            .entry(&profile_id)
            .context("unknown profile")?
            .profile
            .clone();
        let profile_revision = profile.revision();
        let core = select(&profile, self.store.state.settings.preferred_core)
            .map_err(anyhow::Error::msg)?
            .core;
        let current_modes = running.map(|active| Modes {
            proxy: self.proxy.is_some(),
            tun: active.capture.is_some(),
        });
        let replace_profile = !routing_only
            && running.is_some_and(|active| {
                active.profile != profile_id || active.profile_revision != profile_revision
            });
        let live = running.filter(|active| {
            active.session.core == core
                && current_modes == Some(intent.modes)
                && (routing_only || replace_profile || active.routing != routing)
        });
        let existing = running
            .filter(|active| {
                !routing_only
                    && !replace_profile
                    && active.session.core == core
                    && active.routing == routing
                    && current_modes != Some(intent.modes)
                    && (!intent.modes.tun || active.bypass_bound)
            })
            .map(|active| active.epoch);
        let (reload, routing_cleanup) = live
            .and_then(|active| {
                let (send, done) = watch::channel(None);
                let cancel = CancellationToken::new();
                let reload = active.session.reconfigure(
                    active.epoch,
                    replace_profile,
                    cancel.clone(),
                    send,
                )?;
                Some((reload, RoutingCleanup { cancel, done }))
            })
            .unzip();
        let document = self.store.state.routing_document(&routing.route)?;
        self.recover = None;
        self.connection_error = None;
        self.authorization = None;
        let refreshing = matches!(change, SessionChange::Refresh(..));
        let (id, mut ruleset_updates) = match change {
            SessionChange::Refresh(id, updates) => (id, updates),
            _ => (self.next_id(), Rulesets::new()),
        };
        let mut cached = Rulesets::new();
        let mut missing = Vec::new();
        for source in document.sources() {
            if let Some(entry) = ruleset_updates
                .get(source.key())
                .or_else(|| self.store.state.rulesets.get(source.key()))
            {
                cached.insert(source.key().to_owned(), entry.clone());
            } else {
                missing.push(source.clone());
            }
        }
        let needs_rulesets = !missing.is_empty();
        let announce = announce || needs_rulesets;
        let gateway = self
            .active
            .as_ref()
            .filter(|active| active.usable())
            .map(Active::gateway);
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
        let phase = if needs_rulesets {
            "resolving_rulesets"
        } else if reload.is_some() && replace_profile {
            "applying_profile"
        } else if reload.is_some() {
            "applying_routing"
        } else if existing.is_some() {
            "applying_modes"
        } else {
            "starting_core"
        };
        let loader = self.loader.clone();
        let proxy_port = self.proxy_addr.port();
        let tun = self.tun.clone();
        let log_context = core_log::Context {
            source: Source::Active,
            session: Some(id),
            operation: announce.then_some(id),
            profile: Some(profile_id.clone()),
        };
        let handle = tokio::spawn(async move {
            let result = async {
                if !online {
                    return Err(network_failure(false));
                }
                if needs_rulesets {
                    let loaded = http::bound(gateway, async |address| {
                        ruleset::load(
                            &runner,
                            &missing,
                            address,
                            &loader,
                            ruleset::LoadMode::Atomic,
                        )
                        .await
                    })
                    .await?;
                    cached.extend(loaded.clone());
                    ruleset_updates.extend(loaded);
                }
                let mut policy = document.resolve(&cached).map_err(|error| {
                    Failure::new(
                        Scope::Operation,
                        Stage::Validation,
                        Cause::InvalidInput,
                        error.to_string(),
                    )
                })?;
                policy.block_quic = block_quic;
                let fixed_route = (policy.rules.is_empty() && !policy.blocks_quic(policy.fallback))
                    .then_some(policy.fallback);
                let progress_tx = &tx;
                let progress = |next_phase: &'static str| async move {
                    if announce && next_phase != phase {
                        let _ = progress_tx
                            .send(Completion::PreparingSession {
                                operation: id,
                                phase: next_phase,
                                core,
                                tun: need_capture,
                            })
                            .await;
                    }
                };
                let session = if let Some(epoch) = existing {
                    progress("applying_modes").await;
                    ConfiguredCore::Existing {
                        epoch,
                        update: None,
                    }
                } else {
                    runner
                        .configure(
                            CoreRequest {
                                profile: &profile,
                                core,
                                policy: &policy,
                                interface: interface.as_deref().filter(|_| bind_outbounds),
                                logs: log_context.clone(),
                            },
                            reload,
                            progress,
                        )
                        .await?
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
                            |phase| {
                                let sender = tx.clone();
                                async move {
                                    let _ = sender.send(Completion::TunProgress(id, phase)).await;
                                }
                            },
                        )
                        .await?;
                    Some(Capture { tun, relay })
                } else {
                    None
                };
                Ok(Prepared {
                    profile: profile_id,
                    profile_revision,
                    session,
                    capture,
                    rulesets: cached,
                    ruleset_updates,
                    fixed_route,
                })
            }
            .await;
            let _ = tx.send(Completion::Started(id, result)).await;
        });
        self.transition = Some(Transition {
            task: Task { id, handle },
            intent,
            previous,
            routing,
            remove_routing: None,
            core,
            announce,
            routing_only,
            refreshing_rulesets: refreshing,
            capture_start,
            routing_cleanup,
        });
        if announce {
            self.starting(id, phase, core, need_capture).await;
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
                    self.committed_routing(),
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

    fn traffic_counters(&self) -> impl Iterator<Item = (&Id, &Arc<Traffic>)> {
        self.active
            .iter()
            .map(|active| (&active.profile, &active.traffic))
            .chain(
                self.previous_traffic
                    .iter()
                    .map(|(profile, traffic)| (profile, traffic)),
            )
    }

    fn collect_traffic(&self, state: &mut State) -> Vec<TrafficDelta> {
        self.traffic_counters()
            .filter_map(|(profile, traffic)| {
                let entry = state
                    .profiles
                    .iter_mut()
                    .find(|entry| &entry.id == profile)?;
                let delta = TrafficDelta::read(traffic);
                entry.rx = entry.rx.saturating_add(delta.rx);
                entry.tx = entry.tx.saturating_add(delta.tx);
                (delta.rx != 0 || delta.tx != 0).then_some(delta)
            })
            .collect()
    }

    fn save_traffic(&mut self) -> Result<()> {
        let mut state = self.store.state.clone();
        let deltas = self.collect_traffic(&mut state);
        if !deltas.is_empty() {
            self.store.commit(state)?;
            deltas.into_iter().for_each(TrafficDelta::subtract);
        }
        self.previous_traffic.retain(|(_, traffic)| {
            Arc::strong_count(traffic) > 1
                || traffic.rx.load(Ordering::Relaxed) != 0
                || traffic.tx.load(Ordering::Relaxed) != 0
        });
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
        self.previous_traffic.clear();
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
            ConfiguredCore::Existing { epoch, .. }
                if self
                    .active
                    .as_ref()
                    .is_some_and(|active| active.epoch == *epoch && active.usable()) =>
            {
                true
            }
            ConfiguredCore::New { session, .. } if !session.stopped() => false,
            _ => {
                if let Some(capture) = prepared.capture.take() {
                    self.close_capture(capture);
                }
                return Err(Failure::interrupted());
            }
        };
        let profile_changed = reuse
            && !pending.routing_only
            && self.active.as_ref().is_some_and(|active| {
                active.profile != prepared.profile
                    || active.profile_revision != prepared.profile_revision
            });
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
            if !pending.routing_only {
                state.intent = pending.intent.clone();
            }
            state.routing.clone_from(&pending.routing.route);
            state.settings.block_quic = pending.routing.block_quic;
            if let Some(route) = &pending.remove_routing {
                state.rules.retain(|item| &item.id != route);
            }
            state.rulesets.append(&mut prepared.ruleset_updates);
            let deltas = if !reuse || profile_changed {
                self.collect_traffic(&mut state)
            } else {
                Vec::new()
            };
            let removed = state.remove_inactive_missing_profiles();
            self.store
                .commit(state)
                .map_err(|_| io_failure(Stage::Publication, "could not save connection state"))?;
            deltas.into_iter().for_each(TrafficDelta::subtract);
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
        match prepared.session {
            ConfiguredCore::New {
                session,
                bypass_bound,
            } => {
                self.stop_check(Failure::cancelled()).await;
                self.drop_active();
                self.active = Some(Active {
                    epoch: pending.task.id,
                    profile: prepared.profile,
                    profile_revision: prepared.profile_revision,
                    routing: pending.routing.clone(),
                    rulesets: prepared.rulesets,
                    fixed_route: prepared.fixed_route,
                    observation: self
                        .watch_session_traffic
                        .then(|| Observation::new(&session)),
                    session,
                    bypass_bound,
                    capture,
                    health: Health::Checking,
                    failures: 0,
                    traffic: Arc::new(Traffic::default()),
                });
                self.traffic_due = Some(Instant::now() + Duration::from_secs(30));
            }
            ConfiguredCore::Existing { update, .. } => {
                if profile_changed {
                    self.stop_check(Failure::cancelled()).await;
                }
                let active = self.active.as_mut().expect("reusing active core");
                if profile_changed {
                    active.epoch = pending.task.id;
                    let previous = std::mem::replace(&mut active.profile, prepared.profile);
                    let traffic = std::mem::take(&mut active.traffic);
                    self.previous_traffic.push((previous, traffic));
                    active.profile_revision = prepared.profile_revision;
                    active.health = Health::Checking;
                    active.failures = 0;
                    if let Some(observation) = active.observation.take() {
                        observation.connections.pause();
                    }
                    active.observation = self.watch_session_traffic.then(|| {
                        let mut observed = Observation::new(&active.session);
                        // This observation begins with the configuration just published.
                        observed.routing_revision += observed.routing_revision % 2;
                        observed
                    });
                }
                active.routing.clone_from(&pending.routing);
                active.rulesets = prepared.rulesets;
                active.fixed_route = prepared.fixed_route;
                if let Some(update) = update {
                    update.commit();
                }
                let old = std::mem::replace(&mut active.capture, capture);
                if let Some(capture) = old {
                    self.close_capture(capture);
                }
            }
        }
        self.proxy = proxy;
        self.forget_removed_profiles(removed);
        if pending.remove_routing.is_some() {
            self.ruleset_sources = saved_ruleset_sources(&self.store.state);
        }
        self.connection_error = None;
        self.recover = None;
        self.recovery_attempts = 0;
        self.watch_active();
        if !reuse || profile_changed {
            self.start_check().await;
        } else {
            self.connection().await;
        }
        self.changed(if pending.remove_routing.is_some() {
            "routing"
        } else {
            "connection"
        })
        .await;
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
        let gateway = active.session.verification_gateway();
        let probes = self.store.state.settings.probes.clone();
        let network = self.network.generation;
        let revision = self.store.state.revision;
        let check = self.next_id();
        let tx = self.completed.clone();
        self.checking = Some(Task {
            id: check,
            handle: tokio::spawn(async move {
                let result = match gateway.await {
                    Some(lifetime) => {
                        http::bound(Some((addr, lifetime)), |_| http::verify(addr, &probes)).await
                    }
                    None => Err(Failure::interrupted()),
                };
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
        if result
            .as_ref()
            .is_err_and(|failure| failure.cause == Cause::SessionInterrupted)
        {
            if std::mem::take(&mut self.manual_check) {
                self.outcome(check, Err(Failure::interrupted())).await;
            }
            self.next_check = Some(Instant::now());
            return;
        }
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
            self.health_by_profile.insert(
                id.clone(),
                Verification {
                    core: active.session.core,
                    revision: active.profile_revision.clone(),
                    passed,
                    completed_at,
                },
            );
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
        let history = History::new(state, &self.network.key);
        let mut choices: Vec<_> = state
            .profiles
            .iter()
            .filter(|entry| entry.id != id && entry.missing_since_revision.is_none())
            .filter_map(|entry| {
                let core = select(&entry.profile, state.settings.preferred_core)
                    .ok()?
                    .core;
                if self.known_failure(entry, core) {
                    return None;
                }
                self.runner.require(core).ok()?;
                Some((entry, history.get(entry, core).map(speed::estimate)))
            })
            .collect();
        if let Some(best) = choices.iter().filter_map(|(_, estimate)| *estimate).min() {
            choices.retain(|(_, estimate)| *estimate == Some(best));
        }
        let replacement = choices
            .choose(&mut rand::rng())
            .map(|(entry, _)| (entry.id.clone(), entry.profile.name.clone()));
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
                .launch(intent, None, self.committed_routing(), true)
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

    async fn remove_sources(&mut self, sources: HashSet<Id>) -> Result<()> {
        let mut state = self.store.state.clone();
        let removed = state.remove_sources(&sources)?;
        let saved = undo::Removal::capture(&self.store.state, &sources, &removed);
        self.commit_profile_changes(state, removed).await?;
        self.history.removed(saved);
        self.cancel_removed_sources(sources).await;
        self.changed("subscriptions").await;
        Ok(())
    }

    async fn cancel_removed_sources(&mut self, sources: HashSet<Id>) {
        if sources.is_empty() {
            return;
        }
        let mut cancelled = Vec::new();
        self.fetches.retain(|id, (target, _)| {
            if matches!(target, FetchTarget::Refresh { source } if sources.contains(source)) {
                cancelled.push(*id);
                return false;
            }
            true
        });
        for source in sources {
            self.attempted_refresh
                .remove(&RefreshSource::Subscription(source));
        }
        for id in cancelled {
            self.outcome(id, Err(Failure::cancelled())).await;
        }
    }

    async fn commit_profile_changes(&mut self, state: State, removed: HashSet<Id>) -> Result<()> {
        if removed.is_empty() {
            return self.store.commit(state);
        }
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
            self.recover =
                (self.store.state.intent.requested && self.active.is_none()).then(Instant::now);
            self.recovery_attempts = 0;
        }
        self.forget_removed_profiles(removed);
        if selected_removed || active_removed || pending_removed || authorization_removed {
            self.connection().await;
        }
        Ok(())
    }

    async fn start_fetch(&mut self, target: FetchTarget) -> Result<u64> {
        if let FetchTarget::Refresh { source } = &target {
            self.cancel_refresh(source).await;
        }
        let url = match &target {
            FetchTarget::Add { url, group } => {
                state::subscription_url(url)?;
                if let Some(id) = group {
                    self.store.state.require_manual_group(id)?;
                }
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
                self.attempted_refresh.insert(
                    RefreshSource::Subscription(source.clone()),
                    chrono::Utc::now().timestamp(),
                );
                entry.url.clone()
            }
        };
        let epoch = self.active.as_ref().map(|active| active.epoch);
        let gateway = self.active.as_ref().map(Active::gateway);
        let operation = self.next_id();
        let identity = self.store.state.settings.identity.clone();
        let loader = self.loader.clone();
        let tx = self.completed.clone();
        let handle = tokio::spawn(async move {
            let result = http::bound(gateway, async |route| {
                let _slot = loader.acquire().await;
                let _ = tx.send(Completion::Fetching(operation)).await;
                let result = http::subscription(&url, route, &identity).await?;
                let parsed = tokio::task::spawn_blocking(move || parse(&result.bytes))
                    .await
                    .map_err(|_| io_failure(Stage::Validation, "subscription parser failed"))?;
                Ok((parsed, result.interval))
            })
            .await;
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
            json!({"event":"operation","operation":operation,"phase":"queued","route":epoch}),
        )
        .await;
        Ok(operation)
    }

    fn refresh_due(
        &self,
        source: RefreshSource,
        last: Option<i64>,
        interval: u64,
        now: i64,
    ) -> i64 {
        last.max(self.attempted_refresh.get(&source).copied())
            .map_or(now, |last| last.saturating_add(interval as i64))
    }

    fn ruleset_due(&self, source: &RulesetRef, now: i64) -> i64 {
        self.refresh_due(
            RefreshSource::Ruleset(source.key().to_owned()),
            self.store
                .state
                .rulesets
                .get(source.key())
                .map(|entry| entry.checked_at),
            self.store.state.settings.ruleset_refresh_interval_secs,
            now,
        )
    }

    fn subscription_schedule(&self, now: i64) -> impl Iterator<Item = (i64, &Id)> {
        let settings = &self.store.state.settings;
        let enabled = settings.auto_refresh && self.fetches.len() < settings.refresh_parallelism;
        self.store
            .state
            .sources
            .iter()
            .filter(move |source| {
                enabled && source.automatic
                    && !self.fetches.values().any(|(target, _)|
                        matches!(target, FetchTarget::Refresh { source:id } if *id == source.id))
            })
            .map(move |source| {
                let interval = if settings.honor_source_interval {
                    source
                        .advertised_interval_secs
                        .unwrap_or(settings.refresh_interval_secs)
                } else {
                    settings.refresh_interval_secs
                };
                let due = self.refresh_due(
                    RefreshSource::Subscription(source.id.clone()),
                    source.last_refresh,
                    interval,
                    now,
                );
                (due, &source.id)
            })
    }

    fn ruleset_schedule(&self, now: i64) -> impl Iterator<Item = (i64, &RulesetRef)> {
        let enabled = self.store.state.settings.auto_refresh_rulesets
            && self.ruleset_refresh.is_none()
            && self.transition.is_none();
        self.ruleset_sources
            .values()
            .filter(move |_| enabled)
            .map(move |source| (self.ruleset_due(source, now), source))
    }

    fn next_refresh(&self) -> Option<Instant> {
        if !self.network.online() {
            return None;
        }
        let now = chrono::Utc::now().timestamp();
        self.subscription_schedule(now)
            .map(|(due, _)| due)
            .chain(self.ruleset_schedule(now).map(|(due, _)| due))
            .min()
            .map(|due| Instant::now() + Duration::from_secs(due.saturating_sub(now).max(0) as u64))
    }

    async fn refresh_due_sources(&mut self) {
        let now = chrono::Utc::now().timestamp();
        let limit = self.loader.limit();
        let subscriptions: Vec<_> = self
            .subscription_schedule(now)
            .filter(|(due, _)| *due <= now)
            .take(limit.saturating_sub(self.fetches.len()))
            .map(|(_, id)| id.clone())
            .collect();
        for source in subscriptions {
            let _ = self.start_fetch(FetchTarget::Refresh { source }).await;
        }
        let rulesets: Vec<_> = self
            .ruleset_schedule(now)
            .filter(|(due, _)| *due <= now)
            .take(limit)
            .map(|(_, source)| source.clone())
            .collect();
        if !rulesets.is_empty() {
            self.start_ruleset_refresh(rulesets, true).await;
        }
    }

    async fn start_ruleset_refresh(&mut self, sources: Vec<RulesetRef>, automatic: bool) -> u64 {
        if let Some(previous) = self.ruleset_refresh.take() {
            let id = previous.task.id;
            drop(previous);
            self.outcome(id, Err(Failure::cancelled())).await;
        }
        let id = self.next_id();
        let now = chrono::Utc::now().timestamp();
        for source in &sources {
            if self.ruleset_sources.contains_key(source.key()) {
                self.attempted_refresh
                    .insert(RefreshSource::Ruleset(source.key().to_owned()), now);
            }
        }
        let runner = self.runner.clone();
        let gateway = self
            .active
            .as_ref()
            .filter(|active| active.usable())
            .map(Active::gateway);
        let tx = self.completed.clone();
        let loader = self.loader.clone();
        let handle = tokio::spawn(async move {
            let mut errors = Vec::new();
            let result = http::bound(gateway, async |address| {
                let mode = if automatic {
                    ruleset::LoadMode::Scheduled(&mut errors)
                } else {
                    ruleset::LoadMode::Atomic
                };
                ruleset::load(&runner, &sources, address, &loader, mode).await
            })
            .await;
            let _ = tx.send(Completion::Rulesets(id, result, errors)).await;
        });
        self.ruleset_refresh = Some(RulesetRefresh {
            task: Task { id, handle },
            result: None,
        });
        self.emit(json!({"event":"operation","operation":id,"phase":"refreshing_rulesets","command":"refresh_rulesets"})).await;
        id
    }

    async fn finish_ruleset_refresh(&mut self, id: u64, result: Result<Rulesets, Failure>) {
        let updates = match result {
            Ok(updates) => updates,
            Err(error) => {
                self.outcome(id, Err(error)).await;
                return;
            }
        };
        let active_change = self.active.as_ref().is_some_and(|active| {
            active.usable()
                && active.rulesets.iter().any(|(url, current)| {
                    updates
                        .get(url)
                        .is_some_and(|next| current.rules != next.rules)
                })
        });
        let result = if active_change {
            match self
                .launch_with_rulesets(
                    self.store.state.intent.clone(),
                    None,
                    self.committed_routing(),
                    true,
                    SessionChange::Refresh(id, updates),
                )
                .await
            {
                Ok(_) => return,
                Err(_) => Err(io_failure(
                    Stage::Setup,
                    "could not reapply updated routing rules",
                )),
            }
        } else {
            let mut state = self.store.state.clone();
            state.rulesets.extend(updates);
            self.store
                .commit(state)
                .map_err(|_| io_failure(Stage::Publication, "could not save updated rulesets"))
        };
        if result.is_ok() {
            self.changed("routing").await;
        }
        self.outcome(id, result.map(|()| Value::Null)).await;
    }

    async fn publish_fetch(
        &mut self,
        target: FetchTarget,
        parsed: Import,
        interval: Option<u64>,
    ) -> Result<(Id, Vec<crate::profile::Rejection>)> {
        let mut state = self.store.state.clone();
        let source = match target {
            FetchTarget::Add { url, group } => state.add_source(url, group)?,
            FetchTarget::Refresh { source } => source,
        };
        let previous = self
            .transition
            .as_ref()
            .and_then(|pending| pending.previous.as_ref());
        let retained = self
            .active
            .as_ref()
            .filter(|active| active.usable())
            .map(|active| active.profile.as_str())
            .or_else(|| {
                // A missing profile can still be recovered or restored if a switch is cancelled.
                [previous, Some(&self.store.state.intent)]
                    .into_iter()
                    .flatten()
                    .filter(|intent| intent.requested)
                    .filter_map(|intent| intent.selected.as_deref())
                    .find(|id| {
                        self.store
                            .state
                            .entry(id)
                            .is_some_and(|entry| entry.missing_since_revision.is_some())
                    })
            });
        let (rejected, removed) = state.publish_source(
            &source,
            parsed,
            chrono::Utc::now().timestamp(),
            interval,
            retained,
        )?;
        if let Some(pending) = &self.transition
            && pending
                .intent
                .selected
                .as_ref()
                .is_some_and(|id| removed.contains(id))
            && let Some(previous) = &pending.previous
        {
            state.intent.clone_from(previous);
            state.intent.clear_removed_profile(&removed);
        }
        self.commit_profile_changes(state, removed).await?;
        self.changed("subscriptions").await;
        Ok((source, rejected))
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
        let histories = History::new(state, &self.network.key);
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
            let history = histories.get(entry, core).cloned();
            candidates.push(Candidate {
                id,
                profile: entry.profile.clone(),
                core,
                history,
            });
        }
        let total = candidates.len();
        let uses_balancing_setting = candidates
            .iter()
            .any(|candidate| candidate.profile.supports_background_balancing());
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
            uses_balancing_setting,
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
        let traffic: Vec<_> = self
            .traffic_counters()
            .filter(|(profile, _)| profiles.contains(*profile))
            .map(|(_, traffic)| TrafficDelta::read(traffic))
            .collect();
        self.store.commit(state)?;
        traffic.into_iter().for_each(TrafficDelta::subtract);
        if let Some(active) = &mut self.active
            && profiles.contains(&active.profile)
            && let Health::Connected { result } = &mut active.health
        {
            result.headers_us = None;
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

    // Only an explicit Cancel saves partial results. A superseded or invalidated
    // scan must never publish observations into its replacement.
    async fn cancel_scan(&mut self, mut scan: ActiveScan) {
        let id = scan.task.id;
        drop(scan.task);
        let mut samples = Vec::new();
        let mut probes = 0;
        scan.outcomes.retain(|_, progress| {
            match &progress.status {
                Status::Confirmed { measurement } => samples.push(measurement.clone()),
                Status::Probed { .. } => probes += 1,
                Status::Screening { .. } => {}
                _ => return false,
            }
            true
        });
        if scan.outcomes.is_empty() {
            self.outcome(id, Err(Failure::cancelled())).await;
            return;
        }
        let counts = scan.telemetry.counters();
        let result = ResultSet {
            coverage: state::ScanCoverage {
                total: counts.total,
                attempted: counts.attempted,
                confirmed: samples.len() + probes,
                skipped: counts.fall_short_skipped,
                stop: "cancelled".into(),
            },
            samples,
            failure: Some(Failure::cancelled()),
        };
        self.publish_scan(id, result, scan.outcomes).await;
    }

    async fn publish_scan(
        &mut self,
        id: u64,
        result: ResultSet,
        mut outcomes: BTreeMap<Id, Progress>,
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
            !matches!(outcomes.get(&old.profile).map(|p| &p.status), Some(Status::Failed { key, .. }) if key.matches(old))
                && !samples.get(&old.profile).is_some_and(|sample| old.key() == sample.key())
        });
        state.measurements.extend(samples.into_values());
        let data = json!({"coverage":result.coverage});
        state.scan_coverage = Some(result.coverage);
        // A partial scan leaves other profiles' keyed results intact.
        // An inconclusive scan reports its skip without declaring recovery.
        for (profile, progress) in &outcomes {
            let mut value = json!(progress);
            if matches!(
                progress.status,
                Status::Deferred { .. } | Status::Screening { .. }
            ) && let Some(previous) = state.scan_outcomes.get(profile)
                && let Some(key) = profile_failure_key(previous)
            {
                value["last_failure_key"] = key.clone();
            }
            state.scan_outcomes.insert(profile.clone(), value);
        }
        let status = match self.store.commit(state) {
            Ok(()) => {
                // Publication order can differ from actual observation order.
                for entry in &self.store.state.profiles {
                    if let Some(check) = self.health_by_profile.get(&entry.id)
                        && let Some(progress) = outcomes.get(&entry.id)
                        && progress.completed_at > check.completed_at
                        && let Some(outcome) = self.current_outcome(entry, Some(check.core))
                        && (matches!(outcome["outcome"].as_str(), Some("probed" | "confirmed"))
                            || outcome["failure"]["scope"] == "profile")
                    {
                        self.health_by_profile.remove(&entry.id);
                    }
                }
                if let Some(failure) = result.failure {
                    let mut event = Self::operation_failure(id, failure);
                    event["data"] = data;
                    self.emit(event).await;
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

    fn ranks(&self, live: Option<&BTreeMap<Id, Progress>>) -> Vec<Rank> {
        let active = self
            .active
            .as_ref()
            .map(|active| (active.profile.as_str(), active.session.core));
        History::new(&self.store.state, &self.network.key).ranks(active, live)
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
        self.history = undo::History::default();
        self.stop_transition(false).await?;
        self.stop_check(Failure::cancelled()).await;
        self.drop_active();
        let pending: Vec<_> = self.fetches.drain().map(|(id, _)| id).collect();
        for id in pending {
            self.outcome(id, Err(Failure::cancelled())).await;
        }
        if let Some(refresh) = self.ruleset_refresh.take() {
            let id = refresh.task.id;
            drop(refresh);
            self.outcome(id, Err(Failure::cancelled())).await;
        }
        self.ruleset_sources = saved_ruleset_sources(&self.store.state);
        self.archive.take();
        self.stop_scan(Failure::cancelled()).await;
        self.loader
            .set_limit(self.store.state.settings.refresh_parallelism);
        self.attempted_refresh.clear();
        self.health_by_profile.clear();
        self.recovery_attempts = 0;
        self.connection_error = None;
        self.authorization = None;
        self.recover = Some(Instant::now());
        if self.store.set_autostart(enabled).is_err() {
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
        } else if let Some(scan) = self.scan.take_if(|scan| scan.task.id == operation) {
            self.cancel_scan(scan).await;
        } else if self.fetches.remove(&operation).is_some() {
            self.history.fetched(operation, None);
            self.outcome(operation, Err(Failure::cancelled())).await;
        } else if self
            .ruleset_refresh
            .as_ref()
            .is_some_and(|refresh| refresh.task.id == operation)
        {
            self.ruleset_refresh.take();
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
            Completion::PreparingSession {
                operation,
                phase,
                core,
                tun,
            } => {
                if self
                    .transition
                    .as_ref()
                    .is_some_and(|pending| pending.task.id == operation)
                {
                    self.starting(operation, phase, core, tun).await;
                }
            }
            Completion::Fetching(id) => {
                if self.fetches.contains_key(&id) {
                    self.emit(json!({"event":"operation","operation":id,"phase":"fetching"}))
                        .await;
                }
            }
            Completion::Rulesets(id, result, errors) => {
                if let Some(refresh) = self
                    .ruleset_refresh
                    .as_mut()
                    .filter(|refresh| refresh.task.id == id)
                {
                    refresh.result = Some(result);
                    for failure in errors {
                        self.emit(json!({"event":"diagnostic","failure":failure}))
                            .await;
                    }
                }
            }
            Completion::TunProgress(id, phase) => {
                if let Some(pending) = &mut self.transition
                    && pending.task.id == id
                {
                    pending.announce = true;
                    self.emit(json!({"event":"operation","operation":id,"phase":phase}))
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
                let previous = outcomes.insert(progress.profile.clone(), progress);
                if rank_changed
                    || matches!(
                        previous.map(|p| p.status),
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
                let mut pending = self.transition.take().unwrap();
                let result = match result {
                    Ok(prepared) => self.apply_session(&pending, prepared).await,
                    Err(error) => Err(error),
                };
                let cleanup = pending
                    .routing_cleanup
                    .take()
                    .filter(|cleanup| cleanup.done.has_changed().is_ok());
                let cleaning = cleanup.is_some();
                if let Some(cleanup) = cleanup {
                    self.track_cleanup(cleanup.done, false);
                }
                if let Err(error) = &result {
                    if error.cause == Cause::AuthorizationRequired {
                        self.authorization = Some((pending.intent, pending.routing.route));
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
                } else if cleaning {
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
                self.history
                    .fetched(operation, result.as_ref().ok().map(|(id, _)| id));
                self.outcome(
                    operation,
                    result.map(|(source, rejected)| json!({"source":source,"rejected":rejected})),
                )
                .await;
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

fn saved_ruleset_sources(state: &State) -> BTreeMap<String, RulesetRef> {
    let mut sources = BTreeMap::new();
    for route in &state.rules {
        let document = Document::parse(&route.text).expect("validated routing profile");
        for source in document.sources() {
            sources
                .entry(source.key().to_owned())
                .or_insert_with(|| source.clone());
        }
    }
    sources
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
            active
                .observation
                .as_ref()
                .map(|observation| observation.connections.clone()),
        );
    }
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
    use std::fs;
    #[cfg(unix)]
    use std::{os::unix::fs::PermissionsExt, path::Path};
    use tokio::time::advance;
    #[cfg(unix)]
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };

    #[test]
    fn ruleset_retry_schedule_uses_the_configured_interval() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(&temp.path().join("state")).unwrap();
        let (events, _output) = mpsc::channel(16);
        let (logs, _subscription) = watch::channel(None);
        let mut control = Control::new(
            store,
            Runner::new(temp.path().into()),
            "127.0.0.1:0".parse().unwrap(),
            Network::default(),
            events,
            logs,
        );
        let document =
            Document::parse("default direct\n[proxy]\nsrs:https://example.invalid/rules.srs")
                .unwrap();
        let source = document.sources().next().unwrap();
        let now = 1000;
        assert_eq!(control.ruleset_due(source, now), now);
        control.store.state.rulesets.insert(
            source.key().to_owned(),
            Arc::new(crate::routing::Ruleset {
                checked_at: 500,
                rules: vec![Matcher::Domain("example.invalid".into())],
            }),
        );
        assert_eq!(control.ruleset_due(source, now), 4100);
        control
            .attempted_refresh
            .insert(RefreshSource::Ruleset(source.key().to_owned()), 800);
        control.store.state.settings.ruleset_refresh_interval_secs = 120;
        assert_eq!(control.ruleset_due(source, now), 920);
    }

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
            .command(Command::Connect {
                profile: replacement_id.clone(),
                mode: None,
            })
            .await
            .unwrap();
        control
            .publish_fetch(
                FetchTarget::Refresh {
                    source: source.clone(),
                },
                parse(b"[]"),
                None,
            )
            .await
            .unwrap();
        assert!(control.transition.is_none());
        assert_eq!(control.store.state.intent.selected.as_ref(), Some(&id));
        assert!(control.store.state.intent.requested);
        assert!(control.store.state.entry(&replacement_id).is_none());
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

    fn scan_fixture(
        temp: &tempfile::TempDir,
    ) -> (Control, mpsc::Receiver<Value>, Vec<state::Measurement>) {
        let mut store = Store::open(&temp.path().join("state")).unwrap();
        let state = &mut store.state;
        let group = state.group("Group".into());
        let network = Network {
            key: "wifi".into(),
            ..Network::default()
        };
        let mut samples = Vec::new();
        for port in [1080, 1081, 1082] {
            let profile = parse(format!("socks5://example.invalid:{port}").as_bytes())
                .profiles
                .remove(0);
            let entry = state::new_entry(group.clone(), None, profile);
            samples.push(state::Measurement {
                profile: entry.id.clone(),
                revision: entry.profile.revision(),
                core: state.settings.preferred_core,
                endpoint: state.settings.speed_endpoint.clone(),
                network: network.key.clone(),
                headers_us: 1000,
                body_us: 2000,
                bytes: 100_000,
            });
            state.profiles.push(entry);
        }
        let (events, output) = mpsc::channel(16);
        let (logs, _subscription) = watch::channel(None);
        let control = Control::new(
            store,
            Runner::new(temp.path().into()),
            "127.0.0.1:0".parse().unwrap(),
            network,
            events,
            logs,
        );
        (control, output, samples)
    }

    fn probe_failure(sample: &state::Measurement) -> Value {
        json!({
            "profile":sample.profile, "outcome":"probe_failed",
            "key":sample.key(), "failure":{"scope":"profile"}
        })
    }

    #[tokio::test]
    async fn failover_excludes_only_matching_profile_failures_without_erasing_ranks() {
        for mismatch in [
            "none", "profile", "network", "endpoint", "revision", "core", "scope",
        ] {
            let temp = tempfile::tempdir().unwrap();
            let (mut control, mut output, samples) = scan_fixture(&temp);
            let best = &samples[1];
            // Selection requires the executable to be present. The test stops
            // at the notification, before the replacement session starts.
            fs::write(best.core.executable(temp.path()), []).unwrap();
            let mut outcome = probe_failure(best);
            match mismatch {
                "none" => (),
                "scope" => outcome["failure"]["scope"] = json!("service"),
                field => outcome["key"][field] = json!("different"),
            }
            let state = &mut control.store.state;
            state.scan_outcomes.insert(best.profile.clone(), outcome);
            state.measurements.push(best.clone());
            assert_eq!(control.ranks(None)[0].profile, best.profile);
            control.failover(samples[0].profile.clone()).await;
            let notification = output.try_recv().unwrap();
            assert_eq!(notification["kind"], "missing_profile_verification_failed");
            let expected = if mismatch == "none" {
                &samples[2]
            } else {
                best
            };
            assert_eq!(
                notification["replacement"]["id"], expected.profile,
                "{mismatch}"
            );
        }
    }

    fn begin_scan(control: &mut Control, id: u64) {
        control.scan = Some(ActiveScan {
            task: Task {
                id,
                handle: tokio::spawn(std::future::pending()),
            },
            uses_balancing_setting: false,
            started: Instant::now(),
            with_deadlines: false,
            probe_only: false,
            outcomes: BTreeMap::new(),
            cleared: HashSet::new(),
            telemetry: ScanTelemetry::new(1),
            ranks: LiveRanks::new(control.ranks(None)),
        });
    }

    #[tokio::test]
    async fn manual_cancel_keeps_unranked_samples_but_withdrawal_does_not() {
        let temp = tempfile::tempdir().unwrap();
        let (mut control, _output, samples) = scan_fixture(&temp);
        let generation = control.network.generation;
        for (operation, sample) in (1..).zip(&samples) {
            begin_scan(&mut control, operation);
            let status = if operation == 1 {
                control.scan.as_mut().unwrap().probe_only = true;
                Status::Probed {
                    key: sample.clone().into(),
                    headers_us: sample.headers_us,
                }
            } else {
                Status::Screening {
                    key: sample.clone().into(),
                    headers_us: sample.headers_us,
                    body_us: sample.body_us,
                    bytes: sample.bytes,
                }
            };
            control
                .complete(Completion::ScanProgress(
                    operation,
                    generation,
                    Progress {
                        profile: sample.profile.clone(),
                        completed_at: Instant::now(),
                        status,
                    },
                ))
                .await;
            if operation == 3 {
                control.stop_scan(Failure::cancelled()).await;
            } else {
                control
                    .command(Command::Cancel { operation })
                    .await
                    .unwrap();
                assert_eq!(
                    control.snapshot()["scan_coverage"]["confirmed"],
                    u64::from(operation == 1)
                );
            }
        }
        let snapshot = control.snapshot();
        assert_eq!(snapshot["ranks"], json!([]));
        let outcomes = &snapshot["scan_outcomes"];
        assert_eq!(
            outcomes[&samples[0].profile]["headers_us"],
            samples[0].headers_us
        );
        assert_eq!(outcomes[&samples[1].profile]["outcome"], "screening");
        assert_eq!(outcomes[&samples[1].profile]["bytes"], samples[1].bytes);
        assert!(outcomes.get(&samples[2].profile).is_none());
        drop(control);
        let reopened = Store::open(&temp.path().join("state")).unwrap();
        assert_eq!(json!(reopened.state.scan_outcomes), *outcomes);
        assert!(reopened.state.measurements.is_empty());
    }

    #[tokio::test]
    async fn deferral_and_retained_failure_have_independent_networks() {
        let temp = tempfile::tempdir().unwrap();
        let (mut control, _output, samples) = scan_fixture(&temp);
        let sample = &samples[0];
        let id = sample.profile.clone();
        let state = &mut control.store.state;
        let mut outcome = json!({
            "profile":id, "outcome":"deferred","stage":"get_headers",
            "key":sample.key(), "last_failure_key":sample.key(),
        });
        outcome["key"]["network"] = json!("other");
        state.scan_outcomes.insert(id.clone(), outcome);
        let entry = &control.store.state.profiles[0];
        assert!(control.known_failure(entry, sample.core));
        assert!(control.snapshot()["scan_outcomes"].get(&id).is_none());
        control.network.key = "other".into();
        assert!(!control.known_failure(entry, sample.core));
        assert_eq!(
            control.snapshot()["scan_outcomes"][&id]["outcome"],
            "deferred"
        );
    }

    #[tokio::test]
    async fn deferral_preserves_failure_until_a_conclusive_result() {
        let temp = tempfile::tempdir().unwrap();
        let (mut control, _output, samples) = scan_fixture(&temp);
        let sample = &samples[0];
        let id = sample.profile.clone();
        control
            .store
            .state
            .scan_outcomes
            .insert(id.clone(), probe_failure(sample));
        for operation in 1..=3 {
            let confirmed = operation == 3;
            let status = if confirmed {
                Status::Confirmed {
                    measurement: sample.clone(),
                }
            } else {
                Status::Deferred {
                    key: sample.clone().into(),
                    stage: Stage::GetHeaders,
                }
            };
            control
                .publish_scan(
                    operation,
                    ResultSet {
                        samples: if confirmed {
                            vec![sample.clone()]
                        } else {
                            vec![]
                        },
                        coverage: state::ScanCoverage {
                            total: 1,
                            attempted: 1,
                            confirmed: usize::from(confirmed),
                            skipped: usize::from(!confirmed),
                            stop: "completed".into(),
                        },
                        failure: None,
                    },
                    BTreeMap::from([(
                        id.clone(),
                        Progress {
                            profile: id.clone(),
                            completed_at: Instant::now(),
                            status,
                        },
                    )]),
                )
                .await;
            assert_eq!(
                control.known_failure(&control.store.state.profiles[0], sample.core),
                !confirmed
            );
            assert_eq!(
                control.snapshot()["scan_outcomes"][&id]["outcome"],
                if confirmed { "confirmed" } else { "deferred" }
            );
        }
    }

    #[tokio::test]
    async fn partial_scan_preserves_other_failures_and_newer_session_checks() {
        let temp = tempfile::tempdir().unwrap();
        let (mut control, _output, samples) = scan_fixture(&temp);
        let untouched = &samples[0];
        let state = &mut control.store.state;
        state
            .scan_outcomes
            .insert(untouched.profile.clone(), probe_failure(untouched));
        state.measurements.push(untouched.clone());
        let measured = Instant::now();
        let failed_check = |sample: &state::Measurement, completed_at| Verification {
            core: sample.core,
            revision: sample.revision.clone(),
            passed: false,
            completed_at,
        };
        let generation = control.network.generation;
        begin_scan(&mut control, 30);
        control.health_by_profile.insert(
            samples[1].profile.clone(),
            failed_check(&samples[1], measured - Duration::from_secs(1)),
        );
        // Both replies are delivered late. Only the first check predates the measurements.
        control.health_by_profile.insert(
            samples[2].profile.clone(),
            failed_check(&samples[2], measured + Duration::from_secs(1)),
        );
        for sample in &samples[1..] {
            control
                .complete(Completion::ScanProgress(
                    30,
                    generation,
                    Progress {
                        completed_at: measured,
                        profile: sample.profile.clone(),
                        status: Status::Confirmed {
                            measurement: sample.clone(),
                        },
                    },
                ))
                .await;
        }
        control
            .complete(Completion::ScanCompleted(
                30,
                generation,
                ResultSet {
                    samples: samples[1..].to_vec(),
                    coverage: state::ScanCoverage {
                        total: 2,
                        attempted: 2,
                        confirmed: 2,
                        skipped: 0,
                        stop: "completed".into(),
                    },
                    failure: None,
                },
            ))
            .await;
        let failures: Vec<_> = control
            .store
            .state
            .profiles
            .iter()
            .zip(&samples)
            .map(|(entry, sample)| control.known_failure(entry, sample.core))
            .collect();
        assert_eq!(failures, [true, false, true]);
        assert_eq!(control.ranks(None).len(), 3);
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
    async fn live_rank_control_preserves_global_scope_and_commits_on_manual_cancel() {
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
            samples.push(state::Measurement {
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
        let progress = |id, generation| {
            Completion::ScanProgress(
                id,
                generation,
                Progress {
                    completed_at: Instant::now(),
                    profile: samples[1].profile.clone(),
                    status: Status::Confirmed {
                        measurement: samples[1].clone(),
                    },
                },
            )
        };

        // Later samples outside the scope must not hide a matching result.
        for field in ["network", "endpoint", "revision", "core"] {
            let mut other = samples[0].clone();
            other.headers_us = 1;
            match field {
                "network" => other.network.push('2'),
                "endpoint" => other.endpoint.push('2'),
                "revision" => other.revision.push('2'),
                _ => other.core = Core::Mihomo,
            }
            control.store.state.measurements.push(other);
        }
        let ranks = control.ranks(None);
        assert_eq!(ranks.len(), 2);
        assert_eq!(ranks[0].headers_us, samples[0].headers_us);
        let history = History::new(&control.store.state, &control.network.key);
        let running = history.ranks(Some((&samples[0].profile, Core::Mihomo)), None);
        assert_eq!(running[0].headers_us, 1);
        control.store.state.measurements.truncate(2);

        begin_scan(&mut control, 41);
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
        assert_eq!(control.snapshot()["ranks"], recovered["ranks"]);
        assert_eq!(output.try_recv().unwrap()["domain"], "measurements");
        begin_scan(&mut control, 42);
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
        begin_scan(&mut control, 43);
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

    #[cfg(unix)]
    fn executable(path: &Path, script: &str) {
        fs::write(path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[cfg(unix)]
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

    #[cfg(unix)]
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

    #[cfg(unix)]
    async fn connected_proxy(temp: &tempfile::TempDir) -> Control {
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
            interface: Some(crate::platform::LOOPBACK_INTERFACE.into()),
            ..Network::default()
        };
        let (events, _output) = mpsc::channel(128);
        let (logs, _subscription) = watch::channel(None);
        let runner = Runner::new(temp.path().into()).with_proxy_port(proxy_addr.port());
        let mut control = Control::new(store, runner, proxy_addr, network, events, logs);
        control.tun.helper = Some(helper);

        control
            .command(Command::Connect {
                profile,
                mode: None,
            })
            .await
            .unwrap();
        finish_transition(&mut control).await;
        control
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn changing_entrypoints_preserves_the_applied_session_on_failure_and_cancel() {
        let temp = tempfile::tempdir().unwrap();
        let mut control = connected_proxy(&temp).await;
        let proxy_addr = control.proxy.as_ref().unwrap().endpoint;
        let helper = control.tun.helper.clone().unwrap();
        let profile = control.active.as_ref().unwrap().profile.clone();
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

    #[cfg(unix)]
    #[tokio::test]
    async fn verification_delay_schedule_reaches_cap_and_restarts_after_success() {
        let temp = tempfile::tempdir().unwrap();
        let mut control = connected_proxy(&temp).await;
        tokio::time::pause();
        let session = control.active.as_ref().unwrap().epoch;
        let network = control.network.generation;
        let revision = control.store.state.revision;
        let failures = [1, 1, 1, 2, 4, 8, 16, 30, 30, 30].map(|delay| (false, delay));
        for (passed, seconds) in failures.into_iter().chain([(true, 30), (false, 1)]) {
            control.start_check().await;
            let check = control.checking.as_ref().unwrap().id;
            let completed = Instant::now();
            let success = || {
                Ok(Verified {
                    service: 0,
                    ip: None,
                    headers_us: Some(3000),
                })
            };
            for (stale_session, stale_network) in [(session + 1, network), (session, network + 1)] {
                control
                    .verification(
                        check,
                        stale_session,
                        stale_network,
                        revision,
                        completed,
                        success(),
                    )
                    .await;
                assert_eq!(control.checking.as_ref().unwrap().id, check);
                assert!(control.next_check.is_none());
            }
            let result = if passed {
                success()
            } else {
                Err(Failure::new(
                    Scope::Profile,
                    Stage::GetHeaders,
                    Cause::Timeout,
                    "expired",
                ))
            };
            // Delayed processing must not move the next check past its deadline.
            advance(Duration::from_millis(100)).await;
            control
                .verification(check, session, network, revision, completed, result)
                .await;
            assert!(control.checking.is_none());
            assert_eq!(
                control.next_check,
                Some(completed + Duration::from_secs(seconds))
            );
            assert_eq!(
                control.connection_json()["indicator"]["state"],
                if passed {
                    "connected"
                } else {
                    "verification_failed"
                }
            );
            deadline(control.next_check).await;
        }
    }
}
