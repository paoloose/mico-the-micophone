//! Host side of the bridge: control loop on the main thread, effect chain on an audio thread.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use mico_bridge::shm::{FLAG_REALTIME, FLAG_RUNNING, MAX_EFFECTS};
use mico_bridge::{
    API_VERSION, CONTROL_FD, EventFd, FromHost, Region, SHM_FD, ToHost, WAKE_FD, decode, encode,
    split_reference,
};
use mico_ipc::PluginFormat;

use crate::chain::{Chain, Edit, Slot};
use crate::effect::{Effect, MAX_BLOCK, MainThreadHandle};
use crate::{clap, ladspa, lv2};

/// Loads a plugin by reference, applying initial parameter values.
pub fn load(
    reference: &str,
    path: &str,
    params: &BTreeMap<String, f32>,
) -> Result<Box<dyn Effect>, String> {
    let (format, rest) =
        split_reference(reference).ok_or_else(|| format!("bad plugin reference '{reference}'"))?;
    let initial: HashMap<String, f32> = params.iter().map(|(k, v)| (k.clone(), *v)).collect();
    let mut e: Box<dyn Effect> = match format {
        PluginFormat::Clap => Box::new(clap::ClapEffect::load(Path::new(path), rest, &initial)?),
        PluginFormat::Ladspa => Box::new(ladspa::LadspaEffect::load(Path::new(path), rest)?),
        PluginFormat::Lv2 => Box::new(lv2::load(rest, Path::new(path))?),
    };
    if format != PluginFormat::Clap {
        let keys: Vec<String> = e.info().params.iter().map(|p| p.key.clone()).collect();
        for (i, k) in keys.iter().enumerate() {
            if let Some(v) = initial.get(k) {
                e.set_param(i, *v);
            }
        }
    }
    Ok(e)
}

/// Real-time priority asked for (rtkit's usual maximum is 20).
const RT_PRIORITY: i32 = 20;
/// CPU time a real-time thread may use without sleeping before the kernel stops it; rtkit
/// requires a limit no higher than its own (200 ms by default).
const RT_TIME_US: u64 = 200_000;

fn is_realtime() -> bool {
    // SAFETY: querying our own thread's policy.
    let policy = unsafe { libc::sched_getscheduler(0) } & !libc::SCHED_RESET_ON_FORK;
    policy == libc::SCHED_FIFO || policy == libc::SCHED_RR
}

/// Asks rtkit (the system service PipeWire uses) to make this thread real-time.
fn rtkit(tid: i64) -> bool {
    let pid = std::process::id().to_string();
    let tid = tid.to_string();
    let prio = RT_PRIORITY.to_string();
    let quiet = |c: &mut std::process::Command| {
        c.stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    quiet(std::process::Command::new("busctl").args([
        "--system",
        "call",
        "org.freedesktop.RealtimeKit1",
        "/org/freedesktop/RealtimeKit1",
        "org.freedesktop.RealtimeKit1",
        "MakeThreadRealtimeWithPID",
        "ttu",
        &pid,
        &tid,
        &prio,
    ])) || quiet(std::process::Command::new("dbus-send").args([
        "--system",
        "--print-reply",
        "--dest=org.freedesktop.RealtimeKit1",
        "/org/freedesktop/RealtimeKit1",
        "org.freedesktop.RealtimeKit1.MakeThreadRealtimeWithPID",
        &format!("uint64:{pid}"),
        &format!("uint64:{tid}"),
        &format!("uint32:{prio}"),
    ]))
}

/// Best effort real-time priority for the calling thread: directly (needs an rtprio limit)
/// or through rtkit. Sets a CPU-time limit first, so a runaway plugin gets stopped by the
/// kernel instead of freezing the desktop.
fn try_realtime() -> bool {
    // SAFETY: plain syscalls on our own process/thread.
    unsafe {
        let lim = libc::rlimit {
            rlim_cur: RT_TIME_US,
            rlim_max: RT_TIME_US,
        };
        libc::setrlimit(libc::RLIMIT_RTTIME, &lim);
        let p = libc::sched_param {
            sched_priority: RT_PRIORITY,
        };
        if libc::pthread_setschedparam(libc::pthread_self(), libc::SCHED_FIFO, &p) == 0 {
            return true;
        }
    }
    // SAFETY: gettid has no preconditions.
    let tid = unsafe { libc::gettid() } as i64;
    rtkit(tid) && is_realtime()
}

struct Entry {
    tel: usize,
    keys: Vec<String>,
    enabled: bool,
    latency: u32,
    main: Option<Box<dyn MainThreadHandle>>,
}

fn send(w: &mut UnixStream, m: &FromHost) -> bool {
    w.write_all(encode(m).as_bytes()).is_ok()
}

/// Runs the bridge until the daemon says goodbye or closes the control socket.
pub fn run() -> Result<(), String> {
    clap::mark_main_thread();
    // SAFETY: the daemon passes these descriptors; we take ownership exactly once.
    let (control, shm, wake) = unsafe {
        for fd in [CONTROL_FD, SHM_FD, WAKE_FD] {
            if libc::fcntl(fd, libc::F_GETFD) < 0 {
                return Err(format!("fd {fd} is not open: start me through micod"));
            }
        }
        (
            UnixStream::from(OwnedFd::from_raw_fd(CONTROL_FD)),
            OwnedFd::from_raw_fd(SHM_FD),
            EventFd::from_fd(OwnedFd::from_raw_fd(WAKE_FD)),
        )
    };
    let region = Arc::new(Region::open(shm).map_err(|e| e.to_string())?);
    let mut writer = control.try_clone().map_err(|e| e.to_string())?;

    // control messages arrive on their own thread
    let (tx, rx) = mpsc::channel::<Option<ToHost>>();
    std::thread::spawn(move || {
        for line in BufReader::new(control).lines() {
            let Ok(line) = line else { break };
            if line.trim().is_empty() {
                continue;
            }
            match decode::<ToHost>(&line) {
                Ok(m) => {
                    if tx.send(Some(m)).is_err() {
                        return;
                    }
                }
                Err(e) => eprintln!("mico-fx-host: bad control message: {e}"),
            }
        }
        let _ = tx.send(None);
    });

    match rx.recv() {
        Ok(Some(ToHost::Hello { api, .. })) if api == API_VERSION => {}
        Ok(Some(ToHost::Hello { api, .. })) => {
            return Err(format!(
                "daemon speaks bridge API {api}, I speak {API_VERSION}"
            ));
        }
        _ => return Err("expected hello".into()),
    }

    // audio thread
    let (mut edit_tx, mut edit_rx) = rtrb::RingBuffer::<Edit>::new(256);
    let (mut retire_tx, mut retire_rx) = rtrb::RingBuffer::<Box<Slot>>::new(MAX_EFFECTS * 4);
    let stop = Arc::new(AtomicBool::new(false));
    let (rt_tx, rt_rx) = mpsc::channel();
    let audio = {
        let region = region.clone();
        let stop = stop.clone();
        std::thread::Builder::new()
            .name("mico-fx-audio".into())
            .spawn(move || {
                clap::mark_audio_thread();
                let rt = try_realtime();
                let _ = rt_tx.send(rt);
                region.set_flags(FLAG_RUNNING | if rt { FLAG_REALTIME } else { 0 });
                let mut chain = Chain::new();
                let mut buf = vec![0.0f32; MAX_BLOCK];
                // start from the newest input (anything older is stale) and line the output
                // ring up with it
                region.host_start();
                let mut retire = |s: Box<Slot>| {
                    let _ = retire_tx.push(s);
                };
                while !stop.load(Ordering::Acquire) {
                    wake.wait(Duration::from_millis(50));
                    while let Ok(e) = edit_rx.pop() {
                        chain.apply(e, &mut retire);
                    }
                    loop {
                        let n = region.input().pop(&mut buf);
                        if n == 0 {
                            break;
                        }
                        chain.process(&mut buf[..n], &region, &mut retire);
                        region.output().push(&buf[..n]);
                        region.beat();
                    }
                }
                chain.drain(&mut retire);
                region.set_flags(0);
            })
            .map_err(|e| e.to_string())?
    };
    let realtime = rt_rx.recv_timeout(Duration::from_secs(2)).unwrap_or(false);
    // LV2 availability is reported by the scan; loading lilv here would slow every start
    let unavailable = BTreeMap::new();
    send(
        &mut writer,
        &FromHost::Ready {
            api: API_VERSION,
            realtime,
            unavailable,
        },
    );

    let mut entries: HashMap<String, Entry> = HashMap::new();
    let mut free_tel: Vec<usize> = (0..MAX_EFFECTS).rev().collect();
    let mut tel_owner: HashMap<usize, String> = HashMap::new();
    let mut last_latency = 0u32;
    loop {
        let msg = rx.recv_timeout(Duration::from_millis(20));
        match msg {
            Ok(Some(m)) => match m {
                ToHost::Hello { .. } => {}
                ToHost::Add {
                    id,
                    plugin,
                    path,
                    index,
                    enabled,
                    params,
                } => {
                    if entries.contains_key(&id) {
                        continue;
                    }
                    let Some(tel) = free_tel.pop() else {
                        send(
                            &mut writer,
                            &FromHost::Failed {
                                id,
                                error: format!("at most {MAX_EFFECTS} effects"),
                            },
                        );
                        continue;
                    };
                    send(&mut writer, &FromHost::Loading { id: id.clone() });
                    // the daemon blames this plugin if we die before answering
                    region.set_current(Some(tel));
                    let loaded = load(&plugin, &path, &params);
                    region.set_current(None);
                    match loaded {
                        Ok(effect) => {
                            let info = effect.info().clone();
                            let values = effect.values();
                            let latency = effect.latency();
                            let main = effect.main_thread_handle();
                            let slot = Slot::new(tel, effect, enabled);
                            if edit_tx.push(Edit::Insert { index, slot }).is_err() {
                                free_tel.push(tel);
                                send(
                                    &mut writer,
                                    &FromHost::Failed {
                                        id,
                                        error: "effects host is busy".into(),
                                    },
                                );
                                continue;
                            }
                            entries.insert(
                                id.clone(),
                                Entry {
                                    tel,
                                    keys: info.params.iter().map(|p| p.key.clone()).collect(),
                                    enabled,
                                    latency,
                                    main,
                                },
                            );
                            tel_owner.insert(tel, id.clone());
                            send(
                                &mut writer,
                                &FromHost::Added {
                                    id,
                                    slot: tel,
                                    info,
                                    values,
                                    latency,
                                },
                            );
                        }
                        Err(error) => {
                            free_tel.push(tel);
                            send(&mut writer, &FromHost::Failed { id, error });
                        }
                    }
                }
                ToHost::Remove { id } => {
                    if let Some(e) = entries.get_mut(&id) {
                        e.main = None;
                        e.enabled = false;
                        let _ = edit_tx.push(Edit::Remove { tel: e.tel });
                    }
                }
                ToHost::Move { id, to } => {
                    if let Some(e) = entries.get(&id) {
                        let _ = edit_tx.push(Edit::Move { tel: e.tel, to });
                    }
                }
                ToHost::Enable { id, on } => {
                    if let Some(e) = entries.get_mut(&id) {
                        e.enabled = on;
                        let _ = edit_tx.push(Edit::Enable { tel: e.tel, on });
                    }
                }
                ToHost::Set { id, key, value } => {
                    if let Some(e) = entries.get(&id)
                        && let Some(param) = e.keys.iter().position(|k| *k == key)
                    {
                        let _ = edit_tx.push(Edit::Set {
                            tel: e.tel,
                            param,
                            value,
                        });
                    }
                }
                ToHost::Shutdown => break,
            },
            Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        // effects that left the audio thread are destroyed here, on the main thread
        while let Ok(slot) = retire_rx.pop() {
            if let Some(id) = tel_owner.remove(&slot.tel) {
                entries.remove(&id);
                send(&mut writer, &FromHost::Removed { id });
            }
            free_tel.push(slot.tel);
            drop(slot);
        }
        for e in entries.values_mut() {
            if let Some(m) = e.main.as_mut() {
                m.idle();
            }
        }
        let lat: u32 = entries
            .values()
            .filter(|e| e.enabled)
            .map(|e| e.latency)
            .sum();
        if lat != last_latency {
            last_latency = lat;
            region.set_chain_latency(lat);
            send(&mut writer, &FromHost::Latency { samples: lat });
        }
    }
    stop.store(true, Ordering::Release);
    for e in entries.values_mut() {
        e.main = None;
    }
    let _ = audio.join();
    while let Ok(slot) = retire_rx.pop() {
        drop(slot);
    }
    Ok(())
}
