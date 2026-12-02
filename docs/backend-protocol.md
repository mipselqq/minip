# Qt backend protocol

Protocol version **1** is newline-delimited UTF-8 JSON over a single child process's standard input and output. Start `minip-backend` with QProcess, read stdout continuously, and keep stderr separate. There is one backend process per state directory. Commands use an unsigned integer `id`; replies carry the same number in `reply`. Events can arrive before their command's reply. Match operations by the backend-issued `operation` number. Changes are serialized inside the backend.

The first line is `{"event":"hello","protocol":1,"proxy":"127.0.0.1:10808"}`. Request a snapshot after hello. If stdout closes, clear all live verification and active-session UI immediately. On explicit exit send `quit`; for restart, wait for the process to finish and start a fresh process. Selected profile and requested connection persist on exit. Only `disconnect` clears the request.

## Stable commands

| `command` | Other request fields | Successful `data` |
|---|---|---|
| `snapshot` | | Snapshot object |
| `select` | `profile`: ID or null | null |
| `connect` | `profile`: ID, `mode`: `proxy` or `tun` | `operation` |
| `disconnect` | | null |
| `verify` | | null |
| `create_group` | `name` | `group`: ID |
| `reorder_groups` | `groups`: array of every group ID in desired order | null |
| `paste` | `group`: manual group ID, `text` | `rejected`, `operations` |
| `add_subscription` | `url`, optional `group`: manual group ID | `operation` |
| `refresh` | `source`: ID | `operation` |
| `source_automatic` | `source`: ID, `enabled`: boolean | null |
| `save_routing` | `route`: ID or null, `name`, `text` | `route`: ID |
| `apply_routing` | `route`: `direct_all`, `proxy_all`, or custom ID | `operation` if asynchronous, otherwise null |
| `apply_settings` | `settings`: complete object from the snapshot with the requested edits | null |
| `set_ui` | `value`: JSON value | null |
| `share` | `group`: ID | `subscription_urls`, `manual_profiles`. Contains credentials. |
| `export` | `path`: absolute destination | `operation` |
| `preview_import` | `path`: absolute source | `operation` |
| `import` | `token`: token from completed preview | null |
| `cancel` | `operation`: backend operation number | null |
| `quit` | | null |

`select` updates persisted selection while disconnected. Qt keeps transient table selection independently of that value and can always call `connect` on a row. A connection event contains `intent` (selected ID or null, requested boolean, mode), `phase` (disconnected, waiting_for_network, starting, active, recovering), `active` (null or object), `failure`, `pending`, `network`, `cleanup`, and `retry_in_ms`. Active fields include `session`, `profile`, `core` (xray, sing_box, mihomo), `mode`, `routing`, `health`, `checking`, `check_in_ms`, `rx` and `tx`. The table and tray render the same active profile and health. Health is tagged by `state` (checking, connected, verification_failed), with `result` or `failure` when applicable. Retain the last health during a scheduled recheck. An active session can continue forwarding after a failed verification.

The snapshot includes `revision`, `connection`, `settings`, `groups`, `sources`, `profiles`, `routing`, `rules`, `ui`, and the effective subscription `user_agent`. Groups and profiles are in original order. Profile rows expose `id`, `group`, nullable `source`, `name`, `protocol`, `missing`, `adapter` (core and explanation), `rx` and `tx`. For the active row, use the actual core from the connection event. A `state_changed` event carries the committed revision and a domain. A client can coalesce multiple such events into a snapshot request and render from its revision.

Operation events contain `operation` and `phase`. Terminal phases are `completed`, `failed`, and `cancelled`; inspect `data` or `failure`. Additional progress fields are extensible. A failed reply or operation carries `failure` with `scope`, `stage`, `cause`, and a redacted `message`. An observed GET failure makes no inference about the server's condition. Redacted import rejections have `entry` (one-based input entry) and `reason`.

These basics are available now for the table, sidebar, connection and tray state, group import and refresh, routing profile UI, settings, and archive preview. The TUN authorization flow, measuring and ranking payloads, and richer operation progress are under active development. Treat added fields, phases, events and commands as backward compatible extensions. The frontend should ignore event types it doesn't recognize.

```json
{"id":1,"command":"snapshot"}
{"id":2,"command":"create_group","name":"Travel"}
{"id":3,"command":"connect","profile":"<profile ID>","mode":"proxy"}
{"id":4,"command":"disconnect"}
```
