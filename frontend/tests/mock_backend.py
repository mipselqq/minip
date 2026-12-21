#!/usr/bin/env python3
import json
import os
import sys
import time
import threading
from pathlib import Path

def connection_view():
    view = dict(conn)
    intent = conn["intent"]
    active = conn.get("active")
    view.update(can_connect=any(intent["modes"].values()),
                can_disconnect=bool(intent["requested"] or active), indicator=None)
    if active:
        health = active["health"]
        marker = "unavailable" if health.get("failure", {}).get("scope") == "service" else health["state"]
        view["indicator"] = dict(profile=active["profile"], state=marker)
    elif conn["phase"] == "waiting_for_network":
        view["indicator"] = dict(profile=intent["selected"], state="verification_failed")
    return view


def emit(**obj):
    print(json.dumps(obj), flush=True)

def reply(msg, data=None, failure=None):
    if failure:
        emit(reply=msg["id"], ok=False, failure=failure)
    else:
        emit(reply=msg["id"], ok=True, data=data)

def event(name, **obj):
    emit(event=name, **obj)

def op(number, phase, **obj):
    event("operation", operation=number, phase=phase, **obj)

def changed(domain):
    state["revision"] += 1
    event("state_changed", domain=domain, revision=state["revision"])

network = {"generation": 1, "key": "controlled"}
conn = dict(phase="disconnected", network=network,
            intent=dict(requested=False, modes=dict(proxy=False, tun=False), selected=None))
groups = [dict(id="a", name="Manual"), dict(id="b", name="Imported", managed_by="src")]
settings = dict(preferred_core="xray", autostart=False, auto_refresh=False, background_balancing=False, block_quic=False,
    refresh_parallelism=20, honor_source_interval=True, refresh_interval_secs=3600, auto_refresh_rulesets=False,
    ruleset_refresh_interval_secs=3600,
    deadline_multipliers=dict(headers=2, body=2),
    probes=[dict(url="https://example.invalid/", expect=dict(type="ip"))],
    identity=dict(preset="happ_linux", device_headers=True, model="Desktop", os="Linux", os_version="Linux",
    hwid="mock", http="auto", tls="auto"), speed_endpoint="https://example.invalid/test")
profiles = [dict(id=f"p{i}", group="a" if i % 2 else "b", name=f"Sample {i}", protocol="vless", has_profile_url=i != 0,
    source=None if i % 2 else "src", adapter=dict(core="xray", reason="Configured preference"),
    rx=i*10, tx=i*50, missing=i%17==0) for i in range(int(os.environ.get("TEST_PROFILE_COUNT", "2500")))]
state = dict(revision=1, connection=conn, groups=groups, profiles=profiles,
    sources=[dict(id="src", group="b", automatic=True)], settings=settings,
    routing="proxy_all", rules=[dict(id="custom", name="Custom route", text="default direct\n")],
    ranks=[dict(profile="p1", place=1.5, estimated_ms=200.0, headers_us=40000, mbps=100.0),
           dict(profile="p3", place=3, estimated_ms=850.0, headers_us=150000, mbps=20.0),
           dict(profile="p5", place=4, estimated_ms=5200.0, headers_us=400000, mbps=2.0)],
    scan_outcomes={}, ui={}, user_agent="Happ/mock")
ui_file = Path(os.environ["TEST_UI_STATE_FILE"]) if "TEST_UI_STATE_FILE" in os.environ else None
if ui_file and ui_file.exists():
    state["ui"] = json.loads(ui_file.read_text())

saved_groups = None
core_subscriptions = 0
snapshots = 0
rank_recoveries = 0
background_batches = 0
expanded_connections = False
hold_start = False


def activate():
    intent = conn["intent"]
    modes = intent["modes"]
    conn.update(phase="active", failure=None, active=dict(profile=intent["selected"], core="sing_box", session=1,
                routing=state["routing"], modes=modes, proxy="127.0.0.1:10808" if modes["proxy"] else None,
                checking=True, health=dict(state="checking"), rx=4, tx=6))


def disconnect():
    conn["intent"]["requested"] = False
    conn.pop("active", None)
    conn.update(phase="disconnected", failure=None)


def core_entry(sequence, severity, message, source="active", instance="0a1b2c3d-test"):
    return dict(sequence=sequence, timestamp="2026-12-03T08:13:27.410Z", core="sing_box", source=source,
                stream="stderr", message=message, severity=severity, session=7, operation=7, instance=instance)


def core_batch(entries, cursor, missed=0, dropped=0):
    event("core_logs", data=dict(entries=entries, cursor=cursor, missed=missed, dropped_total=dropped))


catalog = dict(
    cores=[dict(value="xray", name="Xray", description="Choose for XHTTP or Xray server pools."),
           dict(value="sing_box", name="sing-box", description="Choose for Hysteria 2 or TUIC."),
           dict(value="mihomo", name="Mihomo", description="Choose for Snell, Mieru, or live reload with SOCKS5.")],
    routes=[dict(id="direct_all", name="Direct All", text="default direct"),
            dict(id="proxy_all", name="Proxy All", text="default proxy")],
    new_route_text="default direct\n", routing_help="Guide from backend\nCurrent configuration:\n")
if os.getenv("MINIP_TEST_LEGACY"):
    event("hello", protocol=1, proxy=None, capabilities=["speedtest"])
    sys.stdin.read()
    sys.exit(0)
event("hello", protocol=1, proxy=None, catalog=catalog, max_request_bytes=1048576,
      capabilities=["speedtest", "defaults", "settings_context", "session_traffic", "core_logs", "connection_modes"])
for line in sys.stdin:
    msg = json.loads(line)
    cmd = msg["command"]
    if cmd == "snapshot":
        snapshots += 1
        if snapshots == 1 and os.getenv("MINIP_TEST_HOLD_SNAPSHOT"):
            held_snapshot = msg
            event("test_snapshot_held")
            continue
        if os.getenv("MINIP_TEST_REJECT_SNAPSHOT"):
            reply(msg, failure=dict(scope="operation", cause="invalid_input", message="Initial snapshot rejected"))
            continue
        counts = {}
        for profile in state["profiles"]:
            group_id = profile["group"]
            counts[group_id] = counts.get(group_id, 0) + 1
        reply(msg, dict(state, connection=connection_view(), groups=[
            dict(group, profile_count=counts.get(group["id"], 0)) for group in state["groups"]
        ]))
    elif cmd == "test_release_snapshot":
        reply(held_snapshot, dict(state, connection=connection_view()))
        reply(msg, {"snapshots": snapshots})
    elif cmd == "test_counters":
        reply(msg, {"snapshots": snapshots, "rank_recoveries": rank_recoveries,
                    "log_subscriptions": core_subscriptions})
    elif cmd == "test_profile_names":
        for profile in state["profiles"]:
            profile["name"] = msg["names"].get(profile["id"], profile["name"])
        changed("profiles")
        reply(msg)
    elif cmd == "scan_ranks":
        rank_recoveries += 1
        assert msg["operation"] == state["scan"] and msg["network_generation"] == network["generation"]
        reply(msg, dict(operation=state["scan"], network_generation=network["generation"],
                        revision=state["scan_rank_revision"], ranks=state["scan_ranks"]))
    elif cmd == "test_background":
        background_batches += 1
        profiles[background_batches - 1]["name"] = "Updated while away"
        for domain in ["profiles", "routing", "settings"]:
            changed(domain)
        conn.update(phase="recovering", failure=None)
        event("connection", connection=connection_view())
        reply(msg, {"revision": state["revision"]})
    elif cmd == "test_activity_burst":
        for number in range(540):
            event("diagnostic", failure=dict(scope="operation", stage="validation", cause="invalid_input",
                                            message=f"Log test event {number}"))
        reply(msg)
    elif cmd == "test_core_burst":
        for start in range(6, 548, 32):
            end = min(start + 32, 548)
            core_batch([core_entry(sequence, "info", f"retained event {sequence}")
                        for sequence in range(start, end)], end - 1, dropped=3)
        reply(msg)
    elif cmd == "settings_context":
        reply(msg, dict(defaults=settings, max_refresh_parallelism=64, happ_user_agent="Happ/mock-preview"))
    elif cmd == "defaults":
        reply(msg, settings)
    elif cmd == "select":
        conn["intent"]["selected"] = msg["profile"]
        event("connection", connection=connection_view())
        reply(msg)
    elif cmd == "connect":
        modes = (dict(proxy=msg["mode"] == "proxy", tun=msg["mode"] == "tun")
                 if "mode" in msg else conn["intent"]["modes"])
        assert any(modes.values())
        conn["intent"] = dict(selected=msg["profile"], modes=modes, requested=True)
        if hold_start:
            conn.update(phase="starting")
        else:
            activate()
        event("connection", connection=connection_view())
        reply(msg)
    elif cmd == "set_modes":
        modes = dict(conn["intent"]["modes"], **{key: msg[key] for key in ["proxy", "tun"] if key in msg})
        conn["intent"]["modes"] = modes
        if not any(modes.values()):
            disconnect()
        elif conn.get("active"):
            conn["active"].update(modes=modes, proxy="127.0.0.1:10808" if modes["proxy"] else None)
        event("connection", connection=connection_view())
        reply(msg)
    elif cmd == "disconnect":
        disconnect()
        event("connection", connection=connection_view())
        reply(msg)
    elif cmd == "test_hold_start":
        hold_start = True
        reply(msg)
    elif cmd == "test_started":
        assert conn["intent"]["requested"]
        activate()
        event("connection", connection=connection_view())
        reply(msg)
    elif cmd == "test_recovering":
        assert conn["intent"]["requested"]
        conn.pop("active", None)
        conn.update(phase="recovering")
        event("connection", connection=connection_view())
        reply(msg)
    elif cmd == "test_waiting_for_network":
        assert conn["intent"]["requested"]
        conn.pop("active", None)
        failure = dict(scope="network", stage="setup", cause="host_network_unavailable",
                       message="host network path is unavailable")
        conn.update(phase="waiting_for_network", failure=failure if msg.get("report_failure") else None)
        event("connection", connection=connection_view())
        reply(msg)
    elif cmd == "test_restore_modes":
        conn["intent"] = dict(requested=False, selected="p1", modes=dict(proxy=True, tun=True))
        changed("all")
        reply(msg)
    elif cmd == "subscribe_core_logs":
        warning = core_entry(3, "warn", "<b>connection refused</b>")
        informational = core_entry(4, "info", "ready")
        late = core_entry(5, "debug", "old process cleanup", "test", "88336611-test")
        if msg["enabled"]:
            if core_subscriptions == 0:
                assert msg["after"] == 0
                core_batch([warning, informational], 4, missed=2)
                core_batch([informational], 4, missed=2)
                core_batch([], 4, dropped=3)
            elif core_subscriptions == 1:
                assert msg["after"] == 4
                core_batch([informational, late], 5, dropped=3)
            else:
                assert msg["after"] in [5, 547]
                core_batch([], msg["after"], dropped=3)
            core_subscriptions += 1
        else:
            assert "after" not in msg
            core_batch([late], 5, dropped=3)
        reply(msg)
    elif cmd == "test_more_connections":
        expanded_connections = True
        reply(msg)
    elif cmd == "session_traffic":
        active = conn.get("active")
        connections = [{"id": 1, "destination": "example.invalid:443", "route": "proxy", "transport": "tcp",
                        "rx": 13024, "tx": 913},
                       {"id": 2, "destination": "peer.invalid:80", "route": "direct", "transport": "tcp"}]
        if expanded_connections:
            connections.extend({"id": i, "destination": "example.invalid:443", "route": "proxy"}
                               for i in range(3, 35))
        reply(msg, {
            "session": active["session"],
            "connections": connections,
            "proxy": {"ip": "192.0.2.1", "rx": 25600, "tx": 6144, "peak_rx_mbps": 7.5}
        } if active else None)
    elif cmd == "verify":
        failure = dict(scope="service", stage="get_headers", cause="http_status", message="Controlled service unavailable")
        op(20, "verifying")
        conn["active"].update(checking=False, health=dict(state="verification_failed", failure=failure))
        event("connection", connection=connection_view())
        op(20, "failed", failure=failure)
        reply(msg, {"operation": 20})
    elif cmd == "test_rechecking":
        conn["active"]["checking"] = True
        event("connection", connection=connection_view())
        reply(msg)
    elif cmd == "test_profile_failure":
        failure = dict(scope="profile", stage="get_headers", cause="timeout", message="Controlled profile GET timeout")
        conn["active"].update(checking=False, health=dict(state="verification_failed", failure=failure))
        event("connection", connection=connection_view())
        reply(msg)
    elif cmd == "test_verified":
        conn["active"].update(checking=False, health=dict(state="connected",
            result=dict(ip="192.0.2.1", headers_us=5000)))
        event("connection", connection=connection_view())
        reply(msg)
    elif cmd == "test_scan_failure":
        op(26, "scanning", total=2, network_generation=1)
        event("scan_progress", operation=26, network_generation=1,
            result=dict(profile="p2", outcome="failed", failure=dict(scope="client",
                stage="core_startup", cause="missing_core", message="Controlled missing core")))
        op(26, "failed", failure=dict(scope="client", stage="core_startup", cause="missing_core",
            message="Controlled missing core"), data=dict(coverage=dict(attempted=0, total=2,
                confirmed=0, stop="setup_failed")))
        changed("measurements")
        reply(msg, {"operation": 26})
    elif cmd == "speedtest" and msg.get("probe_only"):
        assert set(msg["profiles"]) == {"p1", "p2"}
        adaptive = msg["with_deadlines"]
        operation = 28 if adaptive else 27
        op(operation, "scanning", total=2, network_generation=1, with_deadlines=adaptive, probe_only=True)
        reply(msg, {"operation": operation})
        result = dict(profile="p2", outcome="probed", headers_us=23460 if adaptive else 12340)
        event("scan_progress", operation=operation, network_generation=1, result=result)
        state["scan_outcomes"] = {"p2": result}
        op(operation, "completed", data=dict(coverage=dict(attempted=2, total=2, confirmed=1, stop="exhausted")))
        changed("measurements")
    elif cmd == "speedtest":
        assert msg["with_deadlines"] and set(msg["profiles"]) == {"p1", "p2"}
        state["scan"] = 25
        op(25, "scanning", total=2, network_generation=1, with_deadlines=True)
        event("scan_metrics", operation=25, network_generation=1, elapsed_ms=1200, metrics=dict(
            phase="download", total=2, attempted=1, confirmed=0, failed=0, fall_short_skipped=0,
            download_requests=1, payload_bytes=1024, body_ms=12000, min_header_ms=1250, max_header_ms=1250))
        event("scan_progress", operation=25, network_generation=0,
            result=dict(profile="p1", outcome="confirmed", measurement=dict(headers_us=1000, body_us=1000, bytes=999999)))
        event("scan_progress", operation=25, network_generation=1,
            result=dict(profile="p2", outcome="screening", headers_us=2500, body_us=3000, bytes=15000))
        reply(msg, {"operation": 25})
    elif cmd == "test_confirm_rank":
        state["scan_ranks"] = [dict(profile="p2", place=1, estimated_ms=127.5,
            headers_us=2500, mbps=66.6667), *[dict(row, place=row["place"] + 1) for row in state["ranks"]]]
        state["scan_rank_revision"] = 1
        event("scan_ranks", operation=25, network_generation=1, revision=1,
              offset=0, last=True, changes=state["scan_ranks"])
        event("scan_progress", operation=25, network_generation=1,
            result=dict(profile="p2", outcome="confirmed",
                        measurement=dict(headers_us=2500, body_us=3000, bytes=25000)))
        reply(msg)
    elif cmd == "test_rank_begin":
        state["scan"] = msg["operation"]
        state["scan_ranks"] = state["ranks"].copy()
        state["scan_rank_revision"] = 0
        op(state["scan"], "scanning", total=2, network_generation=network["generation"])
        reply(msg)
    elif cmd == "test_rank_chunk":
        if "checkpoint" in msg:
            state["scan_rank_revision"] = msg["revision"]
            state["scan_ranks"] = msg["checkpoint"]
        event("scan_ranks", operation=msg.get("operation", state["scan"]),
              network_generation=msg.get("network_generation", network["generation"]),
              revision=msg["revision"], offset=msg.get("offset", 0), last=msg.get("last", True),
              changes=msg["changes"])
        reply(msg)
    elif cmd == "test_rank_watermark":
        state["scan_rank_revision"] = msg["revision"]
        state["scan_ranks"] = msg["checkpoint"]
        event("scan_metrics", operation=state["scan"], network_generation=network["generation"],
              rank_revision=msg["revision"], metrics={})
        reply(msg)
    elif cmd == "test_rank_publish":
        state["ranks"] = msg["ranks"]
        if "outcomes" in msg:
            state["scan_outcomes"] = msg["outcomes"]
        op(state.pop("scan"), msg.get("phase", "completed"),
           data=dict(coverage=dict(attempted=2, total=2, confirmed=1)))
        state.pop("scan_ranks")
        state.pop("scan_rank_revision")
        if not msg.get("hold"):
            changed("measurements")
        reply(msg)
    elif cmd == "test_rank_release":
        changed("measurements")
        reply(msg)
    elif cmd == "cancel":
        assert msg["operation"] == state["scan"]
        operation = state["scan"]
        state.pop("scan_ranks", None)
        state.pop("scan_rank_revision", None)
        state["scan"] = None
        op(operation, "cancelled")
        event("scan_progress", operation=operation, network_generation=1,
            result=dict(profile="p2", outcome="confirmed", measurement=dict(headers_us=1000, body_us=1000, bytes=999999)))
        reply(msg)
    elif cmd == "reorder_groups":
        assert msg["groups"] == ["b", "a"]
        state["groups"] = sorted(groups, key=lambda group: msg["groups"].index(group["id"]))
        changed("groups")
        reply(msg)
    elif cmd in ("source_automatic", "refresh"):
        source = next(item for item in state["sources"] if item["id"] == msg["source"])
        if cmd == "source_automatic":
            source["automatic"] = msg["enabled"]
        else:
            source["last_refresh"] = 1234
        changed("sources")
        reply(msg)
    elif cmd == "test_manual_sources":
        state["sources"] += [dict(id="manual-1", group="a", automatic=True),
                             dict(id="manual-2", group="a", automatic=False)]
        next(item for item in profiles if item["id"] == "p3")["source"] = "manual-1"
        next(item for item in profiles if item["id"] == "p5")["source"] = "manual-2"
        changed("sources")
        reply(msg)
    elif cmd == "test_more_groups":
        for i in range(50):
            state["groups"].append(dict(id=f"g{i}", name=f"Group {i}", managed_by=f"s{i}"))
            state["sources"].append(dict(id=f"s{i}", group=f"g{i}", automatic=True))
        changed("groups")
        reply(msg)
    elif cmd == "source_urls":
        reply(msg, dict(subscription_urls=[f"https://example.invalid/{s}" for s in msg["sources"]]))
    elif cmd == "undo":
        if saved_groups:
            state["groups"], state["sources"], profiles[:] = saved_groups
            saved_groups = None
            changed("groups")
            reply(msg, dict(undone=True))
        else:
            reply(msg, dict(undone=False))
    elif cmd in ("remove_source", "remove_sources"):
        ids = set(msg["sources"]) if cmd == "remove_sources" else {msg["source"]}
        assert ids and ids <= {item["id"] for item in state["sources"]}
        saved_groups = state["groups"], state["sources"], profiles[:]
        removed = {item["id"] for item in profiles if item["source"] in ids}
        profiles[:] = [item for item in profiles if item["id"] not in removed]
        state["sources"] = [source for source in state["sources"] if source["id"] not in ids]
        state["groups"] = [group for group in state["groups"] if group.get("managed_by") not in ids]
        if (conn.get("active") or {}).get("profile") in removed:
            disconnect()
        if conn["intent"]["selected"] in removed:
            conn["intent"]["selected"] = None
        event("connection", connection=connection_view())
        changed("sources")
        reply(msg)
    elif cmd == "preview_import":
        op(30, "reading_archive")
        op(30, "completed", data=dict(token="mock-token", revision=2, schema=1, groups=2, sources=1, profiles=2500))
        reply(msg, {"operation": 30})
    elif cmd == "import":
        assert msg["token"] == "mock-token"
        state["ui"] = dict(grouped=True, sort_column=6, sort_direction=-1)
        changed("import")
        reply(msg)
    elif cmd == "profile_url":
        profile = next((profile for profile in state["profiles"] if profile["id"] == msg["profile"]), {})
        if profile.get("has_profile_url"):
            reply(msg, {"url": f"vless://synthetic-{profile['id']}@example.invalid:443"})
        else:
            reply(msg, failure=dict(scope="operation", stage="validation", cause="invalid_input",
                                    message="This profile has no URL."))
    elif cmd == "clear_stats":
        cleared = set(msg["profiles"])
        for profile in state["profiles"]:
            if profile["id"] in cleared:
                profile.update(rx=0, tx=0)
        state["ranks"] = [row for row in state["ranks"] if row["profile"] not in cleared]
        for profile in cleared:
            state["scan_outcomes"].pop(profile, None)
        changed("measurements")
        reply(msg)
    elif cmd == "apply_settings":
        state["settings"] = msg["settings"]
        changed("settings")
        reply(msg)
    elif cmd == "apply_routing":
        state["routing"] = msg["route"]
        if "active" in conn:
            conn["active"]["routing"] = msg["route"]
        changed("routing")
        reply(msg)
    elif cmd == "save_routing":
        if msg["text"] == "default direct\ninvalid":
            reply(msg, failure=dict(scope="operation", stage="validation", cause="invalid_input", line=2, message="Line 2: unknown directive"))
        else:
            assert msg["route"] != state["routing"]
            route = msg["route"] or "new-route"
            state["rules"] = [item for item in state["rules"] if item["id"] != route]
            state["rules"].append(dict(id=route, name=msg["name"], text=msg["text"]))
            changed("routing")
            reply(msg, {"route": route})
    elif cmd == "remove_routing":
        route = msg["route"]
        assert any(item["id"] == route for item in state["rules"])
        state["rules"] = [item for item in state["rules"] if item["id"] != route]
        if state["routing"] == route:
            state["routing"] = "proxy_all"
        changed("routing")
        reply(msg)
    elif cmd == "inspect_rulesets":
        rows = [dict(line=index, rules=state.get("translated_rules", {}).get(line.strip()))
                for index, line in enumerate(msg["text"].splitlines(), 1)
                if line.strip().startswith("srs:")]
        reply(msg, {"rulesets": rows})
    elif cmd == "refresh_rulesets":
        assert "srs:" in msg["text"]
        operation = 998
        op(operation, "refreshing_rulesets")
        reply(msg, {"operation": operation})
        state["translated_rules"] = {
            line.strip(): "domain:first.invalid" if line.endswith("/first.srs")
            else "suffix:youtube.com\nip:192.0.2.0/24"
            for line in msg["text"].splitlines() if line.strip().startswith("srs:")
        }
        op(operation, "completed")
    elif cmd == "inspect_paste" and msg["text"] == "https://example.invalid/delayed":
        delayed_preview = msg
    elif cmd == "test_release_preview":
        reply(delayed_preview, {"subscriptions": 1})
        reply(msg)
    elif cmd == "inspect_paste":
        reply(msg, {"subscriptions": 1 if msg["text"] == "https://example.invalid/subscription" else 0})
    elif cmd == "import_text":
        assert msg["name"] == "Imported profiles" and msg["text"] == "vless://synthetic"
        state["groups"] = state["groups"] + [{"id": "clipboard-test", "name": msg["name"]}]
        changed("groups")
        reply(msg, {"rejected": [], "operations": []})
    elif cmd == "paste":
        assert msg["group"] == "a"
        reply(msg, {"rejected": [{"entry": 2, "link": "vless://example.invalid:443",
                                  "reason": "Unsupported option"}], "operations": []})
    elif cmd == "set_ui":
        state["ui"] = msg["value"]
        if ui_file:
            ui_file.write_text(json.dumps(state["ui"]))
        state["revision"] += 1
        reply(msg, {"ui": state["ui"]})
    elif cmd == "test_performance":
        def stream():
            for i in range(1, 60):
                event("scan_progress", operation=99, network_generation=1,
                    result=dict(profile=f"p{(i * 43) % len(profiles)}", outcome="screening",
                                headers_us=i * 1500, body_us=3000, bytes=i * 50))
                time.sleep(0.055)
        op(99, "scanning", total=60, network_generation=1)
        reply(msg, {"operation": 99})
        threading.Thread(target=stream, daemon=True).start()
    elif cmd == "quit":
        reply(msg)
        sys.exit(0)
    elif cmd == "test_eof":
        os.close(1)
        time.sleep(2)
        sys.exit(0)
    else:
        reply(msg)
