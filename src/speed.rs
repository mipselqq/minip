use crate::{
    adapter::Core,
    core_log::{self, Source},
    failure::{Cause, Failure, Scope, Stage},
    http,
    profile::Profile,
    runtime::{LISTENER_CHECK_LIMIT, LISTENER_READINESS_LIMIT, Runner, Session},
    state::{Id, Measurement, ScanCoverage, https_url},
};
use serde::Serialize;
use std::{
    cmp::Ordering,
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::Duration,
};
use tokio::{sync::mpsc, task::JoinSet, time::Instant};

const HEADER_BUDGET: Duration = Duration::from_secs(8);
const QUICK_HEADER_BUDGET: Duration = Duration::from_millis(1250);
const BODY_BUDGET: Duration = Duration::from_secs(12);
const HEADER_BYTES: u64 = 1024;
const INITIAL_BYTES: u64 = 64_000;
const MIN_SAMPLE_US: u64 = 250_000;
const TARGET_SAMPLE_US: u64 = 400_000;
const MAX_HEADER_WINDOW: usize = 8;
const MAX_FULL_BYTES: u64 = 8_000_000;

#[derive(Clone, Copy, Debug)]
pub struct Estimate {
    whole: u128,
    remainder: u128,
    denominator: u128,
}

pub fn estimate(sample: &Measurement) -> Estimate {
    let denominator = u128::from(sample.bytes.max(1));
    let headers = u128::from(sample.headers_us);
    let scaled_body = 1_000_000 * u128::from(sample.body_us);
    // Compare the integer part first, then cross-multiply only the proper fractions.
    Estimate {
        whole: 3 * headers + scaled_body / denominator,
        remainder: scaled_body % denominator,
        denominator,
    }
}

impl Estimate {
    pub fn millis(self) -> f64 {
        (self.whole as f64 + self.remainder as f64 / self.denominator as f64) / 1000.0
    }
}

impl Ord for Estimate {
    fn cmp(&self, other: &Self) -> Ordering {
        self.whole.cmp(&other.whole).then_with(|| {
            (self.remainder * other.denominator).cmp(&(other.remainder * self.denominator))
        })
    }
}
impl PartialOrd for Estimate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl PartialEq for Estimate {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl Eq for Estimate {}

#[derive(Clone, Debug)]
pub struct Candidate {
    pub id: Id,
    pub profile: Profile,
    pub core: Core,
    pub history: Option<Measurement>,
}

#[derive(Clone)]
pub struct Plan {
    pub operation: u64,
    pub runner: Runner,
    pub network: String,
    pub interface: Option<String>,
    pub endpoint: String,
    pub by_connection_time: bool,
    pub deep: bool,
    pub metered: bool,
    pub telemetry: Arc<ScanTelemetry>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Status {
    ConnectionTime {
        headers_us: u64,
    },
    Screening {
        headers_us: u64,
        body_us: u64,
        bytes: u64,
    },
    Confirmed {
        measurement: Measurement,
    },
    Failed {
        failure: Failure,
        key: MeasurementKey,
    },
    Deferred,
}

#[derive(Debug, Serialize)]
pub struct MeasurementKey {
    profile: Id,
    revision: String,
    core: Core,
    endpoint: String,
    network: String,
}

impl MeasurementKey {
    pub fn matches(&self, sample: &Measurement) -> bool {
        self.profile == sample.profile
            && self.revision == sample.revision
            && self.core == sample.core
            && self.endpoint == sample.endpoint
            && self.network == sample.network
    }
}

#[derive(Debug, Serialize)]
pub struct Progress {
    pub profile: Id,
    #[serde(flatten)]
    pub status: Status,
}

pub struct ResultSet {
    pub samples: Vec<Measurement>,
    pub coverage: ScanCoverage,
    pub failure: Option<Failure>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ScanCounters {
    pub phase: &'static str,
    pub total: usize,
    pub attempted: usize,
    pub confirmed: usize,
    pub failed: usize,
    pub deferred_pending: usize,
    pub connection_window: usize,
    pub connection_in_flight: usize,
    pub connection_started: u64,
    pub connection_succeeded: u64,
    pub connection_cancelled: u64,
    pub connection_timeouts: u64,
    pub download_requests: u64,
    pub retries: u64,
    pub payload_bytes: u64,
    pub listener_readiness_ms: u64,
    pub listener_check_ms: u64,
    pub body_ms: u64,
    pub min_header_ms: Option<u64>,
    pub max_header_ms: Option<u64>,
}

pub struct ScanTelemetry {
    counters: Mutex<ScanCounters>,
    payload_bytes: AtomicU64,
    active_header_limits: Mutex<BTreeMap<u64, usize>>,
}

struct HeaderLimit<'a> {
    limits: &'a Mutex<BTreeMap<u64, usize>>,
    ms: u64,
}

impl Drop for HeaderLimit<'_> {
    fn drop(&mut self) {
        let mut limits = self.limits.lock().unwrap();
        let count = limits.get_mut(&self.ms).expect("registered header limit");
        *count -= 1;
        if *count == 0 {
            limits.remove(&self.ms);
        }
    }
}

impl ScanTelemetry {
    pub fn new(total: usize) -> Arc<Self> {
        Arc::new(Self {
            counters: Mutex::new(ScanCounters {
                phase: "preparing",
                total,
                attempted: 0,
                confirmed: 0,
                failed: 0,
                deferred_pending: 0,
                connection_window: 0,
                connection_in_flight: 0,
                connection_started: 0,
                connection_succeeded: 0,
                connection_cancelled: 0,
                connection_timeouts: 0,
                download_requests: 0,
                retries: 0,
                payload_bytes: 0,
                listener_readiness_ms: LISTENER_READINESS_LIMIT.as_millis() as u64,
                listener_check_ms: LISTENER_CHECK_LIMIT.as_millis() as u64,
                body_ms: BODY_BUDGET.as_millis() as u64,
                min_header_ms: None,
                max_header_ms: None,
            }),
            payload_bytes: AtomicU64::default(),
            active_header_limits: Mutex::default(),
        })
    }

    fn update(&self, update: impl FnOnce(&mut ScanCounters)) {
        update(&mut self.counters.lock().unwrap());
    }

    pub fn counters(&self) -> ScanCounters {
        let mut counters = *self.counters.lock().unwrap();
        let limits = self.active_header_limits.lock().unwrap();
        counters.min_header_ms = limits.first_key_value().map(|(&ms, _)| ms);
        counters.max_header_ms = limits.last_key_value().map(|(&ms, _)| ms);
        counters.payload_bytes = self.payload_bytes.load(Relaxed);
        counters
    }

    fn track_header_limit(&self, budget: Duration) -> HeaderLimit<'_> {
        let ms = budget.as_millis() as u64;
        *self
            .active_header_limits
            .lock()
            .unwrap()
            .entry(ms)
            .or_default() += 1;
        HeaderLimit {
            limits: &self.active_header_limits,
            ms,
        }
    }
}

struct HeaderWindow {
    width: usize,
    cap: usize,
    baseline: Option<(usize, f64)>,
    trial_cooldown: usize,
    try_smaller: bool,
    congestion: usize,
    observed: WindowObservation,
}

#[derive(Default)]
struct WindowObservation {
    completed: usize,
    valid: usize,
    regressions: usize,
    elapsed: Duration,
}

impl HeaderWindow {
    fn new(metered: bool) -> Self {
        Self {
            width: if metered { 2 } else { 4 },
            cap: if metered { 4 } else { MAX_HEADER_WINDOW },
            baseline: None,
            trial_cooldown: 0,
            try_smaller: false,
            congestion: 0,
            observed: WindowObservation::default(),
        }
    }

    fn observe(&mut self, completed: usize, valid: usize, regressions: usize, elapsed: Duration) {
        self.observed.completed += completed;
        self.observed.valid += valid;
        self.observed.regressions += regressions;
        self.observed.elapsed += elapsed;
        if self.observed.completed < self.width.max(4) {
            return;
        }
        let WindowObservation {
            completed,
            valid,
            regressions,
            elapsed,
        } = std::mem::take(&mut self.observed);
        if valid <= completed / 2 && regressions < 2 {
            self.width = (self.width + 2).min(self.cap);
            self.baseline = None;
            self.try_smaller = false;
            self.congestion = 0;
            return;
        }
        self.congestion = if regressions >= 2 {
            self.congestion + 1
        } else {
            0
        };
        if self.congestion >= 2 {
            self.width = (self.width / 2).max(1);
            self.baseline = None;
            self.trial_cooldown = 2;
            self.try_smaller = false;
            self.congestion = 0;
            return;
        }
        if regressions >= 2 || valid < 2 {
            return;
        }
        if self.trial_cooldown != 0 {
            self.trial_cooldown -= 1;
            return;
        }
        let rate = valid as f64 / elapsed.as_secs_f64().max(0.001);
        if let Some((previous_width, previous_rate)) = self.baseline.take() {
            let larger = self.width > previous_width;
            let threshold = if larger { 1.10 } else { 0.90 };
            if rate < previous_rate * threshold {
                self.width = previous_width;
                self.try_smaller = larger;
                self.trial_cooldown = 3;
                return;
            }
        }
        let next_width = if self.try_smaller || self.width == self.cap {
            self.width.saturating_sub(1).max(1)
        } else {
            (self.width + 1).min(self.cap)
        };
        if next_width != self.width {
            self.baseline = Some((self.width, rate));
            self.try_smaller = next_width < self.width;
            self.width = next_width;
        } else {
            self.try_smaller = false;
            self.trial_cooldown = 3;
        }
    }
}

struct Probe {
    candidate: Candidate,
    retried: bool,
}

struct Ready {
    candidate: Candidate,
    headers_us: Option<u64>,
}

fn candidate_order(candidates: Vec<Candidate>) -> VecDeque<Candidate> {
    let (mut known, unknown): (Vec<_>, Vec<_>) = candidates
        .into_iter()
        .partition(|candidate| candidate.history.is_some());
    known.sort_by_key(|candidate| candidate.history.as_ref().map(estimate));
    // Bit-reversed traversal spreads early opportunities across the original selection.
    let mut unknown: Vec<_> = unknown.into_iter().enumerate().collect();
    unknown.sort_by_key(|(index, _)| index.reverse_bits());
    let mut known = VecDeque::from(known);
    let mut unknown: VecDeque<_> = unknown
        .into_iter()
        .map(|(_, candidate)| candidate)
        .collect();
    let mut queue = VecDeque::new();
    while !known.is_empty() || !unknown.is_empty() {
        if let Some(candidate) = known.pop_front() {
            queue.push_back(candidate);
        }
        if let Some(candidate) = unknown.pop_front() {
            queue.push_back(candidate);
        }
    }
    queue
}

trait ProbeIo: Clone + Send + Sync + 'static {
    type Session: Send + Sync;

    fn require(&self, _: &Plan, _: Core) -> Result<(), Failure> {
        Ok(())
    }

    fn start(
        &self,
        plan: &Plan,
        candidate: &Candidate,
        download: bool,
    ) -> impl Future<Output = Result<Self::Session, Failure>> + Send;

    fn request(
        &self,
        plan: &Plan,
        session: &Self::Session,
        bytes: u64,
        header_budget: Duration,
    ) -> impl Future<Output = Result<(Duration, Duration), Failure>> + Send;
}

#[derive(Clone, Copy)]
struct NetworkIo;

impl ProbeIo for NetworkIo {
    type Session = Session;

    fn require(&self, plan: &Plan, core: Core) -> Result<(), Failure> {
        plan.runner.require(core).map(|_| ())
    }

    async fn start(
        &self,
        plan: &Plan,
        candidate: &Candidate,
        download: bool,
    ) -> Result<Session, Failure> {
        start_test(plan, candidate, download).await
    }

    async fn request(
        &self,
        plan: &Plan,
        session: &Session,
        bytes: u64,
        header_budget: Duration,
    ) -> Result<(Duration, Duration), Failure> {
        request(plan, session, bytes, header_budget).await
    }
}

pub async fn scan(
    plan: Plan,
    candidates: Vec<Candidate>,
    progress: mpsc::Sender<Progress>,
) -> ResultSet {
    scan_with(plan, candidates, progress, NetworkIo).await
}

async fn scan_with<I: ProbeIo>(
    plan: Plan,
    candidates: Vec<Candidate>,
    progress: mpsc::Sender<Progress>,
    io: I,
) -> ResultSet {
    let total = candidates.len();
    let mut run = Run {
        plan,
        progress,
        io,
        samples: Vec::new(),
        finalists: HashMap::new(),
        attempted: HashSet::new(),
    };
    let result: Result<&str, Failure> = async {
        https_url(&run.plan.endpoint).map_err(|_| {
            Failure::new(
                Scope::Client,
                Stage::Setup,
                Cause::InvalidInput,
                "invalid speedtest endpoint",
            )
        })?;
        for core in Core::ALL {
            if candidates.iter().any(|candidate| candidate.core == core) {
                run.io.require(&run.plan, core)?;
            }
        }
        run.execute(candidate_order(candidates)).await?;
        if run.plan.deep {
            run.repeat_close_finalists().await?;
        }
        Ok("exhausted")
    }
    .await;
    run.plan.telemetry.update(|counts| {
        counts.connection_in_flight = 0;
        counts.phase = if result.is_ok() { "finished" } else { "failed" };
    });
    ResultSet {
        coverage: ScanCoverage {
            total,
            attempted: run.attempted.len(),
            confirmed: run.samples.len(),
            stop: result
                .as_ref()
                .copied()
                .unwrap_or("infrastructure_failure")
                .into(),
        },
        failure: result.err(),
        samples: run.samples,
    }
}

struct Run<I> {
    plan: Plan,
    io: I,
    progress: mpsc::Sender<Progress>,
    samples: Vec<Measurement>,
    finalists: HashMap<Id, Candidate>,
    attempted: HashSet<Id>,
}

impl<I: ProbeIo> Run<I> {
    async fn emit(&self, candidate: &Candidate, status: Status) {
        let _ = self
            .progress
            .send(Progress {
                profile: candidate.id.clone(),
                status,
            })
            .await;
    }

    async fn emit_failure(&self, candidate: &Candidate, failure: Failure) {
        self.plan.telemetry.update(|counts| counts.failed += 1);
        let key = MeasurementKey {
            profile: candidate.id.clone(),
            revision: candidate.profile.revision(),
            core: candidate.core,
            endpoint: self.plan.endpoint.clone(),
            network: self.plan.network.clone(),
        };
        self.emit(candidate, Status::Failed { failure, key }).await;
    }

    async fn execute(&mut self, queue: VecDeque<Candidate>) -> Result<(), Failure> {
        let mut pending = queue
            .into_iter()
            .map(|candidate| Probe {
                candidate,
                retried: false,
            })
            .collect::<VecDeque<_>>();
        let mut ready = VecDeque::new();
        let mut postponed = VecDeque::new();
        let mut tail = VecDeque::new();
        let mut finishing = false;
        let mut window = HeaderWindow::new(self.plan.metered);
        if !self.plan.deep {
            window.width = window.cap;
        }
        let mut considered = 0;
        let mut try_direct = !self.plan.by_connection_time;
        let mut reference = Vec::<Estimate>::new();
        while !pending.is_empty() || !ready.is_empty() || !postponed.is_empty() || !tail.is_empty()
        {
            if ready.is_empty() {
                if pending.is_empty() && !tail.is_empty() {
                    std::mem::swap(&mut pending, &mut tail);
                    finishing = true;
                }
                if pending.is_empty() {
                    std::mem::swap(&mut ready, &mut postponed);
                    self.plan
                        .telemetry
                        .update(|counts| counts.deferred_pending = 0);
                } else if std::mem::take(&mut try_direct) {
                    let candidate = pending.pop_front().unwrap().candidate;
                    ready.push_back(Ready {
                        candidate,
                        headers_us: None,
                    });
                } else {
                    self.discover(
                        &mut pending,
                        &mut ready,
                        &mut window,
                        (!finishing).then_some(&mut tail),
                    )
                    .await?;
                    continue;
                }
            }

            // Give slower responders a regular opportunity while discovery
            // continues. The remaining postponed candidates follow afterwards.
            let explore = considered % 3 == 2;
            considered += 1;
            let index = if self.plan.deep || explore {
                0
            } else {
                ready
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, entry)| {
                        let body_us = entry.candidate.history.as_ref().map_or(0, |sample| {
                            u128::from(sample.body_us) * 1_000_000 / u128::from(sample.bytes.max(1))
                        });
                        3 * u128::from(entry.headers_us.unwrap_or(u64::MAX)) + body_us
                    })
                    .map_or(0, |(index, _)| index)
            };
            let entry = if !self.plan.deep && explore && !postponed.is_empty() {
                let entry = postponed.pop_front().unwrap();
                self.plan
                    .telemetry
                    .update(|counts| counts.deferred_pending = postponed.len());
                entry
            } else {
                ready.remove(index).unwrap()
            };
            if !self.plan.deep
                && !explore
                && !pending.is_empty()
                && entry
                    .headers_us
                    .zip(reference.get(2))
                    .is_some_and(|(headers, third)| {
                        3.0 * headers as f64 / 1000.0 > third.millis() * 1.25
                    })
            {
                self.emit(&entry.candidate, Status::Deferred).await;
                postponed.push_back(entry);
                self.plan
                    .telemetry
                    .update(|counts| counts.deferred_pending = postponed.len());
                continue;
            }

            let candidate = entry.candidate;
            self.attempted.insert(candidate.id.clone());
            self.plan.telemetry.update(|counts| {
                counts.phase = "download";
                counts.attempted = self.attempted.len();
            });
            let direct = entry.headers_us.is_none();
            let budget = if direct && !self.plan.deep {
                Duration::from_millis(650)
            } else {
                HEADER_BUDGET
            };
            let mut result = self.download(&candidate, None, budget).await;
            if direct
                && !self.plan.deep
                && result.as_ref().is_err_and(|failure| {
                    failure.stage == Stage::GetHeaders && ambiguous_failure(failure)
                })
            {
                self.plan.telemetry.update(|counts| counts.retries += 1);
                pending.push_back(Probe {
                    candidate,
                    retried: false,
                });
                continue;
            }
            if let Err(failure) = &result {
                let body_timeout = failure.scope == Scope::Profile
                    && failure.stage == Stage::GetBody
                    && failure.cause == Cause::Timeout;
                if body_timeout || (self.plan.deep && ambiguous_failure(failure)) {
                    self.plan.telemetry.update(|counts| counts.retries += 1);
                    result = self
                        .download(&candidate, body_timeout.then_some(16_000), HEADER_BUDGET)
                        .await;
                }
            }
            match result {
                Ok(measurement) => {
                    reference.push(estimate(&measurement));
                    reference.sort_unstable();
                    reference.truncate(3);
                    self.emit(
                        &candidate,
                        Status::Confirmed {
                            measurement: measurement.clone(),
                        },
                    )
                    .await;
                    self.samples.push(measurement);
                    self.plan
                        .telemetry
                        .update(|counts| counts.confirmed = self.samples.len());
                    if self.plan.deep {
                        self.finalists.insert(candidate.id.clone(), candidate);
                    }
                }
                Err(failure) if failure.scope == Scope::Profile => {
                    self.emit_failure(&candidate, failure).await;
                }
                Err(failure) => return Err(failure),
            }
        }
        Ok(())
    }

    async fn discover(
        &mut self,
        pending: &mut VecDeque<Probe>,
        ready: &mut VecDeque<Ready>,
        window: &mut HeaderWindow,
        mut tail: Option<&mut VecDeque<Probe>>,
    ) -> Result<(), Failure> {
        let start = Instant::now();
        let target = if self.samples.is_empty() {
            2
        } else {
            window.width
        };
        self.plan.telemetry.update(|counts| {
            counts.phase = "connection_time";
            counts.connection_window = window.width;
        });
        let mut tasks = JoinSet::<Result<u64, Failure>>::new();
        let mut in_flight = HashMap::new();
        let mut sequence = 0;
        let mut completed = 0;
        let mut valid = 0;
        let mut regressions = 0;
        let mut yield_at = None;
        loop {
            // Once a result is ready, let the current requests provide
            // alternatives during the grace period without replenishing them.
            while ready.is_empty() && tasks.len() < window.width && !pending.is_empty() {
                let probe = pending.pop_front().unwrap();
                let candidate = probe.candidate.clone();
                let plan = self.plan.clone();
                self.attempted.insert(candidate.id.clone());
                let io = self.io.clone();
                let budget = if tail.is_some() && !self.plan.deep && !probe.retried {
                    QUICK_HEADER_BUDGET
                } else {
                    HEADER_BUDGET
                };
                let task = tasks.spawn(async move {
                    let session = io.start(&plan, &candidate, false).await?;
                    let (headers, _) = io.request(&plan, &session, HEADER_BYTES, budget).await?;
                    Ok(http::micros(headers))
                });
                in_flight.insert(task.id(), (sequence, probe, task));
                self.plan.telemetry.update(|counts| {
                    counts.attempted = self.attempted.len();
                    counts.connection_started += 1;
                    counts.connection_in_flight = in_flight.len();
                });
                sequence += 1;
            }
            let result = if let Some(result) = tasks.try_join_next_with_id() {
                Some(result)
            } else {
                if tail.is_some()
                    && (ready.len() >= target || yield_at.is_some_and(|at| Instant::now() >= at))
                {
                    // Yield promptly to a ready download. Interrupted probes go to
                    // the end of the queue and get to finish during their next turn.
                    let mut interrupted = Vec::new();
                    for (_, (order, probe, task)) in in_flight.drain() {
                        task.abort();
                        interrupted.push((order, probe));
                    }
                    self.plan.telemetry.update(|counts| {
                        counts.connection_cancelled += interrupted.len() as u64;
                        counts.connection_in_flight = in_flight.len();
                    });
                    interrupted.sort_by_key(|(order, _)| *order);
                    if let Some(tail) = &mut tail {
                        tail.extend(interrupted.into_iter().map(|(_, probe)| probe));
                    }
                    break;
                }
                if let Some(at) = yield_at.filter(|at| tail.is_some() && Instant::now() < *at) {
                    tokio::select! {
                        biased;
                        result = tasks.join_next_with_id() => result,
                        _ = tokio::time::sleep_until(at) => continue,
                    }
                } else {
                    tasks.join_next_with_id().await
                }
            };
            let Some(result) = result else {
                break;
            };
            let (id, result) = match result {
                Ok(result) => result,
                Err(error) if error.is_cancelled() => continue,
                Err(_) => return Err(runner_failure()),
            };
            let Some((
                _,
                Probe {
                    candidate, retried, ..
                },
                _,
            )) = in_flight.remove(&id)
            else {
                continue;
            };
            completed += 1;
            self.plan
                .telemetry
                .update(|counts| counts.connection_in_flight = in_flight.len());
            match result {
                Ok(headers_us) => {
                    valid += 1;
                    self.plan
                        .telemetry
                        .update(|counts| counts.connection_succeeded += 1);
                    let grace =
                        Duration::from_millis(if self.samples.is_empty() { 35 } else { 185 });
                    yield_at.get_or_insert_with(|| Instant::now() + grace);
                    regressions += usize::from(candidate.history.as_ref().is_some_and(|history| {
                        headers_us > history.headers_us.saturating_mul(2).saturating_add(100_000)
                    }));
                    self.emit(&candidate, Status::ConnectionTime { headers_us })
                        .await;
                    ready.push_back(Ready {
                        candidate,
                        headers_us: Some(headers_us),
                    });
                }
                Err(failure) if failure.scope == Scope::Profile => {
                    if failure.cause == Cause::Timeout {
                        self.plan
                            .telemetry
                            .update(|counts| counts.connection_timeouts += 1);
                    }
                    regressions +=
                        usize::from(candidate.history.is_some() && ambiguous_failure(&failure));
                    if !retried && ambiguous_failure(&failure) {
                        self.plan.telemetry.update(|counts| counts.retries += 1);
                        tail.as_deref_mut().unwrap_or(pending).push_back(Probe {
                            candidate,
                            retried: true,
                        });
                    } else {
                        self.emit_failure(&candidate, failure).await;
                    }
                }
                Err(failure) => return Err(failure),
            }
        }
        window.observe(completed, valid, regressions, start.elapsed());
        self.plan
            .telemetry
            .update(|counts| counts.connection_in_flight = 0);
        Ok(())
    }

    async fn repeat_close_finalists(&mut self) -> Result<(), Failure> {
        let leading = leaders(&self.samples);
        let Some(&(_, best)) = leading.first() else {
            return Ok(());
        };
        let close: Vec<_> = leading
            .into_iter()
            .filter(|(_, estimate)| estimate.millis() <= best.millis() * 1.05)
            .map(|(index, _)| index)
            .collect();
        if close.len() < 2 {
            return Ok(());
        }
        let bytes = |index: usize| self.samples[index].bytes;
        self.plan
            .telemetry
            .update(|counts| counts.phase = "confirming");
        let mut confirmations = HashMap::<usize, Vec<Measurement>>::new();
        // Alternate the order so a change in network capacity does not consistently favor one finalist.
        for index in close.iter().rev().chain(&close).copied() {
            let candidate = &self.finalists[&self.samples[index].profile];
            match self.measure_once(candidate, bytes(index)).await {
                Ok(measurement) => confirmations.entry(index).or_default().push(measurement),
                Err(failure) if failure.scope == Scope::Profile => {}
                Err(failure) => return Err(failure),
            }
        }
        for (index, mut samples) in confirmations {
            if samples.len() == 2 {
                samples.push(self.samples[index].clone());
                samples.sort_by_key(estimate);
                let measurement = samples.swap_remove(1);
                let candidate = &self.finalists[&measurement.profile];
                self.emit(
                    candidate,
                    Status::Confirmed {
                        measurement: measurement.clone(),
                    },
                )
                .await;
                self.samples[index] = measurement;
            }
        }
        Ok(())
    }

    async fn download(
        &self,
        candidate: &Candidate,
        initial: Option<u64>,
        header_budget: Duration,
    ) -> Result<Measurement, Failure> {
        let session = self.io.start(&self.plan, candidate, true).await?;
        let mut bytes = initial.unwrap_or_else(|| {
            candidate
                .history
                .as_ref()
                .map_or(INITIAL_BYTES, |sample| sized_sample(sample).min(256_000))
        });
        let mut resized = false;
        loop {
            let sample = self
                .download_sample(candidate, &session, bytes, header_budget)
                .await?;
            if sample.body_us >= MIN_SAMPLE_US || bytes == MAX_FULL_BYTES {
                return Ok(sample);
            }
            bytes = if resized {
                // Reach the hard cap if a buffered burst undershot the duration target.
                MAX_FULL_BYTES
            } else {
                sized_sample(&sample).max(2 * bytes).min(MAX_FULL_BYTES)
            };
            resized = true;
            self.emit(
                candidate,
                Status::Screening {
                    headers_us: sample.headers_us,
                    body_us: sample.body_us,
                    bytes: sample.bytes,
                },
            )
            .await;
        }
    }

    async fn measure_once(
        &self,
        candidate: &Candidate,
        bytes: u64,
    ) -> Result<Measurement, Failure> {
        let session = self.io.start(&self.plan, candidate, true).await?;
        self.download_sample(candidate, &session, bytes, HEADER_BUDGET)
            .await
    }
    async fn download_sample(
        &self,
        candidate: &Candidate,
        session: &I::Session,
        bytes: u64,
        header_budget: Duration,
    ) -> Result<Measurement, Failure> {
        self.plan
            .telemetry
            .update(|counts| counts.download_requests += 1);
        let (headers, body) = self
            .io
            .request(&self.plan, session, bytes, header_budget)
            .await?;
        Ok(Measurement {
            profile: candidate.id.clone(),
            revision: candidate.profile.revision(),
            core: candidate.core,
            endpoint: self.plan.endpoint.clone(),
            network: self.plan.network.clone(),
            headers_us: http::micros(headers),
            body_us: http::micros(body).max(1),
            bytes,
        })
    }
}

fn leaders(samples: &[Measurement]) -> Vec<(usize, Estimate)> {
    let mut ranked: Vec<_> = samples
        .iter()
        .enumerate()
        .map(|(index, sample)| (index, estimate(sample)))
        .collect();
    ranked.sort_by_key(|(_, estimate)| *estimate);
    ranked.truncate(3);
    ranked
}

fn sized_sample(sample: &Measurement) -> u64 {
    let projected =
        u128::from(sample.bytes) * u128::from(TARGET_SAMPLE_US) / u128::from(sample.body_us.max(1));
    projected.clamp(u128::from(INITIAL_BYTES), u128::from(MAX_FULL_BYTES)) as u64
}

fn ambiguous_failure(failure: &Failure) -> bool {
    failure.scope == Scope::Profile
        && matches!(
            failure.cause,
            Cause::Timeout | Cause::RequestFailed | Cause::InvalidResponse
        )
}

fn runner_failure() -> Failure {
    Failure::new(
        Scope::Client,
        Stage::CoreProcess,
        Cause::ProcessExited,
        "speedtest worker stopped unexpectedly",
    )
}

async fn start_test(
    plan: &Plan,
    candidate: &Candidate,
    download: bool,
) -> Result<Session, Failure> {
    plan.runner
        .start_test(
            &candidate.profile,
            candidate.core,
            plan.interface.as_deref(),
            core_log::Context {
                source: Source::Test,
                session: None,
                operation: Some(plan.operation),
                profile: Some(candidate.id.clone()),
            },
            download,
        )
        .await
}

async fn request(
    plan: &Plan,
    session: &Session,
    requested: u64,
    header_budget: Duration,
) -> Result<(Duration, Duration), Failure> {
    let request = async {
        let client = http::speedtest_client(session.gateway)?;
        let mut url = https_url(&plan.endpoint).map_err(|_| {
            Failure::new(
                Scope::Client,
                Stage::Setup,
                Cause::InvalidInput,
                "invalid speedtest endpoint",
            )
        })?;
        url.query_pairs_mut()
            .append_pair("bytes", &requested.to_string());
        let request = client
            .get(url)
            .header("accept-encoding", "identity")
            .header("cache-control", "no-cache");
        let (mut response, headers) = {
            let _limit = plan.telemetry.track_header_limit(header_budget);
            http::headers(request, header_budget, Scope::Profile).await?
        };
        if response.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE {
            return Err(Failure::new(
                Scope::Service,
                Stage::Validation,
                Cause::HttpStatus,
                "the HTTPS speedtest endpoint reported HTTP 503",
            ));
        }
        if response.status() != reqwest::StatusCode::OK
            || response
                .headers()
                .get_all(reqwest::header::CONTENT_ENCODING)
                .iter()
                .any(|value| !value.as_bytes().eq_ignore_ascii_case(b"identity"))
            || response
                .content_length()
                .is_some_and(|len| len != requested)
        {
            return Err(Failure::new(
                Scope::Profile,
                Stage::Validation,
                Cause::InvalidResponse,
                "speedtest GET did not return HTTP 200 and the requested uncompressed payload",
            ));
        }
        let start = Instant::now();
        let count = tokio::time::timeout(BODY_BUDGET, async {
            let mut count = 0;
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|_| http::body_failure(Scope::Profile))?
            {
                count += chunk.len() as u64;
                plan.telemetry
                    .payload_bytes
                    .fetch_add(chunk.len() as u64, Relaxed);
                if count > requested {
                    return Err(http::body_failure(Scope::Profile));
                }
            }
            Ok(count)
        })
        .await
        .map_err(|_| {
            Failure::new(
                Scope::Profile,
                Stage::GetBody,
                Cause::Timeout,
                "speedtest response body deadline expired",
            )
        })??;
        if count != requested {
            return Err(http::body_failure(Scope::Profile));
        }
        Ok((headers, start.elapsed()))
    };
    tokio::select! {
        biased;
        error = session.ended() => Err(error),
        result = request => {
            if session.stopped() { Err(session.ended().await) } else { result }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(headers_us: u64, body_us: u64, bytes: u64) -> Measurement {
        Measurement {
            profile: String::new(),
            revision: String::new(),
            core: Core::Xray,
            endpoint: String::new(),
            network: String::new(),
            headers_us,
            body_us,
            bytes,
        }
    }

    #[test]
    fn exact_estimates_recognize_ties_without_rounding_or_overflow() {
        assert_eq!(
            estimate(&sample(50_000, 50_000, 1_000_000)),
            estimate(&sample(25_000, 250_000, 2_000_000))
        );
        assert!(
            estimate(&sample(0, 200_100, 1_000_000)) < estimate(&sample(0, 200_200, 1_000_000))
        );
        assert!(
            estimate(&sample(40_000, 66_667, 1_000_000))
                < estimate(&sample(100_000, 40_000, 1_000_000))
        );
        assert!(
            estimate(&sample(u64::MAX, u64::MAX, u64::MAX))
                > estimate(&sample(0, u64::MAX, u64::MAX - 1))
        );
    }

    #[test]
    fn sizing_keeps_slow_samples_small_and_bounds_fast_samples() {
        assert_eq!(
            sized_sample(&sample(50_000, 512_000, 64_000)),
            INITIAL_BYTES
        );
        assert_eq!(sized_sample(&sample(50_000, 1_707, 64_000)), MAX_FULL_BYTES);
    }

    #[test]
    fn adaptive_window_reverts_unproductive_trials_and_ignores_single_stalls() {
        let second = Duration::from_secs(1);
        let mut window = HeaderWindow::new(true);
        window.observe(4, 3, 0, second);
        assert_eq!(window.width, 3);
        window.observe(4, 3, 1, second);
        assert_eq!(window.width, 2);
        window.observe(4, 3, 1, second);
        assert_eq!(window.width, 2);
        window.observe(4, 2, 2, second);
        window.observe(4, 2, 2, second);
        assert_eq!(window.width, 1);
    }

    #[test]
    fn header_window_trials_use_multiple_partial_batches() {
        let mut window = HeaderWindow::new(true);
        window.width = window.cap;
        let half = Duration::from_millis(500);
        window.observe(2, 2, 0, half);
        assert_eq!(window.width, 4);
        window.observe(2, 2, 0, half);
        assert_eq!(window.width, 3);
        window.observe(4, 4, 0, Duration::from_secs(2));
        assert_eq!(window.width, 4);
    }
}

#[cfg(test)]
mod replay;
