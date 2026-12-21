use anyhow::{Context, Result, bail};
use minip_backend::{
    control::{Control, MAX_REQUEST_BYTES, Request},
    core_log::Subscriber,
    platform,
    runtime::Runner,
    state::Store,
};
use serde_json::json;
use std::{
    io::{self, BufRead, Read},
    net::SocketAddr,
};
use tokio::{
    io::AsyncWriteExt,
    sync::{mpsc, watch},
};

fn main() {
    #[cfg(windows)]
    if let Err(error) = platform::own_children() {
        eprintln!("minip-backend: cannot supervise cores: {error}");
        std::process::exit(1);
    }
    if let Some(code) = platform::auxiliary_process() {
        std::process::exit(code);
    }
    if let Err(error) = run() {
        eprintln!("minip-backend: {error:#}");
        std::process::exit(1);
    }
}

#[tokio::main]
async fn run() -> Result<()> {
    let mut state_dir = platform::state_dir()?;
    let executable = std::env::current_exe()?;
    let mut cores = platform::core_dir(&executable);
    let mut proxy: SocketAddr = "127.0.0.1:10808".parse()?;
    let mut options = std::env::args_os().skip(1);
    while let Some(option) = options.next() {
        let value = options.next().context("missing argument value")?;
        match option.to_str() {
            Some("--state-dir") => state_dir = value.into(),
            Some("--core-dir") => cores = value.into(),
            Some("--proxy") => proxy = value.to_str().context("invalid proxy address")?.parse()?,
            _ => bail!("expected --state-dir, --core-dir or --proxy"),
        }
    }
    anyhow::ensure!(proxy.ip().is_loopback(), "proxy must listen on loopback");
    let store = Store::open(&state_dir)?;
    let runtime = state_dir.join("runtime");
    match std::fs::remove_dir_all(&runtime) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    std::fs::create_dir(&runtime)?;
    let cores = if cores.is_absolute() {
        cores
    } else {
        std::env::current_dir()?.join(cores)
    };
    let runner = Runner::new(cores)
        .with_launcher(platform::CoreLauncher::for_backend(executable))
        .with_runtime(runtime)
        .with_proxy_port(proxy.port());
    let (mut network, monitor) = platform::monitor().await;
    let initial = network.borrow_and_update().clone();
    let (events, mut output) = mpsc::channel(32);
    let (command, requests) = mpsc::channel(16);
    let errors = events.downgrade();
    std::thread::spawn(move || {
        let mut reader = io::stdin().lock();
        let mut line = Vec::new();
        loop {
            line.clear();
            let count = reader
                .by_ref()
                .take(MAX_REQUEST_BYTES as u64 + 1)
                .read_until(b'\n', &mut line)?;
            if count == 0 {
                break;
            }
            let (id, message) = if count > MAX_REQUEST_BYTES {
                if !line.ends_with(b"\n") {
                    reader.skip_until(b'\n')?;
                }
                (None, "request exceeds size limit")
            } else if let Ok(request) = serde_json::from_slice::<Request>(&line) {
                if command.blocking_send(request).is_err() {
                    break;
                }
                continue;
            } else {
                let id = serde_json::from_slice::<serde_json::Value>(&line)
                    .ok()
                    .and_then(|value| value["id"].as_u64());
                (id, "invalid request")
            };
            let failure = json!({"scope":"operation","stage":"validation","cause":"invalid_input","message":message});
            let event = id.map_or_else(
                || json!({"event":"diagnostic","failure":failure}),
                |id| json!({"reply":id,"ok":false,"failure":failure}),
            );
            let Some(errors) = errors.upgrade() else {
                break;
            };
            if errors.blocking_send(event).is_err() {
                break;
            }
        }
        Ok::<(), io::Error>(())
    });
    let (subscription, settings) = watch::channel(None);
    let mut logs = Subscriber::new(runner.logs(), settings);
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        loop {
            let mut line = tokio::select! {
                biased;
                event = output.recv() => match event { Some(event) => serde_json::to_vec(&event)?, None => break },
                Some(batch) = logs.next() => serde_json::to_vec(&batch.event())?,
            };
            line.push(b'\n');
            stdout.write_all(&line).await?;
            stdout.flush().await?;
        }
        Ok::<(), io::Error>(())
    });
    let control = Control::new(store, runner, proxy, initial, events, subscription);
    let result = control.run(requests, network).await;
    monitor.abort();
    writer.await??;
    result
}
