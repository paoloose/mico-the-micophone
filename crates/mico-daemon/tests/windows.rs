//! End to end on Windows: the real `micod` (launcher, then `micod-wasapi`) serves Mico Mic
//! through usbip-win2; a clip played through the socket reaches an app recording Mico Mic, the
//! recording is counted, an application captured with process loopback reaches it too (also
//! Only to Mico), and the daemon shuts down cleanly.
//!
//! Needs usbip-win2 and the Windows Audio service; runs only with `MICO_WINDOWS_E2E=1` (the
//! Windows CI job sets it), since it attaches a device to the machine.
#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use mico_backend_wasapi::{AppOutputPolicy, OutputOverrides};
use mico_graph::{CALL, Graph, Link, Node, NodeKind};
use mico_ipc::{Client, GraphInfo, Request, Response};
use mico_testkit::signal::{db, glitches, rms, sine, tone_db, tone_span};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, DEVICE_STATE_ACTIVE, EDataFlow, IAudioCaptureClient,
    IAudioClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, eCapture,
    eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, STGM_READ,
};

const CLIP_HZ: f32 = 880.0;
const CLIP_DB: f32 = -12.0;
const APP_HZ: f32 = 750.0;
const APP_DB: f32 = -18.0;
/// How loud the app must reach Mico Mic: clearly heard. PowerShell's player goes through
/// Windows' old sound API, which mixes it at a level of its own (-34 dBFS for this file on the
/// runners), so its exact level is not Mico's to check.
const APP_HEARD_DB: f32 = -45.0;

/// Every test attaches the same device: one at a time.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn enabled() -> bool {
    if std::env::var_os("MICO_WINDOWS_E2E").is_some() {
        return true;
    }
    eprintln!("skipped: set MICO_WINDOWS_E2E=1 (needs usbip-win2 and Windows Audio)");
    false
}

/// The daemon, killed if the test fails before it shuts it down.
struct Daemon {
    child: Child,
    log: PathBuf,
    socket: PathBuf,
    /// Its home, kept until the log is read (dropped after the fields above).
    home: tempfile::TempDir,
    _com: Com,
}

struct Com;

impl Com {
    fn init() -> Self {
        // SAFETY: the test runs its Windows audio calls on this thread.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() }.unwrap();
        Self
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: balances the successful initialization on the test thread.
        unsafe { CoUninitialize() };
    }
}

impl Daemon {
    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        match self.child.try_wait() {
            Ok(Some(status)) => eprintln!("micod had exited: {status}"),
            _ => eprintln!("micod was running"),
        }
        if matches!(self.child.try_wait(), Ok(None)) {
            // politely first, so the daemon writes its log out
            let _ = mico_ipc::client::shutdown(&self.socket);
            let end = Instant::now() + Duration::from_secs(10);
            while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        eprintln!("----- micod log -----\n{}", self.log());
        let stderr =
            std::fs::read_to_string(self.home.path().join("micod-stderr.log")).unwrap_or_default();
        eprintln!("----- micod stderr (last lines) -----");
        for line in stderr
            .lines()
            .rev()
            .take(30)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            eprintln!("{line}");
        }
        let usbip = Command::new(r"C:\Program Files\USBip\usbip.exe")
            .arg("port")
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        eprintln!("----- usbip port -----\n{usbip}");
    }
}

fn endpoint(flow: EDataFlow, name_fragment: &str) -> Option<IMMDevice> {
    // SAFETY: COM calls on this thread's apartment; results checked.
    unsafe {
        let e: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).unwrap();
        let all = e.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE).unwrap();
        for i in 0..all.GetCount().unwrap() {
            let d = all.Item(i).unwrap();
            let name = d
                .OpenPropertyStore(STGM_READ)
                .unwrap()
                .GetValue(&PKEY_Device_FriendlyName)
                .unwrap()
                .to_string();
            if name.contains(name_fragment) {
                return Some(d);
            }
        }
        None
    }
}

fn mico_sink_id() -> Option<String> {
    let device = endpoint(eRender, "(Mico)")?;
    // SAFETY: Windows allocates the endpoint identifier and transfers ownership to us.
    unsafe {
        let id = device.GetId().ok()?;
        let value = id.to_string().ok();
        CoTaskMemFree(Some(id.0.cast()));
        value
    }
}

/// Windows can apply a different default input gain on each runner. Calibrate just the
/// temporary Mico endpoint for the exact-level test and restore its previous settings.
struct RecordingLevel {
    volume: IAudioEndpointVolume,
    gain: f32,
    muted: bool,
}

impl RecordingLevel {
    fn unity() -> Self {
        let device = endpoint(eCapture, "Mico Mic").expect("Mico Mic endpoint");
        // SAFETY: COM is initialized by `start`. This is the endpoint created by this test.
        unsafe {
            let volume: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None).unwrap();
            let gain = volume.GetMasterVolumeLevel().unwrap();
            let muted = volume.GetMute().unwrap().as_bool();
            let restore = Self {
                volume,
                gain,
                muted,
            };
            eprintln!("Windows input level was {gain:.2} dB, muted: {muted}");
            restore
                .volume
                .SetMasterVolumeLevel(0.0, std::ptr::null())
                .unwrap();
            restore.volume.SetMute(false, std::ptr::null()).unwrap();
            assert!(restore.volume.GetMasterVolumeLevel().unwrap().abs() < 0.1);
            restore
        }
    }
}

impl Drop for RecordingLevel {
    fn drop(&mut self) {
        // SAFETY: the test thread still owns the COM apartment and the endpoint.
        unsafe {
            let _ = self.volume.SetMute(self.muted, std::ptr::null());
            let _ = self
                .volume
                .SetMasterVolumeLevel(self.gain, std::ptr::null());
        }
    }
}

/// Records the left channel directly with WASAPI for the app-routing test.
fn try_record(secs: f32) -> windows::core::Result<Vec<f32>> {
    let d = endpoint(eCapture, "Mico Mic").ok_or_else(|| {
        windows::core::Error::new(windows::Win32::Foundation::E_FAIL, "no Mico Mic endpoint")
    })?;
    let fmt = WAVEFORMATEX {
        wFormatTag: 3,
        nChannels: 2,
        nSamplesPerSec: 48_000,
        nAvgBytesPerSec: 48_000 * 8,
        nBlockAlign: 8,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    let mut left = Vec::new();
    // SAFETY: COM calls; the buffer is read only between GetBuffer and ReleaseBuffer.
    unsafe {
        let c: IAudioClient = d.Activate(CLSCTX_ALL, None)?;
        c.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            1_000_000,
            0,
            &fmt,
            None,
        )?;
        let cap: IAudioCaptureClient = c.GetService()?;
        c.Start()?;
        let end = Instant::now() + Duration::from_secs_f32(secs);
        while Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
            while cap.GetNextPacketSize()? > 0 {
                let mut data = std::ptr::null_mut();
                let (mut frames, mut flags) = (0u32, 0u32);
                cap.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let n = frames as usize;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    left.extend(std::iter::repeat_n(0.0, n));
                } else {
                    let s = std::slice::from_raw_parts(data as *const f32, 2 * n);
                    left.extend(s.iter().step_by(2));
                }
                cap.ReleaseBuffer(frames)?;
            }
        }
        c.Stop()?;
    }
    Ok(left)
}

fn connect(socket: &Path, deadline: Duration) -> Client {
    let end = Instant::now() + deadline;
    loop {
        match Client::connect(socket, "itest") {
            Ok(c) => return c,
            Err(e) if Instant::now() > end => panic!("cannot connect to micod: {e:?}"),
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    }
}

fn status(c: &mut Client) -> mico_ipc::Status {
    match c.request(Request::Status).unwrap() {
        Response::Status(s) => s,
        other => panic!("{other:?}"),
    }
}

/// Starts the real daemon in a fresh home and connects to it.
fn start() -> (Daemon, Client) {
    let com = Com::init();
    let bin = mico_testkit::bins::mico_bin_dir();
    let home = tempfile::tempdir().unwrap();
    // as in the Linux tests: no microphone or headphones, clips at their own level
    std::fs::write(
        home.path().join("config.toml"),
        "config_version = 1\n[audio]\nmic = \"none\"\nmonitor = \"none\"\n\
         [mix]\nclips_to_mic_db = 0.0\nclips_to_monitor_db = 0.0\n[clips]\nnormalize = false\n",
    )
    .unwrap();
    let child = Command::new(bin.join("micod.exe"))
        .env("MICO_HOME", home.path())
        .env("RUST_LOG", "info")
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(home.path().join("micod-stdout.log")).unwrap())
        .stderr(std::fs::File::create(home.path().join("micod-stderr.log")).unwrap())
        .spawn()
        .unwrap();
    let daemon = Daemon {
        child,
        log: home.path().join("state/micod.log"),
        socket: home.path().join("run/micod.sock"),
        home,
        _com: com,
    };
    let mut c = connect(&daemon.socket, Duration::from_secs(120));
    let s = status(&mut c);
    assert_eq!(s.backend, "wasapi", "{s:?}");
    assert!(
        wait_until(Duration::from_secs(60), || {
            status(&mut c).virtual_mic_available == Some(true)
                && endpoint(eCapture, "Mico Mic").is_some()
        }),
        "Mico Mic did not become available\n{}",
        daemon.log()
    );
    (daemon, c)
}

/// Asks the daemon to shut down and waits for it.
fn shut_down(mut daemon: Daemon, mut c: Client) {
    let _ = c.request(Request::Shutdown);
    let end = Instant::now() + Duration::from_secs(15);
    while matches!(daemon.child.try_wait(), Ok(None)) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        matches!(daemon.child.try_wait(), Ok(Some(_))),
        "micod did not shut down"
    );
}

fn wait_until(timeout: Duration, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    f()
}

fn routing(c: &mut Client) -> GraphInfo {
    match c.request(Request::GetGraph).unwrap() {
        Response::Graph(info) => info,
        other => panic!("{other:?}"),
    }
}

fn apply(c: &mut Client, graph: Graph) -> Graph {
    match c
        .request(Request::ApplyGraph {
            base_revision: graph.revision,
            graph,
            accept_warnings: false,
        })
        .unwrap()
    {
        Response::Graph(info) => info.graph,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_clip_reaches_an_app_recording_mico_mic() {
    if !enabled() {
        return;
    }
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (daemon, mut c) = start();
    let recording_level = RecordingLevel::unity();
    let home = daemon.home.path().to_path_buf();

    let clip = home.join("beep.wav");
    mico_testkit::wav::write_mono(&clip, &sine(CLIP_HZ, CLIP_DB, 48_000)).unwrap();
    c.set_timeout(Some(Duration::from_secs(30))).unwrap();
    match c.request(Request::ImportClip {
        path: clip.display().to_string(),
        name: Some("beep".into()),
        board: None,
    }) {
        Ok(Response::Clip(info)) => assert!(info.loaded, "{info:?}"),
        other => panic!("import failed: {other:?}"),
    }

    let recorded = home.join("recorded.wav");
    let recorder = Command::new(mico_testkit::bins::mico_bin_dir().join("mico.exe"))
        .env("MICO_HOME", &home)
        .args(["--json", "debug", "record", "--secs", "5"])
        .arg(&recorded)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if !wait_until(Duration::from_secs(4), || status(&mut c).consumers >= 1) {
        let output = recorder.wait_with_output().unwrap();
        panic!(
            "the recording was not counted: {output:?}\n{}",
            daemon.log()
        );
    }
    std::thread::sleep(Duration::from_millis(500));
    let played = c
        .request(Request::Play {
            clip: "beep".into(),
            gain_db: None,
            board: None,
        })
        .unwrap();
    assert!(
        matches!(played, Response::Played { playback: Some(_) }),
        "{played:?}"
    );
    let output = recorder.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let channels = mico_testkit::wav::read_planar(&recorded).unwrap();
    assert_eq!(channels.len(), 2);
    let audio = &channels[0];
    assert_eq!(audio.len(), 48_000 * 5);

    let (start, end) = tone_span(audio, CLIP_HZ, -30.0).unwrap_or_else(|| {
        panic!(
            "the clip did not reach Mico Mic ({} frames recorded)",
            audio.len()
        )
    });
    let dur = (end - start) as f32 / 48_000.0;
    let body = &audio[start + 4800..end - 4800];
    let level = tone_db(body, CLIP_HZ);
    let breaks = glitches(body, CLIP_HZ, 0.01);
    eprintln!(
        "clip in Mico Mic: {dur:.3} s at {level:.2} dBFS, {breaks} glitches (RMS {:.2} dBFS)",
        db(rms(body))
    );
    assert!((dur - 1.0).abs() < 0.05, "clip lasted {dur:.3} s");
    assert!((level - CLIP_DB).abs() < 0.5, "clip at {level:.2} dBFS");
    assert_eq!(breaks, 0, "the clip was not clean");

    drop(recording_level);
    shut_down(daemon, c);
}

#[test]
fn a_detached_usb_microphone_is_reported_and_reattached() {
    if !enabled() {
        return;
    }
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (daemon, mut c) = start();
    let usbip = std::env::var_os("MICO_USBIP")
        .unwrap_or_else(|| r"C:\Program Files\USBip\usbip.exe".into());
    let port = std::env::var("MICO_USBIP_PORT")
        .ok()
        .and_then(|port| port.parse().ok())
        .unwrap_or(3240);
    let list = Command::new(&usbip).arg("port").output().unwrap();
    assert!(list.status.success(), "{list:?}");
    let active = mico_backend_wasapi::plan::ports_of(&String::from_utf8_lossy(&list.stdout), port);
    let [port] = active.as_slice() else {
        panic!("expected one Mico USB port: {list:?}");
    };
    let detached = Command::new(&usbip)
        .args(["detach", "-p", port])
        .output()
        .unwrap();
    assert!(detached.status.success(), "{detached:?}");
    assert!(
        wait_until(Duration::from_secs(8), || status(&mut c)
            .virtual_mic_available
            == Some(false)),
        "Mico did not report the missing endpoint\n{}",
        daemon.log()
    );
    assert!(
        wait_until(Duration::from_secs(60), || {
            status(&mut c).virtual_mic_available == Some(true)
                && endpoint(eCapture, "Mico Mic").is_some()
        }),
        "Mico did not recover its endpoint\n{}",
        daemon.log()
    );
    shut_down(daemon, c);
}

#[test]
fn an_application_reaches_mico_mic_and_only_to_mico_moves_it() {
    if !enabled() {
        return;
    }
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (daemon, mut c) = start();
    let home = daemon.home.path().to_path_buf();
    // a player app: PowerShell playing a long tone to the default output
    let song = home.join("song.wav");
    // 16-bit PCM: SoundPlayer plays nothing else
    mico_testkit::wav::write_mono_i16(&song, &sine(APP_HZ, APP_DB, 48_000 * 60)).unwrap();
    let script = format!(
        "$p = New-Object Media.SoundPlayer '{}'; $p.PlayLooping(); Start-Sleep 90",
        song.display()
    );
    let mut player = Command::new("powershell")
        .args(["-NoProfile", "-Command", &script])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    struct Kill<'a>(&'a mut Child);
    impl Drop for Kill<'_> {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let player_pid = player.id();
    let _player = Kill(&mut player);

    let mut application = None;
    assert!(
        wait_until(Duration::from_secs(20), || {
            application = routing(&mut c)
                .applications
                .into_iter()
                .find(|a| a.name.contains("PowerShell"));
            application.is_some()
        }),
        "the player app was not listed: {:?}\n{}",
        routing(&mut c).applications,
        daemon.log()
    );
    let policy = AppOutputPolicy::open().expect("Windows audio policy");
    let before = policy
        .get(player_pid)
        .expect("read the player's initial output");
    let sink = OutputOverrides::both(&mico_sink_id().expect("Mico's silent speaker"));
    assert_ne!(
        before, sink,
        "the player started with a stale Mico override"
    );
    struct Restore<'a> {
        policy: &'a AppOutputPolicy,
        pid: u32,
        before: &'a OutputOverrides,
    }
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            if self.policy.get(self.pid).ok().as_ref() != Some(self.before) {
                let _ = self.policy.set(self.pid, self.before);
            }
        }
    }
    let _restore = Restore {
        policy: &policy,
        pid: player_pid,
        before: &before,
    };
    let mut graph = routing(&mut c).graph;
    graph.nodes.push(Node::new(
        "player",
        NodeKind::Application {
            application: application.unwrap(),
            exclusive: true,
        },
    ));
    graph
        .links
        .push(Link::new("player-call", ("player", "out"), (CALL, "in")));
    let graph = apply(&mut c, graph);

    // a recording that loses its endpoint (it was made again) is tried again on the new one
    let heard = || {
        for attempt in 1..=3 {
            match try_record(2.5) {
                Ok(audio) => return tone_db(&audio[48_000..], APP_HZ),
                Err(e) => eprintln!("recording attempt {attempt} failed: {e}"),
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        f32::NEG_INFINITY
    };
    let mut level = f32::NEG_INFINITY;
    assert!(
        wait_until(Duration::from_secs(10), || {
            level = heard();
            level > APP_HEARD_DB
        }),
        "Mico Mic hears the app at {level:.1} dBFS\n{}",
        daemon.log()
    );
    eprintln!("the app in Mico Mic: {level:.1} dBFS (played at {APP_DB})");
    assert!(
        wait_until(Duration::from_secs(5), || policy
            .get(player_pid)
            .ok()
            .as_ref()
            == Some(&sink)),
        "the app was not moved to Mico App Sink\n{}",
        daemon.log()
    );

    // unchecked: the app goes back to its own output, and Mico Mic still hears it
    let mut graph = graph;
    if let NodeKind::Application { exclusive, .. } = &mut graph.node_mut("player").unwrap().kind {
        *exclusive = false;
    }
    apply(&mut c, graph);
    assert!(
        wait_until(Duration::from_secs(5), || policy
            .get(player_pid)
            .ok()
            .as_ref()
            == Some(&before)),
        "the app was not moved back\n{}",
        daemon.log()
    );
    // Windows switches the app's stream to its usual output: give the capture a moment
    let mut after = f32::NEG_INFINITY;
    assert!(
        wait_until(Duration::from_secs(10), || {
            after = heard();
            after > APP_HEARD_DB
        }),
        "Mico Mic lost the app: {after:.1} dBFS\n{}",
        daemon.log()
    );
    eprintln!("the app in Mico Mic after moving back: {after:.1} dBFS");
    shut_down(daemon, c);
}
