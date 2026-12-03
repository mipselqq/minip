use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering::Relaxed},
};

#[derive(Clone, Copy)]
struct Path {
    headers_ms: u64,
    mbps: f64,
    alive: bool,
    timeout: bool,
}

#[derive(Clone)]
struct Mock {
    paths: Arc<Vec<Path>>,
    bytes: Arc<AtomicU64>,
    network_ops: Arc<tokio::sync::Mutex<()>>,
}

struct MockSession {
    path: Path,
    _guard: tokio::sync::OwnedMutexGuard<()>,
}

impl ProbeIo for Mock {
    type Session = MockSession;

    async fn start(&self, _: &Plan, candidate: &Candidate) -> Result<MockSession, Failure> {
        let path = self.paths[candidate.id.parse::<usize>().unwrap()];
        let guard = self.network_ops.clone().lock_owned().await;
        let session = MockSession {
            path,
            _guard: guard,
        };
        tokio::time::sleep(Duration::from_millis(25)).await;
        Ok(session)
    }

    async fn request(
        &self,
        plan: &Plan,
        session: &MockSession,
        bytes: u64,
        limits: RequestLimits,
    ) -> Result<(Duration, Duration), Failure> {
        let path = session.path;
        let header_budget = limits.headers;
        let _limit = plan.telemetry.track_header_limit(header_budget);
        if !path.alive {
            let duration = if path.timeout {
                header_budget
            } else {
                Duration::from_millis(200 + path.headers_ms)
            };
            tokio::time::sleep(duration.min(header_budget)).await;
            return Err(Failure::new(
                Scope::Profile,
                Stage::GetHeaders,
                if duration >= header_budget {
                    Cause::Timeout
                } else {
                    Cause::RequestFailed
                },
                "scripted unreachable path",
            ));
        }
        let headers = Duration::from_millis(path.headers_ms);
        tokio::time::sleep(headers.min(header_budget)).await;
        if headers > header_budget {
            return Err(Failure::new(
                Scope::Profile,
                Stage::GetHeaders,
                Cause::Timeout,
                "scripted slow headers",
            ));
        }
        drop(_limit);
        let body = Duration::from_secs_f64(bytes as f64 * 8.0 / (path.mbps * 1e6));
        tokio::time::sleep(body.min(limits.body)).await;
        if body > limits.body {
            self.bytes.fetch_add(
                (limits.body.as_secs_f64() * path.mbps * 1e6 / 8.0) as u64,
                Relaxed,
            );
            return Err(Failure::new(
                Scope::Profile,
                Stage::GetBody,
                Cause::Timeout,
                "scripted slow body",
            ));
        }
        self.bytes.fetch_add(bytes, Relaxed);
        Ok((headers, body))
    }
}

fn fraction(seed: u64, index: usize, stream: u64) -> f64 {
    let mut x = seed
        .wrapping_add((index as u64).wrapping_mul(0x9e3779b97f4a7c15))
        .wrapping_add(stream.wrapping_mul(0x60642e2a34326f15));
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    ((x ^ (x >> 31)) >> 11) as f64 / (1_u64 << 53) as f64
}

fn score(path: Path) -> f64 {
    3.0 * path.headers_ms as f64 + 8000.0 / path.mbps
}

fn fixture(seed: u64, link: u64, alive_percent: u64, shape: u64) -> (Mock, Vec<Candidate>) {
    let count = 1000;
    let mut order: Vec<_> = (0..count).collect();
    order.sort_by(|&a, &b| {
        let survival = |id| {
            if shape == 2 {
                0.8 * fraction(seed, id / 25, 3) + 0.2 * fraction(seed, id, 3)
            } else {
                fraction(seed, id, 3)
            }
        };
        survival(a).total_cmp(&survival(b))
    });
    let mut alive = vec![false; count];
    for index in order.into_iter().take(count * alive_percent as usize / 100) {
        alive[index] = true;
    }
    let paths = (0..count)
        .map(|id| {
            let proximity = fraction(seed, id, 1);
            let capacity = fraction(seed, id, 2);
            let bias = match shape {
                0 => 0.7 * capacity + 0.3 * (1.0 - proximity),
                1 => 0.75 * proximity + 0.25 * capacity,
                _ => capacity,
            };
            Path {
                headers_ms: (35.0 + proximity.powi(2) * if shape == 2 { 1700.0 } else { 900.0 })
                    as u64,
                mbps: (0.25 * 1000_f64.powf(bias)).min(link as f64),
                alive: alive[id],
                timeout: fraction(seed, id, 4) < 0.7,
            }
        })
        .collect::<Vec<_>>();
    let profile = crate::profile::parse(b"socks5://127.0.0.1:2999")
        .profiles
        .pop()
        .unwrap();
    let candidates = paths
        .iter()
        .enumerate()
        .map(|(id, path)| {
            let history = if fraction(seed, id, 5) < 0.20 && seed.is_multiple_of(2) {
                let shift = if fraction(seed, id, 6) < 0.3 {
                    2.5
                } else {
                    1.0
                };
                Some(Measurement {
                    profile: id.to_string(),
                    revision: profile.revision(),
                    core: Core::Xray,
                    endpoint: "https://example.invalid/".into(),
                    network: "mock".into(),
                    headers_us: path.headers_ms * 1000,
                    body_us: (1e6 * shift * 8.0 / path.mbps) as u64,
                    bytes: 1_000_000,
                })
            } else {
                None
            };
            Candidate {
                id: id.to_string(),
                profile: profile.clone(),
                core: Core::Xray,
                history,
            }
        })
        .collect();
    (
        Mock {
            paths: Arc::new(paths),
            bytes: Arc::default(),
            network_ops: Arc::default(),
        },
        candidates,
    )
}

#[tokio::test(start_paused = true)]
#[ignore = "benchmark; run with --ignored --nocapture"]
async fn strategy_replay() {
    let seeds = std::env::var("MINIP_REPLAY_SEEDS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(8);
    let offset = std::env::var("MINIP_REPLAY_OFFSET")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    println!(
        "seed,link,alive,shape,strategy,first_s,top10_s,three_s,top10_bytes,three_bytes,best30,top3_s,total_s,bytes,confirmed,download_requests"
    );
    for link in [10, 30, 100, 300] {
        for alive in [20, 60, 100] {
            for shape in 0..3 {
                for seed in offset..offset + seeds {
                    for (strategy, with_deadlines) in
                        [("Speedtest", false), ("WithDeadlines", true)]
                    {
                        let (mock, candidates) = fixture(seed, link, alive, shape);
                        let mut reference: Vec<_> = mock
                            .paths
                            .iter()
                            .copied()
                            .filter(|path| path.alive)
                            .map(score)
                            .collect();
                        reference.sort_by(f64::total_cmp);
                        let top10 = reference[reference.len().div_ceil(10) - 1];
                        let top25 = reference[reference.len().div_ceil(4) - 1];
                        let (tx, mut rx) = mpsc::channel::<Progress>(16);
                        let start = Instant::now();
                        let io = mock.clone();
                        let observer = tokio::spawn(async move {
                            let mut first = f64::INFINITY;
                            let mut top10_s = f64::INFINITY;
                            let mut top3_s = f64::INFINITY;
                            let mut three = f64::INFINITY;
                            let mut top10_bytes = 0;
                            let mut three_bytes = 0;
                            let mut best30 = f64::INFINITY;
                            let mut good = 0;
                            let mut seen = HashSet::new();
                            while let Some(Progress { profile, status }) = rx.recv().await {
                                if matches!(status, Status::Confirmed { .. })
                                    && seen.insert(profile.clone())
                                {
                                    let true_score =
                                        score(io.paths[profile.parse::<usize>().unwrap()]);
                                    let now = start.elapsed().as_secs_f64();
                                    first = first.min(now);
                                    if now <= 30.0 {
                                        best30 = best30.min(true_score / reference[0]);
                                    }
                                    if true_score <= top10 && !top10_s.is_finite() {
                                        top10_s = now;
                                        top10_bytes = io.bytes.load(Relaxed);
                                    }
                                    if true_score <= reference[2] {
                                        top3_s = top3_s.min(now);
                                    }
                                    if true_score <= top25 {
                                        good += 1;
                                        if good == 3 {
                                            three = now;
                                            three_bytes = io.bytes.load(Relaxed);
                                        }
                                    }
                                }
                            }
                            (
                                first,
                                top10_s,
                                three,
                                top10_bytes,
                                three_bytes,
                                best30,
                                top3_s,
                            )
                        });
                        let plan = Plan {
                            operation: 1,
                            runner: Runner::new("unused".into()),
                            network: "mock".into(),
                            interface: None,
                            endpoint: "https://example.invalid/".into(),
                            with_deadlines,
                            telemetry: ScanTelemetry::new(1000),
                        };
                        let counters = plan.telemetry.clone();
                        let result = scan_with(plan, candidates, tx, mock.clone()).await;
                        assert!(result.failure.is_none(), "{:?}", result.failure);
                        assert_eq!(result.coverage.attempted, 1000);
                        let reachable = mock.paths.iter().filter(|path| path.alive).count();
                        assert!(result.coverage.confirmed <= reachable);
                        let metrics = counters.counters();
                        assert_eq!(
                            result.coverage.confirmed + metrics.failed + metrics.fall_short_skipped,
                            1000
                        );
                        let (first, top10_s, three, top10_bytes, three_bytes, best30, top3_s) =
                            observer.await.unwrap();
                        println!(
                            "{seed},{link},{alive},{shape},{strategy},{first:.3},{top10_s:.3},{three:.3},{top10_bytes},{three_bytes},{best30:.3},{top3_s:.3},{:.3},{},{},{}",
                            start.elapsed().as_secs_f64(),
                            mock.bytes.load(Relaxed),
                            result.coverage.confirmed,
                            counters.counters().download_requests
                        );
                    }
                }
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn fall_short_uses_saved_order_and_independent_get_phases() {
    let paths = [
        Path {
            headers_ms: 40,
            mbps: 500.0,
            alive: true,
            timeout: false,
        },
        Path {
            headers_ms: 100,
            mbps: 10.0,
            alive: true,
            timeout: false,
        },
        Path {
            headers_ms: 800,
            mbps: 10.0,
            alive: true,
            timeout: false,
        },
    ];
    let (mut io, mut candidates) = fixture(101, 100, 100, 0);
    io.paths = Arc::new(paths.to_vec());
    candidates.truncate(paths.len());
    candidates[0].history = Some(Measurement {
        profile: candidates[0].id.clone(),
        revision: candidates[0].profile.revision(),
        core: Core::Xray,
        endpoint: "https://example.invalid/".into(),
        network: "mock".into(),
        headers_us: 40_000,
        body_us: 32_000,
        bytes: 2_000_000,
    });
    candidates.swap(0, 1);
    let telemetry = ScanTelemetry::new(candidates.len());
    let plan = Plan {
        operation: 1,
        runner: Runner::new("unused".into()),
        network: "mock".into(),
        interface: None,
        endpoint: "https://example.invalid/".into(),
        with_deadlines: true,
        telemetry,
    };
    let (tx, mut rx) = mpsc::channel(16);
    let result = scan_with(plan, candidates, tx, io).await;
    assert!(result.failure.is_none());
    assert_eq!(result.coverage.confirmed, 2);
    assert_eq!(result.coverage.skipped, 1);
    assert_eq!(result.samples[0].profile, "0");
    assert_eq!(result.samples[1].profile, "1");
    assert_eq!(result.samples[1].headers_us, 100_000);
    assert!(result.samples[1].body_us > 160_000);
    let mut skipped = false;
    while let Some(progress) = rx.recv().await {
        skipped |= progress.profile == "2"
            && matches!(
                progress.status,
                Status::Deferred {
                    stage: Stage::GetHeaders
                }
            );
    }
    assert!(skipped);
}
