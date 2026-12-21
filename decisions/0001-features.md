# Application decisions

## Desktop and cores

Linux, Windows and macOS share one Qt Quick client and [backend protocol](../docs/backend-protocol.md). Keep presentation and OS integration replaceable. The backend owns lifecycle, available actions, defaults, import, adapter selection, [routing](0003-routing.md) and [measurements](0002-speed-testing.md). The client follows [native desktop conventions](0004-ui.md).

Xray, sing-box and Mihomo share one connection lifecycle. Isolate native formats, capabilities, configuration and runtime controls in adapters. Bundle one current stable version per core at each release, without a rollback mechanism. Verify mappings against that version's documentation.

## Linux builds and installation

Publish a tested Linux archive for every pushed commit on every branch, including intermediate commits. Identify it by SHA and architecture, starting with x86-64. CI verifies launch, icon and all cores under a clean account after removing the archive and extracted directory.

Use one executable `install-linux.sh` for bundles and source checkouts. Build missing components before installation, reuse local builds and verify cached core archives against current release checksums. Install resources persistently so the desktop entry, autostart and core lookup survive removal of the checkout. Preserve user state on reinstall.

System installation provisions the privileged TUN helper and PolicyKit action. A user-local reinstall refreshes existing system components only when supplied files differ, requesting authorization for that update. First-time provisioning requires system installation.

## Windows builds and installation

`install_windows.ps1` builds minip from the current checkout and installs it with desktop and Start menu shortcuts. Never substitute a downloaded minip release for the local source.

Publish an x86-64 installer per pushed commit. Install Qt, the client, backend, three cores and TUN service under Program Files. Keep state and startup preferences per user. Only the installer and first TUN authorization require elevation. Grant access by Windows SID and lease system-wide capture to one local backend connection at a time. Stop capture on disconnect, backend loss or service shutdown.

## macOS builds and installation

Build an application archive per pushed commit and architecture, including the shared Qt client, its Qt frameworks, plugins and QML modules, Rust backend, network observer, TUN helper and three cores. Support Apple Silicon and Intel. Use the current SDK on each architecture and let the highest deployment requirement in the bundle determine its minimum OS.

Keep user data outside the application. One `install-macos.sh` handles local installs, system installs and archives from source. Only system installation provisions the launchd service. A local reinstall can update existing TUN components. Authorize the console user through the system dialog and scope the tunnel to the backend’s live socket. Explain that TUN affects system-wide routing.

## Connection lifecycle

Keep selection, requested connection and applied session distinct. Persist selection, entry points and intent across exit, crashes and reboot. Disconnect clears reconnect intent. Cancel restores the prior intent. A newer command takes precedence over rollback and cleanup.

Apply profile and policy together. Preserve working traffic during staging and restore the previous session on failure or cancellation. Reconcile owned processes, sockets and TUN resources before recovery. After core exit, suspend or network change, invalidate verification and exit IP. Retry the requested profile with capped backoff when a path exists.

Proxy and TUN are independent entry points to one profile. Both default off. Migrate the old mode to its corresponding switch. Require at least one to connect. Apply changes to the current session or save them for the next connection when idle. Disabling the last entry point disconnects and keeps a valid selection. Expose a user proxy listener only when Proxy is applied. TUN can use a private relay. Keep the GUI unprivileged and authorize TUN through the system dialog once for unattended recovery.

### Active profile verification

Every connectivity test requires a validated HTTPS GET through the target profile. Use an ordered, configurable list of services with explicit response expectations. Reuse the response for exit IP when possible. A valid response can confirm connectivity without yielding an IP. Generic captive portal HTML, TCP handshakes, HEAD and ICMP cannot confirm it.

- Check immediately on activation, profile switch and network return. Scope results to the session and network. Allow one check at a time and retain the last result during routine rechecks.
- Measure delays from completion. Success resets the failure count and schedules a check in 30 seconds. Report failure immediately and retry after 1, 1, 1, 2, 4, 8, 16, then 30 seconds repeatedly. Pause offline or suspended. Disconnect cancels the timer and check.
- Report stage, scope and known cause. Distinguish profile failures from client, network and shared service failures. Leave untested profiles unclassified. Verification affects indication only. Never fall back to direct traffic on failure.

## Subscriptions

Subscriptions and [remote rulesets](0003-routing.md#remote-rulesets) share one configurable batch limit. Start the next batch after the current one drains.

Each URL owns its entries independently, including in manual groups. Name standalone groups once from the hostname or GitHub `owner/repository`. Refresh only that source and preserve its name. Configure automatic refresh by source and interval, optionally honoring the provider's interval.

Bind additions and refreshes to the active gateway at fetch start, including DNS and redirects, regardless of entry points or verification. Use the host route only when no session is active. Gateway loss interrupts the fetch. Never retry directly. A newer refresh supersedes the earlier one. Failure or cancellation preserves committed data and user traffic.

Explicit removal cancels refresh, removes the source's entries, measurements and owned group, stops affected sessions and clears invalid selection and intent. Preserve manual groups and unrelated entries.

### Missing profiles and automatic failover

A successful refresh removes omitted profiles immediately except for the active one. Mark that profile missing and retain its configuration through recovery and pending switches. Clear the mark on reappearance. Remove it after explicit stop or successful replacement.

Only a fresh profile-scoped verification failure after disappearance can trigger automatic substitution. Notify the user and attempt at most one switch per disappearance. Exclude missing, incompatible and known failing candidates on this network. Prefer the best comparable confirmed Site Rank. Choose randomly among ties or among eligible candidates if none have a rank. A matching failed Connection Test can exclude a candidate while preserving its rank. Without a replacement, continue normal retries. Manual commands take precedence.

### Subscription request identity

Default to Happ Desktop Linux compatibility. Pin the [User-Agent construction](https://github.com/loss-and-quick/happ-sub/blob/456a0a6189705f6a06c0275b7849bb84f44d04c5/src/happ_request.rs#L220-L231) and [release constants](https://github.com/loss-and-quick/happ-sub/blob/456a0a6189705f6a06c0275b7849bb84f44d04c5/src/release.rs) together. For 4.8.3 use `Happ/4.8.3/Linux/2611171047514` on odd days of the month and `Happ/4.8.3/Linux/2611171047614` on even days.

Scope identity to subscription requests and device headers to the original origin. Use a stable app-generated HWID with editable device fields. Allow custom User-Agent and disabling device headers. Default HTTP and TLS negotiation to automatic.

### Import and core selection

- Preserve valid neighbors of rejected entries. Log one warning with redacted links and reasons. Strip credentials, keys and tokens from copied diagnostics.
- Target every protocol supported by a bundled core. Evaluate the full transport, security and extension requirements. Preserve native provider configuration and normalize representable single-server outbounds for other adapters, including previously imported profiles. Translate only equivalent semantics.
- Prefer the requested core when fully compatible. Otherwise rank capable adapters deterministically by support quality. Apply preference changes immediately, staging any replacement with the same profile, entry points and routing.
- Treat a single default Xray `leastPing` or `leastLoad` pool as one profile. Preserve eligible outbounds, observation membership, weights and proxied fallback. Use app-owned listeners, routing, DNS and HTTPS observations. Reject external dependencies and direct fallback.

## Portable application state

Export one versioned snapshot of every persisted field at a single committed revision, including portable keyring secrets, credentials, local rule assets, ownership, identity, UI state, counters, network-scoped history and connection intent. Warn about credentials. Canceled exports preserve the destination.

Validate and stage migrations before confirmed replacement. Failure, cancellation or interruption before commit preserves local state. Reconcile autostart, TUN authorization and requested connections on the destination. Verify the new session afresh.
