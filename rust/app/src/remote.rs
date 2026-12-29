/*! A connection to an `agent-boxd`: `ssh <host> <daemon> connect` for the box, or `<daemon> connect`
run here when the host is empty (this Mac). JSON lines both ways, reconnecting forever. Responses resolve the matching call; everything else arrives as `Incoming`. */

use agent_box_protocol::{encode, Call, Event, Request, ServerMessage};
use anyhow::{anyhow, Result};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

pub enum Incoming {
    Connected,
    Disconnected(String),
    Event(Event),
}

type Pending = Arc<Mutex<HashMap<u64, flume::Sender<Result<Value>>>>>;

/** Closes the connection for good when dropped (the window that owned it closed). */
pub struct RemoteGuard(Arc<Mutex<Connection>>);

// The reconnect loop runs one session at a time. Keep only its unreaped child,
// never a detached watcher with a PID that could later belong to someone else.
#[derive(Default)]
struct Connection {
    closed: bool,
    child: Option<Child>,
}

impl Drop for RemoteGuard {
    fn drop(&mut self) {
        let mut connection = self.0.lock().unwrap();
        connection.closed = true;
        // Break the reader's blocking read. Only the worker waits for the child.
        if let Some(child) = connection.child.as_mut() {
            let _ = child.kill();
        }
    }
}

struct SessionChild<'a>(&'a Mutex<Connection>);

impl<'a> SessionChild<'a> {
    fn attach(owner: &'a Mutex<Connection>, mut child: Child) -> Result<Self> {
        let mut connection = owner.lock().unwrap();
        if connection.closed {
            // The owner disappeared during spawn.
            drop(connection);
            let _ = child.kill();
            let _ = child.wait();
            return Err(anyhow!("connection closed"));
        }
        debug_assert!(connection.child.is_none());
        connection.child = Some(child);
        Ok(Self(owner))
    }
}

impl Drop for SessionChild<'_> {
    fn drop(&mut self) {
        let current = self.0.lock().unwrap().child.take();
        if let Some(mut child) = current {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/** The last lines the connection's process (ssh, or the local daemon) wrote to stderr. */
type ErrLines = Arc<Mutex<std::collections::VecDeque<String>>>;

const ERR_LINES: usize = 20;

/** A mirrored file waits until no call does, and the next one waits this many times as long as the last
took to write: over a slow link (the box through a relay) mirrors use at most about a quarter of it. */
const MIRROR_PACE: u32 = 3;

/** Mirrored files not yet written, by name: a newer copy replaces the waiting one, so they never pile up
on the connection ahead of calls. `kick` wakes the writer. */
#[derive(Clone)]
struct Mirrors {
    waiting: Arc<Mutex<BTreeMap<String, String>>>,
    kick: flume::Sender<()>,
    kicked: flume::Receiver<()>,
}

#[derive(Clone)]
pub struct Remote {
    out: flume::Sender<String>,
    pending: Pending,
    next_id: Arc<AtomicU64>,
    errors: ErrLines,
    mirrors: Mirrors,
}

impl Mirrors {
    fn new() -> Mirrors {
        let (kick, kicked) = flume::bounded(1);
        Mirrors { waiting: Arc::default(), kick, kicked }
    }
}

impl Remote {
    /** Connects to `spec`'s daemon with `path` as the process's PATH, reconnecting forever. */
    pub fn start(spec: crate::behavior::HostSpec, path: String) -> (Remote, flume::Receiver<Incoming>, RemoteGuard) {
        let owner = Arc::new(Mutex::new(Connection::default()));
        let (out_tx, out_rx) = flume::unbounded::<String>();
        let (in_tx, in_rx) = flume::unbounded::<Incoming>();
        let pending: Pending = Arc::default();
        let errors: ErrLines = Arc::default();
        let mirrors = Mirrors::new();
        let remote = Remote { out: out_tx, pending: pending.clone(), next_id: Arc::new(AtomicU64::new(1)), errors: errors.clone(), mirrors: mirrors.clone() };
        let connection = owner.clone();
        std::thread::spawn(move || loop {
            if connection.lock().unwrap().closed {
                break;
            }
            let err = session(&spec, &path, &out_rx, &mirrors, &in_tx, &pending, &connection, &errors);
            for (_, waiter) in pending.lock().unwrap().drain() {
                let _ = waiter.send(Err(anyhow!("disconnected")));
            }
            // ssh's own reason (an unknown host, a refused key) says more than "connection closed".
            let last = errors.lock().unwrap().back().cloned();
            let why = match last {
                Some(l) => format!("{err}: {l}"),
                None => err.to_string(),
            };
            let _ = in_tx.send(Incoming::Disconnected(why));
            std::thread::sleep(Duration::from_secs(spec.retry_secs));
        });
        (remote, in_rx, RemoteGuard(owner))
    }

    /** A connection to nothing: every call fails (for a host with no daemon configured). */
    pub fn detached() -> Remote {
        let (out, _) = flume::unbounded();
        Remote { out, pending: Arc::default(), next_id: Arc::new(AtomicU64::new(1)), errors: Arc::default(), mirrors: Mirrors::new() }
    }

    /** What the connection's process last wrote to stderr, oldest first. */
    pub fn stderr(&self) -> Vec<String> {
        self.errors.lock().unwrap().iter().cloned().collect()
    }

    pub async fn call(&self, call: Call) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = flume::bounded(1);
        self.pending.lock().unwrap().insert(id, tx);
        self.out.send(encode(&Request { id, call })).map_err(|_| anyhow!("connection closed"))?;
        rx.recv_async().await.map_err(|_| anyhow!("disconnected"))?
    }

    /** Fire and forget, for input that doesn't need an answer (terminal keystrokes). */
    pub fn send(&self, call: Call) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let _ = self.out.send(encode(&Request { id, call }));
    }

    /** Like `send`, but only the newest waiting copy per `key` goes out, after any calls (a mirrored file). */
    pub fn send_latest(&self, key: &str, call: Call) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.mirrors.waiting.lock().unwrap().insert(key.to_string(), encode(&Request { id, call }));
        let _ = self.mirrors.kick.try_send(());
    }
}

/** What came in from each machine since launch, by kind (`response` or the event's name): messages and bytes. */
static TRAFFIC: std::sync::LazyLock<Mutex<std::collections::BTreeMap<String, (u64, u64)>>> = std::sync::LazyLock::new(Default::default);

fn count_traffic(host: &str, line: &str, bytes: usize) {
    let kind = line.split_once("\"event\":\"").and_then(|(_, r)| r.split_once('"')).map(|(k, _)| k).unwrap_or("response");
    let host = if host.is_empty() { "local" } else { host };
    let mut t = TRAFFIC.lock().unwrap();
    let e = t.entry(format!("{host} {kind}")).or_default();
    e.0 += 1;
    e.1 += bytes as u64;
}

pub fn traffic() -> Value {
    TRAFFIC.lock().unwrap().iter().map(|(k, (n, b))| (k.clone(), serde_json::json!({"messages": n, "kb": b / 1024}))).collect::<serde_json::Map<_, _>>().into()
}

fn session(
    spec: &crate::behavior::HostSpec,
    path: &str,
    out_rx: &flume::Receiver<String>,
    mirrors: &Mirrors,
    in_tx: &flume::Sender<Incoming>,
    pending: &Pending,
    connection: &Mutex<Connection>,
    errors: &ErrLines,
) -> anyhow::Error {
    let mut cmd = if spec.ssh_host.is_empty() {
        let mut c = Command::new(crate::script::expand(&spec.daemon));
        c.arg("connect");
        c
    } else {
        let mut c = Command::new("/usr/bin/ssh");
        let zlib = if spec.compress { " --zlib" } else { "" };
        c.arg("-T").args(&spec.ssh_options).args([&spec.ssh_host, &format!("{} connect{zlib}", spec.daemon)]);
        c
    };
    // Not a fork with a pre_exec closure: forking this process (Chromium's threads and atfork handlers are in
    // it) can crash in the child. The debug port's socket is marked close-on-exec instead (chromium.rs), so
    // the daemon doesn't inherit it.
    // The listener may have appeared since Chromium initialization, before the first pump.
    // Do this in the parent, never in a pre_exec callback.
    crate::chromium::protect_before_spawn();
    let child = cmd
        .env("PATH", path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return e.into(),
    };
    errors.lock().unwrap().clear();
    if let Some(stderr) = child.stderr.take() {
        let errors = errors.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let line = line.trim().to_string();
                if line.is_empty() {
                    continue;
                }
                let mut e = errors.lock().unwrap();
                e.push_back(line);
                while e.len() > ERR_LINES {
                    e.pop_front();
                }
            }
        });
    }
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let session_child = match SessionChild::attach(connection, child) {
        Ok(guard) => guard,
        Err(e) => return e,
    };
    while out_rx.try_recv().is_ok() {}
    // Connected once the daemon answers, not once ssh starts: an ssh still trying to reach the box
    // isn't a connection. Id 0 matches no call, so the answer is dropped.
    let hello = encode(&Request { id: 0, call: Call::Hello { client: "agent-box-app".into() } });
    if let Err(e) = stdin.write_all(hello.as_bytes()).and_then(|_| stdin.flush()) {
        return e.into();
    }
    let mut answered = false;

    let writer_rx = out_rx.clone();
    let mirrors = mirrors.clone();
    let (stop_tx, stop_rx) = flume::bounded::<()>(1);
    let writer = std::thread::spawn(move || {
        let mut write = |line: &str| stdin.write_all(line.as_bytes()).and_then(|_| stdin.flush()).is_ok();
        let mut mirror_at = Instant::now();
        while stop_rx.is_empty() {
            if let Ok(line) = writer_rx.try_recv() {
                if !write(&line) {
                    break;
                }
                continue;
            }
            let mirror_waits = !mirrors.waiting.lock().unwrap().is_empty();
            if mirror_waits && Instant::now() >= mirror_at {
                let next = mirrors.waiting.lock().unwrap().pop_first();
                if let Some((_, line)) = next {
                    let started = Instant::now();
                    if !write(&line) {
                        break;
                    }
                    mirror_at = Instant::now() + started.elapsed() * MIRROR_PACE;
                }
                continue;
            }
            // None: stop; Some(None): look again; Some(Some(line)): a call to write.
            let selector = flume::Selector::new()
                .recv(&writer_rx, |line| line.ok().map(Some))
                .recv(&mirrors.kicked, |_| Some(None))
                .recv(&stop_rx, |_| None);
            let next = if mirror_waits {
                selector.wait_timeout(mirror_at.saturating_duration_since(Instant::now())).unwrap_or(Some(None))
            } else {
                selector.wait()
            };
            match next {
                None => break,
                Some(Some(line)) if !write(&line) => break,
                _ => {}
            }
        }
    });

    // A daemon too old for --zlib answers in plain JSON lines, which start with `{`; zlib starts otherwise.
    let mut raw = BufReader::new(stdout);
    let plain = raw.fill_buf().map(|b| b.first() == Some(&b'{')).unwrap_or(true);
    let mut reader: Box<dyn BufRead> = if plain { Box::new(raw) } else { Box::new(BufReader::new(flate2::bufread::ZlibDecoder::new(raw))) };
    let mut line = String::new();
    let err = loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break anyhow!("connection closed"),
            Ok(n) => {
                count_traffic(&spec.ssh_host, &line, n);
                match serde_json::from_str::<ServerMessage>(&line) {
                    Ok(m) if !answered => {
                        answered = true;
                        let _ = in_tx.send(Incoming::Connected);
                        if let ServerMessage::Event(e) = m {
                            let _ = in_tx.send(Incoming::Event(e));
                        }
                    }
                    Ok(ServerMessage::Response(r)) => {
                        if let Some(waiter) = pending.lock().unwrap().remove(&r.id) {
                            let _ = waiter.send(match r.error {
                                Some(e) => Err(anyhow!(e)),
                                None => Ok(r.result.unwrap_or(Value::Null)),
                            });
                        }
                    }
                    Ok(ServerMessage::Event(e)) => {
                        let _ = in_tx.send(Incoming::Event(e));
                    }
                    Err(e) => {
                        use std::io::Write as _;
                        let log = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".agent-box/remote.log");
                        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(log) {
                            let _ = writeln!(f, "unreadable message from the box ({e}): {}", line.chars().take(300).collect::<String>());
                        }
                    }
                }
            }
            Err(e) => break e.into(),
        }
    };
    let _ = stop_tx.send(());
    drop(session_child);
    // A previous writer must never consume a call intended for the next session.
    let _ = writer.join();
    err
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_disconnects_leave_no_child_in_the_guard() {
        let owner = Arc::new(Mutex::new(Connection::default()));
        let guard = RemoteGuard(owner.clone());
        let spec = crate::behavior::HostSpec {
            name: "test".into(), ssh_host: String::new(), daemon: "/usr/bin/false".into(),
            ssh_options: Vec::new(), retry_secs: 0, compress: false,
        };
        let (_tx, rx) = flume::unbounded();
        let (tx, _rx) = flume::unbounded();
        let mirrors = Mirrors::new();
        let pending = Pending::default();
        let errors = ErrLines::default();
        for _ in 0..64 {
            let _ = session(&spec, "/usr/bin:/bin", &rx, &mirrors, &tx, &pending, &owner, &errors);
            assert!(owner.lock().unwrap().child.is_none());
        }
        assert!(!owner.lock().unwrap().closed);
        drop(guard);
        assert!(owner.lock().unwrap().closed);
    }

    #[test]
    fn close_interrupts_only_the_current_reader_and_rejects_a_late_spawn() {
        let owner = Arc::new(Mutex::new(Connection::default()));
        let guard = RemoteGuard(owner.clone());
        let mut child = Command::new("/bin/sleep").arg("5").stdout(Stdio::piped()).spawn().unwrap();
        let stdout = child.stdout.take().unwrap();
        let session = SessionChild::attach(&owner, child).unwrap();
        let start = Instant::now();
        drop(guard);
        assert!(BufReader::new(stdout).fill_buf().unwrap().is_empty());
        drop(session);
        assert!(owner.lock().unwrap().child.is_none());
        let late = Command::new("/bin/sleep").arg("5").spawn().unwrap();
        assert!(SessionChild::attach(&owner, late).is_err());
        assert!(start.elapsed() < Duration::from_secs(3));
    }
}
