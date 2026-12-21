# Portable routing profiles

## Policy and matching

Keep the original UTF-8 document in storage and exports. Names are unique after trimming and case normalization. Direct All and Proxy All are immutable single-default policies. Deleting the selected custom policy requires successful replacement with Proxy All first.

Parse one ordered policy for all adapters. Require exactly one direct or proxy default. Allow repeated sections, blank lines and full-line comments starting with `#`. Trim surrounding whitespace, validate matchers and report the offending line before applying anything. First match wins. Use the default for unmatched destinations. A failed proxy never falls back to direct.

Match hostnames supplied by the inbound or DNS mapping. Exact, substring, suffix and regular expression semantics follow the [shared syntax guide](../src/routing_help.txt). Match IPv4 and IPv6 destinations only when known, without initiating resolution. Bare IPs match exactly. CIDRs ignore host bits.

Apply user policy to Proxy and TUN traffic. Keep core transport outside its own tunnel. Verification, subscriptions and scans retain their dedicated gateways.

Block QUIC is an opt-in advanced setting. Reject UDP destination port 443 only when the first matching rule or the default selects Proxy. Direct traffic is unaffected. Apply changes through the same adapter reload or replacement as a policy change. This allows HTTP/3 clients to retry over TCP but cannot require HTTP/2.

On Linux, apply the same TUN policy to outbound connections from local Docker bridges. Keep localhost callbacks, same-bridge traffic and replies to published ports on their original paths.

## Copy Help

The backend supplies the [guide and example](../src/routing_help.txt) through the catalog. Append the editor draft verbatim after the final newline, including pending edits, empty or invalid text. Copying neither saves nor applies a policy.

## Remote rulesets

Resolve missing `srs:` links before core startup. Use raw file endpoints for GitHub file links. Translate destination domains, suffixes, keywords, regexes, IP ranges and logical OR at the link's original position. Reject unsupported fields and combinations at that source line.

Persist translated rules in the archive. Preview the active translation or local cache without fetching. Embedding replaces the link in place and preserves its source as a comment. Save edits to the applied policy as a separate profile. Manual refresh uses draft links. Optional automatic refresh uses saved links on an independent schedule, hourly by default. Bind downloads to the active gateway when available, otherwise the host route. Commit changes affecting an active session only after successful application.

## Adapter mapping

Preserve rule order and fallback across all three adapters. Validate configurations and matching behavior with each bundled core.

| Adapter | Host substring | Destination IP | Target and fallback |
|---|---|---|---|
| [Xray](https://xtls.github.io/en/config/routing.html) | `keyword:` in `domain` | `ip` with `domainStrategy: AsIs` | Tagged freedom or proxy outbound, final catch-all for user inbound |
| [sing-box](https://sing-box.sagernet.org/configuration/route/rule/) | `domain_keyword` | `ip_cidr` | [Route action](https://sing-box.sagernet.org/configuration/route/rule_action/) to direct or selected outbound, `route.final` |
| [Mihomo](https://wiki.metacubex.one/en/config/rules/) | `DOMAIN-KEYWORD` | `IP-CIDR` with `no-resolve` | DIRECT or selected proxy, final MATCH |

Xray pools default to their configured proxied fallback for proxy actions, private gateways and scans. Background Balancing enables the balancer and HTTPS observatory. Isolate pool tags in shared processes and reject unmatched internal routes. Changing this setting reconnects an active pool and cancels scans containing pools. Keep measurements separate by mode.

## Live application

Apply profile and policy together. Route new traffic using the acknowledged policy and preserve existing streams where possible. Routing alone preserves the gateway and verification. A profile change invalidates bound checks and downloads and starts fresh verification. Keep selection and intent when changing policy.

Publish only after native acknowledgement. Rejection, cancellation or commit failure preserves the previous policy. Roll back acknowledged changes in the background. Recover from committed settings if the running configuration is uncertain. Stage a replacement when live application is unavailable. Closing the old process ends its streams.

- [Xray API](https://xtls.github.io/en/config/api.html) uses RoutingService and HandlerService on a private Unix socket. Register a fresh outbound tag, switch rules, then retire the old tag after commit. Replace for WireGuard, actively balanced pools or newly required TUN sniffing. Existing sniffing can stay enabled.
- [Mihomo](https://wiki.metacubex.one/en/api/) reloads over its private Unix socket or Windows named pipe with stable SOCKS listeners. Replace WireGuard sessions to avoid [competing devices](https://github.com/MetaCubeX/mihomo/issues/3255).
- sing-box uses replacement because [full reload closes the instance](https://github.com/SagerNet/sing-box/blob/v1.14.8/cmd/sing-box/cmd_run.go). [Ruleset watching](https://sing-box.sagernet.org/configuration/rule-set/) and [selectors](https://sing-box.sagernet.org/configuration/outbound/selector/) cover only preconfigured resources.
