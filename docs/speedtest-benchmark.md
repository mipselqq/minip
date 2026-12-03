# Current commands

The current Speedtest and Speedtest With Deadlines both use direct downloads with no separate connection-time prechecks. The runs below are historical and describe the earlier two scheduling strategies. Their results are not timings for the current commands.

# Earlier scheduler benchmarks

The normal scan prioritizes promising profiles and continues through the full selection. Deep Scan also retries ambiguous downloads and verifies close leaders. Both modes use one sequential slot for all throughput samples.

## Method and acceptance

The replay runs the production scheduler with scripted core startup, HTTPS timing, rate and failures. The clock advances without wall-clock sleeps. Each selection contains 1,000 distinct profiles. Test 10, 30, 100 and 300 Mbps steady links with exactly 20%, 60% and 100% responsive profiles. Each bandwidth/health pair covers 20 held-out seeds (100–119) and three distributions. These include throughput favored by low latency, throughput favored by high latency, and clustered outages. Half the seeds include scoped history, some with stale rates. The reference Site Rank uses each reachable path's modeled latency and sustainable rate. Ties at each cutoff count as hits.

The criteria are full coverage and one concurrent throughput sample in all runs, p95 time to any confirmed result below 5 seconds, three confirmed profiles from the reference top quartile within 30 seconds in at least 95% of runs per health level, and p95 best estimated page time at 30 seconds no more than twice the reference best. Relative rank quality matters because a 10 Mbps link and a 300 Mbps link produce different absolute rates. Wall time to an exact top-three member and payload to a strong result are secondary measurements.

Run the held-out replay with the command below.

```sh
MINIP_REPLAY_OFFSET=100 MINIP_REPLAY_SEEDS=20 \
  cargo test --release strategy_replay -- --ignored --nocapture
```

The test emits CSV. The model uses steady, isolated paths and deterministic timings. The byte counts cover HTTP bodies. The local HTTPS regression checks pacing and cancellation through a real core.

## Held-out results

Each strategy has 240 runs per health level. Times are seconds. A strong result is a member of the reference top quartile.

| Reachable | Start | First result p95 | First top decile p95 | Three strong p50 / p95 | Three strong in 30 s | Median MB to three | Best / reference at 30 s p95 |
|---|---|---:|---:|---:|---:|---:|---:|
| 20% | Connection Time | 3.20 | 26.07 | 7.99 / 23.76 | 97.1% | 5.70 | 1.70× |
| 20% | Download | 3.87 | 33.40 | 8.57 / 26.25 | 96.2% | 5.65 | 1.70× |
| 60% | Connection Time | 1.31 | 12.03 | 4.35 / 19.99 | 100% | 4.70 | 1.30× |
| 60% | Download | 1.95 | 11.40 | 4.73 / 20.64 | 100% | 4.55 | 1.30× |
| 100% | Connection Time | 1.28 | 9.17 | 4.04 / 17.49 | 98.8% | 4.28 | 1.24× |
| 100% | Download | 1.70 | 8.29 | 3.62 / 20.47 | 98.8% | 4.43 | 1.24× |

Median time to an exact reference top-three member was 34.45 s for Connection Time first and 20.13 s for Download first at 100% reachability across the four bandwidths. At 20% reachability, Connection Time first spent less time waiting on the first useful answer. Keep both starts for these use cases.

| Steady rate | 20% reachable, Connection Time first | 60% reachable, Connection Time first | 100% reachable, Download first |
|---|---:|---:|---:|
| 10 Mbps | 7.56 / 22.21 | 4.36 / 15.04 | 3.49 / 11.16 |
| 30 Mbps | 8.18 / 23.76 | 4.32 / 19.99 | 3.65 / 20.66 |
| 100 Mbps | 8.14 / 23.74 | 4.47 / 19.99 | 3.65 / 20.65 |
| 300 Mbps | 8.07 / 23.68 | 4.47 / 19.99 | 3.65 / 20.65 |

The second table reports p50 / p95 seconds to three strong confirmations. No run omitted a scripted reachable profile. The time to an exact top-three member has a longer tail, especially on high-bandwidth fixtures where latency and throughput favor different profiles.

A paired comparison on seeds 16–25 used the previous exhaustive scheduler before these experiments. The p95 time to three top-quartile results at 20% reachability fell from 97.14 s to 22.92 s, and at 60% from 29.97 s to 18.58 s. At 100% reachability Download first improved the median from 4.72 s to 3.23 s. The p95 moved from 17.08 s to 19.30 s in that dense sample. The historical replay admitted one additional boundary position in each top quartile.

## Experiments

- Serial downloads for the whole queue performed poorly with sparse availability. Long discovery batches also delayed the first strong confirmations. Short discovery deadlines with a full-deadline second pass removed the early wait while preserving coverage.
- Automatic guesses based on a run-wide sample size performed poorly with mixed per-profile capacities. Keep per-profile sizing from the short body sample or matching history. Extra 0.8 s and 1.2 s deadlines on early bodies offered little gain on held-out candidates while adding retry traffic and another decision.
- The initial live run repeatedly restarted unfinished Connection Time attempts. The revised scheduler stops refilling once a validated candidate is ready and lets the final discovery batch drain. On the 100%-reachable replay, median Connection Time starts fell from about 3,108 to 2,002 per 1,000 profiles before the final window tuning, with a similar early ranking time. The 80%-dead case also needs a second attempt for ambiguous failures.
- Use Connection Time first for an unfamiliar provider or frequent failures. Use Download first when nearly all profiles normally respond, especially with useful history on this network. Both starts keep looking after the first leaders and can be cancelled from the panel.

## Real verification

The paced loopback HTTPS test uses a real core at 1, 10, 30, 100 and 300 Mbps. Every successful profile must land within 15% of the target at 1–100 Mbps and within 25% at 300 Mbps. It also checks early ranking with a stalled neighbor, rollback on cancellation, no overlapping speed downloads when starting a replacement, preserving ranks on a shared 503, and exhaustive normal mode.

The live subscription run used the same scheduler on an unshaped link. Connection Time first attempted all 574 profiles and confirmed 424 in 21 min 19 s. The first three confirmed profiles were all in that run’s top quartile, by 5.10 s. The first top-decile profile appeared at 7.17 s and the first exact top-three profile at 30.36 s. The full run read 1.53 GB of HTTP bodies. The numbers describe one live run and inherit variation in the remote paths.

The Download-first check on the same list was cancelled at 60 s after 42 confirmations. It found an exact top-three member of the full reference run at 0.67 s and three members of the top quartile at 2.17 s. It read 389 MB before cancellation.

Deep Scan rechecked 16 representative profiles, including the full run’s top 12. It confirmed all 16 in 20.37 s. The three leaders were the same profiles as in the full run, with second and third exchanging places. Median absolute movement in the estimated page time was 9.2% and the largest was 37.9%. Fine differences in the live order can move between runs.

## Historical Fall Short replay with Connection Time prechecks

The revised fast scan applies an adaptive deadline as soon as each valid GET completes. The deadline affects outstanding header waits from their original start time. An independent body deadline uses fresh download rate and payload size. A whole-selection precheck delayed the first confirmation in replay, so the accepted implementation sorts within bounded batches and publishes confirmations between them.

The table reports 720 runs per strategy across the original 10, 30, 100 and 300 Mbps scenarios. The shared-link check reports 180 additional runs per strategy on a 10 Mbps model that serializes an 8 KiB handshake/header allowance per active discovery request on one bottleneck. A download still runs alone. All fixtures contain 1,000 profiles.

| Scheduler and model | Start | First result p95 | Full scan median | Payload median | Three top-quartile results by 30 s |
|---|---|---:|---:|---:|---:|
| Previous, steady paths | Connection Time | 2.82 s | 28:24 | 396.4 MB | 98.6% |
| Fall Short, steady paths | Connection Time | 4.91 s | 9:05 | 267.4 MB | 97.5% |
| Previous, steady paths | Download | 3.16 s | 28:27 | 396.4 MB | 98.3% |
| Fall Short, steady paths | Download | 5.10 s | 9:06 | 267.4 MB | 97.2% |
| Fall Short, shared 10 Mbps | Connection Time | 4.33 s | 9:13 | 162.5 MB | 97.2% |
| Fall Short, shared 10 Mbps | Download | 5.10 s | 9:12 | 162.5 MB | 96.7% |

The full scan ends earlier and uses fewer bytes. It also confirms fewer profiles because capped requests can be skipped. Download First slightly exceeds the 5 s p95 target for the first confirmation. The shared-link model exercises contention during discovery. It does not establish a performance baseline for actual tethering or for arbitrary traffic mixes.

Set `MINIP_REPLAY_SHARED_LINK=1` for the additional shared 10 Mbps cases.
