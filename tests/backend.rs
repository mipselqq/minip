use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines},
    net::{TcpListener, TcpStream},
    process::{Child, ChildStdin, ChildStdout},
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        ServerConfig,
        pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    },
};

#[tokio::test]
async fn autostart_reconciles_legacy_entry_to_the_installed_gui() {
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("config/autostart");
    let entry = config.join("minip.desktop");
    let mut wire = Wire::open(temp.path(), temp.path().as_os_str()).await;
    let mut settings = wire.command(json!({"command":"snapshot"})).await["settings"].clone();
    assert!(!entry.exists());

    settings["autostart"] = json!(true);
    wire.command(json!({"command":"apply_settings","settings":settings}))
        .await;
    let gui = std::fs::canonicalize(env!("CARGO_BIN_EXE_minip-backend"))
        .unwrap()
        .with_file_name("minip");
    let expected = format!("Exec=\"{}\" --tray", gui.display());
    let check_entry = || {
        let contents = std::fs::read_to_string(&entry).unwrap();
        assert!(contents.lines().any(|line| line == expected), "{contents}");
    };
    check_entry();
    wire.command(json!({"command":"quit"})).await;
    assert!(wire.child.wait().await.unwrap().success());

    std::fs::write(
        &entry,
        "[Desktop Entry]\nType=Application\nName=minip\nExec=minip --tray\nIcon=minip\n",
    )
    .unwrap();
    let mut wire = Wire::open(temp.path(), temp.path().as_os_str()).await;
    let mut settings = wire.command(json!({"command":"snapshot"})).await["settings"].clone();
    assert_eq!(settings["autostart"], true);
    check_entry();

    settings["autostart"] = json!(false);
    wire.command(json!({"command":"apply_settings","settings":settings}))
        .await;
    assert!(!entry.exists());
    wire.command(json!({"command":"quit"})).await;
    assert!(wire.child.wait().await.unwrap().success());
}

#[tokio::test]
async fn disconnected_modes_are_gated_persisted_and_restored_from_archive() {
    let temp = tempfile::tempdir().unwrap();
    let occupied = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = occupied.local_addr().unwrap();
    let mut wire = Wire::open_at(temp.path(), temp.path().as_os_str(), address).await;
    drop(occupied);
    let group = wire
        .command(json!({"command":"create_group","name":"Manual"}))
        .await["group"]
        .clone();
    wire.command(json!({"command":"paste","group":group,"text":"socks5://127.0.0.1:3000"}))
        .await;
    let initial = wire.command(json!({"command":"snapshot"})).await;
    let profile = initial["profiles"][0]["id"].clone();
    assert_eq!(
        initial["connection"]["intent"]["modes"],
        json!({"proxy":false,"tun":false})
    );
    let response = wire
        .request(json!({"command":"connect","profile":profile}))
        .await;
    assert_eq!(response["ok"], false);
    assert!(
        response["failure"]["message"]
            .as_str()
            .unwrap()
            .contains("Proxy or TUN")
    );

    wire.command(json!({"command":"select","profile":profile}))
        .await;
    wire.command(json!({"command":"set_modes","proxy":true}))
        .await;
    wire.command(json!({"command":"set_modes","tun":true}))
        .await;
    let connection = wire.command(json!({"command":"snapshot"})).await["connection"].clone();
    assert_eq!(connection["phase"], "disconnected");
    assert_eq!(connection["intent"]["selected"], profile);
    assert_eq!(
        connection["intent"]["modes"],
        json!({"proxy":true,"tun":true})
    );
    assert!(connection["active"].is_null());
    assert!(TcpStream::connect(address).await.is_err());

    let path = temp.path().join("archive.json");
    let save = wire.command(json!({"command":"export","path":path})).await["operation"]
        .as_u64()
        .unwrap();
    assert_eq!(wire.operation(save).await["phase"], "completed");
    wire.command(json!({"command":"quit"})).await;
    wire.child.wait().await.unwrap();

    let mut wire = Wire::open_at(temp.path(), temp.path().as_os_str(), address).await;
    let restored = wire.command(json!({"command":"snapshot"})).await["connection"].clone();
    assert_eq!(restored["intent"], connection["intent"]);
    wire.command(json!({"command":"set_modes","proxy":false,"tun":false}))
        .await;
    let load = wire
        .command(json!({"command":"preview_import","path":path}))
        .await["operation"]
        .as_u64()
        .unwrap();
    let preview = wire.operation(load).await;
    assert_eq!(preview["data"]["intent"], connection["intent"]);
    wire.command(json!({"command":"import","token":preview["data"]["token"]}))
        .await;
    let restored = wire.command(json!({"command":"snapshot"})).await["connection"].clone();
    assert_eq!(restored["phase"], "disconnected");
    assert_eq!(restored["intent"], connection["intent"]);
    assert!(TcpStream::connect(address).await.is_err());
}

#[tokio::test]
async fn speedtest_confirms_on_slow_and_fast_links_and_cancels_live_ranks() {
    let Some(cores) = std::env::var_os("MINIP_TEST_CORE_DIR") else {
        return;
    };
    let temp = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(temp.path()).await;
    let stalled = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let second = format!("socks5://{}#slow-start", stalled.local_addr().unwrap());
    let (release, released) = tokio::sync::watch::channel(false);
    let target = fixture.address;
    tokio::spawn(async move {
        while let Ok((socket, _)) = stalled.accept().await {
            let mut released = released.clone();
            tokio::spawn(async move {
                if released.wait_for(|ready| *ready).await.is_ok() {
                    let _ = forward(socket, target).await;
                }
            });
        }
    });

    let mut wire = Wire::open(temp.path(), &cores).await;
    let group = wire
        .command(json!({"command":"create_group","name":"Local"}))
        .await["group"]
        .clone();
    wire.command(
        json!({"command":"paste","group":group,"text":format!("{}\n{second}", fixture.profile)}),
    )
    .await;
    let initial = wire.command(json!({"command":"snapshot"})).await;
    let ids: Vec<_> = initial["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].clone())
        .collect();
    assert_eq!(ids.len(), 2);
    let mut settings = initial["settings"].clone();
    settings["speed_endpoint"] = json!(fixture.url("/download"));
    wire.command(json!({"command":"apply_settings","settings":settings}))
        .await;
    fixture.download_rate.store(125_000, Ordering::Relaxed);

    let scan = json!({"command":"speedtest","profiles":ids,"with_deadlines":false});
    let old = wire.command(scan.clone()).await["operation"]
        .as_u64()
        .unwrap();
    let first = tokio::time::timeout(
        Duration::from_secs(5),
        wire.wait(|event| event["operation"] == old && event["result"]["outcome"] == "confirmed"),
    )
    .await
    .expect("a pending probe delayed the first confirmation");
    assert_eq!(first["result"]["profile"], ids[0]);
    let live = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(live["scan"], old);
    assert_eq!(live["ranks"], json!([]));
    assert_eq!(live["scan_ranks"][0]["place"], 1.0);
    wire.command(json!({"command":"cancel","operation":old}))
        .await;
    assert_eq!(wire.operation(old).await["phase"], "cancelled");
    assert_eq!(
        wire.command(json!({"command":"snapshot"})).await["ranks"],
        json!([])
    );
    release.send_replace(true);

    let interrupted = wire.command(scan.clone()).await["operation"]
        .as_u64()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while fixture.active_downloads.load(Ordering::Relaxed) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    wire.command(json!({"command":"cancel","operation":interrupted}))
        .await;

    for (mbps, tolerance) in [
        (1.0, 0.15),
        (10.0, 0.15),
        (30.0, 0.15),
        (100.0, 0.15),
        (300.0, 0.25),
    ] {
        let rate = (mbps * 125_000.0) as usize;
        let (lower, upper) = (mbps * (1.0 - tolerance), mbps * (1.0 + tolerance));
        fixture.download_rate.store(rate, Ordering::Relaxed);
        let run = wire.command(scan.clone()).await["operation"]
            .as_u64()
            .unwrap();
        let completed = wire.operation(run).await;
        assert_eq!(completed["phase"], "completed", "{completed}");
        assert_eq!(completed["data"]["coverage"]["attempted"], 2);
        assert_eq!(completed["data"]["coverage"]["confirmed"], 2);
        let committed = wire.command(json!({"command":"snapshot"})).await;
        let rank = committed["ranks"].as_array().unwrap();
        assert_eq!(rank.len(), 2);
        for row in rank {
            let mbps = row["mbps"].as_f64().unwrap();
            assert!(
                (lower..=upper).contains(&mbps),
                "{mbps} outside {lower}–{upper} Mbps"
            );
        }
    }

    let ranks = wire.command(json!({"command":"snapshot"})).await["ranks"].clone();
    for (with_deadlines, http_status) in [(false, 200), (true, 200), (true, 404)] {
        fixture
            .download_status
            .store(http_status, Ordering::Relaxed);
        let run = wire.command(json!({
            "command":"speedtest", "profiles":ids, "with_deadlines":with_deadlines, "probe_only":true,
        })).await["operation"].as_u64().unwrap();
        let completed = wire.operation(run).await;
        assert_eq!(completed["phase"], "completed", "{completed}");
        let confirmed = if http_status == 200 { 2 } else { 0 };
        assert_eq!(completed["data"]["coverage"]["confirmed"], confirmed);
        let metrics = &wire
            .pending
            .iter()
            .rev()
            .find(|frame| frame["event"] == "scan_metrics" && frame["operation"] == run)
            .unwrap()["metrics"];
        assert_eq!(metrics["probe_finished"], 2);
        assert_eq!(metrics["probe_peak"], 2);
        assert_eq!(metrics["probe_valid"], confirmed);
        assert_eq!(metrics["payload_bytes"], confirmed);
        assert_eq!(metrics["download_requests"], 0);
        let snapshot = wire.command(json!({"command":"snapshot"})).await;
        assert_eq!(snapshot["ranks"], ranks);
        for id in &ids {
            let outcome = &snapshot["scan_outcomes"][id.as_str().unwrap()];
            if http_status == 200 {
                assert_eq!(outcome["outcome"], "probed");
                assert!(outcome["headers_us"].is_u64());
            } else {
                assert_eq!(outcome["outcome"], "probe_failed");
                assert_eq!(outcome["failure"]["cause"], "invalid_response");
            }
        }
    }

    fixture.download_status.store(503, Ordering::Relaxed);
    let run = wire.command(scan.clone()).await["operation"]
        .as_u64()
        .unwrap();
    let failed = wire.operation(run).await;
    assert_eq!(failed["failure"]["scope"], "service");
    assert_eq!(
        wire.command(json!({"command":"snapshot"})).await["ranks"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    fixture.download_status.store(404, Ordering::Relaxed);
    let run = wire.command(scan).await["operation"].as_u64().unwrap();
    assert_eq!(
        wire.operation(run).await["data"]["coverage"]["confirmed"],
        0
    );
    assert_eq!(
        wire.command(json!({"command":"snapshot"})).await["ranks"],
        json!([])
    );

    fixture.download_status.store(200, Ordering::Relaxed);
    let mut additional = Vec::new();
    for index in 0..5 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        additional.push(format!(
            "socks5://{}#profile-{index}",
            listener.local_addr().unwrap()
        ));
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::spawn(forward(socket, target));
            }
        });
    }
    wire.command(json!({"command":"paste","group":group,"text":additional.join("\n")}))
        .await;
    wire.command(json!({"command":"apply_settings","settings":settings}))
        .await;
    let state = wire.command(json!({"command":"snapshot"})).await;
    let profiles: Vec<_> = state["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].clone())
        .collect();
    let fast = wire
        .command(json!({"command":"speedtest","profiles":profiles,"with_deadlines":true}))
        .await["operation"]
        .as_u64()
        .unwrap();
    assert_eq!(
        wire.operation(fast).await["data"]["coverage"],
        json!({"attempted":7,"confirmed":7,"stop":"exhausted","total":7})
    );
    let metrics = wire
        .pending
        .iter()
        .rev()
        .find(|event| event["event"] == "scan_metrics" && event["operation"] == fast)
        .unwrap();
    assert_eq!(metrics["metrics"]["confirmed"], 7);
    assert_eq!(metrics["metrics"]["attempted"], 7);
    assert!(metrics["metrics"]["download_requests"].as_u64().unwrap() >= 7);
    assert!(metrics["metrics"]["payload_bytes"].as_u64().unwrap() > 0);
    assert_eq!(fixture.peak_downloads.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn frontend_protocol_with_real_core_and_local_https() {
    let Some(cores) = std::env::var_os("MINIP_TEST_CORE_DIR") else {
        return;
    };
    let temp = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(temp.path()).await;
    let mut wire = Wire::open(temp.path(), &cores).await;
    let group = wire
        .command(json!({"command":"create_group","name":"Manual"}))
        .await["group"]
        .clone();
    wire.command(json!({"command":"paste","group":group,"text":fixture.profile}))
        .await;
    let snapshot = wire.command(json!({"command":"snapshot"})).await;
    let profile = snapshot["profiles"][0]["id"].clone();
    let mut settings = snapshot["settings"].clone();
    settings["probes"] = json!([{"url":fixture.url("/probe"),"expect":{"type":"ip"}}]);
    settings["speed_endpoint"] = json!(fixture.url("/download"));
    wire.command(json!({"command":"apply_settings","settings":settings}))
        .await;
    wire.command(json!({"command":"connect","profile":profile,"mode":"proxy"}))
        .await;
    let connected = wire
        .wait(|event| {
            event["event"] == "connection"
                && event["connection"]["active"]["health"]["state"] == "connected"
        })
        .await;
    assert_eq!(
        connected["connection"]["active"]["health"]["result"]["ip"],
        "192.0.2.17"
    );
    let proxy: SocketAddr = connected["connection"]["active"]["proxy"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let mut public = TcpStream::connect(proxy).await.unwrap();
    public.write_all(&[5, 1, 0]).await.unwrap();
    let mut reply = [0; 2];
    public.read_exact(&mut reply).await.unwrap();
    assert_eq!(reply, [5, 0]);

    assert!(
        !wire
            .pending
            .iter()
            .any(|event| event["event"] == "core_logs")
    );
    wire.command(json!({"command":"subscribe_core_logs","enabled":true}))
        .await;
    let replay = wire
        .wait(|event| {
            event["event"] == "core_logs"
                && event["data"]["entries"].as_array().is_some_and(|entries| {
                    entries
                        .iter()
                        .any(|entry| entry["severity"] == "info" && entry["source"] == "active")
                })
        })
        .await;
    let entry = replay["data"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["source"] == "active")
        .unwrap();
    assert_eq!(entry["core"], "xray");
    assert_eq!(entry["profile"], profile);
    assert_eq!(
        entry["session"],
        connected["connection"]["active"]["session"]
    );

    let added = wire
        .command(json!({"command":"add_subscription","url":fixture.url("/list")}))
        .await["operation"]
        .as_u64()
        .unwrap();
    let finished = wire.operation(added).await;
    assert_eq!(finished["phase"], "completed", "{finished}");
    let source = finished["data"]["source"].clone();
    let good = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(good["profiles"].as_array().unwrap().len(), 2);

    let scan = wire
        .command(json!({"command":"speedtest","profiles":[profile],"with_deadlines":false}))
        .await["operation"]
        .as_u64()
        .unwrap();
    let finished = wire.operation(scan).await;
    assert_eq!(finished["phase"], "completed", "{finished}");
    assert_eq!(finished["data"]["coverage"]["confirmed"], 1);
    wire.wait(|event| {
        event["event"] == "core_logs"
            && event["data"]["entries"].as_array().is_some_and(|entries| {
                entries.iter().any(|entry| {
                    entry["source"] == "test"
                        && entry["operation"] == scan
                        && entry["session"].is_null()
                })
            })
    })
    .await;
    wire.command(json!({"command":"subscribe_core_logs","enabled":false}))
        .await;
    let after = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(after["ranks"][0]["place"], 1.0);
    assert_eq!(
        after["connection"]["active"]["session"],
        connected["connection"]["active"]["session"]
    );

    fixture.delay_list.store(true, Ordering::Relaxed);
    let fetch = wire
        .command(json!({"command":"refresh","source":source}))
        .await["operation"]
        .as_u64()
        .unwrap();
    fixture.wait_for_lists(2).await;
    wire.command(json!({"command":"cancel","operation":fetch}))
        .await;
    assert_eq!(wire.operation(fetch).await["phase"], "cancelled");

    wire.command(json!({"command":"refresh","source":source}))
        .await;
    fixture.wait_for_lists(3).await;
    wire.child.kill().await.unwrap();

    let mut wire = Wire::open(temp.path(), &cores).await;
    let resumed = wire.command(json!({"command":"snapshot"})).await;
    assert!(
        resumed["connection"]["intent"]["requested"]
            .as_bool()
            .unwrap()
    );
    assert_eq!(resumed["profiles"].as_array().unwrap().len(), 2);
    wire.wait(|event| {
        event["event"] == "connection"
            && event["connection"]["active"]["health"]["state"] == "connected"
    })
    .await;
    assert!(fixture.probes.load(Ordering::Relaxed) >= 2);

    fixture.delay_list.store(false, Ordering::Relaxed);
    let managed = resumed["profiles"][1]["id"].clone();
    let switched = wire
        .command(json!({"command":"connect","profile":managed,"mode":"proxy"}))
        .await["operation"]
        .as_u64()
        .unwrap();
    assert_eq!(wire.operation(switched).await["phase"], "completed");
    wire.wait(|event| {
        event["event"] == "connection"
            && event["connection"]["active"]["profile"] == managed
            && event["connection"]["active"]["health"]["state"] == "connected"
    })
    .await;
    fixture.empty_list.store(true, Ordering::Relaxed);
    let refresh = wire
        .command(json!({"command":"refresh","source":source}))
        .await["operation"]
        .as_u64()
        .unwrap();
    assert_eq!(wire.operation(refresh).await["phase"], "completed");
    let missing = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(missing["profiles"][1]["missing"], true);
    assert_eq!(missing["connection"]["active"]["profile"], managed);
    assert_eq!(
        missing["connection"]["active"]["health"]["state"],
        "connected"
    );

    fixture.probe_status.store(503, Ordering::Relaxed);
    let check = wire.command(json!({"command":"verify"})).await["operation"]
        .as_u64()
        .unwrap();
    let check = wire.operation(check).await;
    assert_eq!(check["failure"]["scope"], "service");
    let shared = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(shared["connection"]["active"]["profile"], managed);

    fixture.probe_status.store(403, Ordering::Relaxed);
    let check = wire.command(json!({"command":"verify"})).await["operation"]
        .as_u64()
        .unwrap();
    let check = wire.operation(check).await;
    assert_eq!(check["failure"]["scope"], "profile");
    let note = wire.wait(|event| event["event"] == "notification").await;
    assert_eq!(note["profile"], managed);
    assert_eq!(note["replacement"]["id"], profile);
    fixture.probe_status.store(200, Ordering::Relaxed);
    wire.wait(|event| {
        event["event"] == "connection"
            && event["connection"]["active"]["profile"] == profile
            && event["connection"]["active"]["health"]["state"] == "connected"
    })
    .await;

    let replaced = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(replaced["profiles"].as_array().unwrap().len(), 1);
    assert_eq!(replaced["groups"][1]["profile_count"], 0);

    fixture.empty_list.store(false, Ordering::Relaxed);
    let refresh = wire
        .command(json!({"command":"refresh","source":source}))
        .await["operation"]
        .as_u64()
        .unwrap();
    assert_eq!(wire.operation(refresh).await["phase"], "completed");
    let restored = wire.command(json!({"command":"snapshot"})).await;
    let returned = restored["profiles"][1]["id"].clone();
    assert_ne!(returned, managed);
    assert_eq!(restored["profiles"][1]["missing"], false);
    let switched = wire
        .command(json!({"command":"connect","profile":returned}))
        .await["operation"]
        .as_u64()
        .unwrap();
    assert_eq!(wire.operation(switched).await["phase"], "completed");
    fixture.delay_list.store(true, Ordering::Relaxed);
    let next_list = fixture.lists.load(Ordering::Relaxed) + 1;
    let refresh = wire
        .command(json!({"command":"refresh","source":source}))
        .await["operation"]
        .as_u64()
        .unwrap();
    fixture.wait_for_lists(next_list).await;

    wire.command(json!({"command":"remove_source","source":source}))
        .await;
    assert_eq!(wire.operation(refresh).await["phase"], "cancelled");
    let removed = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(removed["sources"], json!([]));
    assert_eq!(removed["groups"].as_array().unwrap().len(), 1);
    assert_eq!(removed["groups"][0]["id"], group);
    assert_eq!(removed["profiles"].as_array().unwrap().len(), 1);
    assert_eq!(removed["profiles"][0]["id"], profile);
    assert_eq!(removed["connection"]["phase"], "disconnected");
    assert_eq!(removed["connection"]["intent"]["requested"], false);
    assert!(removed["connection"]["intent"]["selected"].is_null());
    assert!(removed["connection"]["active"].is_null());
    assert_eq!(removed["ranks"][0]["profile"], profile);

    wire.command(json!({"command":"quit"})).await;
    assert!(
        tokio::time::timeout(Duration::from_secs(3), wire.child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
}

struct Wire {
    child: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    pending: VecDeque<Value>,
    id: u64,
}

impl Wire {
    async fn open(temp: &Path, cores: &std::ffi::OsStr) -> Self {
        Self::open_at(temp, cores, "127.0.0.1:0".parse().unwrap()).await
    }

    async fn open_at(temp: &Path, cores: &std::ffi::OsStr, proxy: SocketAddr) -> Self {
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_minip-backend"))
            .arg("--state-dir")
            .arg(temp.join("state"))
            .arg("--core-dir")
            .arg(cores)
            .args(["--proxy", &proxy.to_string()])
            .env("XDG_CONFIG_HOME", temp.join("config"))
            .env("SSL_CERT_FILE", temp.join("cert.pem"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut wire = Self {
            child,
            input,
            output,
            pending: VecDeque::new(),
            id: 0,
        };
        let hello = wire.wait(|event| event["event"] == "hello").await;
        assert!(hello["proxy"].is_null());
        wire
    }

    async fn command(&mut self, value: Value) -> Value {
        let response = self.request(value).await;
        assert_eq!(response["ok"], true, "{response}");
        response["data"].clone()
    }

    async fn request(&mut self, mut value: Value) -> Value {
        self.id += 1;
        let id = self.id;
        value["id"] = json!(id);
        self.input
            .write_all(format!("{value}\n").as_bytes())
            .await
            .unwrap();
        self.wait(|event| event["reply"] == id).await
    }

    async fn operation(&mut self, id: u64) -> Value {
        self.wait(|event| {
            event["operation"] == id
                && matches!(
                    event["phase"].as_str(),
                    Some("completed" | "failed" | "cancelled")
                )
        })
        .await
    }

    async fn wait(&mut self, predicate: impl Fn(&Value) -> bool) -> Value {
        if let Some(position) = self.pending.iter().position(&predicate) {
            return self.pending.remove(position).unwrap();
        }
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let line = self
                    .output
                    .next_line()
                    .await
                    .unwrap()
                    .expect("backend output closed");
                let event: Value = serde_json::from_str(&line).unwrap();
                if predicate(&event) {
                    return event;
                }
                self.pending.push_back(event);
            }
        })
        .await
        .unwrap_or_else(|_| panic!("backend event timed out, pending: {:?}", self.pending))
    }
}

struct Fixture {
    address: SocketAddr,
    profile: String,
    probes: Arc<AtomicUsize>,
    lists: Arc<AtomicUsize>,
    delay_list: Arc<AtomicBool>,
    empty_list: Arc<AtomicBool>,
    probe_status: Arc<AtomicUsize>,
    download_rate: Arc<AtomicUsize>,
    download_status: Arc<AtomicUsize>,
    active_downloads: Arc<AtomicUsize>,
    peak_downloads: Arc<AtomicUsize>,
}

impl Fixture {
    async fn new(temp: &Path) -> Self {
        let accept = certificate(temp);
        let https = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let socks = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = https.local_addr().unwrap();
        let profile = format!("socks5://{}#test", socks.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((socket, _)) = socks.accept().await {
                tokio::spawn(forward(socket, address));
            }
        });
        let fixture = Self {
            address,
            profile: profile.clone(),
            probes: Arc::default(),
            lists: Arc::default(),
            delay_list: Arc::default(),
            empty_list: Arc::default(),
            probe_status: Arc::new(AtomicUsize::new(200)),
            download_rate: Arc::default(),
            download_status: Arc::new(AtomicUsize::new(200)),
            active_downloads: Arc::default(),
            peak_downloads: Arc::default(),
        };
        let (probes, lists, delay_list) = (
            fixture.probes.clone(),
            fixture.lists.clone(),
            fixture.delay_list.clone(),
        );
        let empty_list = fixture.empty_list.clone();
        let probe_status = fixture.probe_status.clone();
        let download_rate = fixture.download_rate.clone();
        let download_status = fixture.download_status.clone();
        let peak_downloads = fixture.peak_downloads.clone();
        let in_flight = fixture.active_downloads.clone();
        tokio::spawn(async move {
            while let Ok((socket, _)) = https.accept().await {
                let (accept, probes, lists, delay_list, profile) = (
                    accept.clone(),
                    probes.clone(),
                    lists.clone(),
                    delay_list.clone(),
                    profile.clone(),
                );
                let empty_list = empty_list.clone();
                let probe_status = probe_status.clone();
                let download_rate = download_rate.clone();
                let download_status = download_status.clone();
                let peak_downloads = peak_downloads.clone();
                let in_flight = in_flight.clone();
                tokio::spawn(async move {
                    let Ok(mut socket) = accept.accept(socket).await else {
                        return;
                    };
                    let mut request = Vec::new();
                    while !request.ends_with(b"\r\n\r\n") {
                        let Ok(byte) = socket.read_u8().await else {
                            return;
                        };
                        request.push(byte);
                    }
                    let request = String::from_utf8(request).unwrap();
                    let mut parts = request.split_whitespace();
                    assert_eq!(parts.next(), Some("GET"));
                    let target = parts.next().unwrap();
                    let mut status = 200;
                    let bytes = if target == "/probe" {
                        status = probe_status.load(Ordering::Relaxed);
                        probes.fetch_add(1, Ordering::Relaxed);
                        b"192.0.2.17".to_vec()
                    } else if target == "/list" {
                        assert!(request.contains("x-hwid:"));
                        lists.fetch_add(1, Ordering::Relaxed);
                        if delay_list.load(Ordering::Relaxed) {
                            let mut eof = [0];
                            let _ = socket.read(&mut eof).await;
                            return;
                        }
                        if empty_list.load(Ordering::Relaxed) {
                            b"[]".to_vec()
                        } else {
                            profile.into_bytes()
                        }
                    } else {
                        let count = target
                            .strip_prefix("/download?bytes=")
                            .unwrap()
                            .parse::<usize>()
                            .unwrap();
                        assert!(count <= 8_000_000);
                        status = download_status.load(Ordering::Relaxed);
                        vec![b'x'; count]
                    };
                    let _ = socket.write_all(format!("HTTP/1.1 {status} Status\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",bytes.len()).as_bytes()).await;
                    let rate = download_rate.load(Ordering::Relaxed);
                    if rate > 0
                        && target.starts_with("/download")
                        && bytes.len() > 1024
                        && status == 200
                    {
                        let active = in_flight.fetch_add(1, Ordering::Relaxed) + 1;
                        peak_downloads.fetch_max(active, Ordering::Relaxed);
                        let start = tokio::time::Instant::now();
                        let mut sent = 0;
                        for chunk in bytes.chunks(32_000) {
                            sent += chunk.len();
                            let wait = Duration::from_secs_f64(sent as f64 / rate as f64);
                            tokio::select! {
                                _ = socket.read_u8() => break,
                                _ = tokio::time::sleep_until(start + wait) => {}
                            }
                            if socket.write_all(chunk).await.is_err() {
                                break;
                            }
                        }
                        in_flight.fetch_sub(1, Ordering::Relaxed);
                    } else {
                        let _ = socket.write_all(&bytes).await;
                    }
                    let _ = socket.shutdown().await;
                });
            }
        });
        fixture
    }

    fn url(&self, path: &str) -> String {
        format!("https://{}{path}", self.address)
    }

    async fn wait_for_lists(&self, count: usize) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.lists.load(Ordering::Relaxed) < count {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }
}

async fn forward(mut socket: TcpStream, target: SocketAddr) -> std::io::Result<()> {
    assert_eq!(socket.read_u8().await?, 5);
    let methods = socket.read_u8().await?;
    socket
        .read_exact(&mut vec![0; usize::from(methods)])
        .await?;
    socket.write_all(&[5, 0]).await?;
    let mut connect = [0; 10];
    socket.read_exact(&mut connect).await?;
    assert_eq!(connect[..8], [5, 1, 0, 1, 127, 0, 0, 1]);
    assert_eq!(u16::from_be_bytes([connect[8], connect[9]]), target.port());
    let mut server = TcpStream::connect(target).await?;
    socket.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0]).await?;
    tokio::io::copy_bidirectional(&mut socket, &mut server).await?;
    Ok(())
}

fn certificate(temp: &Path) -> TlsAcceptor {
    let openssl = |args: &[&str]| {
        let output = Command::new("openssl")
            .current_dir(temp)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    openssl(&[
        "req",
        "-new",
        "-x509",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-subj",
        "/CN=Minip test CA",
        "-addext",
        "basicConstraints=critical,CA:TRUE",
        "-days",
        "1",
        "-keyout",
        "ca.key",
        "-out",
        "cert.pem",
    ]);
    openssl(&[
        "req",
        "-new",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-subj",
        "/CN=Minip test endpoint",
        "-keyout",
        "key.pem",
        "-out",
        "request.csr",
    ]);
    std::fs::write(temp.join("extensions"),"subjectAltName=IP:127.0.0.1\nbasicConstraints=critical,CA:FALSE\nextendedKeyUsage=serverAuth\n").unwrap();
    openssl(&[
        "x509",
        "-req",
        "-in",
        "request.csr",
        "-CA",
        "cert.pem",
        "-CAkey",
        "ca.key",
        "-CAcreateserial",
        "-days",
        "1",
        "-extfile",
        "extensions",
        "-outform",
        "DER",
        "-out",
        "server.der",
    ]);
    openssl(&[
        "pkcs8", "-topk8", "-nocrypt", "-in", "key.pem", "-outform", "DER", "-out", "key.der",
    ]);
    let read = |file: &str| std::fs::read(PathBuf::from(temp).join(file)).unwrap();
    let config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(read("server.der"))],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(read("key.der"))),
        )
        .unwrap();
    TlsAcceptor::from(Arc::new(config))
}
