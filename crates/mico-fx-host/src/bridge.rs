//! Host side of the bridge: control loop on the main thread, effect lanes on an audio thread.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use mico_bridge::shm::{FLAG_REALTIME, FLAG_RUNNING, MAX_EFFECTS, MAX_LANES};
use mico_bridge::{
    API_VERSION, CONTROL_FD, EventFd, FromHost, Region, SHM_FD, ToHost, WAKE_FD, decode, encode,
    split_reference,
};
use mico_ipc::PluginFormat;

use crate::chain::{Edit, Lanes, Slot};
use crate::effect::{Effect, MAX_BLOCK, MainThreadHandle};
use crate::{clap, ladspa, lv2};

/// Loads a plugin by reference, applying initial parameter values.
pub fn load(
    reference: &str,
    path: &str,
    params: &BTreeMap<String, f32>,
) -> Result<Box<dyn Effect>, String> {
    load_instance(reference, path, params, None).map(|(effect, _)| effect)
}

/// [`load`] with the instance's saved state in `state` (VST3 and CLAP); also says whether
/// a saved state was restored.
pub fn load_with_state(
    reference: &str,
    path: &str,
    params: &BTreeMap<String, f32>,
    state: std::path::PathBuf,
) -> Result<(Box<dyn Effect>, bool), String> {
    load_instance(reference, path, params, Some(state))
}

fn load_instance(
    reference: &str,
    path: &str,
    params: &BTreeMap<String, f32>,
    state: Option<std::path::PathBuf>,
) -> Result<(Box<dyn Effect>, bool), String> {
    let (format, rest) =
        split_reference(reference).ok_or_else(|| format!("bad plugin reference '{reference}'"))?;
    if format == PluginFormat::Vst3 {
        let mut plugin = crate::vst3::Vst3Plugin::load(Path::new(path), reference, state)?;
        let restored_state = plugin.restored_state();
        if !restored_state {
            for (index, key) in plugin
                .info()
                .params
                .iter()
                .map(|p| p.key.clone())
                .collect::<Vec<_>>()
                .iter()
                .enumerate()
            {
                if let Some(&value) = params.get(key) {
                    plugin.set_param(index, value);
                }
            }
        }
        return Ok((Box::new(plugin), restored_state));
    }
    let initial: HashMap<String, f32> = params.iter().map(|(k, v)| (k.clone(), *v)).collect();
    if format == PluginFormat::Clap {
        let e = clap::ClapEffect::load(Path::new(path), rest, &initial, state)?;
        let restored = e.restored_state();
        return Ok((Box::new(e), restored));
    }
    let mut e: Box<dyn Effect> = match format {
        PluginFormat::Clap => unreachable!("CLAP is loaded with its state"),
        PluginFormat::Ladspa => Box::new(ladspa::LadspaEffect::load(Path::new(path), rest)?),
        PluginFormat::Lv2 => Box::new(lv2::load(rest, Path::new(path), state)?),
        PluginFormat::Vst3 => unreachable!("VST3 is loaded with its state"),
    };
    {
        let keys: Vec<String> = e.info().params.iter().map(|p| p.key.clone()).collect();
        for (i, k) in keys.iter().enumerate() {
            if let Some(v) = initial.get(k) {
                e.set_param(i, *v);
            }
        }
    }
    Ok((e, false))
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
    /// Fading out after `remove`; no lane may list it again.
    removed: bool,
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
                let mut lanes = Lanes::new();
                let (mut bl, mut br) = (vec![0.0f32; MAX_BLOCK], vec![0.0f32; MAX_BLOCK]);
                let (mut sl, mut sr) = (vec![0.0f32; MAX_BLOCK], vec![0.0f32; MAX_BLOCK]);
                // start from the newest input (anything older is stale) and line the output
                // rings up with it
                region.host_start();
                let mut retire = |s: Box<Slot>| {
                    let _ = retire_tx.push(s);
                };
                while !stop.load(Ordering::Acquire) {
                    wake.wait(Duration::from_millis(50));
                    while let Ok(e) = edit_rx.pop() {
                        lanes.apply(e, &mut retire);
                    }
                    for k in 0..MAX_LANES {
                        let lane = region.lane(k);
                        loop {
                            let n = lane.input().pop_with_sidechain(
                                &mut bl,
                                &mut br,
                                Some([&mut sl, &mut sr]),
                            );
                            if n == 0 {
                                break;
                            }
                            lanes.process_with_sidechain(
                                k,
                                [&mut bl[..n], &mut br[..n]],
                                Some([&sl[..n], &sr[..n]]),
                                &region,
                                &mut retire,
                            );
                            lane.output().push(&bl[..n], &br[..n]);
                            region.beat();
                        }
                    }
                }
                lanes.drain(&mut retire);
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

    let state_root = std::env::var_os("MICO_PLUGIN_STATE_DIR").map(std::path::PathBuf::from);
    let mut entries: HashMap<String, Entry> = HashMap::new();
    let mut free_tel: Vec<usize> = (0..MAX_EFFECTS).rev().collect();
    let mut tel_owner: HashMap<usize, String> = HashMap::new();
    // which plugins each lane runs, as the audio thread will see it
    let mut lanes: Vec<Vec<String>> = vec![Vec::new(); MAX_LANES];
    let mut last_latency = [0u32; MAX_LANES];
    loop {
        let editor_open = entries
            .values()
            .any(|entry| entry.main.as_ref().is_some_and(|main| main.editor_open()));
        let timeout = Duration::from_millis(if editor_open { 4 } else { 20 });
        let msg = rx.recv_timeout(timeout);
        match msg {
            Ok(Some(m)) => match m {
                ToHost::Hello { .. } => {}
                ToHost::Add {
                    id,
                    plugin,
                    path,
                    enabled,
                    params,
                } => {
                    match entries.get(&id) {
                        Some(e) if !e.removed => continue,
                        // re-added while the old instance fades out: they part ways here
                        Some(_) => {
                            entries.remove(&id);
                        }
                        None => {}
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
                    let state = state_root.as_deref().and_then(|root| {
                        crate::vst3::instance_path(root, &id, &plugin).or_else(|| {
                            let format = plugin.split(':').next()?;
                            matches!(format, "clap" | "lv2")
                                .then(|| crate::state_file::path(root, &id, format))
                                .flatten()
                        })
                    });
                    let loaded = load_instance(&plugin, &path, &params, state);
                    region.set_current(None);
                    match loaded {
                        Ok((mut effect, restored_state)) => {
                            let info = effect.info().clone();
                            let values = effect.values();
                            let latency = effect.latency();
                            let main = effect.take_main_thread_handle();
                            let slot = Slot::new(tel, effect, enabled);
                            if edit_tx.push(Edit::Insert { slot }).is_err() {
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
                                    removed: false,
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
                                    restored_state,
                                },
                            );
                        }
                        Err(error) => {
                            free_tel.push(tel);
                            send(&mut writer, &FromHost::Failed { id, error });
                        }
                    }
                }
                ToHost::Lane { lane, plugins } => {
                    if lane >= MAX_LANES {
                        continue;
                    }
                    let list: Vec<String> = plugins
                        .into_iter()
                        .filter(|id| entries.get(id).is_some_and(|e| !e.removed))
                        .take(MAX_EFFECTS)
                        .collect();
                    for (k, other) in lanes.iter_mut().enumerate() {
                        if k != lane {
                            other.retain(|id| !list.contains(id));
                        }
                    }
                    let mut tels = [0usize; MAX_EFFECTS];
                    for (t, id) in tels.iter_mut().zip(&list) {
                        *t = entries[id].tel;
                    }
                    let len = list.len();
                    lanes[lane] = list;
                    let _ = edit_tx.push(Edit::Lane { lane, tels, len });
                }
                ToHost::Remove { id } => {
                    if let Some(e) = entries.get_mut(&id) {
                        e.main = None;
                        e.enabled = false;
                        e.removed = true;
                        let _ = edit_tx.push(Edit::Remove { tel: e.tel });
                    }
                    for l in &mut lanes {
                        l.retain(|x| *x != id);
                    }
                }
                ToHost::Enable { id, on } => {
                    if let Some(e) = entries.get_mut(&id) {
                        e.enabled = on;
                        let _ = edit_tx.push(Edit::Enable { tel: e.tel, on });
                    }
                }
                ToHost::Set { id, key, value } => {
                    if let Some(e) = entries.get_mut(&id)
                        && let Some(param) = e.keys.iter().position(|k| *k == key)
                    {
                        if let Some(handle) = e.main.as_mut() {
                            handle.parameter_changed(&key, value);
                        }
                        let _ = edit_tx.push(Edit::Set {
                            tel: e.tel,
                            param,
                            value,
                        });
                    }
                }
                ToHost::Note {
                    id,
                    pitch,
                    velocity,
                } => {
                    if let Some(e) = entries.get(&id)
                        && e.enabled
                        && !e.removed
                        && edit_tx
                            .push(Edit::Note {
                                tel: e.tel,
                                pitch,
                                velocity,
                            })
                            .is_err()
                    {
                        return Err("effects host note queue full".into());
                    }
                }
                ToHost::Transport {
                    bpm,
                    beats_per_bar,
                    beat_unit,
                } => crate::transport::set(bpm, beats_per_bar, beat_unit),
                ToHost::OpenEditor { id } => {
                    region.set_current(entries.get(&id).map(|e| e.tel));
                    let result = entries
                        .get_mut(&id)
                        .and_then(|e| e.main.as_mut())
                        .ok_or_else(|| "the plugin has no native editor".to_string())
                        .and_then(|main| main.open_editor());
                    region.set_current(None);
                    if let Err(error) = result {
                        send(&mut writer, &FromHost::EditorFailed { id, error });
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
                if entries.get(&id).is_some_and(|e| e.tel == slot.tel) {
                    entries.remove(&id);
                }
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
        for (k, list) in lanes.iter().enumerate() {
            let lat: u32 = list
                .iter()
                .filter_map(|id| entries.get(id))
                .filter(|e| e.enabled)
                .map(|e| e.latency)
                .sum();
            if lat != last_latency[k] {
                last_latency[k] = lat;
                region.lane(k).set_chain_latency(lat);
                send(
                    &mut writer,
                    &FromHost::Latency {
                        lane: k,
                        samples: lat,
                    },
                );
            }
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
