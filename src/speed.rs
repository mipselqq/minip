mod history;
pub(crate) use history::{History, Rank};

use crate::{
    adapter::Core,
    core_log::{self, Source},
    failure::{Cause, Failure, Scope, Stage},
    http,
    profile::Profile,
    runtime::{LISTENER_CHECK_LIMIT, LISTENER_READINESS_LIMIT, ProbeSession, Runner, Session},
    state::{DeadlineMultipliers, Id, Measurement, ScanCoverage, https_url},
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
use tokio::{
    sync::{OwnedMutexGuard, mpsc, watch},
    task::JoinSet,
    time::Instant,
};

const HEADER_BUDGET: Duration = Duration::from_secs(8);
const FAST_HEADER_BUDGET: Duration = Duration::from_millis(1500);
const PROBE_BYTES: u64 = 1;
const PROBE_BODY_LIMIT: Duration = Duration::from_secs(2);
const MAX_PROBE_WINDOW: usize = 512;
const FAST_MAX_BYTES: u64 = 2_000_000;
const BODY_BUDGET: Duration = Duration::from_secs(12);
const INITIAL_BYTES: u64 = 64_000;
const MIN_SAMPLE_US: u64 = 250_000;
const TARGET_SAMPLE_US: u64 = 400_000;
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
    pub with_deadlines: bool,
    pub deadline_multipliers: DeadlineMultipliers,
    pub probe_only: bool,
    pub metered: bool,
    pub telemetry: Arc<ScanTelemetry>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Status {
    Probed {
        headers_us: u64,
        key: MeasurementKey,
    },
    ProbeFailed {
        failure: Failure,
        key: MeasurementKey,
    },
    Screening {
        key: MeasurementKey,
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
    Deferred {
        key: MeasurementKey,
        stage: Stage,
    },
}

#[derive(Debug, Eq, Hash, PartialEq, Serialize)]
pub struct MeasurementKey<T = String> {
    profile: T,
    revision: T,
    core: Core,
    endpoint: T,
    network: T,
}

impl Measurement {
    pub(crate) fn key(&self) -> MeasurementKey<&str> {
        MeasurementKey {
            profile: &self.profile,
            revision: &self.revision,
            core: self.core,
            endpoint: &self.endpoint,
            network: &self.network,
        }
    }
}

impl From<Measurement> for MeasurementKey {
    fn from(sample: Measurement) -> Self {
        Self {
            profile: sample.profile,
            revision: sample.revision,
            core: sample.core,
            endpoint: sample.endpoint,
            network: sample.network,
        }
    }
}

impl MeasurementKey {
    pub fn matches(&self, sample: &Measurement) -> bool {
        sample.key()
            == MeasurementKey {
                profile: &self.profile,
                revision: &self.revision,
                core: self.core,
                endpoint: &self.endpoint,
                network: &self.network,
            }
    }
}

#[derive(Debug, Serialize)]
pub struct Progress {
    // Observation time precedes channel delivery and may precede publication
    // of a finalist's median by several other downloads.
    #[serde(skip)]
    pub completed_at: Instant,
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
    pub fall_short_skipped: usize,
    pub probe_window: usize,
    pub probe_peak: usize,
    pub probe_started: usize,
    pub probe_finished: usize,
    pub probe_valid: usize,
    pub download_requests: u64,
    pub retries: u64,
    pub payload_bytes: u64,
    pub listener_readiness_ms: u64,
    pub listener_check_ms: u64,
    pub body_ms: u64,
    pub min_header_ms: u64,
    pub max_header_ms: u64,
    #[serde(skip)]
    fixed_download_headers_ms: Option<u64>,
}

pub struct ScanTelemetry {
    counters: Mutex<ScanCounters>,
    payload_bytes: AtomicU64,
    active_header_limits: Mutex<BTreeMap<u64, usize>>,
    fast_headers: watch::Sender<Option<Duration>>,
}

struct HeaderLimit<'a> {
    limits: &'a Mutex<BTreeMap<u64, usize>>,
    ms: u64,
}

impl HeaderLimit<'_> {
    fn remove(limits: &mut BTreeMap<u64, usize>, ms: u64) {
        let count = limits.get_mut(&ms).expect("registered header limit");
        *count -= 1;
        if *count == 0 {
            limits.remove(&ms);
        }
    }

    fn set(&mut self, budget: Duration) {
        let ms = budget.as_millis() as u64;
        if ms != self.ms {
            let mut limits = self.limits.lock().unwrap();
            Self::remove(&mut limits, self.ms);
            *limits.entry(ms).or_default() += 1;
            self.ms = ms;
        }
    }
}

impl Drop for HeaderLimit<'_> {
    fn drop(&mut self) {
        Self::remove(&mut self.limits.lock().unwrap(), self.ms);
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
                fall_short_skipped: 0,
                probe_window: 0,
                probe_peak: 0,
                probe_started: 0,
                probe_finished: 0,
                probe_valid: 0,
                download_requests: 0,
                retries: 0,
                payload_bytes: 0,
                listener_readiness_ms: LISTENER_READINESS_LIMIT.as_millis() as u64,
                listener_check_ms: LISTENER_CHECK_LIMIT.as_millis() as u64,
                body_ms: PROBE_BODY_LIMIT.as_millis() as u64,
                min_header_ms: FAST_HEADER_BUDGET.as_millis() as u64,
                max_header_ms: FAST_HEADER_BUDGET.as_millis() as u64,
                fixed_download_headers_ms: None,
            }),
            payload_bytes: AtomicU64::default(),
            active_header_limits: Mutex::default(),
            fast_headers: watch::Sender::new(None),
        })
    }

    fn update(&self, update: impl FnOnce(&mut ScanCounters)) {
        update(&mut self.counters.lock().unwrap());
    }

    pub fn counters(&self) -> ScanCounters {
        let mut counters = *self.counters.lock().unwrap();
        let next_header_ms = counters.fixed_download_headers_ms.unwrap_or_else(|| {
            self.fast_headers
                .borrow()
                .unwrap_or(FAST_HEADER_BUDGET)
                .as_millis() as u64
        });
        let limits = self.active_header_limits.lock().unwrap();
        counters.min_header_ms = limits
            .first_key_value()
            .map_or(next_header_ms, |(&ms, _)| ms);
        counters.max_header_ms = limits
            .last_key_value()
            .map_or(next_header_ms, |(&ms, _)| ms);
        counters.payload_bytes = self.payload_bytes.load(Relaxed);
        counters
    }

    fn enter_download(&self, with_deadlines: bool) {
        self.update(|counts| {
            counts.phase = "download";
            counts.body_ms = BODY_BUDGET.as_millis() as u64;
            counts.fixed_download_headers_ms =
                (!with_deadlines).then_some(HEADER_BUDGET.as_millis() as u64);
        });
    }

    fn note_headers(&self, headers_us: u64, multiplier: f64) {
        let limit = multiplied_budget(headers_us as f64, multiplier);
        self.fast_headers.send_if_modified(|current| {
            if current.is_none_or(|previous| limit < previous) {
                *current = Some(limit);
                true
            } else {
                false
            }
        });
    }

    async fn wait_headers<T>(
        &self,
        budget: Duration,
        adaptive: bool,
        response: impl Future<Output = Result<T, Failure>>,
    ) -> Result<T, Failure> {
        let expired = |shortened| {
            let (cause, message) = if shortened {
                (Cause::AdaptiveLimit, "Fall Short header limit expired")
            } else {
                (Cause::Timeout, "GET deadline expired")
            };
            Failure::new(Scope::Profile, Stage::GetHeaders, cause, message)
        };
        let mut reported = self.track_header_limit(budget);
        if !adaptive {
            return tokio::time::timeout(budget, response)
                .await
                .map_err(|_| expired(false))?;
        }
        let started = Instant::now();
        let mut updates = self.fast_headers.subscribe();
        tokio::pin!(response);
        loop {
            let limit = updates.borrow_and_update().unwrap_or(budget);
            reported.set(limit);
            tokio::select! {
                biased;
                _ = updates.changed() => {}
                _ = tokio::time::sleep_until(started + limit) => return Err(expired(limit < budget)),
                result = &mut response => return result,
            }
        }
    }

    fn adaptive_header_budget(&self) -> Option<Duration> {
        *self.fast_headers.borrow()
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

#[derive(Clone, Copy)]
struct ProbeCapacity {
    parallel: usize,
    listeners: usize,
}

impl ProbeCapacity {
    fn new(metered: bool) -> Self {
        use nix::sys::resource::{Resource, getrlimit};

        let available = getrlimit(Resource::RLIMIT_NOFILE)
            .map_or(1024, |(soft, _)| soft.saturating_sub(64))
            .min(3072) as usize;
        let parallel = (if metered { 64 } else { MAX_PROBE_WINDOW }).min((available / 4).max(1));
        // The core with the most candidates needs one listener per profile,
        // plus two TCP sockets per in-flight probe.
        let listeners =
            (if metered { 256 } else { 2048 }).min(available.saturating_sub(2 * parallel).max(1));
        Self {
            parallel,
            listeners,
        }
    }
}

struct ProbeWindow {
    width: usize,
    floor: usize,
    cap: usize,
    previous: Option<(usize, f64)>,
    best_headers: Option<u64>,
    hold: usize,
}

impl ProbeWindow {
    fn new(metered: bool, cap: usize, with_deadlines: bool) -> Self {
        let width = (if metered || with_deadlines { 8 } else { 32 }).min(cap);
        Self {
            width,
            floor: width,
            cap,
            previous: None,
            best_headers: None,
            hold: 0,
        }
    }

    fn observe(
        &mut self,
        completed: usize,
        valid: usize,
        adaptive_skips: usize,
        remaining_headroom: Option<f64>,
        elapsed: Duration,
    ) {
        if completed < self.width {
            return;
        }
        if self.hold != 0 {
            self.hold -= 1;
            return;
        }
        let rate = valid as f64 / elapsed.as_secs_f64().max(0.001);
        if let Some((previous_width, previous_rate)) = self.previous
            && previous_rate > 0.0
            && rate
                < previous_rate
                    * if self.width > previous_width {
                        1.10
                    } else {
                        0.70
                    }
        {
            self.width = if self.width > previous_width {
                previous_width
            } else {
                (self.width / 2).max(self.floor)
            };
            self.previous = None;
            self.hold = 2;
        } else {
            self.previous = Some((self.width, rate));
            // Timeouts alone do not distinguish slow profiles from a saturated link.
            // Try more work on mixed lists and keep it only if valid replies arrive faster.
            let mixed = valid > 0 && valid * 4 <= completed * 3;
            let trial = if mixed {
                let ramp = if remaining_headroom.is_some() { 4 } else { 2 };
                ramp * self.width
            } else if valid > 0
                && remaining_headroom.is_none_or(|headroom| adaptive_skips == 0 && headroom > 0.15)
            {
                self.width + (self.width / 4).max(1)
            } else {
                self.width
            };
            let growth_limit = self.best_headers.map_or(self.cap, |headers| {
                let horizon = (2.0 * headers as f64 / 1e6).max(0.30);
                ((rate * horizon).ceil() as usize).max(trial)
            });
            let growth = if remaining_headroom.is_none() {
                4 * self.width
            } else {
                trial
            };
            self.width = growth.min(growth_limit).min(self.cap);
        }
    }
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

#[derive(Clone, Copy)]
struct RequestLimits {
    headers: Duration,
    body: Duration,
}

impl RequestLimits {
    const FULL: Self = Self {
        headers: HEADER_BUDGET,
        body: BODY_BUDGET,
    };

    fn classify(self, mut failure: Failure) -> Failure {
        if failure.scope == Scope::Profile
            && failure.cause == Cause::Timeout
            && failure.stage == Stage::GetBody
            && self.body < BODY_BUDGET
        {
            failure.cause = Cause::AdaptiveLimit;
        }
        failure
    }
}

trait ProbeIo: Clone + Send + Sync + 'static {
    type Probes: Send + Sync + 'static;

    fn require(&self, _: &Plan, _: Core) -> Result<(), Failure> {
        Ok(())
    }

    fn start_probes(
        &self,
        plan: &Plan,
        core: Core,
        candidates: &[Candidate],
    ) -> impl Future<Output = Result<Self::Probes, Failure>> + Send;

    fn probe(
        &self,
        plan: &Plan,
        group: &Self::Probes,
        index: usize,
        limits: RequestLimits,
    ) -> impl Future<Output = Result<u64, Failure>> + Send;

    fn request(
        &self,
        plan: &Plan,
        group: &Self::Probes,
        index: usize,
        bytes: u64,
        limits: RequestLimits,
    ) -> impl Future<Output = Result<(Duration, Duration), Failure>> + Send;
}

#[derive(Clone)]
struct NetworkIo {
    lease: Arc<OwnedMutexGuard<()>>,
}

impl ProbeIo for NetworkIo {
    type Probes = ProbeSession;

    fn require(&self, plan: &Plan, core: Core) -> Result<(), Failure> {
        plan.runner.require(core).map(|_| ())
    }

    async fn start_probes(
        &self,
        plan: &Plan,
        core: Core,
        candidates: &[Candidate],
    ) -> Result<ProbeSession, Failure> {
        let profiles: Vec<_> = candidates
            .iter()
            .map(|candidate| &candidate.profile)
            .collect();
        plan.runner
            .start_probes(
                core,
                &profiles,
                plan.interface.as_deref(),
                core_log::Context {
                    source: Source::Test,
                    session: None,
                    operation: Some(plan.operation),
                    profile: candidates
                        .first()
                        .filter(|_| candidates.len() == 1)
                        .map(|candidate| candidate.id.clone()),
                },
                self.lease.clone(),
            )
            .await
    }

    async fn probe(
        &self,
        plan: &Plan,
        group: &ProbeSession,
        index: usize,
        limits: RequestLimits,
    ) -> Result<u64, Failure> {
        let (headers, _) = request(
            plan,
            &group.session,
            group.gateways[index],
            PROBE_BYTES,
            limits,
        )
        .await?;
        Ok(http::micros(headers))
    }

    async fn request(
        &self,
        plan: &Plan,
        group: &ProbeSession,
        index: usize,
        bytes: u64,
        limits: RequestLimits,
    ) -> Result<(Duration, Duration), Failure> {
        request(plan, &group.session, group.gateways[index], bytes, limits).await
    }
}

pub async fn scan(
    plan: Plan,
    candidates: Vec<Candidate>,
    progress: mpsc::Sender<Progress>,
) -> ResultSet {
    let lease = plan.runner.test_lease().await;
    scan_with(plan, candidates, progress, NetworkIo { lease }).await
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
        best_body_us_per_mb: None,
        fall_short_skipped: 0,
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
        Ok(if run.fall_short_skipped == 0 {
            "exhausted"
        } else {
            "fall_short"
        })
    }
    .await;
    run.plan.telemetry.update(|counts| {
        counts.phase = if result.is_ok() { "finished" } else { "failed" };
    });
    ResultSet {
        coverage: ScanCoverage {
            total,
            attempted: run.attempted.len(),
            confirmed: run.plan.telemetry.counters().confirmed,
            skipped: run.fall_short_skipped,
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
    best_body_us_per_mb: Option<u64>,
    fall_short_skipped: usize,
}

impl<I: ProbeIo> Run<I> {
    async fn emit(&self, candidate: &Candidate, completed_at: Instant, status: Status) {
        let _ = self
            .progress
            .send(Progress {
                completed_at,
                profile: candidate.id.clone(),
                status,
            })
            .await;
    }

    async fn emit_failure(&self, candidate: &Candidate, completed_at: Instant, failure: Failure) {
        self.plan.telemetry.update(|counts| counts.failed += 1);
        let key = self.measurement_key(candidate);
        let status = if self.plan.probe_only {
            Status::ProbeFailed { failure, key }
        } else {
            Status::Failed { failure, key }
        };
        self.emit(candidate, completed_at, status).await;
    }

    fn measurement_key(&self, candidate: &Candidate) -> MeasurementKey {
        MeasurementKey {
            profile: candidate.id.clone(),
            revision: candidate
                .profile
                .measurement_revision(self.plan.runner.background_balancing()),
            core: candidate.core,
            endpoint: self.plan.endpoint.clone(),
            network: self.plan.network.clone(),
        }
    }

    fn body_limit(&self, bytes: u64) -> Duration {
        self.best_body_us_per_mb.map_or(BODY_BUDGET, |best| {
            let micros = best as f64 * bytes as f64 / 1_000_000.0;
            multiplied_budget(micros, self.plan.deadline_multipliers.body)
        })
    }

    async fn skip_fall_short(&mut self, candidate: &Candidate, stage: Stage) {
        self.fall_short_skipped += 1;
        self.plan
            .telemetry
            .update(|counts| counts.fall_short_skipped = self.fall_short_skipped);
        self.emit(
            candidate,
            Instant::now(),
            Status::Deferred {
                stage,
                key: self.measurement_key(candidate),
            },
        )
        .await;
    }

    async fn execute(&mut self, queue: VecDeque<Candidate>) -> Result<(), Failure> {
        if self.plan.with_deadlines
            && let Some(headers) = queue
                .iter()
                .filter_map(|candidate| candidate.history.as_ref().map(|sample| sample.headers_us))
                .filter(|&value| value != 0)
                .min()
        {
            self.plan
                .telemetry
                .note_headers(headers, self.plan.deadline_multipliers.headers);
        }
        let capacity = ProbeCapacity::new(self.plan.metered);
        let (mut downloads, pool) = self.discover(queue, capacity).await?;
        if self.plan.probe_only {
            return Ok(());
        }
        self.plan.telemetry.enter_download(self.plan.with_deadlines);
        while !downloads.is_empty() {
            let count = capacity.listeners.min(downloads.len());
            let batch: Vec<_> = downloads.drain(..count).collect();
            let staged;
            let routes = if let Some(pool) = &pool {
                pool
            } else {
                staged = self
                    .stage_probe_pool(batch.iter().cloned())
                    .await?
                    .into_iter()
                    .map(PendingProbe::into_route)
                    .collect();
                &staged
            };
            for candidate in batch {
                let route = &routes[&candidate.id];
                if self.plan.with_deadlines {
                    self.fall_short_download(&candidate, route).await?;
                } else {
                    self.measure_profile(candidate, route).await?;
                }
            }
        }
        if !self.plan.with_deadlines {
            self.repeat_close_finalists(pool.as_ref()).await?;
        }
        Ok(())
    }

    async fn discover(
        &mut self,
        mut pending: VecDeque<Candidate>,
        capacity: ProbeCapacity,
    ) -> Result<(VecDeque<Candidate>, Option<ProbeRoutes<I::Probes>>), Failure> {
        let mut window = ProbeWindow::new(
            self.plan.metered,
            capacity.parallel,
            self.plan.with_deadlines,
        );
        let mut ready = Vec::new();
        let mut fallback = Vec::new();
        let keep_pool = !self.plan.probe_only && pending.len() <= capacity.listeners;
        let mut routes = None;
        let mut sequence = 0;
        while !pending.is_empty() {
            let count = capacity.listeners.min(pending.len());
            self.plan.telemetry.update(|counts| {
                counts.phase = "probing";
                counts.probe_window = window.width;
            });
            let work = self.stage_probe_pool(pending.drain(..count)).await?;
            if keep_pool {
                routes = Some(
                    work.iter()
                        .map(|probe| (probe.candidate.id.clone(), probe.route.clone()))
                        .collect(),
                );
            }
            let mut work = work.into_iter();
            let mut tasks = JoinSet::new();
            let mut started = Instant::now();
            let (mut completed, mut valid, mut adaptive_skips) = (0, 0, 0);
            let mut longest_headers_us = 0;
            loop {
                while tasks.len() < window.width
                    && let Some(probe) = work.next()
                {
                    self.attempted.insert(probe.candidate.id.clone());
                    self.plan.telemetry.update(|counts| {
                        counts.probe_started += 1;
                        counts.probe_peak = counts.probe_peak.max(tasks.len() + 1);
                        counts.attempted = self.attempted.len();
                    });
                    tasks.spawn(probe.run(self.plan.clone(), self.io.clone()));
                }
                let Some(result) = tasks.join_next().await else {
                    break;
                };
                let (ordinal, candidate, completed_at, result) =
                    result.map_err(|_| probe_worker_failure())?;
                let ordinal = ordinal + sequence;
                completed += 1;
                self.plan
                    .telemetry
                    .update(|counts| counts.probe_finished += 1);
                match result {
                    Ok(headers) => {
                        valid += 1;
                        longest_headers_us = longest_headers_us.max(headers);
                        window.best_headers = min_measurement(window.best_headers, headers);
                        self.plan.telemetry.update(|counts| {
                            counts.probe_valid += 1;
                            if self.plan.probe_only {
                                counts.confirmed += 1;
                            }
                        });
                        if self.plan.probe_only {
                            self.emit(
                                &candidate,
                                completed_at,
                                Status::Probed {
                                    headers_us: headers,
                                    key: self.measurement_key(&candidate),
                                },
                            )
                            .await;
                        } else {
                            ready.push((headers, ordinal, candidate));
                        }
                    }
                    Err(failure) if failure.scope == Scope::Profile => {
                        if self.plan.with_deadlines && failure.cause == Cause::AdaptiveLimit {
                            adaptive_skips += 1;
                            self.skip_fall_short(&candidate, failure.stage).await;
                        } else if self.plan.probe_only {
                            self.emit_failure(&candidate, completed_at, failure).await;
                        } else {
                            fallback.push((ordinal, candidate));
                        }
                    }
                    Err(failure) => return Err(failure),
                }
                if completed >= window.width {
                    let headroom =
                        self.plan.telemetry.adaptive_header_budget().map(|limit| {
                            1.0 - longest_headers_us as f64 / limit.as_micros() as f64
                        });
                    window.observe(
                        completed,
                        valid,
                        adaptive_skips,
                        headroom,
                        started.elapsed(),
                    );
                    self.plan
                        .telemetry
                        .update(|counts| counts.probe_window = window.width);
                    started = Instant::now();
                    (completed, valid, adaptive_skips) = (0, 0, 0);
                    longest_headers_us = 0;
                }
            }
            sequence += count;
        }
        ready.sort_unstable_by_key(|(headers, ordinal, _)| (*headers, *ordinal));
        fallback.sort_unstable_by_key(|(ordinal, _)| *ordinal);
        let downloads = ready
            .into_iter()
            .map(|(_, _, candidate)| candidate)
            .chain(fallback.into_iter().map(|(_, candidate)| candidate))
            .collect();
        Ok((downloads, routes))
    }

    async fn stage_probe_pool(
        &self,
        candidates: impl IntoIterator<Item = Candidate>,
    ) -> Result<Vec<PendingProbe<I::Probes>>, Failure> {
        let mut groups = HashMap::<_, Vec<_>>::new();
        for (ordinal, candidate) in candidates.into_iter().enumerate() {
            groups
                .entry(candidate.core)
                .or_default()
                .push((ordinal, candidate));
        }
        let mut probes = Vec::new();
        // Wait for the core to bind its listeners before reserving another
        // group's ports so concurrent launches cannot claim the same port.
        for core in Core::ALL {
            if let Some(group) = groups.remove(&core) {
                let (ordinals, candidates): (Vec<_>, Vec<_>) = group.into_iter().unzip();
                let session = Arc::new(self.io.start_probes(&self.plan, core, &candidates).await?);
                probes.extend(ordinals.into_iter().zip(candidates).enumerate().map(
                    |(index, (ordinal, candidate))| PendingProbe {
                        ordinal,
                        candidate,
                        route: ProbeRoute {
                            index,
                            session: session.clone(),
                        },
                    },
                ));
            }
        }
        probes.sort_unstable_by_key(|probe| probe.ordinal);
        Ok(probes)
    }

    async fn fall_short_download(
        &mut self,
        candidate: &Candidate,
        route: &ProbeRoute<I::Probes>,
    ) -> Result<(), Failure> {
        match self.download(candidate, route, None).await {
            Ok(measurement) => {
                let body_us_per_mb = (1_000_000 * u128::from(measurement.body_us))
                    .div_ceil(u128::from(measurement.bytes));
                self.best_body_us_per_mb = min_measurement(
                    self.best_body_us_per_mb,
                    body_us_per_mb.try_into().unwrap_or(u64::MAX),
                );
                self.confirm(candidate, measurement).await;
            }
            Err(failure) if failure.cause == Cause::AdaptiveLimit => {
                self.skip_fall_short(candidate, failure.stage).await
            }
            Err(failure) if failure.scope == Scope::Profile => {
                self.emit_failure(candidate, Instant::now(), failure).await
            }
            Err(failure) => return Err(failure),
        }
        Ok(())
    }

    async fn measure_profile(
        &mut self,
        candidate: Candidate,
        route: &ProbeRoute<I::Probes>,
    ) -> Result<(), Failure> {
        let mut result = self.download(&candidate, route, None).await;
        if let Err(failure) = &result
            && ambiguous_failure(failure)
        {
            self.plan.telemetry.update(|counts| counts.retries += 1);
            let reduce_payload = failure.stage == Stage::GetBody && failure.cause == Cause::Timeout;
            result = self
                .download(&candidate, route, reduce_payload.then_some(16_000))
                .await;
        }
        match result {
            Ok(measurement) => {
                self.confirm(&candidate, measurement).await;
                self.finalists.insert(candidate.id.clone(), candidate);
            }
            Err(failure) if failure.scope == Scope::Profile => {
                self.emit_failure(&candidate, Instant::now(), failure).await
            }
            Err(failure) => return Err(failure),
        }
        Ok(())
    }

    async fn confirm(&mut self, candidate: &Candidate, measurement: Measurement) {
        self.emit(
            candidate,
            Instant::now(),
            Status::Confirmed {
                measurement: measurement.clone(),
            },
        )
        .await;
        self.samples.push(measurement);
        self.plan
            .telemetry
            .update(|counts| counts.confirmed = self.samples.len());
    }

    async fn repeat_close_finalists(
        &mut self,
        pool: Option<&ProbeRoutes<I::Probes>>,
    ) -> Result<(), Failure> {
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
        let staged;
        let routes = if let Some(pool) = pool {
            pool
        } else {
            staged = self
                .stage_probe_pool(
                    close
                        .iter()
                        .map(|&index| self.finalists[&self.samples[index].profile].clone()),
                )
                .await?
                .into_iter()
                .map(PendingProbe::into_route)
                .collect();
            &staged
        };
        let bytes = |index: usize| self.samples[index].bytes;
        self.plan
            .telemetry
            .update(|counts| counts.phase = "confirming");
        let mut confirmations = HashMap::<usize, (Vec<Measurement>, Instant)>::new();
        // Alternate the order so a change in network capacity does not consistently favor one finalist.
        for index in close.iter().rev().chain(&close).copied() {
            let candidate = &self.finalists[&self.samples[index].profile];
            match self
                .download_sample(
                    candidate,
                    &routes[&candidate.id],
                    bytes(index),
                    RequestLimits::FULL,
                )
                .await
            {
                Ok(measurement) => {
                    let now = Instant::now();
                    let (samples, completed_at) = confirmations
                        .entry(index)
                        .or_insert_with(|| (Vec::new(), now));
                    samples.push(measurement);
                    *completed_at = now;
                }
                Err(failure) if failure.scope == Scope::Profile => {}
                Err(failure) => return Err(failure),
            }
        }
        for (index, (mut samples, completed_at)) in confirmations {
            if samples.len() == 2 {
                samples.push(self.samples[index].clone());
                samples.sort_by_key(estimate);
                let measurement = samples.swap_remove(1);
                let candidate = &self.finalists[&measurement.profile];
                self.emit(
                    candidate,
                    completed_at,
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
        &mut self,
        candidate: &Candidate,
        route: &ProbeRoute<I::Probes>,
        initial: Option<u64>,
    ) -> Result<Measurement, Failure> {
        let mut bytes = initial.unwrap_or_else(|| {
            candidate
                .history
                .as_ref()
                .map_or(INITIAL_BYTES, |sample| sized_sample(sample).min(256_000))
        });
        let cap = if !self.plan.with_deadlines {
            MAX_FULL_BYTES
        } else {
            FAST_MAX_BYTES
        };
        let mut resized = false;
        loop {
            let limits = if !self.plan.with_deadlines {
                RequestLimits::FULL
            } else {
                RequestLimits {
                    headers: FAST_HEADER_BUDGET,
                    body: self.body_limit(bytes),
                }
            };
            let sample = self
                .download_sample(candidate, route, bytes, limits)
                .await?;
            if self.plan.with_deadlines {
                self.plan
                    .telemetry
                    .note_headers(sample.headers_us, self.plan.deadline_multipliers.headers);
            }
            if sample.body_us >= MIN_SAMPLE_US || bytes == cap {
                return Ok(sample);
            }
            bytes = if resized {
                // Reach the hard cap if a buffered burst undershot the duration target.
                cap
            } else {
                sized_sample(&sample).max(2 * bytes).min(cap)
            };
            resized = true;
            self.emit(
                candidate,
                Instant::now(),
                Status::Screening {
                    headers_us: sample.headers_us,
                    body_us: sample.body_us,
                    bytes: sample.bytes,
                    key: sample.into(),
                },
            )
            .await;
        }
    }

    async fn download_sample(
        &self,
        candidate: &Candidate,
        route: &ProbeRoute<I::Probes>,
        bytes: u64,
        limits: RequestLimits,
    ) -> Result<Measurement, Failure> {
        self.plan.telemetry.update(|counts| {
            counts.download_requests += 1;
            counts.body_ms = limits.body.as_millis() as u64;
        });
        let (headers, body) = self
            .io
            .request(&self.plan, &route.session, route.index, bytes, limits)
            .await
            .map_err(|failure| limits.classify(failure))?;
        let headers_us = http::micros(headers);
        let key = self.measurement_key(candidate);
        Ok(Measurement {
            profile: key.profile,
            revision: key.revision,
            core: key.core,
            endpoint: key.endpoint,
            network: key.network,
            headers_us,
            body_us: http::micros(body).max(1),
            bytes,
        })
    }
}

type ProbeRoutes<P> = HashMap<Id, ProbeRoute<P>>;

struct ProbeRoute<P> {
    index: usize,
    session: Arc<P>,
}

impl<P> Clone for ProbeRoute<P> {
    fn clone(&self) -> Self {
        Self {
            index: self.index,
            session: self.session.clone(),
        }
    }
}

struct PendingProbe<P> {
    ordinal: usize,
    candidate: Candidate,
    route: ProbeRoute<P>,
}

impl<P> PendingProbe<P> {
    fn into_route(self) -> (Id, ProbeRoute<P>) {
        (self.candidate.id, self.route)
    }
}

impl<P: Send + Sync> PendingProbe<P> {
    async fn run(
        self,
        plan: Plan,
        io: impl ProbeIo<Probes = P>,
    ) -> (usize, Candidate, Instant, Result<u64, Failure>) {
        let limits = RequestLimits {
            headers: FAST_HEADER_BUDGET,
            body: PROBE_BODY_LIMIT,
        };
        let result = io
            .probe(&plan, &self.route.session, self.route.index, limits)
            .await;
        if plan.with_deadlines
            && let Ok(headers) = result.as_ref()
        {
            plan.telemetry
                .note_headers(*headers, plan.deadline_multipliers.headers);
        }
        (self.ordinal, self.candidate, Instant::now(), result)
    }
}

fn probe_worker_failure() -> Failure {
    Failure::new(
        Scope::Client,
        Stage::CoreProcess,
        Cause::ProcessExited,
        "speedtest probe worker stopped unexpectedly",
    )
}

fn multiplied_budget(micros: f64, multiplier: f64) -> Duration {
    Duration::from_micros((micros * multiplier).ceil().max(1.0) as u64)
}

fn min_measurement(previous: Option<u64>, value: u64) -> Option<u64> {
    Some(previous.map_or(value, |previous| previous.min(value)))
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

async fn request(
    plan: &Plan,
    session: &Session,
    gateway: std::net::SocketAddr,
    requested: u64,
    limits: RequestLimits,
) -> Result<(Duration, Duration), Failure> {
    let request = async {
        let client = http::speedtest_client(gateway)?;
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
        let (mut response, headers) = plan
            .telemetry
            .wait_headers(
                limits.headers,
                plan.with_deadlines,
                http::send_headers(request, Scope::Profile),
            )
            .await?;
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
        let count = tokio::time::timeout(limits.body, async {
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

    #[test]
    fn scan_metrics_keep_the_header_limit_between_requests_and_across_phases() {
        let limits = |telemetry: &ScanTelemetry| {
            let counters = telemetry.counters();
            (
                counters.min_header_ms,
                counters.max_header_ms,
                counters.body_ms,
            )
        };
        let adaptive = ScanTelemetry::new(100);
        assert_eq!(limits(&adaptive), (1500, 1500, 2000));
        adaptive.note_headers(100_000, 2.0);
        assert_eq!(limits(&adaptive), (200, 200, 2000));
        {
            let _earlier_probe = adaptive.track_header_limit(Duration::from_millis(200));
            let _later_probe = adaptive.track_header_limit(Duration::from_millis(80));
            adaptive.note_headers(40_000, 2.0);
            assert_eq!(limits(&adaptive), (80, 200, 2000));
        }
        adaptive.enter_download(true);
        adaptive.note_headers(300_000, 2.0);
        assert_eq!(limits(&adaptive), (80, 80, 12000));

        let regular = ScanTelemetry::new(100);
        assert_eq!(limits(&regular), (1500, 1500, 2000));
        regular.enter_download(false);
        assert_eq!(limits(&regular), (8000, 8000, 12000));
    }

    #[tokio::test(start_paused = true)]
    async fn first_valid_probe_shortens_99_in_flight_requests_from_their_own_starts() {
        let telemetry = ScanTelemetry::new(100);
        let mut probes = JoinSet::new();
        let mut expected = Vec::new();
        for lag in 0..99 {
            let lag = Duration::from_millis(lag / 5);
            let telemetry = telemetry.clone();
            probes.spawn(async move {
                tokio::time::sleep(lag).await;
                let started = Instant::now();
                let failure = telemetry
                    .wait_headers(
                        FAST_HEADER_BUDGET,
                        true,
                        std::future::pending::<Result<(), Failure>>(),
                    )
                    .await
                    .unwrap_err();
                assert_eq!(failure.cause, Cause::AdaptiveLimit);
                assert_eq!(started.elapsed(), Duration::from_millis(80));
                lag
            });
            expected.push(lag);
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
        telemetry.note_headers(40_000, 2.0);
        let mut completed = Vec::new();
        while let Some(probe) = probes.join_next().await {
            completed.push(probe.unwrap());
        }
        completed.sort_unstable();
        assert_eq!(completed, expected);
    }

    #[tokio::test(start_paused = true)]
    async fn each_better_reply_tightens_the_running_timer() {
        let telemetry = ScanTelemetry::new(1);
        let started = Instant::now();
        let (response, ()) = tokio::join!(
            telemetry.wait_headers(
                FAST_HEADER_BUDGET,
                true,
                std::future::pending::<Result<(), Failure>>()
            ),
            async {
                for (wait_ms, sample_us) in [(25, 100_000), (25, 50_000), (20, 45_000)] {
                    tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                    telemetry.note_headers(sample_us, 2.0);
                }
            }
        );
        assert_eq!(response.unwrap_err().cause, Cause::AdaptiveLimit);
        assert_eq!(started.elapsed(), Duration::from_millis(90));
    }

    #[tokio::test(start_paused = true)]
    async fn first_header_sample_can_extend_an_in_flight_budget() {
        let telemetry = ScanTelemetry::new(1);
        let (response, ()) = tokio::join!(
            telemetry.wait_headers(FAST_HEADER_BUDGET, true, async {
                tokio::time::sleep(Duration::from_millis(1700)).await;
                Ok(())
            }),
            async {
                tokio::time::sleep(Duration::from_millis(800)).await;
                telemetry.note_headers(800_000, 2.5);
            }
        );
        assert!(response.is_ok());
        assert_eq!(telemetry.counters().min_header_ms, 2000);
    }

    #[test]
    fn only_a_shortened_body_timeout_is_classified_as_an_adaptive_skip() {
        let limits = RequestLimits {
            headers: FAST_HEADER_BUDGET,
            body: multiplied_budget(40_000.0, 1.5),
        };
        assert_eq!(limits.body, Duration::from_millis(60));
        assert_eq!(multiplied_budget(8_000_000.0, 2.0), Duration::from_secs(16));
        let expired = |stage| Failure::new(Scope::Profile, stage, Cause::Timeout, "expired");
        assert_eq!(
            limits.classify(expired(Stage::GetHeaders)).cause,
            Cause::Timeout
        );
        assert_eq!(
            limits.classify(expired(Stage::GetBody)).cause,
            Cause::AdaptiveLimit
        );
        assert_eq!(
            RequestLimits::FULL.classify(expired(Stage::GetBody)).cause,
            Cause::Timeout
        );
    }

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
}

#[cfg(test)]
mod replay;
