use crate::routing::Action;
use serde::Serialize;
use std::{
    collections::BTreeMap,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use tokio_util::sync::CancellationToken;

pub(crate) const RELAY_LIMIT: usize = 512;
// One public proxy listener and one TUN relay can be active in the same session.
const LIST_LIMIT: usize = 2 * RELAY_LIMIT;
const MAX_FRAME: usize = 262;

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Ingress {
    Proxy,
    Tun,
}

#[derive(Clone, Copy)]
pub(crate) enum Direction {
    Tx,
    Rx,
}

#[derive(Clone, Copy, Serialize)]
pub(crate) struct Bytes {
    pub rx: u64,
    pub tx: u64,
}

#[derive(Default)]
struct Counters {
    rx: AtomicU64,
    tx: AtomicU64,
}

impl Counters {
    fn add(&self, direction: Direction, bytes: u64) {
        let counter = match direction {
            Direction::Tx => &self.tx,
            Direction::Rx => &self.rx,
        };
        counter.fetch_add(bytes, Ordering::Relaxed);
    }

    fn snapshot(&self) -> Bytes {
        Bytes {
            rx: self.rx.load(Ordering::Relaxed),
            tx: self.tx.load(Ordering::Relaxed),
        }
    }
}

struct Row {
    destination: Option<String>,
    ingress: Ingress,
    listener: CancellationToken,
    bytes: Counters,
}

#[derive(Serialize)]
pub(crate) struct Connection {
    id: u64,
    destination: Option<String>,
    route: Option<Action>,
    transport: &'static str,
    ingress: Ingress,
    #[serde(flatten)]
    bytes: Bytes,
}

#[derive(Default)]
pub(crate) struct Connections {
    rows: Mutex<BTreeMap<u64, Arc<Row>>>,
    paused: AtomicBool,
    bytes: Counters,
}

impl Connections {
    pub(crate) fn pause(&self) {
        self.paused.store(true, Ordering::Relaxed);
        self.rows.lock().expect("connection registry").clear();
    }

    pub(crate) fn paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    pub(crate) fn snapshot(&self, route: Option<Action>) -> Vec<Connection> {
        self.rows
            .lock()
            .expect("connection registry")
            .iter()
            .filter(|(_, row)| !row.listener.is_cancelled())
            .map(|(&id, row)| Connection {
                id,
                destination: row.destination.clone(),
                route,
                transport: "tcp",
                ingress: row.ingress,
                bytes: row.bytes.snapshot(),
            })
            .collect()
    }

    pub(crate) fn bytes(&self) -> Bytes {
        self.bytes.snapshot()
    }

    fn open(
        &self,
        destination: Option<String>,
        ingress: Ingress,
        listener: &CancellationToken,
        next_id: &AtomicU64,
    ) -> Open<'_> {
        let mut rows = self.rows.lock().expect("connection registry");
        if rows.len() == LIST_LIMIT {
            rows.retain(|_, row| !row.listener.is_cancelled());
        }
        let entry = if rows.len() < LIST_LIMIT && !listener.is_cancelled() && !self.paused() {
            let id = next_id.fetch_add(1, Ordering::Relaxed) + 1;
            let row = Arc::new(Row {
                destination,
                ingress,
                listener: listener.clone(),
                bytes: Counters::default(),
            });
            rows.insert(id, row.clone());
            Some((id, row))
        } else {
            None
        };
        Open {
            registry: self,
            entry,
        }
    }
}

struct Open<'a> {
    registry: &'a Connections,
    entry: Option<(u64, Arc<Row>)>,
}

impl Open<'_> {
    fn add(&self, direction: Direction, bytes: u64) {
        self.registry.bytes.add(direction, bytes);
        if let Some((_, row)) = &self.entry {
            row.bytes.add(direction, bytes);
        }
    }
}

impl Drop for Open<'_> {
    fn drop(&mut self) {
        if let Some((id, _)) = &self.entry {
            self.registry
                .rows
                .lock()
                .expect("connection registry")
                .remove(id);
        }
    }
}

// This observer sees only bytes already written to the peer. Unknown or invalid
// handshakes disable observation, and the relay still copies both streams.
pub(crate) struct Observer<'a> {
    registry: &'a Connections,
    ingress: Ingress,
    listener: &'a CancellationToken,
    next_id: &'a AtomicU64,
    client: Frame,
    server: Frame,
    greeted: bool,
    negotiated: bool,
    destination: Option<Option<String>>,
    early_tx: u64,
    ignored: bool,
    open: Option<Open<'a>>,
}

impl<'a> Observer<'a> {
    pub(crate) fn new(
        registry: &'a Connections,
        ingress: Ingress,
        listener: &'a CancellationToken,
        next_id: &'a AtomicU64,
    ) -> Self {
        Self {
            registry,
            ingress,
            listener,
            next_id,
            client: Frame::new(),
            server: Frame::new(),
            greeted: false,
            negotiated: false,
            destination: None,
            early_tx: 0,
            ignored: false,
            open: None,
        }
    }

    pub(crate) fn forwarded(&mut self, direction: Direction, bytes: &[u8]) {
        if let Some(open) = &self.open {
            open.add(direction, bytes.len() as u64);
            return;
        }
        if self.ignored {
            return;
        }
        self.ignored = match direction {
            Direction::Tx => self.client_bytes(bytes).is_err(),
            Direction::Rx => self.server_bytes(bytes).is_err(),
        };
    }

    fn client_bytes(&mut self, mut bytes: &[u8]) -> Result<(), ()> {
        if !self.greeted {
            let Some(frame) = self.client.read(&mut bytes, greeting_size)? else {
                return Ok(());
            };
            if !frame[2..].contains(&0) {
                return Err(());
            }
            self.greeted = true;
        }
        if self.destination.is_none() {
            // CMD 1 is CONNECT. BIND and UDP ASSOCIATE remain opaque.
            let Some(frame) = self.client.read(&mut bytes, address_size)? else {
                return Ok(());
            };
            if frame[1] != 1 {
                return Err(());
            }
            self.destination = Some(destination(frame));
        }
        self.early_tx += bytes.len() as u64;
        Ok(())
    }

    fn server_bytes(&mut self, mut bytes: &[u8]) -> Result<(), ()> {
        if !self.negotiated {
            let Some(frame) = self.server.read(&mut bytes, |_| Ok(Some(2)))? else {
                return Ok(());
            };
            if !self.greeted || frame != [5u8, 0].as_slice() {
                return Err(());
            }
            self.negotiated = true;
        }
        let Some(frame) = self.server.read(&mut bytes, address_size)? else {
            return Ok(());
        };
        if frame[1] != 0 {
            return Err(());
        }
        let destination = self.destination.take().ok_or(())?;
        let open = self
            .registry
            .open(destination, self.ingress, self.listener, self.next_id);
        open.add(Direction::Tx, self.early_tx);
        open.add(Direction::Rx, bytes.len() as u64);
        self.open = Some(open);
        Ok(())
    }
}

struct Frame {
    bytes: [u8; MAX_FRAME],
    len: usize,
}

impl Frame {
    fn new() -> Self {
        Self {
            bytes: [0; MAX_FRAME],
            len: 0,
        }
    }

    fn read(
        &mut self,
        input: &mut &[u8],
        size: impl Fn(&[u8]) -> Result<Option<usize>, ()>,
    ) -> Result<Option<&[u8]>, ()> {
        while let Some((&byte, rest)) = input.split_first() {
            let next = self.bytes.get_mut(self.len).ok_or(())?;
            *next = byte;
            self.len += 1;
            *input = rest;
            if size(&self.bytes[..self.len])? == Some(self.len) {
                let len = std::mem::take(&mut self.len);
                return Ok(Some(&self.bytes[..len]));
            }
        }
        Ok(None)
    }
}

fn greeting_size(frame: &[u8]) -> Result<Option<usize>, ()> {
    match frame {
        [5, count, ..] if *count > 0 => Ok(Some(2 + usize::from(*count))),
        [5] => Ok(None),
        _ => Err(()),
    }
}

// Requests and replies use the same address encoding. The caller checks CMD/REP.
fn address_size(frame: &[u8]) -> Result<Option<usize>, ()> {
    match frame {
        [5, _, 0, 1, ..] => Ok(Some(10)),
        [5, _, 0, 3, size, ..] if *size > 0 => Ok(Some(7 + usize::from(*size))),
        [5, _, 0, 4, ..] => Ok(Some(22)),
        [5] | [5, _] | [5, _, 0] | [5, _, 0, 3] => Ok(None),
        _ => Err(()),
    }
}

fn destination(frame: &[u8]) -> Option<String> {
    let end = frame.len() - 2;
    let port = u16::from_be_bytes([frame[end], frame[end + 1]]);
    match frame[3] {
        1 => {
            let ip = Ipv4Addr::from(<[u8; 4]>::try_from(&frame[4..end]).ok()?);
            Some(SocketAddr::from((ip, port)).to_string())
        }
        3 => {
            let name = &frame[5..end];
            if !name
                .iter()
                .all(|&byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_'))
            {
                return None;
            }
            Some(format!("{}:{port}", std::str::from_utf8(name).ok()?))
        }
        4 => {
            let ip = Ipv6Addr::from(<[u8; 16]>::try_from(&frame[4..end]).ok()?);
            Some(SocketAddr::from((ip, port)).to_string())
        }
        _ => None,
    }
}
