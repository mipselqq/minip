# Speed testing large subscriptions

The fast scan should find several demonstrably fast profiles in a selection of thousands, on the user's current network. Deep Scan should measure the whole selection. Both commands use the same scheduler, measurement code, and core-selection rules. A scan leaves the active VPN session and chosen profile alone.

Each scan uses an isolated test session. Its core dials the candidate server using the host's network path, including when the active session uses TUN. Send the measurement GET through the candidate's tunnel. Keep the active session available to user traffic throughout setup, testing and cleanup.

## Candidate order

- **Speedtest** starts sampling downloads immediately. Favor previously fast profiles on this network. Interleave unexplored candidates throughout the queue, drawing from across the selection so a large subscription's ordering cannot monopolize the first attempts. With no relevant history, start with a spread of candidates.
- **Speedtest by connection time** first sends a small HTTPS GET through each candidate it considers. Queue successful candidates for download as responses arrive, preferring shorter request-to-headers times. Start measuring downloads as soon as candidates are available. Reserve some download slots over the course of the scan for slower responders and profiles without recent measurements. A high-latency path can still deliver excellent throughput.
- History guides scheduling only. Scope measurements to the profile revision, core, test endpoint and network. After a network change, discard old in-flight results and start estimating capacity again. Reuse an isolated test-core instance for multiple profiles where its adapter supports it.

## Measurement and early selection

1. Measure core startup, time to valid HTTP headers, and body transfer separately. Give startup its own allowance. Give the body a fresh time budget when headers arrive. A fast header response from any profile must never shorten another profile's body budget.
2. Use comparable, bounded HTTPS payloads through the candidate's outbound. Validate the response status and requested size. Read only the short sample during screening. Increase the requested bytes for confirmation on fast links so a timer tick or a buffered burst cannot decide the winner. Cap both bytes and duration on every transfer.
3. Use short body samples to prioritize confirmation. Allow a warm-up before evaluating progress. An early stall, a noisy sample, or a low rate measured while other candidates share the link leaves the candidate inconclusive. Retry a sample of inconclusive candidates under lighter load. Reserve a share of the exploration budget for these retries and unfamiliar profiles even when history already supplies good candidates.
4. Confirm each finalist with an uncontended download. Pause new screening work and let existing measurement traffic drain before timing it. Repeat close or inconsistent finalists in a different order. Use the estimated page time defined below to identify confirmed leaders. Expose sustained download rate separately.
5. In fast mode, publish the first confirmed result immediately. An initial stopping rule is three confirmed leaders followed by two fresh exploration batches yielding no improvement beyond measurement variability. Continue to exhaustion or the run's time or byte budget if the rule is never reached. Report the best confirmed profiles and coverage. Candidates left in the queue remain untested. A fast scan can miss a stronger profile.
6. With **Deep Scan on**, visit the entire selection, give every reachable candidate an uncontended full measurement, and retry ambiguous outcomes once. Keep per-probe limits. Disable early completion based on leaders. Report incomplete coverage after cancellation or interruption.

## Site Rank

Estimate network time to load a reference page through each profile. The initial reference workload allows for three sequential waits for response headers and 1,000,000 bytes of critical downloads. These are calibration assumptions. Validate the predicted ordering against observed loading times on a repeatable set of pages before tuning either constant. Browser rendering and site-specific server work are outside the estimate.

For a confirmed probe, let `t` be request-to-headers time in milliseconds and `r` sustained body download rate in decimal Mbps. Use the same probe for both. The estimated time in milliseconds is:

```text
estimated_ms = 3 * t + 8000 / r
```

Derive the ordering from the original measurement precision, before any formatting. For exact comparison, retain integer durations and byte counts: for a sample carrying `b` bytes in `d` ticks after headers with `h` ticks to headers, the estimate in ticks is the ratio `(3*h*b + 1_000_000*d) / b`. Compare ratios by value with overflow-safe arithmetic. This also recognizes equal estimates from different input pairs.

Rank all profiles with a comparable confirmed measurement on the current network from shortest estimated time to longest, starting at 1. Use one result per profile. After a repeat confirmation, use the median of that confirmation's estimates. For equal estimates occupying positions `i` through `j`, give every member the arithmetic mean `(i+j)/2`; the next position is `j+1`. No secondary metric breaks a tie. Table filters, group boundaries and sort direction leave the assigned places unchanged. Keep failed, stale and unmeasured profiles unranked.

Reference cases:

- 40 ms at 120 Mbps gives about 187 ms, 500 ms at 300 Mbps gives about 1,527 ms, and 20 ms at 1 Mbps gives 8,060 ms. Their places in this set are 1, 2 and 3.
- Estimates of 200, 200, 300, 400, 400 and 400 ms produce places 1.5, 1.5, 3, 5, 5 and 5. Estimates of 200.1 and 200.2 ms remain distinct even if both tooltips display 200 ms.

## Adaptive parallelism

Use one bounded queue with separate limits for lightweight requests and body transfers, shared across all three core adapters. Start conservatively. Initial tuning values are eight concurrent header probes and two short body samples, with one body sample on a known metered link. Full measurements always run one at a time.

- Adjust limits between batches. For header probes, track valid completions per second. For body samples, track aggregate useful bytes per second. Raise one limit at a time while the corresponding rate improves and response times remain stable. Keep independent hard caps on probes, sockets and test-core processes.
- When extra concurrency adds no useful work, return to the smaller limit. Halve the affected limit when higher load repeatedly inflates response times or stalls multiple previously responsive paths. A single dead server gives no evidence about local congestion. Reassess after capacity changes, including changes within the same mobile session.
- Use a time and byte budget for fast mode, accounting for all concurrent transfers and their outstanding reservations. Use smaller byte budgets on known metered links. The controller also adapts from measurements when a phone hotspot appears as ordinary Wi-Fi. No separate bandwidth calibration download is required.

## Publication and tuning

Stream provisional results tagged with the run and network generation. On completion, atomically publish this run's measured results and coverage. On cancellation, immediately accept the next command, retain the previous committed results, and clean up only the canceled run's resources. Keep successful measurements, adaptive deferrals, timeouts, invalid responses and untested profiles distinguishable.

If a shared prerequisite fails, report one run-level diagnostic identifying the failed stage and known cause. Preserve unaffected confirmed results and mark remaining candidates untested. A broken test runner, missing core, or loss of the host network must never produce a list of failed servers.

The initial limits and stopping rule are tuning hypotheses. Calibrate them against repeated Deep Scans on the same candidate sets. Include stable 300 Mbps, variable tethering, cold starts, high-latency fast servers, and large sets with many unreachable entries. Measure time and bytes to the first confirmed fast profile, the gap to the best confirmed Deep Scan result, and how frequently fast mode misses all of the Deep Scan leaders. Tune for those outcomes together.

Waterdisco supplies the two search orders and the idea of early elimination. Its download deadline can shrink to four times the fastest header response even when the body is progressing well. The independent phase budgets above address that failure. [Waterdisco scheduler](https://github.com/mipselqq/waterdisco/blob/5273bdb4384bccc7778818da537a9f7922638595/src/ui/mainWindow/TestRunner.cpp#L755-L865) · [Waterdisco deadlines](https://github.com/mipselqq/waterdisco/blob/5273bdb4384bccc7778818da537a9f7922638595/core/internal/probe/fallshort.go#L26-L67)

## Regression checks

Use a controlled endpoint or scripted adapter, a controllable clock, and a fixed candidate order or random seed. Run both commands with Deep Scan on and off where applicable. Check the sequence of probe starts, completions, cancellations and published results. A final ranking alone can conceal a scheduling regression.

| Scenario | Expected observation |
|---|---|
| Simulate a missing core before a batch starts, then repeat with the test runner crashing after one confirmed candidate. | The UI reports the actual setup or runner error. No untested candidate becomes a failed server. The confirmed result continues to be attributable to its own measurement. |
| Stream user traffic through active server A while measuring candidate B, then cancel the scan. Repeat in local proxy and TUN modes. | Test transport reaches B directly from the host, and the HTTPS measurement exits through B. User traffic continues through A. Canceling the scan releases only test resources. |
| Block ICMP while the test endpoint accepts a valid HTTPS GET through the candidate. Then allow ICMP and make the endpoint reject GET. | Connection testing succeeds only in the first case. The endpoint observes GET in both cases. The second case yields no successful timing. |
| One candidate responds promptly while other header probes remain pending | Ordinary Speedtest starts with a body sample. By Connection Time can start sampling the successful candidate before the last header probe finishes. |
| A previous probe returned headers in 40 ms. A confirmed candidate takes 100 ms for headers and another 80 ms for 2,000,000 bytes. Both phases fit their own budgets. | The candidate completes at 180 ms and receives a valid body measurement. Crossing 160 ms from request start cannot cancel the transfer. |
| The endpoint sends a 503 with a full body, or a 200 with a truncated body | Neither response yields a confirmed Mbps value or a place among the leaders. |
| Two screening downloads share a bottleneck. A candidate is slow during screening and fast when measured alone. | The shared sample is provisional. No other test traffic overlaps its confirmation. Ranking uses the isolated rate. With repeatable samples, 120 Mbps at 40 ms ranks ahead of 200 Mbps at 100 ms for the reference page. |
| Adding workers improves useful throughput on a stable link. Then capacity drops on the same Wi-Fi and extra workers cause persistent stalls across profiles. | Parallelism rises in the first phase and backs off in the second. One isolated dead profile does not trigger congestion backoff. The configured resource caps hold throughout. |
| The fast scan meets its stopping criterion early, or several workers simultaneously request the last available byte budget | Report actual coverage and the stop reason. Unstarted profiles remain untested. Concurrent reservations fit within the remaining payload budget. With Deep Scan on and no interruption, every selected candidate receives an outcome even when three clear leaders appear early. |
| Cancel A, start B immediately, then deliver A's result and cleanup events. Separately, change networks halfway through a probe. | B can start before A finishes cleanup. Late events cannot publish into B, release B's resources, or overwrite the last committed scan. Old-network samples cannot rank candidates on the new network. The selected VPN profile and connection intent survive both cases. |

### Performance baseline

For scheduler changes, replay the previous accepted version and the proposed version against the same seeded sets of at least 1,000 candidates and the same bandwidth traces. Include a steady 300 Mbps link and tethering with capacity changes within a run. Include unreachable entries, historically fast profiles that have slowed, and fast unknown profiles late in the selection. Use multiple seeds. Obtain the reference ranking from uncontended full measurements on a repeatable link trace.

Record median and 95th-percentile time and payload bytes to the first confirmed member of the reference top three (including ties at the cutoff), the fraction of runs that find none of those three, and the lowest confirmed estimated page time divided by the best reference time. Count misses separately from successful timings. Keep the fixture version, seeds, budgets and scheduler parameters with each baseline. Compare speed, data use and misses together before accepting a tuning change.

The first implementation needs measured baselines. Numerical performance tolerances can be set after measuring repeatability. The behavioral checks above apply from the first implementation.
