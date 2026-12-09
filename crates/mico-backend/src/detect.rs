//! Chooses between the PipeWire and PulseAudio backends at runtime.
//!
//! The decision is a pure function of a [`Probe`] (unit-tested for every combination); the
//! probe itself only looks at sockets, `/proc` and which client libraries can be loaded, so the
//! launcher does not need to link any audio library.

use std::path::{Path, PathBuf};

use crate::BackendKind;

/// Oldest PipeWire client library the native backend supports (needs `pw_buffer.requested`).
pub const MIN_PIPEWIRE: (u32, u32, u32) = (0, 3, 49);

/// Facts gathered about the running system.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Probe {
    /// Backend forced by configuration or `MICO_BACKEND`.
    pub forced: Option<BackendKind>,
    /// Process name serving the PulseAudio socket (`pipewire-pulse`, `pipewire`, `pulseaudio`).
    pub pulse_server: Option<String>,
    /// Whether a PipeWire socket exists.
    pub pipewire_socket: bool,
    /// Version of the loadable `libpipewire-0.3.so.0`, if any.
    pub libpipewire: Option<(u32, u32, u32)>,
    /// Whether `libpulse.so.0` can be loaded.
    pub libpulse: bool,
    /// Whether this is macOS, where Core Audio is always the sound server.
    pub core_audio: bool,
    /// Whether this is Windows, where WASAPI is always the sound server.
    pub wasapi: bool,
}

/// Outcome of [`decide`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub backend: BackendKind,
    pub reason: String,
}

fn pipewire_usable(p: &Probe) -> bool {
    p.libpipewire.is_some_and(|v| v >= MIN_PIPEWIRE)
}

/// Picks a backend, or explains why none is usable.
pub fn decide(p: &Probe) -> Result<Decision, String> {
    let ok = |backend, reason: &str| {
        Ok(Decision {
            backend,
            reason: reason.to_string(),
        })
    };
    if let Some(forced) = p.forced {
        return match forced {
            BackendKind::CoreAudio if !p.core_audio => {
                Err("Core Audio backend forced, but this is not macOS".into())
            }
            BackendKind::Wasapi if !p.wasapi => {
                Err("WASAPI backend forced, but this is not Windows".into())
            }
            b if p.wasapi && b != BackendKind::Wasapi => {
                Err(format!("{b} backend forced, but Windows uses WASAPI"))
            }
            BackendKind::PipeWire | BackendKind::Pulse if p.core_audio => Err(format!(
                "{forced} backend forced, but macOS uses Core Audio"
            )),
            BackendKind::PipeWire if !p.pipewire_socket => {
                Err("PipeWire backend forced, but no PipeWire server is running".into())
            }
            BackendKind::PipeWire if !pipewire_usable(p) => Err(format!(
                "PipeWire backend forced, but libpipewire {} is missing or older than {}.{}.{}",
                fmt_ver(p.libpipewire),
                MIN_PIPEWIRE.0,
                MIN_PIPEWIRE.1,
                MIN_PIPEWIRE.2
            )),
            BackendKind::Pulse if !p.libpulse => {
                Err("PulseAudio backend forced, but libpulse is missing".into())
            }
            BackendKind::Pulse if p.pulse_server.is_none() => Err(
                "PulseAudio backend forced, but no PulseAudio-compatible server is running".into(),
            ),
            b => ok(b, "forced by configuration"),
        };
    }
    if p.wasapi {
        return ok(BackendKind::Wasapi, "WASAPI is the sound server (Windows)");
    }
    if p.core_audio {
        return ok(
            BackendKind::CoreAudio,
            "Core Audio is the sound server (macOS)",
        );
    }
    match p.pulse_server.as_deref() {
        // A real PulseAudio daemon serves audio (e.g. Ubuntu 22.04 default). PipeWire may
        // still run for screen capture, but audio devices live in PulseAudio.
        Some("pulseaudio") => {
            if p.libpulse {
                ok(BackendKind::Pulse, "PulseAudio is the sound server")
            } else {
                Err("PulseAudio is running but libpulse.so.0 cannot be loaded".into())
            }
        }
        // PipeWire serves the PulseAudio protocol: prefer the native API.
        Some(_) if p.pipewire_socket && pipewire_usable(p) => {
            ok(BackendKind::PipeWire, "PipeWire is the sound server")
        }
        Some(_) if p.libpulse => ok(
            BackendKind::Pulse,
            "PipeWire client library too old or missing; using its PulseAudio interface",
        ),
        Some(_) => Err("no usable client library (need libpipewire >= 0.3.49 or libpulse)".into()),
        None if p.pipewire_socket && pipewire_usable(p) => ok(
            BackendKind::PipeWire,
            "PipeWire is running (no PulseAudio interface)",
        ),
        None if p.pipewire_socket => Err(format!(
            "PipeWire {} is too old and pipewire-pulse is not running",
            fmt_ver(p.libpipewire)
        )),
        None => Err("no sound server found (neither PipeWire nor PulseAudio is running)".into()),
    }
}

fn fmt_ver(v: Option<(u32, u32, u32)>) -> String {
    v.map_or_else(
        || "(not installed)".into(),
        |(a, b, c)| format!("{a}.{b}.{c}"),
    )
}

/// Parses "1.6.9" / "0.3.48" style versions.
pub fn parse_version(s: &str) -> Option<(u32, u32, u32)> {
    let mut it = s
        .trim()
        .split(|c: char| !c.is_ascii_digit())
        .filter(|p| !p.is_empty());
    let a = it.next()?.parse().ok()?;
    let b = it.next()?.parse().ok()?;
    let c = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    Some((a, b, c))
}

/// `$XDG_RUNTIME_DIR`, falling back to `/run/user/<uid>`.
#[cfg(unix)]
pub fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        // SAFETY: getuid has no preconditions and cannot fail.
        .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() })))
}

/// Windows has no runtime directory for sound servers: the temporary directory stands in.
#[cfg(windows)]
pub fn runtime_dir() -> PathBuf {
    std::env::temp_dir()
}

/// Path of the PulseAudio native socket (honours `PULSE_SERVER=unix:...`).
pub fn pulse_socket(runtime: &Path) -> Option<PathBuf> {
    if let Ok(server) = std::env::var("PULSE_SERVER") {
        return server.strip_prefix("unix:").map(PathBuf::from);
    }
    Some(runtime.join("pulse").join("native"))
}

/// Path of the PipeWire socket (honours `PIPEWIRE_REMOTE`).
pub fn pipewire_socket(runtime: &Path) -> PathBuf {
    let name = std::env::var("PIPEWIRE_REMOTE").unwrap_or_else(|_| "pipewire-0".into());
    if name.starts_with('/') {
        PathBuf::from(name)
    } else {
        runtime.join(name)
    }
}

/// Gathers a [`Probe`] from the running system.
pub fn probe_system(forced: Option<BackendKind>) -> Probe {
    let rt = runtime_dir();
    Probe {
        forced,
        pulse_server: pulse_socket(&rt).and_then(|s| sys::socket_peer_comm(&s)),
        pipewire_socket: sys::is_socket(&pipewire_socket(&rt)),
        libpipewire: sys::libpipewire_version(),
        libpulse: sys::can_load(c"libpulse.so.0"),
        core_audio: cfg!(target_os = "macos"),
        wasapi: cfg!(windows),
    }
}

/// On Windows there is no PipeWire or PulseAudio to look for.
#[cfg(windows)]
mod sys {
    use std::ffi::CStr;
    use std::path::Path;

    pub fn is_socket(_: &Path) -> bool {
        false
    }

    pub fn socket_peer_comm(_: &Path) -> Option<String> {
        None
    }

    pub fn can_load(_: &CStr) -> bool {
        false
    }

    pub fn libpipewire_version() -> Option<(u32, u32, u32)> {
        None
    }
}

/// The few OS calls the probe needs. Kept small and isolated because they use FFI.
#[cfg(unix)]
mod sys {
    #![allow(unsafe_code)]

    use std::ffi::CStr;
    #[cfg(target_os = "linux")]
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::FileTypeExt;
    use std::os::unix::net::UnixStream;
    use std::path::Path;

    pub fn is_socket(p: &Path) -> bool {
        std::fs::metadata(p).is_ok_and(|m| m.file_type().is_socket())
    }

    /// Connects to a Unix socket and returns the `comm` of the process serving it.
    pub fn socket_peer_comm(path: &Path) -> Option<String> {
        if !is_socket(path) {
            return None;
        }
        let stream = UnixStream::connect(path).ok()?;
        peer_comm(&stream)
    }

    #[cfg(not(target_os = "linux"))]
    fn peer_comm(_stream: &UnixStream) -> Option<String> {
        // PipeWire and PulseAudio servers are a Linux matter; the peer is not looked up.
        Some("unknown".into())
    }

    #[cfg(target_os = "linux")]
    fn peer_comm(stream: &UnixStream) -> Option<String> {
        let mut cred = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: valid fd, `cred` is a properly sized ucred and `len` matches it.
        let rc = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut cred as *mut libc::ucred).cast(),
                &mut len,
            )
        };
        if rc != 0 || cred.pid <= 0 {
            // Socket exists but the peer is unknown (e.g. another namespace): still a server.
            return Some("unknown".into());
        }
        let comm = std::fs::read_to_string(format!("/proc/{}/comm", cred.pid)).ok()?;
        Some(comm.trim().to_string())
    }

    pub fn can_load(name: &CStr) -> bool {
        // SAFETY: dlopen with a valid C string; the handle is closed again immediately.
        unsafe {
            let h = libc::dlopen(name.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
            if h.is_null() {
                return false;
            }
            libc::dlclose(h);
        }
        true
    }

    pub fn libpipewire_version() -> Option<(u32, u32, u32)> {
        // SAFETY: dlopen/dlsym with valid C strings. `pw_get_library_version` takes no
        // arguments and returns a static NUL-terminated string; it is copied before dlclose.
        unsafe {
            let h = libc::dlopen(
                c"libpipewire-0.3.so.0".as_ptr(),
                libc::RTLD_LAZY | libc::RTLD_LOCAL,
            );
            if h.is_null() {
                return None;
            }
            let sym = libc::dlsym(h, c"pw_get_library_version".as_ptr());
            let v = if sym.is_null() {
                None
            } else {
                let f: extern "C" fn() -> *const libc::c_char = std::mem::transmute(sym);
                let p = f();
                (!p.is_null()).then(|| CStr::from_ptr(p).to_string_lossy().into_owned())
            };
            libc::dlclose(h);
            v.and_then(|s| super::parse_version(&s))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe(
        pulse: Option<&str>,
        pw: bool,
        libpw: Option<(u32, u32, u32)>,
        libpulse: bool,
    ) -> Probe {
        Probe {
            forced: None,
            pulse_server: pulse.map(String::from),
            pipewire_socket: pw,
            libpipewire: libpw,
            libpulse,
            core_audio: false,
            wasapi: false,
        }
    }

    const NEW: Option<(u32, u32, u32)> = Some((1, 6, 9));
    const JAMMY: Option<(u32, u32, u32)> = Some((0, 3, 48));

    #[test]
    fn decision_table() {
        use BackendKind::*;
        let cases: &[(Probe, Option<BackendKind>)] = &[
            // modern distro: PipeWire with pipewire-pulse
            (
                probe(Some("pipewire-pulse"), true, NEW, true),
                Some(PipeWire),
            ),
            // PipeWire serving pulse from the main process
            (probe(Some("pipewire"), true, NEW, true), Some(PipeWire)),
            // PipeWire without the pulse shim
            (probe(None, true, NEW, false), Some(PipeWire)),
            // Ubuntu 22.04 default: PulseAudio for audio, PipeWire for screencast
            (probe(Some("pulseaudio"), true, JAMMY, true), Some(Pulse)),
            // plain PulseAudio system
            (probe(Some("pulseaudio"), false, None, true), Some(Pulse)),
            // Ubuntu 22.04 switched to PipeWire 0.3.48: too old for native, use pulse API
            (
                probe(Some("pipewire-pulse"), true, JAMMY, true),
                Some(Pulse),
            ),
            // pulse socket from an unknown peer, no PipeWire
            (probe(Some("unknown"), false, None, true), Some(Pulse)),
            // nothing running
            (probe(None, false, NEW, true), None),
            // old PipeWire without pulse shim
            (probe(None, true, JAMMY, true), None),
            // PulseAudio without libpulse
            (probe(Some("pulseaudio"), false, None, false), None),
        ];
        for (p, want) in cases {
            let got = decide(p).ok().map(|d| d.backend);
            assert_eq!(got, *want, "{p:?}");
        }
    }

    #[test]
    fn forced_backend_is_validated() {
        let mut p = probe(Some("pipewire-pulse"), true, NEW, true);
        p.forced = Some(BackendKind::Pulse);
        assert_eq!(decide(&p).unwrap().backend, BackendKind::Pulse);
        p.forced = Some(BackendKind::PipeWire);
        assert_eq!(decide(&p).unwrap().backend, BackendKind::PipeWire);
        let mut old = probe(Some("pipewire-pulse"), true, JAMMY, true);
        old.forced = Some(BackendKind::PipeWire);
        assert!(decide(&old).unwrap_err().contains("older than"));
        let mut nopulse = probe(None, true, NEW, false);
        nopulse.forced = Some(BackendKind::Pulse);
        assert!(decide(&nopulse).is_err());
    }

    #[test]
    fn versions_parse() {
        assert_eq!(parse_version("1.6.9"), Some((1, 6, 9)));
        assert_eq!(parse_version("0.3.48\n"), Some((0, 3, 48)));
        assert_eq!(parse_version("1.2"), Some((1, 2, 0)));
        assert_eq!(parse_version("x"), None);
        assert!(Some((0, 3, 49)) >= Some(MIN_PIPEWIRE));
        assert!((1, 0, 0) > MIN_PIPEWIRE);
    }

    #[test]
    fn macos_always_uses_core_audio() {
        let mac = Probe {
            core_audio: true,
            ..Probe::default()
        };
        assert_eq!(decide(&mac).unwrap().backend, BackendKind::CoreAudio);
        let forced = |b| Probe {
            forced: Some(b),
            ..mac.clone()
        };
        assert_eq!(
            decide(&forced(BackendKind::CoreAudio)).unwrap().backend,
            BackendKind::CoreAudio
        );
        assert!(decide(&forced(BackendKind::PipeWire)).is_err());
        // and Core Audio is refused elsewhere
        let linux = Probe {
            forced: Some(BackendKind::CoreAudio),
            ..probe(Some("pipewire-pulse"), true, NEW, true)
        };
        assert!(decide(&linux).is_err());
    }

    #[test]
    fn windows_always_uses_wasapi() {
        let win = Probe {
            wasapi: true,
            ..Probe::default()
        };
        assert_eq!(decide(&win).unwrap().backend, BackendKind::Wasapi);
        let forced = |b| Probe {
            forced: Some(b),
            ..win.clone()
        };
        assert_eq!(
            decide(&forced(BackendKind::Wasapi)).unwrap().backend,
            BackendKind::Wasapi
        );
        assert!(decide(&forced(BackendKind::PipeWire)).is_err());
        assert!(decide(&forced(BackendKind::CoreAudio)).is_err());
        let linux = Probe {
            forced: Some(BackendKind::Wasapi),
            ..probe(Some("pipewire-pulse"), true, NEW, true)
        };
        assert!(decide(&linux).is_err());
    }

    #[test]
    fn probe_runs_on_this_machine() {
        // Must not panic whatever the environment; on a desktop it usually finds a server.
        let p = probe_system(None);
        let _ = decide(&p);
    }
}
