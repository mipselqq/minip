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
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::Duration,
};
use tokio::{sync::mpsc, time::Instant};

const HEADER_BUDGET: Duration = Duration::from_secs(8);
const FAST_HEADER_BUDGET: Duration = Duration::from_millis(1500);
const FAST_HEADER_FLOOR: Duration = Duration::from_millis(650);
const FAST_BODY_FLOOR: Duration = Duration::from_secs(2);
const HEADER_MARGIN_US: u64 = 250_000;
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
    pub telemetry: Arc<ScanTelemetry>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Status {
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
    Deferred {
        stage: Stage,
    },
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
    pub fall_short_skipped: usize,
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
    header_ms: AtomicU64,
}

struct HeaderLimit<'a>(&'a AtomicU64);

impl Drop for HeaderLimit<'_> {
    fn drop(&mut self) {
        self.0.store(0, Relaxed);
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
            header_ms: AtomicU64::default(),
        })
    }

    fn update(&self, update: impl FnOnce(&mut ScanCounters)) {
        update(&mut self.counters.lock().unwrap());
    }

    pub fn counters(&self) -> ScanCounters {
        let mut counters = *self.counters.lock().unwrap();
        let header_ms = self.header_ms.load(Relaxed);
        counters.min_header_ms = (header_ms != 0).then_some(header_ms);
        counters.max_header_ms = counters.min_header_ms;
        counters.payload_bytes = self.payload_bytes.load(Relaxed);
        counters
    }

    fn track_header_limit(&self, budget: Duration) -> HeaderLimit<'_> {
        self.header_ms.store(budget.as_millis() as u64, Relaxed);
        HeaderLimit(&self.header_ms)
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
            && ((failure.stage == Stage::GetHeaders && self.headers < FAST_HEADER_BUDGET)
                || (failure.stage == Stage::GetBody && self.body < BODY_BUDGET))
        {
            failure.cause = Cause::AdaptiveLimit;
        }
        failure
    }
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
    ) -> impl Future<Output = Result<Self::Session, Failure>> + Send;

    fn request(
        &self,
        plan: &Plan,
        session: &Self::Session,
        bytes: u64,
        limits: RequestLimits,
    ) -> impl Future<Output = Result<(Duration, Duration), Failure>> + Send;
}

#[derive(Clone, Copy)]
struct NetworkIo;

impl ProbeIo for NetworkIo {
    type Session = Session;

    fn require(&self, plan: &Plan, core: Core) -> Result<(), Failure> {
        plan.runner.require(core).map(|_| ())
    }

    async fn start(&self, plan: &Plan, candidate: &Candidate) -> Result<Session, Failure> {
        start_test(plan, candidate).await
    }

    async fn request(
        &self,
        plan: &Plan,
        session: &Session,
        bytes: u64,
        limits: RequestLimits,
    ) -> Result<(Duration, Duration), Failure> {
        request(plan, session, bytes, limits).await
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
        best_headers_us: None,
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
            confirmed: run.samples.len(),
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
    best_headers_us: Option<u64>,
    best_body_us_per_mb: Option<u64>,
    fall_short_skipped: usize,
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

    fn body_limit(&self, bytes: u64) -> Duration {
        self.best_body_us_per_mb.map_or(BODY_BUDGET, |best| {
            let micros = 3 * u128::from(best) * u128::from(bytes) / 1_000_000;
            Duration::from_micros(micros.try_into().unwrap_or(u64::MAX))
                .clamp(FAST_BODY_FLOOR, BODY_BUDGET)
        })
    }

    async fn skip_fall_short(&mut self, candidate: &Candidate, stage: Stage) {
        self.fall_short_skipped += 1;
        self.plan
            .telemetry
            .update(|counts| counts.fall_short_skipped = self.fall_short_skipped);
        self.emit(candidate, Status::Deferred { stage }).await;
    }

    async fn execute(&mut self, queue: VecDeque<Candidate>) -> Result<(), Failure> {
        if self.plan.with_deadlines {
            self.best_headers_us = queue
                .iter()
                .filter_map(|candidate| candidate.history.as_ref().map(|sample| sample.headers_us))
                .filter(|&headers| headers != 0)
                .min();
            for candidate in queue {
                self.fall_short_download(&candidate).await?;
            }
        } else {
            for candidate in queue {
                self.measure_profile(candidate).await?;
            }
            self.repeat_close_finalists().await?;
        }
        Ok(())
    }

    fn header_limit(&self) -> Duration {
        self.best_headers_us.map_or(FAST_HEADER_BUDGET, |best| {
            Duration::from_micros(best.saturating_mul(4).saturating_add(HEADER_MARGIN_US))
                .clamp(FAST_HEADER_FLOOR, FAST_HEADER_BUDGET)
        })
    }

    async fn fall_short_download(&mut self, candidate: &Candidate) -> Result<(), Failure> {
        self.begin_download(candidate);
        match self.download(candidate, None).await {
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
                self.emit_failure(candidate, failure).await
            }
            Err(failure) => return Err(failure),
        }
        Ok(())
    }

    async fn measure_profile(&mut self, candidate: Candidate) -> Result<(), Failure> {
        self.begin_download(&candidate);
        let mut result = self.download(&candidate, None).await;
        if let Err(failure) = &result
            && ambiguous_failure(failure)
        {
            self.plan.telemetry.update(|counts| counts.retries += 1);
            let reduce_payload = failure.stage == Stage::GetBody && failure.cause == Cause::Timeout;
            result = self
                .download(&candidate, reduce_payload.then_some(16_000))
                .await;
        }
        match result {
            Ok(measurement) => {
                self.confirm(&candidate, measurement).await;
                self.finalists.insert(candidate.id.clone(), candidate);
            }
            Err(failure) if failure.scope == Scope::Profile => {
                self.emit_failure(&candidate, failure).await
            }
            Err(failure) => return Err(failure),
        }
        Ok(())
    }

    fn begin_download(&mut self, candidate: &Candidate) {
        self.attempted.insert(candidate.id.clone());
        self.plan.telemetry.update(|counts| {
            counts.phase = "download";
            counts.attempted = self.attempted.len();
        });
    }

    async fn confirm(&mut self, candidate: &Candidate, measurement: Measurement) {
        self.emit(
            candidate,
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
        &mut self,
        candidate: &Candidate,
        initial: Option<u64>,
    ) -> Result<Measurement, Failure> {
        let session = self.io.start(&self.plan, candidate).await?;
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
                    headers: self.header_limit(),
                    body: self.body_limit(bytes),
                }
            };
            let sample = self
                .download_sample(candidate, &session, bytes, limits)
                .await?;
            if self.plan.with_deadlines {
                self.best_headers_us = min_measurement(self.best_headers_us, sample.headers_us);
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
        let session = self.io.start(&self.plan, candidate).await?;
        self.download_sample(candidate, &session, bytes, RequestLimits::FULL)
            .await
    }
    async fn download_sample(
        &self,
        candidate: &Candidate,
        session: &I::Session,
        bytes: u64,
        limits: RequestLimits,
    ) -> Result<Measurement, Failure> {
        self.plan.telemetry.update(|counts| {
            counts.download_requests += 1;
            counts.body_ms = limits.body.as_millis() as u64;
        });
        let (headers, body) = self
            .io
            .request(&self.plan, session, bytes, limits)
            .await
            .map_err(|failure| limits.classify(failure))?;
        let headers_us = http::micros(headers);
        Ok(Measurement {
            profile: candidate.id.clone(),
            revision: candidate.profile.revision(),
            core: candidate.core,
            endpoint: self.plan.endpoint.clone(),
            network: self.plan.network.clone(),
            headers_us,
            body_us: http::micros(body).max(1),
            bytes,
        })
    }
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

async fn start_test(plan: &Plan, candidate: &Candidate) -> Result<Session, Failure> {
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
        )
        .await
}

async fn request(
    plan: &Plan,
    session: &Session,
    requested: u64,
    limits: RequestLimits,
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
            let _limit = plan.telemetry.track_header_limit(limits.headers);
            http::headers(request, limits.headers, Scope::Profile).await?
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
    fn a_shortened_phase_is_skipped_independently_of_the_other_phase() {
        let limits = RequestLimits {
            headers: FAST_HEADER_FLOOR,
            body: BODY_BUDGET,
        };
        let expired = |stage| Failure::new(Scope::Profile, stage, Cause::Timeout, "expired");
        assert_eq!(
            limits.classify(expired(Stage::GetHeaders)).cause,
            Cause::AdaptiveLimit
        );
        assert_eq!(
            limits.classify(expired(Stage::GetBody)).cause,
            Cause::Timeout
        );
        assert_eq!(
            RequestLimits::FULL
                .classify(expired(Stage::GetHeaders))
                .cause,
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
