//! A daemon of another protocol version (e.g. still running from before an update) holds the
//! socket: `mico` names it instead of saying Mico is not running, and `mico daemon stop`
//! stops it even though it cannot talk to it otherwise.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

/// A protocol 1 daemon: refuses newer clients at `hello`, stops on `shutdown`. Sends the
/// request types it saw.
fn fake_old_daemon(socket: &Path) -> (mpsc::Receiver<String>, Arc<AtomicBool>) {
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let listener = UnixListener::bind(socket).unwrap();
    let (tx, rx) = mpsc::channel();
    let stopped = Arc::new(AtomicBool::new(false));
    let stop = stopped.clone();
    let path = socket.to_owned();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|n| n > 0) {
                let msg: serde_json::Value = serde_json::from_str(&line).unwrap();
                line.clear();
                let id = &msg["id"];
                let kind = msg["req"]["type"].as_str().unwrap_or_default().to_string();
                let _ = tx.send(kind.clone());
                let reply = match kind.as_str() {
                    "hello" => serde_json::json!({"v": 1, "id": id, "err": {
                        "code": "protocol_mismatch",
                        "message": "daemon speaks protocol 1.x, client 2.x"}}),
                    _ => serde_json::json!({"v": 1, "id": id, "ok": {"type": "ok"}}),
                };
                let _ = writeln!(stream, "{reply}");
                if kind == "shutdown" {
                    let _ = std::fs::remove_file(&path);
                    stop.store(true, Ordering::SeqCst);
                    return;
                }
            }
        }
    });
    (rx, stopped)
}

fn mico(home: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_mico"))
        .args(args)
        .env("MICO_HOME", home)
        .output()
        .unwrap()
}

#[test]
fn an_older_daemon_is_named_and_can_be_stopped() {
    let home = tempfile::tempdir().unwrap();
    let socket = home.path().join("run/micod.sock");
    let (seen, stopped) = fake_old_daemon(&socket);

    let doctor = mico(home.path(), &["--no-start", "doctor"]);
    let text = String::from_utf8_lossy(&doctor.stdout);
    assert!(
        text.contains("another version is running") && text.contains("mico daemon restart"),
        "{text}"
    );

    let play = mico(home.path(), &["--no-start", "play", "x"]);
    let err = String::from_utf8_lossy(&play.stderr);
    assert!(!play.status.success());
    assert!(err.contains("another version"), "{err}");
    assert!(!err.contains("not running"), "{err}");

    let stop = mico(home.path(), &["daemon", "stop"]);
    assert!(stop.status.success(), "{stop:?}");
    assert!(
        String::from_utf8_lossy(&stop.stdout).contains("micod stopped"),
        "{stop:?}"
    );
    assert!(stopped.load(Ordering::SeqCst));
    let kinds: Vec<String> = seen.try_iter().collect();
    assert!(kinds.contains(&"shutdown".to_string()), "{kinds:?}");
    // the old daemon only ever saw handshakes before the shutdown
    assert!(
        kinds.iter().all(|k| k == "hello" || k == "shutdown"),
        "{kinds:?}"
    );
    std::thread::sleep(Duration::from_millis(50));
    assert!(!socket.exists());
}
