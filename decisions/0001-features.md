# Client features

## Desktop and cores

- Implement Linux first, with native Qt bindings and Qt Quick. Keep platform integration and presentation replaceable for future SwiftUI on macOS, WinUI on Windows, or GTK on Linux. Only implement the Linux Qt frontend now.
- Support Xray, sing-box, and Mihomo through a common connection lifecycle. Adding a core should require a new adapter and its capability information. Keep user-visible behavior consistent across cores.
- Ship the latest stable versions of the three cores together with the application. Refresh the bundled versions for each release. Support a single version per core and provide no rollback mechanism.
- Follow the system theme, provide a tray icon and autostart support, and send the window to the tray when closed. Explicit quit exits the application.

## Linux builds and installation

GitHub Actions must build and publish a Linux archive for each pushed commit on every branch, including intermediate commits in a multi-commit push. Identify each artifact by commit SHA and architecture. Start with x86-64.

Include an executable `install-linux.sh`, the GUI, the three bundled cores, the application icon and required application resources. The installer copies them to persistent install locations and registers a desktop entry for the current user. System installation also installs the privileged TUN helper and its PolicyKit action. Reinstalling updates the application while preserving user state. The desktop entry, autostart and core lookup must work independently of the download or extraction directory.

A user-local reinstall also refreshes existing system TUN components when the bundle includes them and their files differ. Request administrator authorization only for that system update. A first user-local install leaves TUN provisioning to the explicit system install.

Use the same `install-linux.sh` in the source checkout. When a complete bundle is unavailable, build minip and prepare all required files before installing. Reuse Cargo and CMake build outputs for the same checkout and verify cached core archives against the latest stable release checksums before reuse.

CI acceptance check: install the produced archive under a clean user account, remove both the archive and extracted directory, then launch through the installed desktop entry. Verify the GUI starts, the icon resolves and each installed core can run. Publish the tested archive.

## Connection lifecycle

Keep the user's chosen profile, connection intent, and actual connection status distinct.

Every connection test sends an HTTP GET over HTTPS through the profile under test and validates the expected response. This applies to every core and entry point, including manual tests, background verification, recovery and speedtest probes. ICMP echo, TCP connect and HTTP HEAD cannot substitute for GET, including on failure.

- Ask the selected adapter to apply the requested server profile and routing configuration as one operation. An adapter may update its running core or stage a replacement process. A successful server profile switch starts fresh verification, including when the core process is reused. Keep established streams on their original route where the adapter can preserve them.
- Maintain one authoritative state machine for the connection. Model valid transitions explicitly. Derive window and tray status, available actions, and progress from the same state. Show measured progress when the total is known and the current phase or indeterminate progress otherwise.
- Canceling an operation restores the user's prior intent. For a switch from A to B, preserve A where feasible and restore A if the switch already disturbed it. An explicit disconnect clears connection intent and pending reconnects. A newer command always takes precedence over an earlier operation, including its rollback or cleanup.
- Support local proxy and TUN as independent traffic entry points to the same active profile. A new installation defaults both to off. Save each choice and include it in state exports. Migrate the previously saved mode into its corresponding enabled entry point.
- Require at least one entry point to connect. Editing the choices while disconnected prepares the next connection. While connected, apply changes to the current profile, keeping unaffected traffic working where possible. Failure or cancellation preserves the previously applied entry points. Turning off the last entry point disconnects, clears reconnect intent and retains the selection if its profile remains in the list.
- Expose the local proxy for user traffic only while Proxy is applied. TUN can run independently through an internal relay. Run the GUI as the logged-in user. Request privileged authorization through the system dialog. Authorize TUN setup once on first use so routine operation and recovery work unattended.
- Throughout the application, “Connected” requires a successful HTTP GET through the active profile to an external service. Ship a small ordered list of IP lookup services as working defaults. Use the same response for verification and exit IP display whenever possible. A valid response can confirm connectivity independently of IP availability if it matches the service's known success condition. An IP lookup failure leaves the IP unknown. Scope results to the current connection and network. Advanced settings can override the list and restore the built-in defaults. Each entry defines its HTTPS URL and expected response (for example a plain IP or a JSON IP field). A captive portal's generic HTML response cannot confirm connectivity.
- Verification controls the indication only. Traffic assigned to the core continues to enter it while verification is pending or unsuccessful. A failed probe must never trigger direct fallback. Automatic profile substitution follows the subscription disappearance rule below.
- Preserve the selected profile and the user's connection intent across window closure, explicit application exit, crashes, and reboot. On the next launch, reconnect the selected profile if connection was requested. An explicit disconnect persists across launches.
- Recover automatically after suspend, hibernation, network loss and return, and changes between Ethernet and Wi-Fi. Invalidate stale verification and exit IP data, reconcile the core with the current network, and verify again. Retry the selected profile while connection is requested. Automatic server switching is limited to the subscription disappearance case below.

### Crash recovery

An unexpected core exit invalidates its verification immediately. Keep the GUI responsive, show the failure and retry the requested profile with capped backoff while connection intent remains active. Disconnect cancels recovery. On application restart, reconcile any surviving app-owned processes, sockets and TUN resources before starting the requested session.

Regression checks: terminate each core during an active connection and during a speedtest. Verify the GUI survives, the affected operation reports the failure and an unrelated session keeps working. Terminate the GUI during a subscription refresh and relaunch. Verify the last committed data is intact, only one session owns the network resources and Connected requires a fresh GET.

### Active profile verification

Start a verification immediately when the profile becomes active. Until its first result on this network, show Checking. A successful check sets Connected, clears the consecutive failure count and schedules the next check in 30 seconds. A failed check sets Verification failed immediately. After consecutive failures use retry delays of 1, 1, 1, 2, 4, 8, 16, then 30 seconds, repeating 30 seconds until success. A success at any point restores the normal schedule.

Carry a structured outcome from the backend to the UI with the failed stage and the most specific known cause. Distinguish a candidate's unsuccessful GET from a client or core startup failure, a missing network path and a shared test-service outage when identified. When the cause is uncertain, report the observed failure without attributing it to the server. An infrastructure failure invalidates affected live verification and leaves untested candidates without a new server result. Only a fresh profile verification failure, excluding known client or shared infrastructure errors, can trigger subscription failover.

Measure each delay from completion of the previous verification. Allow one active-profile verification at a time. While a scheduled check runs, retain the last result for this session and network. Disconnect cancels the timer and in-flight check. Suspend or loss of the network pauses checks. On resume or network return/change, invalidate the old result and start a fresh check as soon as the active profile has a network path. Ignore late completions from a previous session or network.

Regression check with a controllable clock: exercise the full failure sequence, including two retries at the cap. Recover on one retry, verify the next check waits 30 seconds, then fail and verify retries restart at one second. Switch profiles during a check and confirm that the old result cannot recolor the new row or schedule another check.

Entry point regression check: start with both off, exercise Proxy only, TUN only and both enabled, and restart or restore an exported state in each combination. Confirm that TUN-only operation has no usable public proxy listener, both enabled share the active profile, and disabling the last entry point stops reconnects. Fail or cancel adding TUN while proxy traffic flows and confirm the applied proxy stays available.

## Subscriptions

Importing a subscription creates a source-managed group named after its hostname, or `owner/repository` for a GitHub file URL. The name is assigned on import and preserved on refresh. Separate subscription URLs retain separate identities even on the same host. Its contents change through refresh. A manual group accepts pasted server profiles and multiple subscription URLs. Track ownership by source so refreshing one URL updates only its own entries. Each URL supports automatic updates and uses the same fetch rules as a standalone subscription.

Explicitly removing a subscription removes its profiles, saved measurements and any group it owns. Removing a source from a manual group preserves that group and its other entries. Cancel an in-flight refresh of the removed source. Clear a removed selection and its reconnect intent and disconnect a session using a removed profile.

### Fetching a subscription

Use the same route selection for adding a subscription by URL and for manual or automatic refreshes. Choose the route when the fetch starts. With an active profile, use it as the gateway regardless of which entry points are enabled, including for subscription hostname resolution and HTTP redirects. Verification affects only the connection indicator.

Expose an automatic subscription refresh toggle and interval in Advanced Settings. Run refreshes and speedtests alongside the active core session. Starting, completing, failing or canceling either operation preserves user traffic and the active session. The failover below is a separate connection operation triggered by a failed verification.

| State at fetch start | Expected route |
|---|---|
| A profile is active, including while its connectivity check is pending or has failed | Fetch through that profile. A gateway error ends the fetch without a direct retry. |
| A profile is selected but none is active, or no profile has been selected | Fetch from the host using its normal network route. |

If the bound profile's session disappears during the fetch, report the interrupted operation. Preserve the last committed subscription on failure or cancellation. A new fetch chooses its route from the current state.

### Missing profiles and automatic failover

- When a successful refresh omits the active profile, retain its last usable configuration and mark it as missing from the source. Remove other omitted entries immediately. Clear the mark if the profile reappears. A failed or canceled refresh does not mark profiles missing. If verification of the retained profile continues to pass, keep using it.
- If an active missing profile fails a fresh verification after the refresh that marked it missing, send a desktop notification and choose a replacement. Among compatible profiles still present in their sources or added manually, prefer the best confirmed Site Rank on the current network (lowest place number). Break equal ranks randomly. If no eligible candidate has a rank, choose an eligible candidate at random. Exclude the failing profile and candidates known to be failing on the current network.
- Make at most one automatic switch attempt per disappearance episode. A newer manual command or disconnect takes precedence. If no replacement is eligible, keep the current profile and its normal retry schedule.
- Remove the missing profile once its connection is explicitly stopped or a switch to another profile succeeds. Disabling the last entry point counts as stopping the connection. Clear the selection if it refers to the removed profile. Keep the missing profile available while its connection is being recovered or a switch is still pending.

Regression checks: refresh a source through its active profile while user traffic flows, with and without the active entry present in the new list. If omitted, verify it survives and keeps serving traffic while green. Fail its next verification and check that one notification and one switch are issued, using the best eligible Site Rank or the random fallback when ranks are absent. Verify that the missing profile disappears after a successful switch or explicit disconnect and survives a canceled switch. Repeat with a canceled refresh and with a manual disconnect racing the failed check.

### Subscription request identity

Subscription downloads support configurable client identity. Default to the Happ Desktop Linux compatibility preset for additions, manual refreshes and automatic refreshes. The reference implementation for Happ 4.8.3 produces `Happ/4.8.3/Linux/2611171047514` on odd days of the month and `Happ/4.8.3/Linux/2611171047614` on even days. Pin the version and corresponding format together. These are observations of that release. [UA construction](https://github.com/loss-and-quick/happ-sub/blob/456a0a6189705f6a06c0275b7849bb84f44d04c5/src/happ_request.rs#L220-L231) · [Release constants](https://github.com/loss-and-quick/happ-sub/blob/456a0a6189705f6a06c0275b7849bb84f44d04c5/src/release.rs)

Offer a custom User-Agent and editable device fields for providers that need them. The Happ preset enables device headers (HWID, model, OS and OS version) with a stable app-generated identifier. Allow disabling device headers. Use automatic HTTP and TLS negotiation by default. Apply the identity only to subscription requests, keeping device identifiers scoped to the subscription origin on redirects. Probe services, speedtests and user traffic do not receive these headers. [Happ subscription identity](https://www.happ.su/main/privacy-policy)

### Import and core selection

- Accept diverse subscription formats and test against the user's subscription corpus when supplied. Process servers independently so a malformed or incompatible entry does not prevent importing its valid neighbors.
- Cover every protocol supported by at least one bundled core. Evaluate the entire server configuration, including transport, security settings, and required extensions. Check parameters against the official documentation for the bundled core version. Translate equivalent parameters only when their semantics are preserved.
- Normalize structured single-server outbounds to the same connection settings as server links when their options can be represented. Keep the provider configuration for its source adapter and evaluate translated settings for other adapters, including for previously imported profiles.
- Use the preferred core whenever it can represent the complete configuration. Otherwise choose a capable core using a deterministic ranking based on support quality for that feature combination. A configuration that requires a particular core uses it regardless of preference. Apply a changed core preference to the current connection immediately. If it selects a different compatible adapter, stage that adapter with the current profile, entry points and routing policy. Keep the applied connection available while staging.
- Import Xray provider profiles with a single default `leastPing` or `leastLoad` balancer as one profile. Preserve its eligible outbounds, observation membership, weights and proxied fallback. Use app-owned listeners, routing, DNS and HTTPS observation settings. Provider listener settings and destination rules do not apply. Reject profiles whose selected pool needs external dependencies or a direct fallback.
- Report rejected servers as a warning in the Application log with a `Copy debug info` action. Associate each entry with its redacted link when available and the reason it was rejected. Remove credentials, keys, and subscription tokens before exporting diagnostics.

## Speed testing

Follow the [speed testing decision](0002-speed-testing.md) for scheduling, measurement, cancellation, and regression checks.

## Routing

Ship Direct All and Proxy All. Custom profiles choose a direct or proxy default with ordered hostname and destination IP rules, including portable rules translated from linked sing-box rulesets. Copy Help copies the syntax guide, example and current routing draft together for editing with an AI assistant. All three core adapters compile the same [routing profile syntax](0003-routing.md).

## Portable application state

Export one versioned archive containing a consistent snapshot of **all persisted application state**. Include subscription URLs and credentials, manual profiles, group order and source ownership, routing profiles and local rule assets, all settings and identity values, UI state, traffic counters, measurement history, selected profile and connection intent. Include application-owned secrets stored in the OS keyring as portable values. New persisted fields belong in the snapshot by default. Indicate that the archive contains credentials when choosing the destination.

Import validates the complete archive, stages supported schema migrations, and replaces local state after the user confirms replacement. Failure, cancellation or interruption before commit preserves the prior state. A canceled export leaves the destination intact. Restore autostart and connection intent through normal platform integration. Obtain any required TUN authorization on the destination and freshly verify connectivity there. Saved measurements remain associated with their original network.

Regression check: populate each store, export during a subscription refresh, then import on a clean installation with the original subscription server offline. Groups, credentials, settings, files, counters and history must round-trip from one committed revision. Repeat with a truncated archive and a canceled import over populated local state and verify that the original revision survives.

## User interface

Follow the [desktop interface specification](0004-ui.md) for tray routing profiles, restart, settings, subscription views, core explanations, Site Rank, selection, and rendering targets.
