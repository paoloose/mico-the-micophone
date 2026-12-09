//! The control socket: accepts clients and shuttles lines to/from the controller.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;

use mico_ipc::local::{UnixListener, UnixStream};
use mico_ipc::{ErrorCode, MAX_LINE, RequestEnvelope, ServerEnvelope, decode, encode};

use crate::controller::Msg;

pub type ClientId = u64;

static NEXT_CLIENT: AtomicU64 = AtomicU64::new(1);

/// Binds the socket, replacing a stale one (the instance lock is already held).
pub fn bind(path: &Path) -> std::io::Result<UnixListener> {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let l = UnixListener::bind(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(l)
}

pub fn spawn_accept_loop(listener: UnixListener, tx: mpsc::Sender<Msg>) {
    std::thread::Builder::new()
        .name("mico-accept".into())
        .spawn(move || {
            for stream in listener.incoming() {
                match stream {
                    Ok(s) => {
                        if !same_user(&s) {
                            tracing::warn!("rejected a client of another user");
                            continue;
                        }
                        spawn_client(s, tx.clone());
                    }
                    Err(e) => tracing::warn!(error = %e, "accept failed"),
                }
            }
        })
        .expect("spawn accept thread");
}

/// Whether the peer runs as our user (a failed lookup lets it through: the socket lives in a
/// private directory anyway).
#[cfg(target_os = "linux")]
fn same_user(s: &UnixStream) -> bool {
    use std::os::fd::AsRawFd;
    #[allow(unsafe_code)]
    // SAFETY: getuid has no preconditions; getsockopt writes a ucred of the given size.
    unsafe {
        let mut cred = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let rc = libc::getsockopt(
            s.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        );
        rc != 0 || cred.uid == libc::getuid()
    }
}

/// Windows reports no peer for a Unix socket; the socket lives in the user's own
/// `%LOCALAPPDATA%`, which other users cannot open.
#[cfg(windows)]
fn same_user(_: &UnixStream) -> bool {
    true
}

#[cfg(all(unix, not(target_os = "linux")))]
fn same_user(s: &UnixStream) -> bool {
    use std::os::fd::AsRawFd;
    #[allow(unsafe_code)]
    // SAFETY: getuid has no preconditions; getpeereid writes two ids.
    unsafe {
        let (mut uid, mut gid) = (0, 0);
        libc::getpeereid(s.as_raw_fd(), &mut uid, &mut gid) != 0 || uid == libc::getuid()
    }
}

fn spawn_client(stream: UnixStream, tx: mpsc::Sender<Msg>) {
    let id = NEXT_CLIENT.fetch_add(1, Ordering::Relaxed);
    let (out_tx, out_rx) = mpsc::channel::<ServerEnvelope>();
    let Ok(write_half) = stream.try_clone() else {
        return;
    };
    if tx
        .send(Msg::Connected {
            client: id,
            tx: out_tx.clone(),
        })
        .is_err()
    {
        return;
    }

    std::thread::Builder::new()
        .name(format!("mico-client-{id}-w"))
        .spawn(move || {
            let mut w = std::io::BufWriter::new(write_half);
            while let Ok(msg) = out_rx.recv() {
                if w.write_all(encode(&msg).as_bytes()).is_err() {
                    break;
                }
                // batch whatever else is queued, then flush
                while let Ok(more) = out_rx.try_recv() {
                    if w.write_all(encode(&more).as_bytes()).is_err() {
                        return;
                    }
                }
                if w.flush().is_err() {
                    break;
                }
            }
            let _ = w.get_ref().shutdown(std::net::Shutdown::Both);
        })
        .expect("spawn client writer");

    std::thread::Builder::new()
        .name(format!("mico-client-{id}-r"))
        .spawn(move || {
            let mut reader = BufReader::new(stream);
            loop {
                let mut line = String::new();
                match Read::by_ref(&mut reader)
                    .take(MAX_LINE as u64)
                    .read_line(&mut line)
                {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                if line.trim().is_empty() {
                    continue;
                }
                if !line.ends_with('\n') {
                    let _ = out_tx.send(ServerEnvelope::err(
                        0,
                        ErrorCode::BadRequest,
                        "line too long",
                    ));
                    break;
                }
                match decode::<RequestEnvelope>(&line) {
                    Ok(env) => {
                        if tx
                            .send(Msg::Request {
                                client: id,
                                id: env.id,
                                req: env.req,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(e) => {
                        // try to recover the id so the client can match the error
                        let rid = serde_json::from_str::<serde_json::Value>(&line)
                            .ok()
                            .and_then(|v| v.get("id")?.as_u64())
                            .unwrap_or(0);
                        let _ = out_tx.send(ServerEnvelope::err(
                            rid,
                            ErrorCode::BadRequest,
                            e.to_string(),
                        ));
                    }
                }
            }
            let _ = tx.send(Msg::Disconnected(id));
        })
        .expect("spawn client reader");
}
