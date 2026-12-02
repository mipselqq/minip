use crate::{
    adapter::select,
    failure::{Cause, Failure, Scope, Stage},
    http::{self, Verified},
    platform::{self, Network},
    profile::{Import, Rejection, parse},
    runtime::{Forward, Proxy, Runner, Session, Traffic},
    state::{self, Id, Intent, Mode, Routing, Settings, State, Store},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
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
    Select {
        profile: Option<Id>,
    },
    Connect {
        profile: Id,
        mode: Mode,
    },
    Disconnect,
    Verify,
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
    mode: Mode,
    routing: Id,
    session: Session,
    health: Health,
    failures: usize,
    traffic: Arc<Traffic>,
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
}

enum FetchTarget {
    Add { url: String, group: Option<Id> },
    Refresh { source: Id },
}

enum Completion {
    Started(u64, Result<Session, Failure>),
    Exited(u64, Failure),
    Verified {
        check: u64,
        session: u64,
        network: u64,
        revision: u64,
        result: Result<Verified, Failure>,
    },
    Fetched {
        operation: u64,
        epoch: Option<u64>,
        result: Result<(Import, Option<u64>), Failure>,
    },
    ArchivePreview(u64, Result<State>),
    Exported(u64, PathBuf, Result<tempfile::NamedTempFile>),
}

pub struct Control {
    store: Store,
    runner: Runner,
    proxy: Proxy,
    network: Network,
    events: mpsc::Sender<Value>,
    completed: mpsc::Sender<Completion>,
    rx: mpsc::Receiver<Completion>,
    serial: u64,
    active: Option<Active>,
    transition: Option<Transition>,
    exit_watch: Option<Task>,
    checking: Option<Task>,
    next_check: Option<Instant>,
    recover: Option<Instant>,
    recovery_attempts: usize,
    connection_error: Option<Failure>,
    fetches: HashMap<u64, (FetchTarget, Task)>,
    attempted_refresh: HashMap<Id, i64>,
    archive: Option<Task>,
    preview: Option<(Id, State)>,
    health_by_profile: HashMap<Id, bool>,
    closing: usize,
    cleanup: mpsc::UnboundedSender<()>,
    cleaned: mpsc::UnboundedReceiver<()>,
}

impl Control {
    pub fn new(
        store: Store,
        runner: Runner,
        proxy: Proxy,
        network: Network,
        events: mpsc::Sender<Value>,
    ) -> Self {
        let (completed, rx) = mpsc::channel(32);
        let (cleanup, cleaned) = mpsc::unbounded_channel();
        Self {
            store,
            runner,
            proxy,
            network,
            events,
            completed,
            rx,
            serial: 0,
            active: None,
            transition: None,
            exit_watch: None,
            checking: None,
            next_check: None,
            recover: Some(Instant::now()),
            recovery_attempts: 0,
            connection_error: None,
            fetches: HashMap::new(),
            attempted_refresh: HashMap::new(),
            archive: None,
            preview: None,
            health_by_profile: HashMap::new(),
            closing: 0,
            cleanup,
            cleaned,
        }
    }

    pub async fn run(
        mut self,
        mut commands: mpsc::Receiver<Request>,
        mut network: watch::Receiver<Network>,
    ) -> Result<()> {
        self.emit(json!({"event":"hello", "protocol":1, "proxy":self.proxy.endpoint}))
            .await;
        if platform::autostart(self.store.state.settings.autostart).is_err() {
            self.emit(json!({"event":"diagnostic","failure":io_failure(Stage::Setup, "could not reconcile desktop autostart")})).await;
        }
        self.connection().await;
        loop {
            let auto = self.automatic_refresh();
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
                            let error = error.downcast_ref::<Failure>().cloned().unwrap_or_else(|| operation_failure(Stage::Validation, error.to_string()));
                            json!({"reply":request.id,"ok":false,"failure":error})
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
                Some(completion) = self.rx.recv() => self.complete(completion).await,
                Some(()) = self.cleaned.recv() => {
                    self.closing -= 1;
                    self.connection().await;
                }
                _ = deadline(self.next_check) => self.start_check().await,
                _ = deadline(self.recover) => self.recover().await,
                _ = deadline(auto.as_ref().map(|(when, _)| *when)) => {
                    if let Some((_, source)) = auto {
                        let _ = self.start_fetch(FetchTarget::Refresh { source }).await;
                    }
                }
            }
        }
        self.transition.take();
        self.checking.take();
        self.fetches.clear();
        self.archive.take();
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
        let active = self.active.as_ref().map(|active| {
            let until = self.next_check.map(|when| when.saturating_duration_since(Instant::now()).as_millis());
            json!({"session":active.epoch,"profile":active.profile,"core":active.session.core,"mode":active.mode,
                "routing":active.routing,"health":active.health,"checking":self.checking.is_some(),"check_in_ms":until,
                "rx":active.traffic.rx.load(Ordering::Relaxed),"tx":active.traffic.tx.load(Ordering::Relaxed)})
        });
        let phase = if self.transition.is_some() {
            "starting"
        } else if self.active.is_some() {
            "active"
        } else if self.store.state.intent.requested && !self.network.online() {
            "waiting_for_network"
        } else if self.store.state.intent.requested {
            "recovering"
        } else {
            "disconnected"
        };
        json!({"intent":self.store.state.intent,"network":self.network,"pending":self.transition.as_ref().map(|pending| pending.task.id),
            "phase":phase,"active":active,"failure":self.connection_error,"cleanup":self.closing,
            "retry_in_ms":self.recover.map(|when| when.saturating_duration_since(Instant::now()).as_millis())})
    }

    async fn connection(&self) {
        self.emit(json!({"event":"connection","connection":self.connection_json()}))
            .await;
    }

    fn snapshot(&self) -> Value {
        let state = &self.store.state;
        let profiles: Vec<_> = state.profiles.iter().map(|entry| {
            json!({
                "id":entry.id,"group":entry.group,"source":entry.source,"name":entry.profile.name,"protocol":entry.profile.protocol(),
                "missing":entry.missing_since_revision.is_some(),"rx":entry.rx,"tx":entry.tx,
                "adapter":select(&entry.profile,state.settings.preferred_core).ok()
            })
        }).collect();
        let sources: Vec<_> = state.sources.iter().map(|source| {
            json!({"id":source.id,"group":source.group,"automatic":source.automatic,"last_refresh":source.last_refresh,
                "advertised_interval_secs":source.advertised_interval_secs})
        }).collect();
        json!({"revision":state.revision,"connection":self.connection_json(),"settings":state.settings,"groups":state.groups,"sources":sources,
            "profiles":profiles,"routing":state.routing,"rules":state.rules,"measurements":state.measurements,"scan_coverage":state.scan_coverage,
            "ui":state.ui,"user_agent":state.settings.identity.user_agent(http::happ_day())})
    }

    async fn command(&mut self, command: Command) -> Result<Value> {
        match command {
            Command::Snapshot => return Ok(self.snapshot()),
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
                self.store.commit(state)?;
                self.connection().await;
            }
            Command::Connect { profile, mode } => {
                ensure!(
                    self.store.state.entry(&profile).is_some(),
                    "unknown profile"
                );
                let previous = self.prior_intent();
                let intent = Intent {
                    selected: Some(profile),
                    requested: true,
                    mode,
                };
                let mut state = self.store.state.clone();
                state.intent = intent.clone();
                self.store.commit(state)?;
                self.stop_transition(false).await?;
                self.recovery_attempts = 0;
                let id = self
                    .launch(
                        intent,
                        Some(previous),
                        self.store.state.routing.clone(),
                        true,
                    )
                    .await?;
                return Ok(json!({"operation":id}));
            }
            Command::Disconnect => {
                let mut state = self.store.state.clone();
                state.intent.requested = false;
                self.collect_traffic(&mut state);
                self.store.commit(state)?;
                self.reset_traffic();
                self.stop_transition(false).await?;
                self.drop_active();
                self.recover = None;
                self.connection_error = None;
                self.connection().await;
            }
            Command::Verify => {
                ensure!(
                    self.active.is_some() && self.network.online(),
                    "no active network session"
                );
                if self.checking.is_none() {
                    self.start_check().await;
                }
            }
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
                self.stop_transition(false).await?;
                if self.active.is_some() || self.store.state.intent.requested {
                    let id = self
                        .launch(self.store.state.intent.clone(), None, route, true)
                        .await?;
                    return Ok(json!({"operation":id}));
                }
                let mut state = self.store.state.clone();
                state.routing = route;
                self.store.commit(state)?;
                self.changed("routing").await;
            }
            Command::ApplySettings { settings } => {
                settings.validate()?;
                let mut state = self.store.state.clone();
                let verify_changed = serde_json::to_value(&settings.probes)?
                    != serde_json::to_value(&state.settings.probes)?;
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
                if verify_changed && self.active.is_some() {
                    self.checking.take();
                    self.active.as_mut().unwrap().health = Health::Checking;
                    self.start_check().await;
                }
                self.changed("settings").await;
            }
            Command::SetUi { value } => {
                let mut state = self.store.state.clone();
                state.ui = value;
                self.store.commit(state)?;
                self.changed("ui").await;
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
                return Ok(json!({"subscription_urls":urls,"manual_profiles":profiles}));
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

    fn prior_intent(&self) -> Intent {
        self.transition
            .as_ref()
            .and_then(|pending| pending.previous.clone())
            .unwrap_or_else(|| self.store.state.intent.clone())
    }

    async fn stop_transition(&mut self, restore: bool) -> Result<()> {
        if let Some(pending) = self.transition.take() {
            if restore && let Some(previous) = &pending.previous {
                let mut state = self.store.state.clone();
                state.intent = previous.clone();
                self.store.commit(state)?;
            }
            if pending.announce {
                self.outcome(pending.task.id, Err(Failure::cancelled()))
                    .await;
            }
        }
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
        let id = self.next_id();
        let tx = self.completed.clone();
        let runner = self.runner.clone();
        let online = self.network.online();
        let handle = tokio::spawn(async move {
            let result = if !online {
                Err(network_failure(false))
            } else if intent.mode == Mode::Tun {
                Err(Failure::new(
                    Scope::Client,
                    Stage::TunSetup,
                    Cause::StartFailed,
                    "TUN platform helper is unavailable",
                ))
            } else {
                runner.start(&profile, core, &policy, None).await
            };
            let _ = tx.send(Completion::Started(id, result)).await;
        });
        self.transition = Some(Transition {
            task: Task { id, handle },
            intent,
            previous,
            routing,
            announce,
        });
        if announce {
            self.emit(
                json!({"event":"operation","operation":id,"phase":"starting_core","core":core}),
            )
            .await;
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
        {
            if let Err(error) = self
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
    }

    fn schedule_recovery(&mut self, failure: Failure) {
        self.connection_error = Some(failure);
        self.recovery_attempts = self.recovery_attempts.saturating_add(1);
        self.recover = (self.store.state.intent.requested && self.network.online())
            .then(|| Instant::now() + retry_delay(self.recovery_attempts));
    }

    fn collect_traffic(&self, state: &mut State) {
        if let Some(active) = &self.active
            && let Some(entry) = state
                .profiles
                .iter_mut()
                .find(|entry| entry.id == active.profile)
        {
            entry.rx = entry
                .rx
                .saturating_add(active.traffic.rx.load(Ordering::Relaxed));
            entry.tx = entry
                .tx
                .saturating_add(active.traffic.tx.load(Ordering::Relaxed));
        }
    }

    fn reset_traffic(&self) {
        if let Some(active) = &self.active {
            active.traffic.rx.store(0, Ordering::Relaxed);
            active.traffic.tx.store(0, Ordering::Relaxed);
        }
    }

    fn save_traffic(&mut self) -> Result<()> {
        if self.active.is_some() {
            let mut state = self.store.state.clone();
            self.collect_traffic(&mut state);
            self.store.commit(state)?;
            self.reset_traffic();
        }
        Ok(())
    }

    fn drop_active(&mut self) {
        self.proxy.target.send_replace(None);
        self.exit_watch.take();
        self.checking.take();
        self.next_check = None;
        if let Some(active) = self.active.take() {
            let mut ended = active.session.death();
            drop(active);
            self.closing += 1;
            let tx = self.cleanup.clone();
            tokio::spawn(async move {
                let _ = ended.wait_for(Option::is_some).await;
                let _ = tx.send(());
            });
        }
    }

    async fn change_network(&mut self, network: Network) {
        self.network = network;
        self.health_by_profile.clear();
        let _ = self.stop_transition(false).await;
        let _ = self.save_traffic();
        self.drop_active();
        self.recovery_attempts = 0;
        self.recover = self.network.online().then(Instant::now);
        self.connection_error = (!self.network.online() && self.store.state.intent.requested)
            .then(|| network_failure(false));
        self.connection().await;
    }

    async fn activate(&mut self, epoch: u64, intent: Intent, routing: Id, session: Session) {
        let profile = intent.selected.expect("started a selected profile");
        self.drop_active();
        let tx = self.completed.clone();
        let mut ended = session.death();
        self.exit_watch = Some(Task {
            id: epoch,
            handle: tokio::spawn(async move {
                let result = ended
                    .wait_for(Option::is_some)
                    .await
                    .ok()
                    .and_then(|value| value.clone())
                    .unwrap_or_else(Failure::interrupted);
                let _ = tx.send(Completion::Exited(epoch, result)).await;
            }),
        });
        let traffic = Arc::new(Traffic::default());
        self.proxy.target.send_replace(Some(Forward {
            addr: session.traffic,
            lifetime: session.lifetime(),
            traffic: traffic.clone(),
        }));
        self.active = Some(Active {
            epoch,
            profile,
            mode: intent.mode,
            routing,
            session,
            health: Health::Checking,
            failures: 0,
            traffic,
        });
        self.connection_error = None;
        self.recovery_attempts = 0;
        self.start_check().await;
    }

    async fn start_check(&mut self) {
        self.next_check = None;
        let Some(active) = &self.active else { return };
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
        result: Result<Verified, Failure>,
    ) {
        let Some(active) = &mut self.active else {
            return;
        };
        if self.checking.as_ref().is_none_or(|task| task.id != check)
            || active.epoch != session
            || network != self.network.generation
            || active.session.stopped()
        {
            return;
        }
        self.checking.take();
        let id = active.profile.clone();
        let profile_failure = result
            .as_ref()
            .is_err_and(|failure| failure.scope == Scope::Profile);
        let passed = result.is_ok();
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
        self.next_check = Some(Instant::now() + retry_delay(active.failures));
        self.connection().await;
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
        let mode = state.intent.mode;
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
            let revision = entry.profile.revision();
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
                mode,
            };
            let _ = self
                .launch(intent, None, self.store.state.routing.clone(), true)
                .await;
        }
    }

    async fn start_fetch(&mut self, target: FetchTarget) -> Result<u64> {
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
                ensure!(!self.fetches.values().any(|(target,_)| matches!(target, FetchTarget::Refresh { source:id } if id == source)), "subscription refresh is already running");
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

    async fn start_archive(&mut self, path: PathBuf, preview: bool) -> Result<u64> {
        ensure!(
            self.archive.is_none(),
            "an archive operation is already running"
        );
        ensure!(path.is_absolute(), "use an absolute archive path");
        let id = self.next_id();
        let tx = self.completed.clone();
        if !preview {
            self.save_traffic()?;
        }
        let state = (!preview).then(|| self.store.state.clone());
        let handle = tokio::spawn(async move {
            let completion = if let Some(state) = state {
                let destination = path.clone();
                let result =
                    tokio::task::spawn_blocking(move || state::prepare_write(&destination, &state))
                        .await
                        .and_then(Ok);
                Completion::Exported(
                    id,
                    path,
                    result
                        .context("could not prepare archive")
                        .and_then(|value| value),
                )
            } else {
                let result = tokio::task::spawn_blocking(move || state::read_archive(&path)).await;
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
        self.drop_active();
        let pending: Vec<_> = self.fetches.drain().map(|(id, _)| id).collect();
        for id in pending {
            self.outcome(id, Err(Failure::cancelled())).await;
        }
        self.archive.take();
        self.attempted_refresh.clear();
        self.health_by_profile.clear();
        self.recovery_attempts = 0;
        self.connection_error = None;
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
                    Ok(session) if !session.stopped() => {
                        let mut state = self.store.state.clone();
                        state.intent = pending.intent.clone();
                        state.routing = pending.routing.clone();
                        self.collect_traffic(&mut state);
                        match self.store.commit(state) {
                            Ok(()) => {
                                self.activate(
                                    id,
                                    pending.intent.clone(),
                                    pending.routing.clone(),
                                    session,
                                )
                                .await;
                                self.changed("connection").await;
                                Ok(json!({"session":id}))
                            }
                            Err(_) => Err(io_failure(
                                Stage::Publication,
                                "could not save connection state",
                            )),
                        }
                    }
                    Ok(_) => Err(Failure::interrupted()),
                    Err(error) => Err(error),
                };
                if let Err(error) = &result {
                    if self.active.is_some() {
                        if let Some(previous) = pending.previous {
                            let mut state = self.store.state.clone();
                            state.intent = previous;
                            let _ = self.store.commit(state);
                        }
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
            Completion::Exited(epoch, failure) => {
                if self
                    .active
                    .as_ref()
                    .is_some_and(|active| active.epoch == epoch)
                {
                    let _ = self.save_traffic();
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
                result,
            } => {
                self.verification(check, session, network, revision, result)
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
                    && !self.active.as_ref().is_some_and(|active| {
                        Some(active.epoch) == epoch && !active.session.stopped()
                    }) {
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
                    self.preview = Some((token,state));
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
