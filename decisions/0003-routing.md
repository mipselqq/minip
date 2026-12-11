# Portable routing profiles

A routing profile has a display name and one UTF-8 text document. Store and export the original text. Compile it for the active core when applying the profile. Ship two built-ins: **Direct All** contains just `default direct`; **Proxy All** contains just `default proxy`. Both appear alongside custom profiles.

## Copy Help

Copy the following plain-text guide, then append the heading `Current configuration:`, a newline and the full text in the routing editor at click time. Preserve whitespace, rule order and pending edits, including empty or invalid drafts.

```text
Apply the requested edits to the current configuration below. Preserve unrelated rules and their order. Return the complete updated profile as plain text.
Start with "default direct" (host network) or "default proxy" (selected VPN server).
For exceptions, use [proxy] or [direct], then one rule per line.
Use keyword:TEXT for a case-insensitive hostname substring, domain:NAME for an exact match, suffix:NAME for a domain and its subdomains, or suffix:.NAME for subdomains only. Use regex:PATTERN for a Go regular expression.
ip: matches a destination IPv4 or IPv6 address or CIDR range without triggering DNS resolution.
srs:URL inserts portable destination rules from a binary sing-box ruleset at that line. Use its HTTP(S) URL.
Sections may repeat. The first matching rule wins. Unmatched destinations use the default.
Blank lines are allowed. A default alone is a complete profile.

Example:
default direct
[proxy]
keyword:youtube.com
keyword:googlevideo.com
ip:192.0.2.0/24
```

## Selective proxy example

The user's selective proxy list can be pasted verbatim below the section header:

```text
default direct

[proxy]
keyword:geminiweb-pa.clients6.google.com
keyword:deezer.com
keyword:dzcdn.net
keyword:youtube.com
keyword:youtu.be
keyword:ytimg.com
keyword:i.ytimg.com
keyword:s.ytimg.com
keyword:googlevideo.com
keyword:ggpht.com
keyword:yt3.ggpht.com
keyword:yt4.ggpht.com
keyword:youtube-nocookie.com
keyword:youtube.googleapis.com
```

Trim surrounding whitespace. Reject an unknown directive, missing or duplicate default, empty keyword, invalid IP address or prefix, or matcher outside a section. Report the offending line before applying anything.

## Remote rulesets

`srs:https://github.com/dainch/SingBox-rulesets/blob/main/youtube.srs` downloads the binary from GitHub's raw file endpoint. Translate destination domains, suffixes, keywords, regular expressions and IP ranges into portable rules. Within a ruleset, these destination fields and logical OR match any listed value. Reject unsupported fields and logical combinations with an error at the source line.

Resolve missing rulesets before starting the selected core. Keep a persistent copy of the translated rules and include it in state archives. Manual refresh loads the links in the editor draft. When enabled in Advanced Settings, automatic refresh checks saved links at the configured interval, which defaults to one hour. Use the active private gateway when available and the host route otherwise. When rules used by the active session change, apply them through the connection lifecycle and publish the update after the core confirms it or a replacement session is ready. A failed or cancelled update preserves the previously committed rules.

Hover over an `srs:` link to preview the translated rules from the active session or the local cache. Embed replaces the link in the draft with its portable rules at the same position. An embedded copy follows normal text editing and saved-profile rules.

## Runtime and adapters

Apply the policy to traffic entering the local proxy or captured by TUN. Use the hostname supplied by the inbound or available from the client's DNS mapping. Use IP rules when the original destination IP is available. These rules do not trigger DNS resolution of hostname-only destinations. A bare IPv4 or IPv6 address matches that address exactly. A CIDR matches its entire network, ignoring any host bits in the rule. Use the fallback when no rule matches. Keep the core's own transport outside its tunnel to avoid loops. Verification, speedtests and subscription fetches keep their explicitly specified gateways.

Parse once into an ordered list of matchers and actions plus a fallback. Generate native rules in that order. Keep the previous applied policy on validation failure or cancellation. Expose which policy is actually applied. Selecting a routing policy preserves the chosen server and connection intent.

| Core | Hostname substring | Destination IP | Actions and fallback |
|---|---|---|---|
| Xray | `keyword:` in `domain` | `ip` with `domainStrategy: AsIs` | Target tagged freedom or selected proxy outbounds. End with a catch-all for the user inbound. |
| sing-box | `domain_keyword` | `ip_cidr` | Target direct or the selected outbound. Set `route.final` to the fallback. |
| Mihomo | `DOMAIN-KEYWORD` | `IP-CIDR` with `no-resolve` | Target DIRECT or the selected proxy. Finish with MATCH and the fallback target. |

For an imported Xray server pool, an explicit proxy action, the private gateway and isolated speedtests route to the profile's configured fallback server by default, with no background pool probes. With Background Balancing enabled, these routes use the profile's balancer and its HTTPS observatory. Give each pool independent outbound tags when profiles share a test core. Direct actions use the host route only for user traffic. Unmatched internal routes in a balancing configuration reject traffic. Applying a change reconnects an active pool and cancels any in-progress scan containing a pool. Keep measurement history separate for the two modes.

Validate emitted configurations and exercise matching with each bundled core. [Xray routing](https://xtls.github.io/en/config/routing.html) · [sing-box rules](https://sing-box.sagernet.org/configuration/route/rule/) · [sing-box actions](https://sing-box.sagernet.org/configuration/route/rule_action/) · [Mihomo rules](https://wiki.metacubex.one/en/config/rules/)

### Live application

The selected adapter applies the server profile and policy together. It can reuse a running core for compatible changes, including refreshing rulesets used by the session. Established connections keep their chosen route where the adapter preserves them. New connections use the applied policy. A routing-only update keeps the private gateway and verification state. A server profile change starts a new verification and invalidates checks and fetches bound to the previous profile. The tray changes its selection after the native update is acknowledged and the policy is committed. A rejected update preserves the previous configuration. Cancellation or publication failure after an acknowledged native update restores the previous configuration in the background. If the running configuration cannot be confirmed, recover the session from the last committed settings.

- Xray uses RoutingService and HandlerService on a private Unix socket. It can register an outbound under a new tag, switch the routing table and unregister the previous tag after commit. Changes involving WireGuard or a pool with active background balancing use a replacement process. A TUN session needs a replacement when its current inbound lacks sniffing and the new policy requires hostname matching. A session already configured for sniffing can keep using it through later changes. [Xray API](https://xtls.github.io/en/config/api.html)
- Mihomo reloads the generated config through its private Unix controller. The SOCKS listeners retain their addresses and options. WireGuard profiles use session replacement because a config reload can leave competing WireGuard devices. [Mihomo config API](https://wiki.metacubex.one/en/api/) · [WireGuard reload issue](https://github.com/MetaCubeX/mihomo/issues/3255)
- sing-box uses session replacement. Its file watcher reloads individual rulesets and selectors choose from outbounds already configured at startup. Reloading the full configuration closes the running instance. [sing-box rulesets](https://sing-box.sagernet.org/configuration/rule-set/) · [sing-box selectors](https://sing-box.sagernet.org/configuration/outbound/selector/) · [sing-box reload implementation](https://github.com/SagerNet/sing-box/blob/v1.14.8/cmd/sing-box/cmd_run.go)

When a live update is unavailable, stage and apply a replacement core through the normal connection lifecycle. Established connections end when the old core closes.

## Regression checks

- Apply each built-in in local proxy and TUN modes. Verify the observed egress for user traffic. A failed proxy in Proxy All never causes direct fallback.
- With the example above, both `www.youtube.com` and `notyoutube.com` use the proxy. Unrelated names and IP-only destinations go direct.
- Exercise a bare IP and an overlapping range under opposite actions. The first match wins. Verify IPv4, IPv6 and the unmatched fallback across the three cores.
- Place `keyword:music.youtube.com` under `[direct]` before a proxy rule for `keyword:youtube.com`. The music hostname goes direct. Reversing the rules makes it use the proxy.
- With profile A active, open B, add an unsaved line and click Copy Help. The clipboard contains the guide, then B’s exact editor text including that line. Repeat after clearing the editor: the configuration section is empty. Copying neither saves nor applies the draft.
- Apply an invalid edit while a working policy is active. The editor identifies the line and the tray still identifies the working policy. Verify these outcomes across all three cores.
- Hold a TCP connection through each core while changing the default and then applying overlapping rules. Check that the open stream still works on its original route for a live update, and that new connections follow the new policy. Check that session replacement still works on sing-box. Reject an update and cancel one after submission to verify rollback and the applied tray selection.
