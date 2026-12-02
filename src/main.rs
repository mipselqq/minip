use anyhow::{Context, Result, bail};
use minip_backend::{
    control::{Control, Request},
    core_log::Subscriber,
    platform,
    runtime::{Proxy, Runner},
    state::Store,
};
use serde_json::json;
use std::{
    io::{self, BufRead},
    net::SocketAddr,
};
use tokio::{
    io::AsyncWriteExt,
    sync::{mpsc, watch},
};

const MAX_REQUEST: usize = 32 * 1024 * 1024;

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("minip-backend: {error:#}");
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let mut state_dir = platform::state_dir()?;
    let executable = std::env::current_exe()?;
    let mut cores = executable
        .parent()
        .context("missing executable directory")?
        .join("cores");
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
    let runner = Runner::new(cores).with_runtime(runtime);
    let proxy = Proxy::bind(proxy)
        .await
        .context("could not listen on the local proxy address")?;
    let initial = platform::snapshot().await;
    let (network, monitor) = platform::monitor(initial.clone());
    let (events, mut output) = mpsc::channel(32);
    let (command, requests) = mpsc::channel(16);
    let errors = events.downgrade();
    std::thread::spawn(move || {
        let mut reader = io::stdin().lock();
        let mut line = Vec::new();
        loop {
            let count = bounded_line(&mut reader, &mut line)?;
            if !count {
                break;
            }
            match serde_json::from_slice::<Request>(&line) {
                Ok(request) => {
                    if command.blocking_send(request).is_err() {
                        break;
                    }
                }
                Err(_) => {
                    let id = serde_json::from_slice::<serde_json::Value>(&line)
                        .ok()
                        .and_then(|value| value["id"].as_u64());
                    let failure = json!({"scope":"operation","stage":"validation","cause":"invalid_input","message":"invalid request"});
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
            }
        }
        Ok::<(), io::Error>(())
    });
    let (subscription, settings) = watch::channel(None);
    let mut logs = Subscriber::new(runner.logs(), settings);
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        loop {
            let event = tokio::select! {
                biased;
                event = output.recv() => match event { Some(event) => event, None => break },
                Some(batch) = logs.next() => json!({"event":"core_logs","data":batch}),
            };
            let mut line = serde_json::to_vec(&event)?;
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

fn bounded_line(reader: &mut impl BufRead, line: &mut Vec<u8>) -> io::Result<bool> {
    line.clear();
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            return Ok(!line.is_empty());
        }
        let end = chunk.iter().position(|byte| *byte == b'\n');
        let count = end.map_or(chunk.len(), |index| index + 1);
        if count > MAX_REQUEST - line.len() {
            return Err(io::Error::other("request exceeds size limit"));
        }
        line.extend_from_slice(&chunk[..count]);
        reader.consume(count);
        if end.is_some() {
            return Ok(true);
        }
    }
}
