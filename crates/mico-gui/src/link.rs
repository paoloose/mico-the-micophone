//! Connection to the daemon, behind a trait so the UI can be tested with a mock.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use mico_config::Paths;
use mico_ipc::{Client, ClientError, Event, GraphInfo, Request, Response, SharedClient, Topic};

const CLIENT: &str = concat!("mico-gui/", env!("CARGO_PKG_VERSION"));

/// Connection state shown in the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkState {
    Connecting,
    Connected {
        backend: String,
    },
    Disconnected(String),
    /// The user turned Mico off: the daemon is stopped and Mico Mic does not exist.
    Off,
}

/// Something that happened on the connection.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    Event(Event),
    Reply(Response),
    GraphApplied(Result<GraphInfo, String>),
    /// The `apply_graph` was refused because the patch changed meanwhile.
    GraphConflict,
    Error(String),
}

/// What the UI needs from a daemon connection.
pub trait DaemonLink {
    /// Fire-and-forget request; the reply arrives through [`DaemonLink::poll`].
    fn send(&mut self, req: Request);
    /// Everything received since the last call (also drives reconnection).
    fn poll(&mut self) -> Vec<Incoming>;
    fn state(&self) -> LinkState;
    /// Turns Mico on (starts the daemon) or off (stops it, which removes Mico Mic).
    fn set_power(&mut self, on: bool);
}

struct Pending {
    reply: mpsc::Receiver<Result<Response, ClientError>>,
    apply_graph: bool,
}

/// The real connection over the Unix socket, with automatic reconnect and daemon start.
pub struct SocketLink {
    socket: PathBuf,
    client: Option<SharedClient>,
    events: Option<mpsc::Receiver<Event>>,
    pending: Vec<Pending>,
    apply_send_error: Option<String>,
    state: LinkState,
    next_attempt: Instant,
    tried_start: bool,
    /// A daemon of another version was asked to stop (once per window).
    replaced: bool,
    /// False after the user turned Mico off: no automatic daemon start until turned on.
    wanted: bool,
}

impl std::fmt::Debug for SocketLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SocketLink")
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

impl Default for SocketLink {
    fn default() -> Self {
        Self::new(Paths::from_env().socket())
    }
}

impl SocketLink {
    pub fn new(socket: PathBuf) -> Self {
        Self {
            socket,
            client: None,
            events: None,
            pending: Vec::new(),
            apply_send_error: None,
            state: LinkState::Connecting,
            next_attempt: Instant::now(),
            tried_start: false,
            replaced: false,
            wanted: true,
        }
    }

    fn try_connect(&mut self) -> Vec<Incoming> {
        match Client::connect(&self.socket, CLIENT) {
            Ok(c) => {
                let backend = c.welcome().backend.clone();
                let (client, events) = c.into_shared();
                if let Ok(rx) = client.send(Request::Subscribe {
                    topics: vec![Topic::State, Topic::Meters, Topic::Voices],
                }) {
                    self.pending.push(Pending {
                        reply: rx,
                        apply_graph: false,
                    });
                }
                if let Ok(rx) = client.send(Request::GetGraph) {
                    self.pending.push(Pending {
                        reply: rx,
                        apply_graph: false,
                    });
                }
                self.client = Some(client);
                self.events = Some(events);
                // started by someone else (e.g. `mico play`) while we were off
                self.wanted = true;
                self.state = LinkState::Connected { backend };
                Vec::new()
            }
            Err(ClientError::NotRunning(_)) if !self.wanted => {
                self.state = LinkState::Off;
                self.next_attempt = Instant::now() + Duration::from_secs(1);
                Vec::new()
            }
            Err(ClientError::Incompatible(_)) if self.wanted && !self.replaced => {
                // an older or newer daemon cannot serve this window: stop it once and let
                // the next attempt start this version's
                self.replaced = true;
                let _ = mico_ipc::client::shutdown(&self.socket);
                self.state = LinkState::Connecting;
                self.next_attempt = Instant::now() + Duration::from_millis(300);
                Vec::new()
            }
            Err(ClientError::NotRunning(_)) if !self.tried_start => {
                self.tried_start = true;
                start_daemon();
                self.state = LinkState::Connecting;
                self.next_attempt = Instant::now() + Duration::from_millis(300);
                Vec::new()
            }
            Err(e) => {
                self.state = LinkState::Disconnected(e.to_string());
                self.next_attempt = Instant::now() + Duration::from_secs(1);
                Vec::new()
            }
        }
    }
}

impl DaemonLink for SocketLink {
    fn send(&mut self, req: Request) {
        let apply_graph = matches!(req, Request::ApplyGraph { .. });
        if let Some(c) = &self.client {
            match c.send(req) {
                Ok(reply) => self.pending.push(Pending { reply, apply_graph }),
                Err(error) => {
                    if apply_graph {
                        self.apply_send_error = Some(error.to_string());
                    }
                    self.client = None;
                }
            }
        } else if apply_graph {
            self.apply_send_error = Some("Connect to Mico before applying routing changes".into());
        }
    }

    fn poll(&mut self) -> Vec<Incoming> {
        let mut out = Vec::new();
        if let Some(error) = self.apply_send_error.take() {
            out.push(Incoming::GraphApplied(Err(error)));
        }
        if self.client.as_ref().is_some_and(|c| !c.is_alive()) {
            self.client = None;
            self.events = None;
            self.state = if self.wanted {
                LinkState::Disconnected("connection to the Mico daemon lost".into())
            } else {
                LinkState::Off
            };
            self.next_attempt = Instant::now() + Duration::from_millis(500);
            self.tried_start = false;
        }
        if self.client.is_none() && Instant::now() >= self.next_attempt {
            out.extend(self.try_connect());
        }
        if let Some(ev) = &self.events {
            while let Ok(e) = ev.try_recv() {
                out.push(Incoming::Event(e));
            }
        }
        self.pending
            .retain(|pending| match pending.reply.try_recv() {
                Ok(Ok(Response::Graph(graph))) if pending.apply_graph => {
                    out.push(Incoming::GraphApplied(Ok(graph)));
                    false
                }
                Ok(Ok(_)) if pending.apply_graph => {
                    out.push(Incoming::GraphApplied(Err(
                        "Mico returned an unexpected routing reply".into(),
                    )));
                    false
                }
                Ok(Ok(r)) => {
                    out.push(Incoming::Reply(r));
                    false
                }
                Ok(Err(e)) => {
                    let conflict = matches!(&e, mico_ipc::ClientError::Daemon(body)
                        if body.code == mico_ipc::ErrorCode::Conflict);
                    out.push(if pending.apply_graph && conflict {
                        Incoming::GraphConflict
                    } else if pending.apply_graph {
                        Incoming::GraphApplied(Err(e.to_string()))
                    } else {
                        Incoming::Error(e.to_string())
                    });
                    false
                }
                Err(mpsc::TryRecvError::Empty) => true,
                Err(mpsc::TryRecvError::Disconnected) => {
                    if pending.apply_graph {
                        out.push(Incoming::GraphApplied(Err(
                            "Connection lost while applying routing".into(),
                        )));
                    }
                    false
                }
            });
        out
    }

    fn state(&self) -> LinkState {
        self.state.clone()
    }

    fn set_power(&mut self, on: bool) {
        if on {
            self.wanted = true;
            self.tried_start = false;
            self.state = LinkState::Connecting;
            self.next_attempt = Instant::now();
            return;
        }
        self.wanted = false;
        if let Some(c) = self.client.take() {
            // wait briefly for the reply so the request is not lost if the window exits now
            let _ = c.request(Request::Shutdown, Duration::from_millis(500));
        }
        self.events = None;
        self.pending.clear();
        self.state = LinkState::Off;
        // give the daemon time to exit before looking for it again
        self.next_attempt = Instant::now() + Duration::from_secs(2);
    }
}

/// Starts the daemon next to the window's executable, detached and without a console window.
#[cfg(windows)]
pub fn start_daemon() {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let micod = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("micod.exe")))
        .filter(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from("micod.exe"));
    let _ = std::process::Command::new(micod)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW)
        .spawn();
}

/// Starts the daemon: via its systemd user unit when installed, otherwise directly.
#[cfg(unix)]
pub fn start_daemon() {
    let unit = std::process::Command::new("systemctl")
        .args(["--user", "start", "mico.service"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if unit {
        return;
    }
    use std::os::unix::process::CommandExt;
    let micod = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("micod")))
        .filter(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from("micod"));
    let _ = std::process::Command::new(micod)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn();
}

/// The AppleScript that asks for audio files on macOS and prints one POSIX path per line.
const MAC_CHOOSER: &str = r#"set picked to choose file with prompt "Add clips" of type {"public.audio"} with multiple selections allowed
set out to ""
repeat with f in picked
set out to out & POSIX path of f & linefeed
end repeat
return out"#;

/// The PowerShell that asks for audio files on Windows (the system's open dialog) and prints
/// one path per line, in UTF-8.
const WINDOWS_CHOOSER: &str = "[Console]::OutputEncoding = [Text.Encoding]::UTF8; \
Add-Type -AssemblyName System.Windows.Forms; \
$d = New-Object System.Windows.Forms.OpenFileDialog; \
$d.Title = 'Add clips'; $d.Multiselect = $true; \
$d.Filter = 'Audio|*.wav;*.mp3;*.ogg;*.oga;*.flac'; \
if ($d.ShowDialog() -eq 'OK') { $d.FileNames }";

/// Opens a native file chooser: the system one on macOS and Windows, zenity/kdialog/qarma
/// elsewhere when available. Returns None when no chooser exists (the window then explains
/// drag and drop).
pub fn pick_audio_files() -> Option<Vec<PathBuf>> {
    if cfg!(windows) {
        #[cfg(windows)]
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new("powershell");
        cmd.args(["-NoProfile", "-STA", "-Command", WINDOWS_CHOOSER]);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000); // no console window
        let o = cmd.output().ok()?;
        return Some(
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(PathBuf::from)
                .collect(),
        );
    }
    if cfg!(target_os = "macos") {
        // cancelling makes osascript fail with nothing on stdout: no files
        let o = std::process::Command::new("osascript")
            .args(["-e", MAC_CHOOSER])
            .output()
            .ok()?;
        return Some(
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(PathBuf::from)
                .collect(),
        );
    }
    let filters = "*.wav *.mp3 *.ogg *.oga *.flac *.WAV *.MP3 *.OGG *.FLAC";
    let tries: [(&str, Vec<String>); 3] = [
        (
            "zenity",
            vec![
                "--file-selection".into(),
                "--multiple".into(),
                "--separator=\n".into(),
                "--title=Add clips".into(),
                format!("--file-filter=Audio | {filters}"),
            ],
        ),
        (
            "qarma",
            vec![
                "--file-selection".into(),
                "--multiple".into(),
                "--separator=\n".into(),
            ],
        ),
        (
            "kdialog",
            vec![
                "--getopenfilename".into(),
                ".".into(),
                format!("Audio ({filters})"),
                "--multiple".into(),
                "--separate-output".into(),
            ],
        ),
    ];
    for (prog, args) in tries {
        match std::process::Command::new(prog).args(&args).output() {
            Ok(o) => {
                let files = String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(PathBuf::from)
                    .collect();
                return Some(files);
            }
            Err(_) => continue,
        }
    }
    None
}

/// Whether a dropped file looks like audio.
pub fn is_audio(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        matches!(
            e.to_ascii_lowercase().as_str(),
            "wav" | "mp3" | "ogg" | "oga" | "flac"
        )
    })
}
