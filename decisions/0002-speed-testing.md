# Speed testing large subscriptions

All four context-menu tests consider the entire selection unless interrupted. **Connection Test** and **Deadline Connection Test** end after the shared parallel probe phase. Publish their header timings and failures without changing throughput measurements or Site Rank. **Speedtest** and **Deadline Speedtest** continue to sequential downloads. The Deadline modes apply Fall Short. Speedtest uses full phase limits, retries ambiguous downloads and confirms close leaders. A scan leaves the active VPN session and chosen profile alone.

Each scan uses test cores isolated from the active session. The core dials the candidate server using the host's network path, including when the active session uses TUN. Send measurement GETs through the candidate's tunnel. Keep the active session available to user traffic throughout setup, testing and cleanup. Connecting, disconnecting, switching the active profile and enabling TUN leave the scan running on the same physical network.

## Candidate order and measurement

1. Probe the entire selection first. Favor profiles with the best comparable saved Site Rank and interleave unexplored profiles from across the selection. Each probe issues a separate HTTPS GET for one byte and validates the response. A probe uses 1.5 s for response headers until an adaptive budget is available and 2 s for its body. The backend refills the probe window as individual requests finish. It sizes the window using the observed rate of validated probes and backs off when widening fails to improve it. When most replies succeed, keep growth modest and leave headroom for the current adaptive deadline. When many probes time out but others succeed, try a wider window and back off if the rate of valid replies fails to improve. Keep the starting window as the minimum so a run of slow profiles cannot serialize the scan. Cap the window at 512, or 64 when the host marks its connection as metered. The host's descriptor limit can lower these caps.
2. Start the download phase after all probes have finished. Try validated profiles in order of fresh time to headers. Speedtest puts inconclusive probes at the end for a full download attempt. Deadline Speedtest also retries inconclusive probes at the end, except those already excluded by an adaptive deadline. Use comparable history to seed the adaptive header limit and choose an initial payload size.
3. Allow only one download measurement at a time across cores and successive operations. Capture time to valid HTTP headers and sustained body rate from the same validated GET. Time to headers includes connection setup and the server's wait before responding. Give core startup its own allowance and start the body deadline when headers arrive. A header measurement can tighten the header budget. Body limits use body measurements.
4. Start unfamiliar paths with a small download. Increase the requested size when the body arrives too quickly for a sustained estimate, up to 2 MB per transfer in Deadline Speedtest and 8 MB in Speedtest. Speedtest retries ambiguous downloads once, with a smaller first payload for body timeouts, and repeats close leaders in alternating order. Keep the result from a complete, validated GET. Use the median of successful repetitions as specified below.
5. Publish each confirmed result as its measurement completes. Keep measuring until every candidate has an outcome, the user cancels, or a shared prerequisite fails. Preserve prior measurements for adaptive skips and report actual coverage. Scope measurements to the profile revision, core, endpoint and network.

Use a shared test process per core for a bounded group of profiles. Each profile has a separate loopback SOCKS port pinned to its outbound. Use the prepared processes for both phases when the selection fits the group and provision larger selections in groups. A network change withdraws in-flight results and invalidates their scheduling feedback.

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

## Fall Short deadlines

The Deadline modes use an adaptive budget for GET headers. Multiply the best comparable time to validated headers by the configured header multiplier. Seed it from comparable history when available. Start with 1.5 s if no comparable result exists. Apply each new budget to requests still waiting for headers, measured from each request's original start. Deadline Speedtest sets a separate body budget for each download by multiplying its projected transfer time at the best fresh confirmed throughput by the configured body multiplier. Use 12 s until the first confirmation. Start the body timer after headers arrive. Apply no floor or cap to either adaptive budget. A timeout caused by a shortened budget is an adaptive skip. The one-byte probe body retains its fixed 2 s validation limit.

Advanced Settings exposes both multipliers independently. Each defaults to 2× and takes effect at the start of the next scan. For example, with 100 ms as the best comparable header result, the default adaptive budget is 200 ms.

## Publication and tuning

Stream provisional results and a live Site Rank tagged with the run and network generation. On completion, atomically publish this run's measured results and coverage. On cancellation, immediately accept the next command, retain the previous committed results, and clean up only the canceled run's resources. Keep successful measurements, adaptive deferrals, timeouts, invalid responses and untested profiles distinguishable.

If a shared prerequisite fails, report one run-level diagnostic identifying the failed stage and known cause. Preserve unaffected confirmed results and mark remaining candidates untested. A broken test runner, missing core, or loss of the host network must never produce a list of failed servers.

The initial limits and prioritization thresholds are tuning hypotheses. Calibrate them against repeated runs with Speedtest on the same candidate sets. Include stable 300 Mbps, variable tethering, cold starts, high-latency fast servers, and large sets with many unreachable entries. Measure time and bytes to the first confirmed fast profile, the gap to the best confirmed Speedtest result, and how frequently Fall Short misses all of those leaders within an observation window. Tune for those outcomes together.

Waterdisco supplies the adaptive deadline model. Its total download deadline can be anchored to the best observed connection time. minip uses distinct header and body phases so a short connection deadline cannot cut off a progressing body. [Waterdisco deadlines](https://github.com/mipselqq/waterdisco/blob/5273bdb4384bccc7778818da537a9f7922638595/core/internal/probe/fallshort.go#L24-L63)

## Regression checks

Use a controlled endpoint or scripted adapter, a controllable clock, and a fixed candidate order or random seed. Run both commands. Check the sequence of probe starts, completions, cancellations and published results. A final ranking alone can conceal a scheduling regression.

| Scenario | Expected observation |
|---|---|
| Simulate a missing core before a batch starts, then repeat with the test runner crashing after one confirmed candidate. | The UI reports the actual setup or runner error. No untested candidate becomes a failed server. The confirmed result continues to be attributable to its own measurement. |
| Stream user traffic through active server A while measuring candidate B, then cancel the scan. Repeat in local proxy and TUN modes. | Test transport reaches B directly from the host, and the HTTPS measurement exits through B. User traffic continues through A. Canceling the scan releases only test resources. |
| Block ICMP while the test endpoint accepts a valid HTTPS GET through the candidate. Then allow ICMP and make the endpoint reject GET. | Connection testing succeeds only in the first case. The endpoint observes GET in both cases. The second case yields no successful timing. |
| Comparable saved Site Rank is available for some candidates | Both commands try a past leader first and give unfamiliar profiles early slots. A fresh validated GET produces both timings. |
| A previous probe returned headers in 100 ms. The next candidate takes 150 ms for headers and 80 ms for its body. Its body fits the independent body budget. | The sample completes at 230 ms. The 200 ms header budget can no longer cancel the body. |
| The endpoint sends a 503 with a full body, or a 200 with a truncated body | Neither response yields a confirmed Mbps value or a place among the leaders. |
| Several candidates are ready to download or a scan is replaced during a body transfer. | Every speed sample uses the exclusive slot, including resizing requests and tests from the replacement scan. No other test traffic overlaps it. |
| The first valid GET shortens the deadline while probes are still waiting for headers. | Apply the new budget to each outstanding probe immediately. Begin speed measurements after probing ends and report adaptive skips separately. |
| Cancel A, start B immediately, then deliver A's result and cleanup events. Separately, change networks halfway through a probe. | B can start before A finishes cleanup. Late events cannot publish into B, release B's resources, or overwrite the last committed scan. Old-network samples cannot rank candidates on the new network. The selected VPN profile and connection intent survive both cases. |

### Performance baseline

For scheduler changes, replay the previous accepted version and the proposed version against the same seeded sets of at least 1,000 candidates and the same bandwidth traces. Include a steady 300 Mbps link and tethering with capacity changes within a run. Include unreachable entries, historically fast profiles that have slowed, and fast unknown profiles late in the selection. Use multiple seeds. Obtain the reference ranking from uncontended full measurements on a repeatable link trace.

Record median and 95th-percentile time and payload bytes to the first confirmed member of the reference top three (including ties at the cutoff), the fraction of runs that find none of those three, and the lowest confirmed estimated page time divided by the best reference time. Count misses separately from successful timings. Keep the fixture version, seeds, budgets and scheduler parameters with each baseline. Compare speed, data use and misses together before accepting a tuning change.

See the [scheduler benchmark](../docs/speedtest-benchmark.md) for the measured baseline and the criteria used to compare prioritization strategies.
