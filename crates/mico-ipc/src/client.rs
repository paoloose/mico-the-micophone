//! Client side of the protocol.
//!
//! [`Client`] is a simple blocking client (one request at a time; events that arrive in
//! between are queued). [`Client::into_shared`] turns it into a [`SharedClient`] whose reader
//! thread routes replies and delivers events on a channel, for GUIs.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use crate::{
    ENVELOPE_VERSION, ErrorBody, ErrorCode, Event, MAX_SERVER_LINE, PROTO, Request,
    RequestEnvelope, Response, ServerEnvelope, decode, encode,
};

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("the Mico daemon is not running ({0})")]
    NotRunning(std::io::Error),
    /// A daemon of another protocol version holds the socket (stop it with [`shutdown`]).
    #[error(
        "a Mico daemon of another version is running ({0}); replace it with `mico daemon restart`"
    )]
    Incompatible(String),
    #[error("connection to the daemon failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("{}", .0.message)]
    Daemon(ErrorBody),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("the daemon did not answer in time")]
    Timeout,
    #[error("the daemon closed the connection")]
    Closed,
}

impl ClientError {
    pub fn code(&self) -> Option<ErrorCode> {
        match self {
            ClientError::Daemon(b) => Some(b.code),
            _ => None,
        }
    }
}

/// Requests waiting for their reply, by id.
type Pending = Arc<Mutex<HashMap<u64, mpsc::Sender<Result<Response, ClientError>>>>>;

/// Information from the daemon's welcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Welcome {
    pub daemon: String,
    pub backend: String,
}

pub struct Client {
    writer: UnixStream,
    reader: BufReader<UnixStream>,
    next_id: u64,
    events: VecDeque<Event>,
    welcome: Welcome,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("welcome", &self.welcome)
            .finish_non_exhaustive()
    }
}

fn read_envelope(reader: &mut BufReader<UnixStream>) -> Result<ServerEnvelope, ClientError> {
    let mut line = String::new();
    let n = Read::by_ref(reader)
        .take(MAX_SERVER_LINE as u64)
        .read_line(&mut line)?;
    if n == 0 {
        return Err(ClientError::Closed);
    }
    if !line.ends_with('\n') && n >= MAX_SERVER_LINE {
        return Err(ClientError::Protocol(format!(
            "reply longer than {MAX_SERVER_LINE} bytes"
        )));
    }
    decode(&line).map_err(|e| {
        // a whole reply can be megabytes: show its start only
        let start: String = line.trim_end().chars().take(200).collect();
        ClientError::Protocol(format!("{e}: {start}"))
    })
}

/// Asks whatever daemon holds `socket` to shut down, without a handshake, so it works with
/// daemons of any protocol version (`shutdown` has not changed). Returns once the request
/// was answered or the connection closed.
pub fn shutdown(socket: &Path) -> Result<(), ClientError> {
    let mut stream = UnixStream::connect(socket).map_err(ClientError::NotRunning)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.write_all(
        encode(&RequestEnvelope {
            v: ENVELOPE_VERSION,
            id: 1,
            req: Request::Shutdown,
        })
        .as_bytes(),
    )?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    Ok(())
}

impl Client {
    /// Connects and performs the handshake. `client` identifies the caller (`mico-cli/0.1.0`).
    pub fn connect(socket: &Path, client: &str) -> Result<Self, ClientError> {
        let stream = UnixStream::connect(socket).map_err(ClientError::NotRunning)?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        let reader = BufReader::new(stream.try_clone()?);
        let mut c = Client {
            writer: stream,
            reader,
            next_id: 1,
            events: VecDeque::new(),
            welcome: Welcome {
                daemon: String::new(),
                backend: String::new(),
            },
        };
        let hello = c.request(Request::Hello {
            proto: PROTO,
            client: client.into(),
        });
        let hello = match hello {
            Err(ClientError::Daemon(b)) if b.code == ErrorCode::ProtocolMismatch => {
                return Err(ClientError::Incompatible(b.message));
            }
            other => other?,
        };
        match hello {
            Response::Welcome {
                proto,
                daemon,
                backend,
            } => {
                if proto.major != PROTO.major {
                    return Err(ClientError::Incompatible(format!(
                        "daemon speaks protocol {}.{}, this client {}.{}",
                        proto.major, proto.minor, PROTO.major, PROTO.minor
                    )));
                }
                c.welcome = Welcome { daemon, backend };
                Ok(c)
            }
            other => Err(ClientError::Protocol(format!(
                "unexpected handshake reply {other:?}"
            ))),
        }
    }

    pub fn welcome(&self) -> &Welcome {
        &self.welcome
    }

    /// Sets how long a request may wait for its reply.
    pub fn set_timeout(&mut self, t: Option<Duration>) -> Result<(), ClientError> {
        self.reader.get_ref().set_read_timeout(t)?;
        Ok(())
    }

    /// Sends a request and waits for its reply.
    pub fn request(&mut self, req: Request) -> Result<Response, ClientError> {
        let id = self.next_id;
        self.next_id += 1;
        let line = encode(&RequestEnvelope {
            v: ENVELOPE_VERSION,
            id,
            req,
        });
        self.writer.write_all(line.as_bytes())?;
        loop {
            let env = read_envelope(&mut self.reader).map_err(|e| match e {
                ClientError::Io(io)
                    if matches!(
                        io.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    ClientError::Timeout
                }
                e => e,
            })?;
            if let Some(ev) = env.ev {
                self.events.push_back(ev);
                continue;
            }
            if env.id != Some(id) {
                continue;
            }
            if let Some(err) = env.err {
                return Err(ClientError::Daemon(err));
            }
            return env
                .ok
                .ok_or_else(|| ClientError::Protocol("reply without result".into()));
        }
    }

    /// Waits for the next event (`None` timeout = forever).
    pub fn next_event(&mut self, timeout: Option<Duration>) -> Result<Option<Event>, ClientError> {
        if let Some(e) = self.events.pop_front() {
            return Ok(Some(e));
        }
        self.reader.get_ref().set_read_timeout(timeout)?;
        loop {
            match read_envelope(&mut self.reader) {
                Ok(env) => {
                    if let Some(ev) = env.ev {
                        return Ok(Some(ev));
                    }
                }
                Err(ClientError::Io(e))
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    return Ok(None);
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Moves the connection to a background reader thread.
    pub fn into_shared(self) -> (SharedClient, mpsc::Receiver<Event>) {
        let (ev_tx, ev_rx) = mpsc::channel();
        for e in self.events {
            let _ = ev_tx.send(e);
        }
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let mut reader = self.reader;
        let _ = reader.get_ref().set_read_timeout(None);
        let p = pending.clone();
        let alive = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let alive_r = alive.clone();
        std::thread::Builder::new()
            .name("mico-ipc-reader".into())
            .spawn(move || {
                while let Ok(env) = read_envelope(&mut reader) {
                    {
                        {
                            if let Some(ev) = env.ev {
                                if ev_tx.send(ev).is_err() {
                                    break;
                                }
                                continue;
                            }
                            let Some(id) = env.id else { continue };
                            let tx = p.lock().ok().and_then(|mut m| m.remove(&id));
                            if let Some(tx) = tx {
                                let r = match (env.ok, env.err) {
                                    (_, Some(e)) => Err(ClientError::Daemon(e)),
                                    (Some(ok), None) => Ok(ok),
                                    (None, None) => {
                                        Err(ClientError::Protocol("empty reply".into()))
                                    }
                                };
                                let _ = tx.send(r);
                            }
                        }
                    }
                }
                alive_r.store(false, Ordering::Release);
                // fail every waiting request
                if let Ok(mut m) = p.lock() {
                    for (_, tx) in m.drain() {
                        let _ = tx.send(Err(ClientError::Closed));
                    }
                }
            })
            .expect("spawn reader thread");
        (
            SharedClient {
                writer: Arc::new(Writer(Mutex::new(self.writer))),
                pending,
                next_id: Arc::new(AtomicU64::new(self.next_id)),
                welcome: self.welcome,
                alive,
            },
            ev_rx,
        )
    }
}

/// Write half; shutting the socket down when the last handle goes away also ends the
/// reader thread (which holds a duplicate of the socket).
struct Writer(Mutex<UnixStream>);

impl Drop for Writer {
    fn drop(&mut self) {
        if let Ok(s) = self.0.lock() {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }
}

/// A thread-safe client; replies are routed by a reader thread.
#[derive(Clone)]
pub struct SharedClient {
    writer: Arc<Writer>,
    pending: Pending,
    next_id: Arc<AtomicU64>,
    welcome: Welcome,
    alive: Arc<std::sync::atomic::AtomicBool>,
}

impl std::fmt::Debug for SharedClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedClient")
            .field("welcome", &self.welcome)
            .finish_non_exhaustive()
    }
}

impl SharedClient {
    pub fn welcome(&self) -> &Welcome {
        &self.welcome
    }

    /// Whether the connection is still open.
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// Sends a request and waits up to `timeout` for the reply.
    pub fn request(&self, req: Request, timeout: Duration) -> Result<Response, ClientError> {
        let rx = self.send(req)?;
        match rx.recv_timeout(timeout) {
            Ok(r) => r,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(ClientError::Timeout),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(ClientError::Closed),
        }
    }

    /// Sends a request without waiting; the reply arrives on the returned channel.
    pub fn send(
        &self,
        req: Request,
    ) -> Result<mpsc::Receiver<Result<Response, ClientError>>, ClientError> {
        if !self.is_alive() {
            return Err(ClientError::Closed);
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        self.pending
            .lock()
            .map_err(|_| ClientError::Closed)?
            .insert(id, tx);
        let line = encode(&RequestEnvelope {
            v: ENVELOPE_VERSION,
            id,
            req,
        });
        let mut w = self.writer.0.lock().map_err(|_| ClientError::Closed)?;
        if let Err(e) = w.write_all(line.as_bytes()) {
            if let Ok(mut m) = self.pending.lock() {
                m.remove(&id);
            }
            return Err(e.into());
        }
        Ok(rx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    /// A tiny fake daemon answering hello and echoing play requests as errors.
    fn fake_daemon(path: &Path) -> std::thread::JoinHandle<()> {
        let listener = UnixListener::bind(path).unwrap();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut w = stream.try_clone().unwrap();
            let r = BufReader::new(stream);
            for line in r.lines() {
                let Ok(line) = line else { break };
                let env: RequestEnvelope = decode(&line).unwrap();
                let reply = match env.req {
                    Request::Hello { .. } => ServerEnvelope::ok(
                        env.id,
                        Response::Welcome {
                            proto: PROTO,
                            daemon: "test".into(),
                            backend: "fake".into(),
                        },
                    ),
                    Request::Play { clip, .. } => {
                        // an event first, then the error
                        w.write_all(
                            encode(&ServerEnvelope::event(Event::ClipStarted {
                                clip: clip.clone(),
                            }))
                            .as_bytes(),
                        )
                        .unwrap();
                        ServerEnvelope::err(
                            env.id,
                            ErrorCode::ClipNotFound,
                            format!("no clip named '{clip}'"),
                        )
                    }
                    _ => ServerEnvelope::ok(env.id, Response::Ok),
                };
                w.write_all(encode(&reply).as_bytes()).unwrap();
            }
        })
    }

    #[test]
    fn blocking_client_handshakes_and_queues_events() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("s.sock");
        let t = fake_daemon(&sock);
        let mut c = Client::connect(&sock, "test").unwrap();
        assert_eq!(c.welcome().backend, "fake");
        let e = c
            .request(Request::Play {
                clip: "x".into(),
                gain_db: None,
                board: None,
            })
            .unwrap_err();
        assert_eq!(e.code(), Some(ErrorCode::ClipNotFound));
        assert_eq!(e.to_string(), "no clip named 'x'");
        assert_eq!(
            c.next_event(Some(Duration::from_millis(10))).unwrap(),
            Some(Event::ClipStarted { clip: "x".into() })
        );
        assert!(matches!(c.request(Request::StopAll).unwrap(), Response::Ok));
        drop(c);
        t.join().unwrap();
    }

    #[test]
    fn shared_client_routes_replies_and_events() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("s.sock");
        let t = fake_daemon(&sock);
        let (c, events) = Client::connect(&sock, "test").unwrap().into_shared();
        let e = c.request(
            Request::Play {
                clip: "y".into(),
                gain_db: None,
                board: None,
            },
            Duration::from_secs(2),
        );
        assert!(matches!(e, Err(ClientError::Daemon(_))));
        assert_eq!(
            events.recv_timeout(Duration::from_secs(2)).unwrap(),
            Event::ClipStarted { clip: "y".into() }
        );
        assert!(matches!(
            c.request(Request::Status, Duration::from_secs(2)).unwrap(),
            Response::Ok
        ));
        drop(c);
        drop(events);
        t.join().unwrap();
    }

    #[test]
    fn missing_daemon_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let e = Client::connect(&dir.path().join("none.sock"), "t").unwrap_err();
        assert!(matches!(e, ClientError::NotRunning(_)));
    }
}
