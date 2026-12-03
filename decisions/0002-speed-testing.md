# Speed testing large subscriptions

Both speedtest commands visit the entire selection unless interrupted. Their normal mode should find several demonstrably fast profiles early in selections of thousands. Deep Scan gives ambiguous downloads another attempt and repeats close leaders for a more reliable ordering. A scan leaves the active VPN session and chosen profile alone.

Each scan uses isolated test sessions. The core dials the candidate server using the host's network path, including when the active session uses TUN. Send the measurement GET through the candidate's tunnel. Keep the active session available to user traffic throughout setup, testing and cleanup.

## Candidate order

- **Speedtest** starts with a download immediately. Favor previously fast profiles on this network and interleave unexplored candidates from across the selection. Subsequent discovery can use lightweight Connection Time probes.
- **Speedtest by connection time** starts with small HTTPS GETs. Begin the first download as soon as a validated result is available. For subsequent downloads, prefer short waits for headers and favorable history. Give some early measurement slots to slower responders and unfamiliar profiles to account for high-latency paths with good throughput. Defer profiles whose Connection Time points to a slow result and return to them as the scan progresses.
- History guides scheduling. Scope measurements to the profile revision, core, test endpoint and network. After a network change, discard old in-flight results and start estimating capacity again. Reuse an isolated test-core instance for multiple requests to the same candidate.

## Measurement

1. Measure core startup, time to valid HTTP headers, and body transfer separately. Give startup its own allowance. Give the body a fresh time budget when headers arrive. A fast header response from any profile must never shorten another profile's body budget.
2. Use comparable, bounded HTTPS payloads through the candidate's outbound. Validate the response status and requested size. Start with a small download on an unfamiliar path. Increase the requested size when the body arrives too quickly for a sustained estimate, up to 8 MB per transfer. Keep the result from a complete, validated GET. Retry body timeouts with a smaller first payload.
3. Allow only one speed measurement at a time, including short samples. Before starting a download, pause Connection Time probes and drain or cancel their traffic. Requeue interrupted probes. Ambiguous Connection Time failures get another chance.
4. Deep Scan retries other ambiguous downloads once and repeats close leaders in a different order. Use the median of the successful confirmations as specified below.
5. Publish the first confirmed result immediately. Keep measuring until every candidate has an outcome, the user cancels, or a shared prerequisite fails. Report actual coverage.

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

Adapt concurrency for small Connection Time GETs. Cap the window at eight, or four on a known metered link. Start normal scans at the cap to find responsive paths quickly. Deep Scan starts at four, or two on a known metered link. A download uses its own exclusive slot across all three core adapters, through cancellation and cleanup.

Yield to ready downloads after a short discovery grace period, then revisit interrupted and ambiguous probes with their full deadline. During this final pass, let in-flight discovery requests finish to avoid repeatedly restarting slow paths. Compare useful completions per second across active discovery intervals. Retain a wider window when it improves the rate and try a smaller window when it can sustain the rate. Halve the window when multiple previously responsive paths regress in successive observations. A single dead server gives no evidence about local congestion. Keep process and payload limits independent of adaptive decisions.

## Publication and tuning

Stream provisional results and a live Site Rank tagged with the run and network generation. On completion, atomically publish this run's measured results and coverage. On cancellation, immediately accept the next command, retain the previous committed results, and clean up only the canceled run's resources. Keep successful measurements, adaptive deferrals, timeouts, invalid responses and untested profiles distinguishable.

If a shared prerequisite fails, report one run-level diagnostic identifying the failed stage and known cause. Preserve unaffected confirmed results and mark remaining candidates untested. A broken test runner, missing core, or loss of the host network must never produce a list of failed servers.

The initial limits and prioritization thresholds are tuning hypotheses. Calibrate them against repeated Deep Scans on the same candidate sets. Include stable 300 Mbps, variable tethering, cold starts, high-latency fast servers, and large sets with many unreachable entries. Measure time and bytes to the first confirmed fast profile, the gap to the best confirmed Deep Scan result, and how frequently normal mode misses all of the Deep Scan leaders within an observation window. Tune for those outcomes together.

Waterdisco supplies the two search orders and the idea of early elimination. Its download deadline can shrink to four times the fastest header response even when the body is progressing well. The independent phase budgets above address that failure. [Waterdisco scheduler](https://github.com/mipselqq/waterdisco/blob/5273bdb4384bccc7778818da537a9f7922638595/src/ui/mainWindow/TestRunner.cpp#L755-L865) · [Waterdisco deadlines](https://github.com/mipselqq/waterdisco/blob/5273bdb4384bccc7778818da537a9f7922638595/core/internal/probe/fallshort.go#L26-L67)

## Regression checks

Use a controlled endpoint or scripted adapter, a controllable clock, and a fixed candidate order or random seed. Run both commands with Deep Scan on and off where applicable. Check the sequence of probe starts, completions, cancellations and published results. A final ranking alone can conceal a scheduling regression.

| Scenario | Expected observation |
|---|---|
| Simulate a missing core before a batch starts, then repeat with the test runner crashing after one confirmed candidate. | The UI reports the actual setup or runner error. No untested candidate becomes a failed server. The confirmed result continues to be attributable to its own measurement. |
| Stream user traffic through active server A while measuring candidate B, then cancel the scan. Repeat in local proxy and TUN modes. | Test transport reaches B directly from the host, and the HTTPS measurement exits through B. User traffic continues through A. Canceling the scan releases only test resources. |
| Block ICMP while the test endpoint accepts a valid HTTPS GET through the candidate. Then allow ICMP and make the endpoint reject GET. | Connection testing succeeds only in the first case. The endpoint observes GET in both cases. The second case yields no successful timing. |
| One candidate responds promptly while other header probes remain pending | Ordinary Speedtest starts with a body sample. By Connection Time can start sampling the successful candidate before the last header probe finishes. |
| A previous probe returned headers in 40 ms. The next candidate takes 100 ms for headers and another 80 ms for its body. Both phases fit their own budgets. | The sample completes at 180 ms. Crossing 160 ms from request start cannot cancel the transfer. The payload can be increased if the sample was short. |
| The endpoint sends a 503 with a full body, or a 200 with a truncated body | Neither response yields a confirmed Mbps value or a place among the leaders. |
| Several candidates are ready to download or a scan is replaced during a body transfer. | Every speed sample uses the exclusive slot, including resizing requests and tests from the replacement scan. No other test traffic overlaps it. |
| Adding workers improves useful throughput on a stable link. Then capacity drops on the same Wi-Fi and extra workers cause persistent stalls across profiles. | Parallelism rises in the first phase and backs off in the second. One isolated dead profile does not trigger congestion backoff. The configured resource caps hold throughout. |
| Three clear leaders appear early and several responders have been deferred. | Publish the leaders immediately, then finish the remainder of the selection. A subsequent cancellation leaves unstarted profiles untested. |
| Cancel A, start B immediately, then deliver A's result and cleanup events. Separately, change networks halfway through a probe. | B can start before A finishes cleanup. Late events cannot publish into B, release B's resources, or overwrite the last committed scan. Old-network samples cannot rank candidates on the new network. The selected VPN profile and connection intent survive both cases. |

### Performance baseline

For scheduler changes, replay the previous accepted version and the proposed version against the same seeded sets of at least 1,000 candidates and the same bandwidth traces. Include a steady 300 Mbps link and tethering with capacity changes within a run. Include unreachable entries, historically fast profiles that have slowed, and fast unknown profiles late in the selection. Use multiple seeds. Obtain the reference ranking from uncontended full measurements on a repeatable link trace.

Record median and 95th-percentile time and payload bytes to the first confirmed member of the reference top three (including ties at the cutoff), the fraction of runs that find none of those three, and the lowest confirmed estimated page time divided by the best reference time. Count misses separately from successful timings. Keep the fixture version, seeds, budgets and scheduler parameters with each baseline. Compare speed, data use and misses together before accepting a tuning change.

See the [scheduler benchmark](../docs/speedtest-benchmark.md) for the measured baseline and the criteria used to compare prioritization strategies.
