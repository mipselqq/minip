# Project guidelines

Follow the principle of least surprise. Read the [feature requirements](decisions/0001-features.md) and [UI specification](decisions/0004-ui.md), plus the applicable linked decisions, before implementing or reviewing behavior.

## Code and architecture

- Write idiomatic Rust. Use types and ownership to enforce invariants and prefer safe Rust for memory and concurrency.
- Favor the smallest readable implementation that fully solves the problem. Keep stable decisions concrete and inject dependencies through narrow adapters at likely points of change. Judge brevity by how easy the code is to understand and maintain.
- Keep shared behavior consistent across core adapters. Isolate platform integration so another platform can be added when needed. Use the active platform's native controls and conventions.

## Performance and reliability

- Choose efficient algorithms and use the platform's efficient rendering path while preserving maintainability. Minimize CPU, memory and battery overhead above the cores. Prefer event-driven work, incremental UI updates and bounded concurrency for independent operations. Avoid gratuitous animations, redraws and idle wakeups.
- Make recovery a normal part of the lifecycle. Preserve user intent and committed state across failures. Reconcile runtime resources and restore service when dependencies and the network are available.

## State and concurrency

- Make invalid states unrepresentable where practical. Model lifecycle transitions explicitly and derive visible status, progress and available actions from authoritative application state. Show the real operation phase and measured progress when the total is known. Show indeterminate progress otherwise. Report success only when the operation has actually succeeded.
- Every long-running user or automation operation supports immediate cancellation. Accept the next command immediately. Release resources safely in the background and report any cleanup still in progress. Serialize conflicting changes to shared resources.
- Give the latest command precedence over earlier work, including cleanup. Scope asynchronous results and resources to the operation that owns them.
- Publish updates atomically so cancellation preserves the last committed data.

## Review

- Review changes against the applicable specifications and verify normal operation, failure and cancellation paths affected by the change. Record what was verified and any gaps that remain.
- Check interoperability and configuration mappings against the documentation for the supported core versions. Verify equivalent behavior across affected adapters.

## Subscription parser fixture

- Use the local `test_subs.txt` corpus for offline subscription parser and import regression checks. It contains snapshots of the owner's subscription GET responses obtained with the Happ Linux identity and a shared HWID. Treat the captured server configurations as private test data. Keep the fixture local.
- Read one JSON record per line. Each record contains `source`, `status`, `encoding` and `body`. A numeric status is the HTTP status code. A string identifies a fetch failure. Pass each successful response body independently to the production subscription parser. Decode the fixture's `base64` encoding only when the record says so. Let the production parser handle any encoding within the original response.
- Check that each valid server entry is preserved with its configuration and that an invalid entry leaves its valid neighbors importable. Use this corpus exclusively for parsing and import tests. Never dial the listed servers or use them for connectivity checks or speedtests. Their availability is temporary.
