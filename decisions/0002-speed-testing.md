# Speed testing decisions

## Isolation and scheduling

A scan owns its test processes and the captured selection. Dial candidates over the physical network even under TUN. Send measurement GETs through the candidate. Keep user traffic on the active session. Changes to entry points or the active profile leave a scan running on the same network.

Share a process per core across a bounded group of profiles, each with a loopback SOCKS port pinned to its outbound. Reuse prepared processes across both phases when possible. Keep one exclusive download slot across cores, retries and successive scans.

1. Probe the entire selection with separate validated one-byte HTTPS GETs. Interleave comparable past leaders with unexplored candidates from across the selection. Refill on each completion.
2. Size the window by validated replies per second. Grow cautiously when most replies succeed. Try wider windows for mixed successes and timeouts. Back off when throughput stops improving. Keep the starting width as a minimum. Cap concurrency at 512, or 64 on metered networks, subject to host descriptor limits.
3. Connection Test ends after probing. Its results can change eligibility for [failover](0001-features.md#missing-profiles-and-automatic-failover) while preserving throughput and Site Rank.
4. Speedtest downloads sequentially after all probes finish. Order by fresh time to headers. Retry inconclusive probes last unless excluded by an adaptive deadline. Use comparable history for initial sizing. Start small on unknown paths and increase payloads that finish too quickly to estimate sustained rate.
5. Cap transfers at 8 MB in Speedtest and 2 MB in Deadline Speedtest. Ordinary Speedtest retries ambiguous downloads once, reducing payload after body timeouts. Repeat close leaders in alternating order and use the median estimate.

## Measurement and deadlines

Scope results to profile, configuration revision, adapter, endpoint and network. Measure request-to-headers time including setup and server wait, and sustained body rate from the same complete, validated HTTPS GET. Require HTTP 200 and the exact requested uncompressed byte count. Budget core startup separately.

| Phase | Ordinary limit | Deadline modes |
|---|---|---|
| Probe headers | 1.5 s | Adaptive, initially 1.5 s without history |
| Probe body | 2 s | 2 s |
| Download headers | 8 s | Adaptive |
| Download body | 12 s | Adaptive, initially 12 s |

Fall Short uses separate header and body budgets so a fast connection cannot cut off a progressing download. Multiply the best comparable validated header time, seeded from history, by the header multiplier. Recalculate outstanding waits from their original start times. Start the body timer at headers and multiply the projected transfer time at the best fresh confirmed rate by the body multiplier. Both multipliers default to 2× and are captured at scan start. Neither budget has a floor or cap. Count only timeouts caused by shortened limits as adaptive skips. [Deadline model](https://github.com/mipselqq/waterdisco/blob/5273bdb4384bccc7778818da537a9f7922638595/core/internal/probe/fallshort.go#L24-L63)

## Site Rank

Estimate network time for three sequential waits and 1,000,000 critical download bytes. For header time `t` in ms and rate `r` in decimal Mbps, `estimated_ms = 3*t + 8000/r`. Validate these calibration assumptions against repeatable page loads before tuning.

Compare the exact ratio `(3*h*b + 1_000_000*d) / b` using overflow-safe arithmetic, with header and body durations `h` and `d` in the same ticks and payload `b` in bytes. Round only for display.

Rank one comparable confirmed result per profile globally, fastest first from 1. Positions `i` through `j` tied exactly share `(i+j)/2`. The next position is `j+1`. No secondary metric, filter, group or sort direction changes places. Leave profiles without a valid measurement unranked.

## Publication and tuning

Stream provisional results and ranks scoped to operation and network generation. Commit completed measurements and actual coverage atomically. Preserve prior measurements for adaptive skips. Keep skips, timeouts, invalid responses and untested candidates distinct. On shared infrastructure failure, report one diagnosis and preserve confirmed results. On explicit cancellation, keep completed measurements and connection timings. Keep screening samples visible as estimates and exclude them from ranking. A superseding scan or network change discards pending results. Accept the next command immediately and isolate cleanup by operation.

Compare scheduler changes with the [accepted benchmark](../docs/speedtest-benchmark.md) on identical seeded sets of at least 1,000 candidates and uncontended reference rankings. Include steady 300 Mbps and varying tether traces, cold starts, high latency, unreachable candidates, stale leaders and fast unknowns. Across multiple seeds record median and p95 time and bytes to a reference top-three result including ties, miss rate and best observed/reference estimate ratio. Keep fixture version, seeds, budgets and parameters with each baseline.
