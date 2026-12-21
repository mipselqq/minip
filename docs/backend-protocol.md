# Desktop backend protocol

Protocol **1** uses newline-delimited UTF-8 JSON over a single child process's standard input and output. Start `minip-backend` as a child process, read stdout continuously, and keep stderr separate. A state directory has one backend owner. Send requests with an unsigned integer `id`; replies carry the same number in `reply`. Backend-issued operation and session numbers belong to that process. Events can arrive before their command's reply.

The first line is a `hello` event with `protocol:1`, `proxy:null`, `max_request_bytes`, a `capabilities` array and a static `catalog`. The current capabilities are `core_logs`, `connection_modes`, `session_traffic`, `speedtest`, `defaults` and `settings_context`. The GUI and backend ship together. Both desktop clients require the limit and the catalog at startup and reject older handshakes that lack them. Use the catalog for the lifetime of that backend process.

- `cores` lists the adapters in preference-menu order. Each has a stable `value` used in settings, sessions and logs, a display `name` and a plain-text `description`. The adapter decision for a profile comes from its snapshot row.
- `routes` lists read-only built-ins with `id`, `name` and `text`. Append the snapshot’s custom `rules` to this list. Initialize new drafts with `new_route_text`.
- `routing_help` is the complete Copy Help prefix including its final newline. Append the editor draft verbatim, even when empty or invalid.

Request a snapshot after hello. Clear all live verification and active-session UI when stdout closes. For explicit exit, send `quit`. For restart, wait for the child to exit and start a fresh process. Selected profile, both configured modes and connection intent persist on exit. An explicit `disconnect` clears the request.

## Commands

| `command` | Other request fields | Successful `data` |
|---|---|---|
| `snapshot` | | Current frontend snapshot |
| `session_traffic` | Optional `enabled`: defaults to true | Current relay traffic sample, or null when disabled or without a usable session |
| `subscribe_core_logs` | `enabled`: boolean, optional `after`: last seen sequence, default 0 | null |
| `defaults` | | Default settings object with the installation's current HWID |
| `settings_context` | | `defaults`, `max_refresh_parallelism` and the current `happ_user_agent` preview, independent of the selected preset. Request on opening settings. |
| `select` | `profile`: ID or null | null |
| `connect` | `profile`: ID. Legacy clients may pass `mode`: `proxy` or `tun` to select that single mode for the connection. | `operation` |
| `set_modes` | `proxy` and/or `tun`: booleans. Omitted choices retain their desired values. | `operation` when staged, otherwise null |
| `authorize_tun` | | `operation` for retrying the pending combination after a dismissed authorization |
| `disconnect` | | null |
| `verify` | | `operation` for the one current verification |
| `speedtest` | `profiles`: captured profile IDs, optional `with_deadlines` and `probe_only` (both default to false) | `operation` |
| `clear_stats` | `profiles`: captured profile IDs | null. Remove saved measurements, outcomes and traffic totals for those profiles. A running scan reports its progress normally and excludes those profiles from result publication. Its snapshot lists excluded IDs in `scan_cleared`. |
| `scan_ranks` | `operation`, `network_generation` | Current rank checkpoint for that scan, or null if the scope has expired |
| `create_group` | `name` | `group`: ID |
| `reorder_groups` | `groups`: array of every group ID in desired order | null |
| `inspect_paste` | `text` | Read-only. `subscriptions` counts HTTP(S) URL candidates if every nonblank line is one, otherwise zero. Let users edit a single candidate before download validation. Discard previews superseded by a newer import action. |
| `import_text` | `text`, optional `name` | With a name, commit a new manual group and local profiles together. Without a name, require standalone URLs and add each as its own source-managed group. Returns the same fields as `paste`. |
| `paste` | `group`: manual group ID, `text` | `rejected`, `operations` and optional `remaining` if further fetches could not start |
| `add_subscription` | `url`, optional `group`: manual group ID | `operation` |
| `refresh` | `source`: ID | `operation` |
| `remove_source` | `source`: ID | null |
| `remove_sources` | `sources`: nonempty array of source IDs | null. Remove all listed sources in one revision. |
| `source_urls` | `sources`: ordered array of source IDs | `subscription_urls` in request order. Contains credentials. |
| `undo` | | `undone` is true if the latest group edit was reversed, false for empty history. |
| `source_automatic` | `source`: ID, `enabled`: boolean | null |
| `save_routing` | `route`: existing custom ID or null for a new profile, `name`, `text` | `route`: ID. Names are unique after trimming and case normalization. |
| `remove_routing` | `route`: custom routing profile ID | `operation` when switching an active session to Proxy All before removal, otherwise an empty reply |
| `apply_routing` | `route`: `direct_all`, `proxy_all`, or custom ID | `operation` if asynchronous, otherwise null |
| `inspect_rulesets` | `text`: editor draft, `route`: ID or null | `rulesets`: source line and translated text, or null text for an unresolved link |
| `refresh_rulesets` | `text`: editor draft | `operation` |
| `apply_settings` | `settings`: complete object from the snapshot with the requested edits | `operation` if a connection update starts, otherwise null |
| `set_ui` | `value`: JSON value | `ui`: saved value. This acknowledgement does not invalidate the profile snapshot. |
| `profile_url` | `profile`: ID of the row being copied | `url`: original or generated connection URL. Contains credentials. |
| `share` | `group`: ID | `subscription_urls`, `profile_links` and `manual_profiles`. Contains credentials. |
| `export` | `path`: absolute destination outside the live state directory | `operation` |
| `preview_import` | `path`: absolute source | `operation` |
| `import` | `token`: token from completed preview, after confirmation | null |
| `cancel` | `operation`: backend operation number | null |
| `quit` | | null |

```json
{"id":1,"command":"snapshot"}
{"id":2,"command":"create_group","name":"Travel"}
{"id":7,"command":"set_modes","proxy":true,"tun":true}
{"id":3,"command":"connect","profile":"<profile ID>"}
{"id":4,"command":"speedtest","profiles":["<profile ID>"],"with_deadlines":true}
{"id":5,"command":"cancel","operation":7}
{"id":6,"command":"disconnect"}
```

Check the serialized UTF-8 request including its newline against `max_request_bytes` (32 MiB) before writing. The backend discards an oversized line and emits an uncorrelated `diagnostic`, then resumes reading. A normal reply contains `ok:true` and `data`. An error reply contains `ok:false` and `failure`. Treat added fields, phases, events and commands as backward compatible extensions.

`settings.background_balancing` defaults to false. When false, an Xray pool uses its configured fallback outbound for connections and tests. When true, Xray runs the pool's balancer and its observatory. Changing the setting restarts an active pool and cancels any in-progress scan containing a pool.

`settings.block_quic` defaults to false. When enabled, only Proxy destinations in the applied policy reject UDP/443, including a Proxy default. Direct destinations and the private gateway are unaffected. On an active connection, `apply_settings` stages this flag with routing and returns an operation. Read the committed value from `snapshot` after completion. Cancellation or failure retains the previous flag.

## State, events and cancellation

`groups[].profile_count` is the number of stored profiles in that group, including retained profiles marked missing.

`snapshot` includes `revision`, `connection`, `settings`, `groups`, `sources`, `profiles`, `routing`, `rules`, `ui`, the effective subscription `user_agent`, and the scan fields below. Profiles and groups arrive in stored order. Profile rows carry `id`, `group`, nullable `source`, `name`, `protocol`, `has_profile_url`, `missing`, `adapter` (core and explanation), `rx` and `tx`. An active row uses the actual core from the connection event. A `state_changed` event carries the committed revision and a domain. A client can coalesce those events into a request for the latest snapshot.

`select` updates persisted selection while disconnected. Each client keeps transient table selection independently and can call `connect` on any row. `connection` events and snapshots share these fields.

- `intent` contains `selected` (ID or null), `requested` and `modes` (the `proxy` and `tun` booleans). `phase` is `disconnected`, `waiting_for_network`, `starting`, `active` or `recovering`. `pending` is an operation ID during a switch and `pending_intent` contains its desired intent. Both fields are null when no connection change is pending. `cleanup` counts resources still closing in the background. `failure` and `retry_in_ms` are nullable.
- `can_connect` indicates whether a profile may be activated with the desired entry points. `can_disconnect` includes pending connections and recovery. Use the same values for menus, tray and toolbar.
- `indicator` is null or contains `profile` and `state` for the table and tray. States are `checking`, `connected`, `verification_failed` and `unavailable` (client, network or service failure during verification). While waiting for the host network, the requested profile has the failed indicator even without an active session.
- `network` carries a hashed `key`, runtime `generation`, `interface`, `suspended` and `metered`. Review network-scoped results only against the current generation or persisted key as appropriate. On Linux, TUN transport and scans follow the lowest-metric usable default in the host's main routing table, IPv4 first and IPv6 otherwise. Equal metrics retain kernel order. Minip ignores its own capture routes, gives no preference to Ethernet or Wi-Fi and leaves host route metrics and filtering settings unchanged.
- `active` is null until a core is ready. It contains `session`, `profile`, `core` (`xray`, `sing_box`, `mihomo`), the applied `modes` booleans, `proxy` (the bound loopback address when Proxy is applied, null otherwise), applied `routing`, `health`, `checking`, nullable `check_in_ms`, and live byte deltas `rx` and `tx`. Committed byte totals are in the profile rows. Use the same active profile and health for table and tray.
- `health.state` is `checking`, `connected`, or `verification_failed`. Connected carries `result` with service index, nullable exit `ip` and `headers_us`. A failed check carries `failure`. Routine rechecks retain the last health until a result arrives. Traffic continues through the selected policy after a failed verification.

New installations start with both modes off. Configuring modes while disconnected saves the choices for the next connection. `connect` requires at least one mode. Turning off the last mode clears the connection request and scheduled retries. The selection is retained if its profile remains in the list. While an entry point change is pending, the client can show the requested combination from `pending_intent`. A failed or cancelled change preserves the previous applied combination. After `authorization_required`, send `authorize_tun` to retry the same profile and mode combination.

The public Proxy listener and the unadvertised TUN relay both send policy-routed traffic through one active core. The core's separate forced-profile gateway serves verification and subscriptions in either mode. A verified result requires a validated HTTPS GET through that gateway. Mode changes reuse an active session when it has the required network configuration. Adding TUN to a core started without a physical-interface bypass stages a core configured for capture before replacing the previous session. Established connections to the old core end when it closes. An entry point removed from a reused session closes its own streams.

Cancelling a staged connection restores its prior intent. Cancelling a manual check drops the request and resumes the normal timer. A core exit clears live health and starts recovery if connection is still requested. Linux route/address notifications and logind sleep signals invalidate old results. A disconnect or core replacement invalidates any refresh bound to its old gateway.

Applying a routing policy or refreshing an active ruleset can retain the current session ID when the adapter supports live reload. The connection event keeps the last committed `active.routing` during the operation and publishes the new value after acknowledgement and persistence. Existing streams keep their previous route. A cancelled operation can leave rollback running in the background, reflected in `cleanup`. An unsupported live change uses normal session replacement with a new session ID. A server profile switch gets a new logical session ID even when the adapter updates the same process, and requires a fresh GET through the new profile. Core logs retain their process launch identifiers. Updating the preferred core triggers a connection transition immediately if the new preference selects a different compatible adapter for the requested profile.

Operation events contain `operation` and `phase`. Terminal phases are `completed`, `failed` and `cancelled`. Inspect `data` or `failure`. Nonterminal phases currently include `starting_core`, `applying_modes`, `applying_routing`, `applying_profile`, `authorizing_tun`, `setting_up_tun`, `verifying`, `queued`, `fetching`, `scanning`, `reading_archive` and `writing_archive`. These phases are indeterminate except where events supply measured work or a total. A failed operation or reply has a `failure` object with `scope`, `stage`, `cause`, a redacted `message`, and a one-based `line` for routing syntax errors.

`scope` can be `profile`, `client`, `network`, `service` or `operation`. Common causes include `missing_core`, `start_failed`, `authorization_required`, `process_exited`, `session_interrupted`, `host_network_unavailable`, `network_changed`, `timeout`, `request_failed`, `invalid_response`, `http_status`, `invalid_input`, `io` and `cancelled`. An observed GET failure describes the observed stage without attributing the cause to the proxy server. A trusted HTTPS service returning HTTP 503 produces a service-scoped failure. Use a distinct client/system status for known infrastructure failures.

## Connections traffic

The `session_traffic` capability supplies an on-demand sample for the active session in both Proxy and TUN modes. Collection starts disabled. While the Connections tab is visible and the window is in the foreground, send `session_traffic` without arguments to enable observation and obtain a sample. Later requests sample the same observation period. When the tab or window goes to the background, send `enabled:false` to stop SOCKS observation and discard its diagnostic rows and counters. Resume starts a fresh observation period. Regular forwarding and persisted profile counters continue independently. The backend has no sampling timer or connection events for this feature.

```json
{"id":30,"command":"session_traffic"}
{"reply":30,"ok":true,"data":{"session":7,"scope":"relay_tcp_since_enabled","connections":[{"id":3,"destination":"example.invalid:443","route":null,"transport":"tcp","ingress":"tun","rx":1024,"tx":128}],"relay":{"rx":3072,"tx":256},"proxy":{"ip":"192.0.2.1","rx":null,"tx":null,"peak_rx_mbps":null},"host":null}}
{"id":31,"command":"session_traffic","enabled":false}
{"reply":31,"ok":true,"data":null}
```

- Use `session` to discard responses for a previous active session. Row IDs are unique inside a session and are independent of destination. `ingress` identifies the public `proxy` listener or the `tun` relay. A row is listed after the no-auth SOCKS5 CONNECT reply succeeds and remains while the relay is open. The destination is the requested host and port, with IPv6 in brackets. It can be null if the name cannot be represented safely. A core can subsequently refine the destination or fail its upstream dial.
- Scope `relay_tcp_since_enabled` includes only TCP streams accepted while observation is enabled. Connections already open at the beginning of observation stay absent. An empty list means no observed open connections. The two listeners are bounded to 512 streams each. `rx` and `tx` count bytes forwarded towards and from the client after the SOCKS handshake, respectively. `relay` includes payload from observed connections that have since closed. Probes, downloads and subscription fetches use separate listeners and are excluded.
- `route` is available only when the applied policy has a single unconditional route. It is null for selective policies and observations spanning a live policy change. The Proxy card gets measured `rx` and `tx` when the entire observed scope routes through the profile. For other policies those counters are null. `proxy.ip` is the current verified exit IP, or null. Host-wide data and peak rates are unavailable.
- The common relay observes TCP CONNECT for Xray, sing-box and Mihomo without depending on core logs. UDP ASSOCIATE control messages are forwarded without observation. The datagrams do not pass through this TCP relay. Xray's aggregate statistics do not give this live connection list. Mihomo and sing-box expose connection trackers through their Clash APIs, but using their UDP, chain or rule data would require separate adapter integrations and correlation with the application's session and ingress. The backend does not enable these APIs for this feature.

## Subscription, routing and state operations

`settings.refresh_parallelism` sets a shared batch size for subscriptions and rulesets, including missing links during startup. The default is 20 and the allowed range is 1–64. Once a batch fills, the next batch waits for all its requests to finish or be cancelled. A subscription operation moves from `queued` to `fetching` when it acquires a slot. Either phase is cancellable.

Each distinct ruleset URL is fetched once per operation. Manual refresh and startup require every link to succeed. Scheduled refresh keeps failed links at their previous versions, reports failures and applies successful updates together.

Subscription fetches choose their route at operation start. An active session routes the complete GET and redirects through its forced-profile gateway, using proxy-side name resolution. Without an active session the host resolves and dials. Session interruption ends the fetch. The Happ preset uses a pinned 4.8.3 identity with UTC+3 day parity. Device headers and URL basic auth stay within the original origin. Parser diagnostics carry a one-based `entry`, a redacted `reason` and an optional `link` containing only the scheme and safely parsed endpoint. The original link, URL credentials, path, query and fragment are excluded from diagnostics.

A refresh commits only the affected source, marking an omitted active profile missing and removing all other omitted entries. A newer refresh supersedes a pending refresh of that source. An exact configuration match or an unambiguous same-name, same-protocol, same-endpoint update retains the existing profile ID. A fresh profile-scoped GET failure on a missing active entry can emit `notification` with `kind:missing_profile_verification_failed`, the failed profile's `profile` ID and `name`, and optional `replacement` with ID and name. The client displays the desktop notification. Client, network and service failures alone cannot trigger that switch. The replacement is selected from eligible profiles by current-network measurement or by random choice. A profile-scoped failure from a matching committed Connection Test excludes a candidate even when its previous Site Rank is retained.

An explicit disconnect or a successful switch removes a departing missing profile and its measurements in the same revision as the connection change. The backend emits `state_changed` so clients can refresh the profile list and group counts.

`remove_source` removes the source, its profiles and their stored measurements in one revision. It removes the group when that source owns the group. In a manual group, other sources and manually added profiles stay. A refresh of the removed source is cancelled. If one of its profiles is selected, clear that selection and its reconnect intent. An active session using a removed profile stops.

Both bulk commands reject unknown source IDs without partial results. The backend keeps up to 32 group edits in memory in command order. Creating a group, adding a source, importing or pasting, reordering groups and removing one or more sources each count as one edit. Undo cancels unfinished downloads from that addition and removes its committed entries. Undo of removal restores the original IDs, configurations, order and saved measurements without reconnecting. Refreshes, connection changes and settings remain independent. Replacing application state or restarting the backend clears the history.

The built-in routing IDs are `direct_all` and `proxy_all`. Profiles store the original text. The backend validates the syntax before accepting an edit or apply and changes the applied ID after startup succeeds. Save an edit of the currently applied policy under a new ID, then apply that ID. Copy Help uses the frontend's current draft and `catalog.routing_help`. The `resolving_rulesets` phase precedes core startup if an `srs:` link requires downloading and translation. `refreshing_rulesets` downloads draft or scheduled ruleset links. `inspect_rulesets` reads the applied rules or cached translation locally. The `auto_refresh_rulesets` setting enables automatic updates of saved links. `ruleset_refresh_interval_secs` sets the interval independently of subscriptions and defaults to 3600 seconds. Manual groups treat standalone HTTP(S) lines in plain link lists as subscription URLs. Structured JSON and YAML documents are parsed whole, including URL-valued fields. Use `http-proxy://` or `https-proxy://` with an explicit port for an HTTP proxy share link.

An export captures one committed snapshot and publishes via a same-directory atomic rename. Import preview validates the full archive and returns the schema and source/profile/group counts, persisted connection intent, `credentials:true`, and a confirmation token. Treat the archive as a credential-bearing file. Until confirmation, the local state remains untouched. Restore autostart through the backend and reverify the selected profile on the destination. Cancelling preparation preserves the destination and current state. Application-owned credentials are stored in the private state, so the current schema has no separate keyring store to migrate.

State and exports use schema 2. A schema 1 file maps its saved `mode` to the corresponding enabled checkbox and preserves its selected profile and connection request. A schema 1 intent with the old default Proxy mode, no profile and no connection request migrates to both modes off.

## Speedtest data

All four modes use `speedtest`. Pass `probe_only:true` for Connection Test and `false` for Speedtest. Set `with_deadlines:true` for Deadline Connection Test or Deadline Speedtest. All modes start with the same parallel one-byte GET probes. The backend starts with the best comparable saved results interleaved with unexplored profiles, refills the probe window after individual completions, and adjusts its width from successful GET completions per second. It opens up to 512 concurrent probes, or 64 on a metered network. The host descriptor limit can lower these caps. The test process for each core serves multiple profiles through loopback SOCKS ports pinned to their outbounds. Both phases reuse the prepared processes when the selection fits in one group. Larger selections use bounded groups. Linux binds test-core transport to the physical interface. A proxy with a literal loopback endpoint uses the loopback interface independently of other candidates.

Connection Test modes publish their probe outcomes and finish after that phase. In the second phase of either Speedtest, the backend sorts successful probes by fresh time to headers and runs one throughput measurement at a time. Inconclusive probes follow in the original history-aware order. Each sample uses the same validated HTTPS GET for time to headers and throughput. Requests use the configured endpoint with a `bytes` query parameter and require an HTTP 200 response with exactly that much uncompressed payload. Speedtest uses fixed phase limits, retries ambiguous downloads, and confirms close leaders. The Deadline modes can skip a profile at an adaptive deadline. The next scan waits for the previous scan’s owned processes to stop before starting network work.

`scan_progress` events report `operation`, `network_generation` and `result`, with profile ID and an `outcome` of `screening`, `confirmed`, `failed`, `deferred`, `probed` or `probe_failed`. The last two apply to Connection Test modes. `probed` carries `headers_us` and `probe_failed` carries a scoped `failure`. Neither changes throughput results or Site Rank. Their committed outcomes are scoped to the profile revision, core, endpoint and network. Screening includes phase timings and bytes, confirmation includes the full `measurement`, and failures include a scoped `failure`. Fall Short emits `deferred` with the affected `stage` when a shortened deadline excludes a candidate. This outcome leaves its committed history eligible for ranking. The terminal operation includes `coverage` with `total`, `attempted`, `confirmed`, `stop` and optional nonzero `skipped`. The stop reason is `fall_short` when the run finishes with adaptive skips. An infrastructure failure ends the run with one diagnostic and commits measurements already confirmed. Explicit cancellation commits received `confirmed`, `probed` and `screening` results together with `coverage.stop` set to `cancelled`. Only confirmed downloads affect Site Rank. Keep screening estimates marked with `~` when no confirmed measurement exists. Other profiles retain their previous data. A replacement scan or network change withdraws pending results.

A snapshot exposes `scan` (current operation or null), `scan_with_deadlines`, `scan_probe_only`, `scan_coverage`, `scan_outcomes` and committed `ranks`. Coverage describes the latest committed scan. Outcomes retain scoped results for profiles outside a partial scan. An adaptive skip can carry `last_failure_key` for the previous profile failure. During failover the backend compares conclusive scans with active checks by observation time. While a scan is active, `scan_ranks` and `scan_rank_revision` provide the current live ranking and its sequence. Revision zero starts with the committed ranking. A terminal operation with coverage is followed by a `measurements` state change for committed data. Keep the live view until that snapshot arrives, including for a `cancelled` event with coverage. Cancellation without coverage restores the previous committed view.

Live `scan_ranks` events carry `operation`, `network_generation`, `revision`, zero-based `offset`, `last` and up to 128 `changes`. A row carries `profile`, shared `place`, `estimated_ms`, `headers_us` and `mbps`. A change containing just `profile` removes its rank. The backend coalesces changes over 100 ms. Apply a revision after its contiguous chunks arrive, and ignore stale scopes and revisions. Use the rank-only command with the current operation and network generation to replace the live ranking after a gap. Its reply contains the same scope fields, `revision` and `ranks`. Scan metrics include `rank_revision` so clients can detect a missed final chunk. A foreground snapshot also supplies a fresh checkpoint.

Rank is global across groups and uses comparable measurements on the current network. Measurements incorporate profile configuration revision, core, endpoint, and network key. Keep ranks independent of visual filtering and sorting.

A `scan_metrics` event carries `operation`, `network_generation`, `elapsed_ms` and `metrics`. While running, the backend sends changed counters at most four times per second, plus one final update before publication. The snapshot exposes the current counters as `scan_metrics` and elapsed time as `scan_elapsed_ms`. The start event carries `with_deadlines` and `probe_only`.

- `phase` is one of `preparing`, `probing`, `download`, `confirming`, `finished` or `failed`.
- `total` is the selection size. `attempted`, `confirmed`, `failed` and `fall_short_skipped` count distinct profiles. Add confirmed, failed and skipped for settled work. In probe-only runs, `confirmed` counts valid probe replies.
- `probe_window` is the current parallel probe target and `probe_peak` is the highest number of outstanding probes observed. `probe_started`, `probe_finished` and `probe_valid` count probes launched, probes settled and responses validated. Probes alone do not add a ranking result.
- `download_requests` counts all sequential samples, including resized downloads and repeated confirmations. `retries` counts ambiguous attempts scheduled for retry. `payload_bytes` counts HTTP body bytes read across requests, including partial responses.
- `listener_readiness_ms` and `listener_check_ms` identify startup limits. `body_ms` is the body timeout for the current or most recent request and defaults to the upcoming phase's limit on entry. `min_header_ms` and `max_header_ms` report the range of header limits currently applied to outstanding requests. When no request is waiting for headers, both report the budget that applies to the next request in the current phase.

A one-byte probe has a fixed 2 s body budget. The Deadline modes use 1.5 s for headers until comparable history or a validated response supplies a result. The adaptive header budget is the best comparable result multiplied by `settings.deadline_multipliers.headers` and applies to outstanding requests from their own start times. The independent download body limit is the projected transfer time for the requested bytes at the best fresh confirmed rate, multiplied by `settings.deadline_multipliers.body`. Before the first confirmed download use 12 s. Both multipliers default to 2 and are captured when a scan starts. Neither adaptive duration has a floor or cap. Ordinary Speedtest uses fixed download phase limits of 8 s and 12 s. Each body timer starts after headers arrive.


## Core logs

The `core_logs` capability advertises opt-in replay and live updates through the same stdout protocol. Log events are off until subscribed. The backend still collects a rolling, process-local buffer of 512 sanitized entries. Send the following when opening the tab. Use the last processed sequence as `after` to resume without duplicates. Reset the cursor when starting a new backend process.

```json
{"id":20,"command":"subscribe_core_logs","enabled":true,"after":17}
{"reply":20,"ok":true,"data":null}
{"event":"core_logs","data":{"entries":[{"sequence":18,"timestamp":"2026-12-03T08:13:27.410Z","core":"sing_box","source":"active","instance":"b2cccbec-fb5c-4915-a7c8-386ff6c04652","session":7,"operation":7,"profile":"ee8077bd-30a8-4008-a8bc-925cef400c42","stream":"stderr","severity":"warn","message":"connection refused"}],"cursor":18,"missed":0,"dropped_total":0}}
{"id":21,"command":"subscribe_core_logs","enabled":false}
```

- Color by `severity`: `trace`, `debug`, `info`, `warn`, `error`, `fatal`, or `unknown`. Render `message` as plain text. The backend recognizes Xray bracketed levels, sing-box level prefixes, Mihomo Logrus fields, and a few explicit startup or panic prefixes. A line with no recognized level is `unknown`, regardless of stream. Core diagnostics default to info and higher. Xray access logs are disabled.
- `core` is `xray`, `sing_box`, or `mihomo`. `stream` is the core's `stdout` or `stderr`. `timestamp` is the UTC time observed by the backend, in RFC 3339 with milliseconds. `sequence` orders backend observations across cores and pipes.
- `source` is `active` for the main profile core, `test` for isolated speedtest cores, or `tun` for the auxiliary sing-box TUN capture. `instance` identifies one process launch, including pooled speedtest launches. `session`, `operation`, and `profile` are nullable. Active startup lines already carry the pending session number. Test lines carry the enclosing scan operation. A shared test process leaves `profile` null unless it serves exactly one candidate. A TUN process keeps its launch identifiers when reused across active profile switches. Old-process logs can arrive after a connection transition. Use connection, operation and diagnostic events for the separate Application tab and to determine connection health.
- Each batch contains up to 32 entries. `cursor` is the sequence to send on resume. `missed` counts buffered entries overwritten ahead of this cursor since the preceding batch or requested starting point. `dropped_total` is the cumulative number of discarded lines from rate, size, encoding, safety or ingestion limits, including counts forwarded by the TUN helper. Compare it with the previous batch to display loss. A batch can have zero entries and still carry a new drop count. Events can cross the subscribe or unsubscribe reply, so use the client tab's current subscription state to decide whether to accept them.
- Capture drains the two child pipes independently of frontend consumption. Lines above 4 KiB, invalid UTF-8, and complete PEM blocks are discarded. The ingestion ceiling is 128 lines per second per pipe. Before buffering, the backend strips terminal and Unicode display controls, suppresses secret-bearing fields and recognizable configuration fragments, and masks URLs, opaque IDs and recognized configured values. Redaction deliberately removes some benign text. Logs may still include operational details such as IP addresses and interface names. Log history is memory-only and ends with the backend process.

Logging tests use synthetic credentials and fixtures based on output from the three supported releases. Coverage includes stdout/stderr and instance metadata, concurrent capture with and without a subscriber, replay and loss, TUN forwarding before readiness, and real-core active and test events over stdio. The installed PolicyKit authorization path is separate from the helper relay tests.

## Windows installation paths

The installer places `minip.exe`, `minip-backend.exe`, `minip-tun-helper.exe` and `cores\` in `%ProgramFiles%\minip`. The backend stores per-user state under `%LOCALAPPDATA%\minip`. The `minip-tun` service owns the capture process and routes for the duration of a backend pipe connection. Windows reports `authorizing_tun` for a new account approval and `setting_up_tun` when acquiring the service lease.

## macOS installation paths

The [macOS installer](../macos/README.md) packages the GUI, backend, network observer and TUN helper in `minip.app/Contents/MacOS`. The three bundled cores live in `Contents/Helpers`. The protocol and command-line overrides match Linux. The backend owns `~/Library/Application Support/minip` and reconciles `~/Library/LaunchAgents/org.minip.login.plist` with the autostart setting.

The network observer sends changes to the backend over a private pipe. Sleep and wake invalidate verification and measurements in the same way as a network change. Each launched core has a supervisor that terminates the child when the backend closes its lease, including on a crash. Xray and Mihomo use private short Unix socket paths to stay within the Darwin socket path limit.

A system install registers `/Library/LaunchDaemons/org.minip.tun.plist`. The daemon accepts a local stream on `/var/run/org.minip.tun.sock`. The helper checks peer credentials, active console ownership and the root-owned per-user authorization. The only setup fields are the relay port and physical interface. The socket leases the system-wide tunnel. Closing it releases capture. The Linux Docker bridge integration is specific to the Linux host.

## Linux installation paths

Run `./install-linux.sh` from an extracted Linux bundle or a source checkout. The installer uses a complete bundle when present. From source it builds the Rust and Qt applications and downloads the latest stable x86-64 core binaries from the public GitHub release pages, verifying the SHA-256 digest listed for each asset. Source builds require Rust with Cargo, CMake 3.21 or newer, a C++17 toolchain and the [Qt development and runtime modules](../frontend/README.md). Core downloads require curl, awk, grep, sha256sum, unzip, tar and gzip. Set `MINIP_CORE_DIR` to a directory with executable `xray`, `sing-box` and `mihomo` files to use local cores.

Source installs reuse Cargo and CMake outputs and verified core archives under `${XDG_CACHE_HOME:-$HOME/.cache}/minip/install`. The installer checks the latest release metadata on each automatic core install and reuses an archive when its digest matches. Source installs use `flock` and `sha256sum` to coordinate and identify cached builds.

Run `./install-linux.sh --system` to install the application and TUN components system-wide. If needed, the script requests `sudo` for the final copy and desktop registration. The default installation places the launcher in `~/.local/bin` and registers a desktop entry for the current user. If a system TUN helper is already installed, the default installation also copies the bundled helper, capture core and PolicyKit action with administrator authorization when they differ.

Build with `cargo build --locked --release`. It produces `minip-backend` and `minip-tun-helper`. The backend expects core executables named `xray`, `sing-box` and `mihomo` in a `cores` directory adjacent to the executable. For development, `--core-dir /absolute/path`, `--state-dir /absolute/path` and `--proxy 127.0.0.1:0` override defaults. The Proxy SOCKS5 listener defaults to `127.0.0.1:10808` and binds only while Proxy is applied. A port of zero requests a dynamically allocated port. Read the bound address from `connection.active.proxy`. TUN uses a separate ephemeral IPv4 loopback endpoint regardless of the Proxy address.

State defaults to `$XDG_STATE_HOME/minip` or `$HOME/.local/state/minip`. It contains a single private `state.json` revision, an ownership lock and a runtime directory. The backend discards stale per-session configuration directories after obtaining the lock. The user autostart entry is `$XDG_CONFIG_HOME/autostart/minip.desktop` or `$HOME/.config/autostart/minip.desktop`. It starts the Qt GUI from the same installation as the backend using an absolute path.

TUN uses a root-owned `/usr/libexec/minip/minip-tun-helper`, its fixed root-owned `/usr/libexec/minip/cores/sing-box`, and the installed PolicyKit action from `linux/org.minip.tun.policy`. The first TUN request uses the desktop authorization agent. On successful setup the helper registers the active local user for future invocations of that specific action. The helper accepts only a bounded setup frame with a loopback port and physical interface. The open stdin pipe leases the routes to the backend. Host traffic is scoped to the requesting UID, with a physical-interface bypass for bound core sockets.

When two interfaces share an IPv4 LAN, check the return path as well as the default route. If both interfaces answer ARP for the same address, the gateway can deliver replies to the wrong interface. Unbound host sockets can still work while interface-bound core sockets time out. Minip does not change host ARP settings.

With `nft` and kernel bridge connection tracking, TUN also applies the active policy to unmarked outbound connections from veth peers on `docker0` and `br-*` bridges, including bridges created after connection. This scope is host-wide because forwarded packets carry no desktop UID. The helper leaves loopback callbacks, peer-to-peer bridge traffic, replies to published ports and existing packet marks alone. It leaves forwarding and NAT to the container runtime. If the bridge rules cannot be installed, host TUN remains active and the TUN log warns that containers are outside capture. The helper removes its own routes and nftables table on exit and reconciles stale ownership on restart.

An unsuccessful PolicyKit invocation surfaces `authorization_required` and waits for an explicit retry. The failure message distinguishes a dismissed dialog from a refusal or launcher error. Updated helpers report fixed diagnostics for capture-binary, interface, route-ownership, capture-startup, route-installation and authorization-registration failures. A helper that exits without identifying a setup failure reports that it exited before the interface was ready.

The helper configures IPv4 capture on every launch. It adds the IPv6 address and capture routes when Linux enables IPv6 for new interfaces.

## Verification and coverage

The tested release executables were Xray 26.11.9, sing-box 1.14.9 and Mihomo 1.19.34. Core configuration and SOCKS routing checks used these releases and local synthetic endpoints. The checked-in subscription corpus runs only through the offline production parser and adapter renderer. It never supplies a network endpoint to runtime tests.

```sh
cargo test --locked
MINIP_TEST_CORE_DIR=/absolute/path/to/cores cargo test --locked
MINIP_TEST_TUN_NETWORK=isolated MINIP_TEST_CORE_DIR=/absolute/path/to/cores \
  unshare -Urn cargo test --locked tun::linux::tests::namespace_capture_routes_and_cleans_up
```

Cargo marks tests with missing opt-in variables as ignored. The namespace test requires both variables and a fresh network namespace. The optional HTTPS regression generates a loopback-only certificate with `openssl` and installs its CA only for the test backend process. Real-core checks exercise ordered routing and forced gateways, core termination with an unrelated session alive, request validation, archive atomicity, and recovery after killing the backend during a subscription refresh. They also cover cancellation and missing-profile failover, including a service-scoped failure that leaves the active profile in place. The namespace test verifies the privileged capture engine and owned route cleanup independent of desktop authorization. Run it in fresh namespaces with `net.ipv6.conf.default.disable_ipv6` set to 0 and to 1 to verify both routing modes.

The namespace test also needs `nft`, `curl`, bridge connection tracking and nested network namespaces. It checks interface selection as two defaults on the same LAN exchange priority during capture, then tests link loss. It creates a veth pair and a masquerading bridge, then checks that a container reaches the same TUN relay as the host and that cleanup preserves unrelated NAT rules.

Current gaps include native provider graphs with dependent outbounds, extensions and protocols outside the adapter matrix, complete TUN DNS mapping and UDP accounting, the installed desktop authorization path, and measurements on a varied set of live tethered subscriptions. See the [controlled speedtest benchmarks](speedtest-benchmark.md) for the current replay and shaped-link results. The scheduler has time and byte limits per transfer. Speedtest repeats close leaders in alternating order.

Configuration references include [Xray routing](https://xtls.github.io/en/config/routing.html), [sing-box route rules](https://sing-box.sagernet.org/configuration/route/rule/), [sing-box TUN](https://sing-box.sagernet.org/configuration/inbound/tun/), and [Mihomo routing](https://wiki.metacubex.one/en/config/rules/).
