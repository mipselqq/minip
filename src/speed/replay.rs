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
    trace_start: Option<Instant>,
    network_ops: Arc<tokio::sync::RwLock<()>>,
    link: Option<Arc<ProbeLink>>,
}

const MODELED_PROBE_WIRE_BYTES: u64 = 8192;

struct ProbeLink {
    mbps: u64,
    schedule: std::sync::Mutex<LinkSchedule>,
}

#[derive(Default)]
struct LinkSchedule {
    finish: Option<Instant>,
    steady_start: Option<Instant>,
    scheduled: usize,
}

impl ProbeLink {
    async fn transmit(&self) {
        let finish = {
            let mut queue = self.schedule.lock().unwrap();
            let start = queue
                .finish
                .unwrap_or_else(Instant::now)
                .max(Instant::now());
            if queue.scheduled == 512 {
                queue.steady_start = Some(start);
            }
            queue.scheduled += 1;
            let finish = start
                + Duration::from_nanos((MODELED_PROBE_WIRE_BYTES * 8_000).div_ceil(self.mbps));
            queue.finish = Some(finish);
            finish
        };
        tokio::time::sleep_until(finish).await;
    }

    fn steady_mbps(&self) -> f64 {
        let queue = self.schedule.lock().unwrap();
        let elapsed = queue
            .finish
            .unwrap()
            .duration_since(queue.steady_start.unwrap());
        (queue.scheduled - 512) as f64 * (MODELED_PROBE_WIRE_BYTES * 8) as f64
            / elapsed.as_secs_f64()
            / 1e6
    }
}

impl ProbeIo for Mock {
    type Probes = Vec<Path>;

    async fn start_probes(
        &self,
        _: &Plan,
        _: Core,
        candidates: &[Candidate],
    ) -> Result<Vec<Path>, Failure> {
        tokio::time::sleep(Duration::from_millis(25)).await;
        Ok(candidates
            .iter()
            .map(|candidate| self.paths[candidate.id.parse::<usize>().unwrap()])
            .collect())
    }

    async fn probe(
        &self,
        plan: &Plan,
        group: &Vec<Path>,
        index: usize,
        limits: RequestLimits,
    ) -> Result<u64, Failure> {
        let _slot = self
            .network_ops
            .try_read()
            .expect("probe overlapped a download");
        let path = group[index];
        let response = async {
            let start = Instant::now();
            let headers = async {
                if !path.alive {
                    tokio::time::sleep(if path.timeout {
                        limits.headers
                    } else {
                        Duration::from_millis(200 + path.headers_ms)
                    })
                    .await;
                    return Err(Failure::new(
                        Scope::Profile,
                        Stage::GetHeaders,
                        Cause::RequestFailed,
                        "scripted unreachable path",
                    ));
                }
                tokio::time::sleep(Duration::from_millis(path.headers_ms)).await;
                if let Some(link) = &self.link {
                    link.transmit().await;
                }
                Ok(http::micros(start.elapsed()))
            };
            tokio::time::timeout(limits.headers, headers)
                .await
                .map_err(|_| {
                    Failure::new(
                        Scope::Profile,
                        Stage::GetHeaders,
                        Cause::Timeout,
                        "scripted probe timed out",
                    )
                })?
        };
        let headers = plan
            .telemetry
            .wait_headers(limits.headers, plan.with_deadlines, response)
            .await?;
        self.bytes.fetch_add(PROBE_BYTES, Relaxed);
        Ok(headers)
    }

    async fn request(
        &self,
        plan: &Plan,
        group: &Vec<Path>,
        index: usize,
        bytes: u64,
        limits: RequestLimits,
    ) -> Result<(Duration, Duration), Failure> {
        let _slot = self
            .network_ops
            .try_write()
            .expect("download overlapped another request");
        let path = group[index];
        let header_budget = limits.headers;
        let headers = plan
            .telemetry
            .wait_headers(header_budget, plan.with_deadlines, async {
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
                Ok(headers)
            })
            .await?;
        let phase = self.trace_start.map(|start| start.elapsed().as_secs_f64());
        let (body, received) = transfer(path.mbps, phase, bytes, limits.body);
        tokio::time::sleep(body).await;
        self.bytes.fetch_add(received, Relaxed);
        if received != bytes {
            return Err(Failure::new(
                Scope::Profile,
                Stage::GetBody,
                Cause::Timeout,
                "scripted slow body",
            ));
        }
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

// A repeatable link trace that changes capacity during a transfer.
fn transfer(mbps: f64, phase: Option<f64>, bytes: u64, budget: Duration) -> (Duration, u64) {
    const EPOCH: f64 = 4.0;
    const TETHER: [f64; 4] = [35.0, 300.0, 10.0, 100.0];
    let Some(phase) = phase else {
        let body = Duration::from_secs_f64(bytes as f64 * 8.0 / (mbps * 1e6));
        let received = if body <= budget {
            bytes
        } else {
            (budget.as_secs_f64() * mbps * 1e6 / 8.0) as u64
        };
        return (body.min(budget), received);
    };
    let mut remaining = bytes as f64;
    let mut elapsed = 0.0;
    let budget = budget.as_secs_f64();
    let mut epoch = (phase / EPOCH) as usize;
    while elapsed < budget {
        let rate = mbps.min(TETHER[epoch % TETHER.len()]);
        let interval = ((epoch + 1) as f64 * EPOCH - phase - elapsed).max(0.0);
        epoch += 1;
        let bytes_per_second = rate * 125_000.0;
        let needed = remaining / bytes_per_second;
        let step = interval.min(needed).min(budget - elapsed);
        elapsed += step;
        if step >= needed {
            return (Duration::from_secs_f64(elapsed), bytes);
        }
        remaining -= step * bytes_per_second;
    }
    (
        Duration::from_secs_f64(elapsed),
        (bytes as f64 - remaining) as u64,
    )
}

fn score(path: Path, tether: bool) -> f64 {
    if !tether {
        return 3.0 * path.headers_ms as f64 + 8000.0 / path.mbps;
    }
    let (body, _) = transfer(
        path.mbps,
        Some(path.headers_ms as f64 / 1000.0),
        1_000_000,
        Duration::from_secs(60),
    );
    3.0 * path.headers_ms as f64 + body.as_secs_f64() * 1_000.0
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
            trace_start: None,
            network_ops: Arc::default(),
            link: None,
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
    let tether = std::env::var_os("MINIP_REPLAY_TETHER").is_some();
    println!(
        "seed,link,alive,shape,strategy,first_s,top10_s,three_s,top10_bytes,three_bytes,best30,top3_s,total_s,bytes,confirmed,download_requests,top3_bytes,best_reference_ratio"
    );
    let links: &[u64] = if tether { &[300] } else { &[10, 30, 100, 300] };
    for &link in links {
        for alive in [20, 60, 100] {
            for shape in 0..3 {
                for seed in offset..offset + seeds {
                    for (strategy, with_deadlines) in
                        [("Speedtest", false), ("WithDeadlines", true)]
                    {
                        let (mut mock, candidates) = fixture(seed, link, alive, shape);
                        let start = Instant::now();
                        mock.trace_start = tether.then_some(start);
                        let mut reference: Vec<_> = mock
                            .paths
                            .iter()
                            .copied()
                            .filter(|path| path.alive)
                            .map(|path| score(path, tether))
                            .collect();
                        reference.sort_by(f64::total_cmp);
                        let reference_best = reference[0];
                        let top10 = reference[reference.len().div_ceil(10) - 1];
                        let top25 = reference[reference.len().div_ceil(4) - 1];
                        let (tx, mut rx) = mpsc::channel::<Progress>(16);
                        let io = mock.clone();
                        let observer = tokio::spawn(async move {
                            let mut first = f64::INFINITY;
                            let mut top10_s = f64::INFINITY;
                            let mut top3_s = f64::INFINITY;
                            let mut top3_bytes = 0;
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
                                        score(io.paths[profile.parse::<usize>().unwrap()], tether);
                                    let now = start.elapsed().as_secs_f64();
                                    first = first.min(now);
                                    if now <= 30.0 {
                                        best30 = best30.min(true_score / reference[0]);
                                    }
                                    if true_score <= top10 && !top10_s.is_finite() {
                                        top10_s = now;
                                        top10_bytes = io.bytes.load(Relaxed);
                                    }
                                    if true_score <= reference[2] && !top3_s.is_finite() {
                                        top3_s = now;
                                        top3_bytes = io.bytes.load(Relaxed);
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
                                top3_bytes,
                            )
                        });
                        let plan = Plan {
                            operation: 1,
                            runner: Runner::new("unused".into()),
                            network: "mock".into(),
                            interface: None,
                            endpoint: "https://example.invalid/".into(),
                            with_deadlines,
                            probe_only: false,
                            metered: false,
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
                        let (
                            first,
                            top10_s,
                            three,
                            top10_bytes,
                            three_bytes,
                            best30,
                            top3_s,
                            top3_bytes,
                        ) = observer.await.unwrap();
                        let best_ratio = result
                            .samples
                            .iter()
                            .map(|sample| estimate(sample).millis() / reference_best)
                            .min_by(f64::total_cmp)
                            .unwrap_or(f64::INFINITY);
                        println!(
                            "{seed},{link},{alive},{shape},{strategy},{first:.3},{top10_s:.3},{three:.3},{top10_bytes},{three_bytes},{best30:.3},{top3_s:.3},{:.3},{},{},{},{top3_bytes},{best_ratio:.5}",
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
        probe_only: false,
        metered: false,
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

#[tokio::test(start_paused = true)]
async fn probe_window_fills_a_shared_300_mbps_model_and_scales_on_10_mbps() {
    for (mbps, with_deadlines) in [(10, false), (10, true), (300, false), (300, true)] {
        let total = 2048;
        let (mut io, candidates) = fixture(101, mbps, 100, 0);
        let candidates: Vec<_> = (0..total)
            .map(|id| {
                let mut candidate = candidates[0].clone();
                candidate.id = id.to_string();
                candidate
            })
            .collect();
        io.paths = Arc::new(vec![
            Path {
                headers_ms: 50,
                mbps: mbps as f64,
                alive: true,
                timeout: false
            };
            total
        ]);
        let link = Arc::new(ProbeLink {
            mbps,
            schedule: Default::default(),
        });
        io.link = Some(link.clone());
        let telemetry = ScanTelemetry::new(total);
        let plan = Plan {
            operation: 1,
            runner: Runner::new("unused".into()),
            network: "mock".into(),
            interface: None,
            endpoint: "https://example.invalid/".into(),
            with_deadlines,
            probe_only: false,
            metered: false,
            telemetry: telemetry.clone(),
        };
        let (progress, _receiver) = mpsc::channel(total);
        let mut run = Run {
            plan,
            io,
            progress,
            samples: Vec::new(),
            finalists: HashMap::new(),
            attempted: HashSet::new(),
            best_body_us_per_mb: None,
            fall_short_skipped: 0,
        };
        let (downloads, _) = run
            .discover(
                candidates.into(),
                ProbeCapacity {
                    parallel: 512,
                    listeners: total,
                },
            )
            .await
            .unwrap();
        assert_eq!(downloads.len(), total);
        let report = telemetry.counters();
        let measured = link.steady_mbps();
        println!(
            "{} Mbps model (deadlines={with_deadlines}): {:.2} Mbps after ramp, peak {} parallel probes",
            mbps, measured, report.probe_peak
        );
        assert_eq!(report.probe_valid, total);
        assert!(measured >= 0.95 * mbps as f64);
        assert!(report.probe_peak <= MAX_PROBE_WINDOW);
        if mbps == 300 {
            assert!(report.probe_peak >= 256);
        } else {
            assert!(report.probe_peak <= 64);
        }
    }
}
