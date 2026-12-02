use crate::{
    adapter::Core,
    core_log::{self, Source},
    failure::{Cause, Failure, Scope, Stage},
    http,
    profile::Profile,
    routing::{PROXY, Policy},
    runtime::Runner,
    state::{Id, Measurement, ScanCoverage, https_url},
};
use serde::Serialize;
use std::{
    cmp::Ordering,
    collections::{HashMap, VecDeque},
    time::Duration,
};
use tokio::{sync::mpsc, task::JoinSet, time::Instant};

const HEADER_BUDGET: Duration = Duration::from_secs(8);
const BODY_BUDGET: Duration = Duration::from_secs(12);
const FAST_TIME: Duration = Duration::from_secs(90);
const FAST_BYTES: u64 = 96_000_000;
const METERED_BYTES: u64 = 24_000_000;
const HEADER_BYTES: u64 = 1024;
const SCREEN_BYTES: u64 = 256_000;
const FULL_BYTES: u64 = 2_000_000;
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
    },
    Deferred,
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

struct Budget {
    bytes: u64,
    deadline: Option<Instant>,
}

impl Budget {
    fn reserve(&mut self, bytes: u64) -> bool {
        if self.deadline.is_some_and(|end| end <= Instant::now()) || self.bytes < bytes {
            return false;
        }
        self.bytes -= bytes;
        true
    }

    fn reason(&self) -> &'static str {
        if self.deadline.is_some_and(|end| end <= Instant::now()) {
            "time_budget"
        } else {
            "byte_budget"
        }
    }
}

struct Limits {
    headers: usize,
    bodies: usize,
    header_rate: Option<f64>,
    body_rate: Option<f64>,
    next_header_trial: bool,
}

impl Limits {
    fn new(metered: bool) -> Self {
        Self {
            headers: 8,
            bodies: if metered { 1 } else { 2 },
            header_rate: None,
            body_rate: None,
            next_header_trial: true,
        }
    }

    fn observe(&mut self, totals: &Observation, metered: bool) {
        let header_supported = totals.header_attempts > 1;
        let body_supported = totals.body_attempts > 1 && !metered;
        if header_supported && (self.next_header_trial || !body_supported) {
            tune(
                &mut self.headers,
                &mut self.header_rate,
                totals.headers as f64 / totals.seconds,
                totals.header_regressions,
                10,
            );
            self.next_header_trial = false;
        } else if body_supported {
            tune(
                &mut self.bodies,
                &mut self.body_rate,
                totals.bytes as f64 / totals.seconds,
                totals.body_regressions,
                4,
            );
            self.next_header_trial = true;
        }
    }
}

fn tune(limit: &mut usize, previous: &mut Option<f64>, rate: f64, regressions: usize, cap: usize) {
    if regressions >= 2 {
        *limit = (*limit / 2).max(1);
    } else if rate > 0.0 {
        if previous.is_none_or(|old| rate > old * 1.05) {
            *limit = (*limit + 1).min(cap);
        } else if *limit > 1 {
            *limit -= 1;
        }
    }
    *previous = Some(rate);
}

#[derive(Default)]
struct Observation {
    seconds: f64,
    headers: usize,
    header_attempts: usize,
    header_regressions: usize,
    bytes: u64,
    body_attempts: usize,
    body_regressions: usize,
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

pub async fn scan(
    plan: Plan,
    candidates: Vec<Candidate>,
    progress: mpsc::Sender<Progress>,
) -> ResultSet {
    let total = candidates.len();
    let mut run = Run {
        plan,
        progress,
        samples: Vec::new(),
        finalists: HashMap::new(),
        attempted: 0,
        budget: Budget {
            bytes: u64::MAX,
            deadline: None,
        },
    };
    if !run.plan.deep {
        run.budget = Budget {
            bytes: if run.plan.metered {
                METERED_BYTES
            } else {
                FAST_BYTES
            },
            deadline: Some(Instant::now() + FAST_TIME),
        };
    }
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
                run.plan.runner.require(core)?;
            }
        }
        let reason = run.execute(candidate_order(candidates)).await?;
        if !run.plan.deep {
            run.repeat_close_finalists().await?;
        }
        Ok(reason)
    }
    .await;
    let result = match result {
        Err(error) if error.scope == Scope::Operation && error.cause == Cause::Timeout => {
            Ok("time_budget")
        }
        other => other,
    };
    ResultSet {
        coverage: ScanCoverage {
            total,
            attempted: run.attempted,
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

struct Run {
    plan: Plan,
    progress: mpsc::Sender<Progress>,
    samples: Vec<Measurement>,
    finalists: HashMap<Id, Candidate>,
    attempted: usize,
    budget: Budget,
}

impl Run {
    async fn emit(&self, candidate: &Candidate, status: Status) {
        let _ = self
            .progress
            .send(Progress {
                profile: candidate.id.clone(),
                status,
            })
            .await;
    }

    async fn execute(&mut self, mut queue: VecDeque<Candidate>) -> Result<&'static str, Failure> {
        let mut limits = Limits::new(self.plan.metered);
        let mut no_improvement = 0;
        while !queue.is_empty() {
            if self
                .budget
                .deadline
                .is_some_and(|deadline| deadline <= Instant::now())
            {
                return Ok("time_budget");
            }
            let old_leaders = leaders(&self.samples);
            let (mut screened, observation) = self.screen(&mut queue, &limits).await?;
            limits.observe(&observation, self.plan.metered);
            if screened.is_empty()
                && observation.header_attempts == 0
                && observation.body_attempts == 0
            {
                return Ok(self.budget.reason());
            }
            screened
                .sort_by_key(|(_, result)| (result.is_err(), result.as_ref().ok().map(estimate)));
            let mut selected = 0;
            let mut retried = false;
            for (candidate, result) in screened {
                let primary = result.is_ok() && (self.plan.deep || selected < 2);
                // One inconclusive candidate per batch gets an isolated chance.
                let retry = result.is_err() && (self.plan.deep || !retried);
                if primary || retry {
                    selected += usize::from(primary);
                    retried |= retry;
                    let bytes = result.as_ref().ok().map_or(FULL_BYTES, confirmation_size);
                    if !self.budget.reserve(bytes) {
                        self.emit(&candidate, Status::Deferred).await;
                        return Ok(self.budget.reason());
                    }
                    match self.measure(&candidate, bytes).await {
                        Ok(measurement) => {
                            if !self.plan.deep {
                                self.finalists
                                    .insert(candidate.id.clone(), candidate.clone());
                            }
                            self.emit(
                                &candidate,
                                Status::Confirmed {
                                    measurement: measurement.clone(),
                                },
                            )
                            .await;
                            self.samples.push(measurement);
                        }
                        Err(failure)
                            if failure.scope == Scope::Profile && self.plan.deep && primary =>
                        {
                            match self.measure(&candidate, bytes).await {
                                Ok(measurement) => {
                                    self.emit(
                                        &candidate,
                                        Status::Confirmed {
                                            measurement: measurement.clone(),
                                        },
                                    )
                                    .await;
                                    self.samples.push(measurement);
                                }
                                Err(failure) if failure.scope == Scope::Profile => {
                                    self.emit(&candidate, Status::Failed { failure }).await
                                }
                                Err(failure) => return Err(failure),
                            }
                        }
                        Err(failure) if failure.scope == Scope::Profile => {
                            self.emit(&candidate, Status::Failed { failure }).await
                        }
                        Err(failure) => return Err(failure),
                    }
                } else {
                    let status = if let Err(failure) = result {
                        Status::Failed { failure }
                    } else {
                        Status::Deferred
                    };
                    self.emit(&candidate, status).await;
                }
            }
            if !self.plan.deep && self.samples.len() >= 3 {
                let improved = old_leaders.len() < 3
                    || leaders(&self.samples)
                        .iter()
                        .zip(&old_leaders)
                        .any(|((_, new), (_, old))| new.millis() < old.millis() * 0.95);
                no_improvement = if improved { 0 } else { no_improvement + 1 };
                if no_improvement >= 2 {
                    return Ok("leaders_stable");
                }
            }
        }
        Ok("exhausted")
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
        let required = close.iter().map(|&index| bytes(index)).sum::<u64>() * 2;
        if !self.budget.reserve(required) {
            return Ok(());
        }
        let mut confirmations = HashMap::<usize, Vec<Measurement>>::new();
        // Alternate the order so a change in network capacity does not consistently favor one finalist.
        for index in close.iter().rev().chain(&close).copied() {
            let candidate = &self.finalists[&self.samples[index].profile];
            match self.measure(candidate, bytes(index)).await {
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

    async fn screen(
        &mut self,
        queue: &mut VecDeque<Candidate>,
        limits: &Limits,
    ) -> Result<(Vec<(Candidate, Result<Measurement, Failure>)>, Observation), Failure> {
        let start = Instant::now();
        let mut information = Observation::default();
        let mut headers = JoinSet::new();
        let mut bodies = JoinSet::new();
        let mut ready = Vec::<(u64, Candidate)>::new();
        let mut next_slow = false;
        let mut results = Vec::new();
        let width = if self.plan.by_connection_time {
            limits.headers
        } else {
            limits.bodies
        };
        for _ in 0..width {
            let Some(candidate) = queue.pop_front() else {
                break;
            };
            if self.plan.by_connection_time {
                if !self.budget.reserve(HEADER_BYTES) {
                    queue.push_front(candidate);
                    break;
                }
                information.header_attempts += 1;
                self.attempted += 1;
                self.spawn(&mut headers, candidate, HEADER_BYTES);
            } else {
                if !self.budget.reserve(SCREEN_BYTES) {
                    queue.push_front(candidate);
                    break;
                }
                information.body_attempts += 1;
                self.attempted += 1;
                self.spawn(&mut bodies, candidate, SCREEN_BYTES);
            }
        }
        loop {
            while bodies.len() < limits.bodies {
                let selected = if next_slow {
                    ready.iter().enumerate().max_by_key(|(_, entry)| entry.0)
                } else {
                    ready.iter().enumerate().min_by_key(|(_, entry)| entry.0)
                };
                let Some((index, _)) = selected else { break };
                let (_, candidate) = ready.swap_remove(index);
                next_slow = !next_slow;
                if !self.budget.reserve(SCREEN_BYTES) {
                    self.emit(&candidate, Status::Deferred).await;
                    continue;
                }
                information.body_attempts += 1;
                self.spawn(&mut bodies, candidate, SCREEN_BYTES);
            }
            tokio::select! {
                Some(completion) = headers.join_next() => {
                    let (candidate, result) = completion.map_err(|_| runner_failure())?;
                    match result {
                        Ok(sample) => {
                            information.headers += 1;
                            information.header_regressions += usize::from(candidate.history.as_ref().is_some_and(|history| sample.headers_us > history.headers_us.saturating_mul(2)));
                            ready.push((sample.headers_us,candidate));
                        }
                        Err(error) if error.scope == Scope::Profile => {
                            information.header_regressions += usize::from(candidate.history.is_some());
                            results.push((candidate,Err(error)));
                        }
                        Err(error) => return Err(error)
                    }
                }
                Some(completion) = bodies.join_next() => {
                    let (candidate, result) = completion.map_err(|_| runner_failure())?;
                    match &result {
                        Ok(sample) => {
                            information.bytes += sample.bytes;
                            information.body_regressions += usize::from(candidate.history.as_ref().is_some_and(|history| {
                                u128::from(sample.body_us) * u128::from(history.bytes) > 2 * u128::from(history.body_us) * u128::from(sample.bytes)
                            }));
                            self.emit(&candidate, Status::Screening { headers_us:sample.headers_us, body_us:sample.body_us, bytes:sample.bytes }).await;
                        }
                        Err(error) if error.scope == Scope::Profile => information.body_regressions += usize::from(candidate.history.is_some()),
                        Err(error) => return Err(error.clone()),
                    }
                    results.push((candidate,result));
                }
                else => break,
            }
        }
        information.seconds = start.elapsed().as_secs_f64().max(0.001);
        Ok((results, information))
    }

    fn spawn(
        &self,
        set: &mut JoinSet<(Candidate, Result<Measurement, Failure>)>,
        candidate: Candidate,
        bytes: u64,
    ) {
        let plan = self.plan.clone();
        let deadline = self.budget.deadline;
        set.spawn(async move {
            let result = measure(&plan, &candidate, bytes, deadline).await;
            (candidate, result)
        });
    }

    async fn measure(&self, candidate: &Candidate, bytes: u64) -> Result<Measurement, Failure> {
        measure(&self.plan, candidate, bytes, self.budget.deadline).await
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

fn confirmation_size(sample: &Measurement) -> u64 {
    let projected = (u128::from(sample.bytes) * 250_000 / u128::from(sample.body_us.max(1))) as u64;
    projected.clamp(FULL_BYTES, MAX_FULL_BYTES)
}

fn runner_failure() -> Failure {
    Failure::new(
        Scope::Client,
        Stage::CoreProcess,
        Cause::ProcessExited,
        "speedtest worker stopped unexpectedly",
    )
}

async fn measure(
    plan: &Plan,
    candidate: &Candidate,
    requested: u64,
    deadline: Option<Instant>,
) -> Result<Measurement, Failure> {
    let operation = async {
        let policy = Policy::parse(PROXY).expect("built-in routing policy");
        let session = plan
            .runner
            .start(
                &candidate.profile,
                candidate.core,
                &policy,
                plan.interface.as_deref(),
                core_log::Context {
                    source: Source::Test,
                    session: None,
                    operation: Some(plan.operation),
                    profile: Some(candidate.id.clone()),
                },
            )
            .await?;
        let request = async {
            let client = http::client(Some(session.gateway), None)?;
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
            let (mut response, headers) =
                http::headers(request, HEADER_BUDGET, Scope::Profile).await?;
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
                    .content_length()
                    .is_some_and(|len| len != requested)
            {
                return Err(Failure::new(
                    Scope::Profile,
                    Stage::Validation,
                    Cause::InvalidResponse,
                    "speedtest GET did not return HTTP 200 and the requested size",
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
            Ok(Measurement {
                profile: candidate.id.clone(),
                revision: candidate.profile.revision(),
                core: candidate.core,
                endpoint: plan.endpoint.clone(),
                network: plan.network.clone(),
                headers_us: http::micros(headers),
                body_us: http::micros(start.elapsed()).max(1),
                bytes: count,
            })
        };
        tokio::select! {
            biased;
            error = session.ended() => Err(error),
            result = request => {
                if session.stopped() { Err(session.ended().await) } else { result }
            }
        }
    };
    if let Some(deadline) = deadline {
        tokio::time::timeout_at(deadline, operation)
            .await
            .map_err(|_| {
                Failure::new(
                    Scope::Operation,
                    Stage::Setup,
                    Cause::Timeout,
                    "scan time budget expired",
                )
            })?
    } else {
        operation.await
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
    fn fast_budget_reserves_overlapping_payloads() {
        let mut budget = Budget {
            bytes: 20,
            deadline: None,
        };
        assert!(budget.reserve(8));
        assert!(budget.reserve(8));
        assert!(!budget.reserve(8));
        assert!(budget.reserve(4));
        assert!(!budget.reserve(1));
    }

    #[test]
    fn adaptive_limit_ignores_single_stall_and_backs_off_on_repeated_paths() {
        let (mut width, mut rate) = (2, None);
        tune(&mut width, &mut rate, 100.0, 0, 4);
        assert_eq!(width, 3);
        tune(&mut width, &mut rate, 120.0, 1, 4);
        assert_eq!(width, 4);
        tune(&mut width, &mut rate, 115.0, 2, 4);
        assert_eq!(width, 2);
    }
}
