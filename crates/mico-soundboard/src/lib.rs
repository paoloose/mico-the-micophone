//! The soundboard: the clip library, loading clips in the background, and playing them
//! through the engine.
//!
//! [`Soundboard`] is owned by the daemon's controller, which turns its [`Error`]s into
//! protocol replies and broadcasts the clip list when it changes. The engine is passed into
//! the calls that use it (the controller replaces the engine when the backend restarts).
//!
//! Clips load on background threads through the decoded-audio cache
//! ([`mico_clip::import`]). Clips up to [`ImportOptions::stream_secs`] (60 s by default) are
//! held in memory and start instantly; longer clips are *streamed*: every instance gets its
//! own reader thread and ring ([`mico_clip::stream`]). A long import reports its progress
//! (see [`OnProgress`]) and can be cancelled ([`Soundboard::cancel_import`]).

mod banks;

use std::collections::HashMap;
use std::fmt;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use mico_clip::{ClipError, ImportOptions, Prepared, Streamed};
use mico_config::{ClipEntry, Library, Paths};
use mico_core::clip::{ClipData, ClipId};
use mico_core::dsp::db_to_lin;
use mico_core::engine::{
    Command, EngineController, Event as EngineEvent, PlaybackId, Retrigger, Source, VoiceKey,
};
use mico_core::stream::DEFAULT_RING_FRAMES;
use mico_ipc::{ClipInfo, ClipPatch, Preparing, RetriggerName};

/// A clip loaded in the background, ready for [`Soundboard::clip_loaded`].
#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
    pub prepared: Prepared,
    pub info: mico_clip::ClipInfo,
    /// The cache file (None when the cache could not be written and a short clip was
    /// decoded into memory instead).
    pub cache: Option<PathBuf>,
    /// The waveform overview ([`mico_clip::peaks`]); empty when it could not be read.
    pub peaks: Vec<u8>,
}

/// The waveform overview of a loaded clip.
fn overview(prepared: &Prepared) -> Vec<u8> {
    match prepared {
        Prepared::Memory(d) => mico_clip::peaks::of_memory(d),
        Prepared::Streamed(s) => mico_clip::peaks::of_cache(&s.cache).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "no waveform for a streamed clip");
            Vec::new()
        }),
    }
}

/// The outcome of loading one clip in the background.
pub type LoadResult = Result<Loaded, String>;

/// Called on a loader thread when a clip has loaded (or failed to); the receiver hands the
/// result back to [`Soundboard::clip_loaded`] on the controller thread.
pub type OnLoaded = Box<dyn Fn(String, LoadResult) -> bool + Send>;

/// Called on a loader thread while a slow load (a long file) is in progress, about every
/// percent; the receiver hands it to [`Soundboard::clip_progress`].
pub type OnProgress = Box<dyn Fn(String, Preparing) + Send>;

/// Loader threads: one long import does not hold up the others.
const LOADERS: usize = 2;
/// Loads quicker than this report no progress (cached and short clips).
const QUIET_LOAD: Duration = Duration::from_millis(250);

/// Why a soundboard request failed.
#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// No clip matches the key, or it is not loaded at all.
    NotFound(String),
    /// The clip exists but cannot play (still loading or failed to load).
    NotPlayable(String),
    /// No import of that clip is in progress.
    NotPreparing(String),
    BadRequest(String),
    ImportFailed(String),
    /// The engine's command queue is full.
    Busy,
    Internal(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotFound(m)
            | Error::NotPlayable(m)
            | Error::NotPreparing(m)
            | Error::BadRequest(m)
            | Error::ImportFailed(m)
            | Error::Internal(m) => f.write_str(m),
            Error::Busy => f.write_str("the audio engine is busy"),
        }
    }
}

impl std::error::Error for Error {}

fn not_found(key: &str) -> Error {
    Error::NotFound(format!("no clip named '{key}'"))
}

/// Clip counts for status and diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counts {
    /// Clips in the library.
    pub total: usize,
    /// Clips known to the loader (loading, loaded or failed).
    pub tracked: usize,
    pub loaded: usize,
    pub failed: usize,
}

pub fn retrigger(s: &str) -> Retrigger {
    match s {
        "overlap" => Retrigger::Overlap,
        "toggle" => Retrigger::Toggle,
        _ => Retrigger::Restart,
    }
}

pub fn retrigger_name(s: &str) -> RetriggerName {
    match s {
        "overlap" => RetriggerName::Overlap,
        "toggle" => RetriggerName::Toggle,
        _ => RetriggerName::Restart,
    }
}

pub fn retrigger_str(r: RetriggerName) -> &'static str {
    match r {
        RetriggerName::Restart => "restart",
        RetriggerName::Overlap => "overlap",
        RetriggerName::Toggle => "toggle",
    }
}

struct LoadedClip {
    key: VoiceKey,
    data: Option<Arc<ClipData>>,
    stream: Option<Streamed>,
    cache: Option<PathBuf>,
    peaks: Option<Arc<[u8]>>,
    duration: f64,
    error: Option<String>,
    /// Set while loading; cancels it.
    cancel: Option<Arc<AtomicBool>>,
    preparing: Option<Preparing>,
    pending_import: bool,
}

struct LoadJob {
    clip: String,
    path: PathBuf,
    source: Option<PathBuf>,
    cancel: Arc<AtomicBool>,
}

/// Imports through the cache; when the cache cannot be written, a short clip is still decoded
/// into memory.
fn load_clip(
    path: &Path,
    cache: &Path,
    opts: &ImportOptions,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32, &'static str),
) -> LoadResult {
    let mut ctl = mico_clip::Control {
        cancel: Some(cancel),
        progress,
    };
    match mico_clip::import(path, ClipId(0), cache, opts, &mut ctl) {
        Ok(i) => Ok(Loaded {
            peaks: overview(&i.prepared),
            prepared: i.prepared,
            info: i.info,
            cache: Some(i.cache),
        }),
        Err(e @ ClipError::Cache { .. }) => {
            match mico_clip::preload_short(path, ClipId(0), opts, &mut ctl) {
                Ok((data, info)) => {
                    tracing::warn!(error = %e, "clip cache unusable; loaded into memory");
                    Ok(Loaded {
                        peaks: mico_clip::peaks::of_memory(&data),
                        prepared: Prepared::Memory(data),
                        info,
                        cache: None,
                    })
                }
                Err(ClipError::Cancelled) => Err(ClipError::Cancelled.to_string()),
                Err(_) => Err(e.to_string()),
            }
        }
        Err(e) => Err(e.to_string()),
    }
}

fn load_job(
    job: &LoadJob,
    cache: &Path,
    opts: &ImportOptions,
    progress: &mut dyn FnMut(f32, &'static str),
) -> LoadResult {
    let Some(source) = job.source.as_ref() else {
        return load_clip(&job.path, cache, opts, &job.cancel, progress);
    };
    let copying = |e| format!("cannot copy {}: {e}", source.display());
    let parent = job.path.parent().expect("clip file in clips directory");
    let suffix = job
        .path
        .extension()
        .map(|s| format!(".{}", s.to_string_lossy()))
        .unwrap_or_default();
    std::fs::create_dir_all(parent).map_err(copying)?;
    let mut staged = tempfile::Builder::new()
        .prefix(".mico-import-")
        .suffix(&suffix)
        .tempfile_in(parent)
        .map_err(copying)?;
    copy_input(source, staged.as_file_mut(), &job.cancel, progress).map_err(copying)?;
    let loaded = load_clip(staged.path(), cache, opts, &job.cancel, &mut |f, stage| {
        progress(0.05 + f * 0.95, stage);
    })?;
    staged.as_file().sync_all().map_err(copying)?;
    if job.cancel.load(Ordering::Acquire) {
        return Err(ClipError::Cancelled.to_string());
    }
    staged
        .persist_noclobber(&job.path)
        .map_err(|e| copying(e.error))?;
    if job.cancel.load(Ordering::Acquire) {
        let _ = std::fs::remove_file(&job.path);
        return Err(ClipError::Cancelled.to_string());
    }
    Ok(loaded)
}

fn copy_input(
    source: &Path,
    destination: &mut std::fs::File,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32, &'static str),
) -> io::Result<()> {
    let mut input = std::fs::File::open(source)?;
    let total = input.metadata()?.len().max(1);
    let mut buf = vec![0u8; 64 * 1024];
    let (mut copied, mut reported) = (0u64, 0.0f32);
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "import cancelled",
            ));
        }
        let n = input.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        destination.write_all(&buf[..n])?;
        copied += n as u64;
        let fraction = (copied as f32 / total as f32).min(1.0);
        if fraction - reported >= 0.2 {
            reported = fraction;
            progress(fraction * 0.05, "copying");
        }
    }
}

fn spawn_loaders(
    cache: PathBuf,
    opts: ImportOptions,
    done: OnLoaded,
    progress: Option<OnProgress>,
) -> mpsc::Sender<LoadJob> {
    let (job_tx, job_rx) = mpsc::channel::<LoadJob>();
    let job_rx = Arc::new(Mutex::new(job_rx));
    let done = Arc::new(Mutex::new(done));
    let progress = Arc::new(Mutex::new(progress));
    let stop = Arc::new(AtomicBool::new(false));
    for n in 0..LOADERS {
        let (job_rx, done, progress, stop, cache) = (
            job_rx.clone(),
            done.clone(),
            progress.clone(),
            stop.clone(),
            cache.clone(),
        );
        std::thread::Builder::new()
            .name(format!("mico-loader-{n}"))
            .spawn(move || {
                loop {
                    let job = match job_rx.lock() {
                        Ok(rx) => rx.recv(),
                        Err(_) => break,
                    };
                    let Ok(job) = job else { break };
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let started = Instant::now();
                    let mut report = |fraction: f32, stage: &'static str| {
                        if started.elapsed() < QUIET_LOAD {
                            return;
                        }
                        if let Ok(p) = progress.lock()
                            && let Some(p) = p.as_ref()
                        {
                            p(
                                job.clip.clone(),
                                Preparing {
                                    fraction,
                                    stage: stage.into(),
                                },
                            );
                        }
                    };
                    let result = load_job(&job, &cache, &opts, &mut report);
                    let go_on = done.lock().map(|d| d(job.clip, result)).unwrap_or(false);
                    if !go_on {
                        stop.store(true, Ordering::Relaxed);
                        break;
                    }
                }
            })
            .expect("spawn loader");
    }
    job_tx
}

/// Removes leftovers from the decoded-audio cache: unfinished files and older formats.
fn clean_cache(dir: PathBuf) {
    let _ = std::thread::Builder::new()
        .name("mico-cache-clean".into())
        .spawn(move || {
            let Ok(rd) = std::fs::read_dir(&dir) else {
                return;
            };
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let stale_partial = (name.ends_with(".part") || name.ends_with(".tmp"))
                    && e.metadata().and_then(|m| m.modified()).is_ok_and(|m| {
                        m.elapsed()
                            .is_ok_and(|age| age > Duration::from_secs(24 * 60 * 60))
                    });
                if stale_partial || name.ends_with("-v1.pcm") {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        });
}

/// A playback the soundboard started.
#[derive(Debug, Clone, PartialEq)]
pub struct Started {
    /// Clip id.
    pub clip: String,
    pub key: VoiceKey,
    pub duration_secs: f64,
    /// The instance's gain: the clip's plus the play request's.
    pub gain_db: f32,
    /// The Soundboard node it plays out of.
    pub board: String,
    pub streamed: bool,
}

/// What a play request did.
#[derive(Debug, Clone, PartialEq)]
pub enum PlayOutcome {
    Started(Started),
    /// A toggle clip was playing: it was stopped instead (clip id).
    Toggled(String),
}

/// The clip library and the clips loaded from it.
pub struct Soundboard {
    paths: Paths,
    library: Library,
    writable: bool,
    clips: HashMap<String, LoadedClip>,
    keys: HashMap<VoiceKey, String>,
    next_key: u64,
    /// Voices playing per clip id.
    playing: HashMap<String, u32>,
    loader: mpsc::Sender<LoadJob>,
    opts: ImportOptions,
    /// The engine board slot of each Soundboard node in the patch, in patch order.
    boards: Vec<(String, u8)>,
}

impl fmt::Debug for Soundboard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Soundboard")
            .field("clips", &self.library.clips.len())
            .field("playing", &self.playing.len())
            .finish_non_exhaustive()
    }
}

impl Soundboard {
    /// Loads the library from `paths.library_file` and queues every clip for loading.
    /// `on_loaded` returns false to stop the loader. The second value is a warning if the
    /// library could not be read (then it is empty and never saved).
    pub fn open(paths: &Paths, opts: ImportOptions, on_loaded: OnLoaded) -> (Self, Option<String>) {
        Self::open_with(paths, opts, on_loaded, None)
    }

    /// [`Soundboard::open`] that also reports the progress of slow loads.
    pub fn open_with(
        paths: &Paths,
        opts: ImportOptions,
        on_loaded: OnLoaded,
        on_progress: Option<OnProgress>,
    ) -> (Self, Option<String>) {
        let (library, writable, warning) = match mico_config::load_library(&paths.library_file) {
            Ok(l) => (l.value, true, None),
            Err(e) => {
                tracing::error!(error = %e, "clip library not loaded");
                (Library::default(), false, Some(e.to_string()))
            }
        };
        let mut sb = Soundboard {
            paths: paths.clone(),
            library,
            writable,
            clips: HashMap::new(),
            keys: HashMap::new(),
            next_key: 1,
            playing: HashMap::new(),
            loader: spawn_loaders(paths.cache_dir.clone(), opts, on_loaded, on_progress),
            opts,
            boards: vec![(mico_graph::BOARD.into(), 0)],
        };
        clean_cache(paths.cache_dir.clone());
        let ids: Vec<String> = sb.library.clips.iter().map(|e| e.id.clone()).collect();
        for id in ids {
            sb.queue_load(&id, None);
        }
        (sb, warning)
    }

    fn key_for(&mut self, clip: &str) -> VoiceKey {
        if let Some(c) = self.clips.get(clip) {
            return c.key;
        }
        let key = VoiceKey(self.next_key);
        self.next_key += 1;
        self.keys.insert(key, clip.to_string());
        self.clips.insert(
            clip.to_string(),
            LoadedClip {
                key,
                data: None,
                stream: None,
                cache: None,
                peaks: None,
                duration: 0.0,
                error: None,
                cancel: None,
                preparing: None,
                pending_import: false,
            },
        );
        key
    }

    fn queue_load(&mut self, clip: &str, source: Option<PathBuf>) {
        let Some(entry) = self.library.clips.iter().find(|e| e.id == clip) else {
            return;
        };
        let path = self.paths.clip_file(&entry.file);
        self.key_for(clip);
        let cancel = Arc::new(AtomicBool::new(false));
        if let Some(l) = self.clips.get_mut(clip) {
            l.cancel = Some(cancel.clone());
            l.pending_import = source.is_some();
        }
        let _ = self.loader.send(LoadJob {
            clip: clip.to_string(),
            path,
            source,
            cancel,
        });
    }

    /// Records the progress of a slow load (shown as `preparing` in the clip list).
    pub fn clip_progress(&mut self, clip: &str, p: Preparing) {
        if let Some(l) = self.clips.get_mut(clip)
            && l.cancel.is_some()
        {
            l.preparing = Some(p);
        }
    }

    /// Cancels an import still being prepared; it then fails with "import cancelled".
    pub fn cancel_import(&mut self, key: &str) -> Result<(), Error> {
        let id = self.id_of(key)?;
        match self.clips.get(&id).and_then(|l| l.cancel.as_ref()) {
            Some(c) => {
                c.store(true, Ordering::Release);
                Ok(())
            }
            None => Err(Error::NotPreparing(format!(
                "clip '{key}' is not being imported"
            ))),
        }
    }

    /// Stores the result of a background load.
    pub fn clip_loaded(&mut self, clip: &str, result: LoadResult) {
        let Some(entry) = self.clips.get_mut(clip) else {
            // The user removed the clip while its worker was finishing.
            return;
        };
        let key = entry.key;
        let cancelled = entry
            .cancel
            .take()
            .is_some_and(|c| c.load(Ordering::Relaxed));
        let result = if cancelled {
            Err(ClipError::Cancelled.to_string())
        } else {
            result
        };
        entry.preparing = None;
        match result {
            Ok(l) => {
                entry.duration = l.info.duration_secs;
                entry.cache = l.cache;
                entry.peaks = (!l.peaks.is_empty()).then(|| l.peaks.into());
                entry.error = None;
                match l.prepared {
                    Prepared::Memory(mut data) => {
                        data.id = ClipId(key.0);
                        entry.data = Some(Arc::new(data));
                        entry.stream = None;
                    }
                    Prepared::Streamed(s) => {
                        entry.data = None;
                        entry.stream = Some(s);
                    }
                }
            }
            Err(e) => {
                tracing::warn!(clip, error = %e, "clip failed to load");
                entry.error = Some(e);
                entry.peaks = None;
                entry.data = None;
                entry.stream = None;
            }
        }
    }

    /// Completes an import once its clip has loaded: the clip, or the error (and the failed
    /// clip is removed again).
    pub fn finish_import(
        &mut self,
        engine: &mut EngineController,
        clip: &str,
    ) -> Result<ClipInfo, Error> {
        match self.info(clip) {
            Some(info) if info.loaded => {
                let entry = self.clips.get_mut(clip).expect("loaded clip");
                if std::mem::take(&mut entry.pending_import)
                    && let Err(e) = self.write_library(&self.library)
                {
                    self.remove_entry(engine, clip);
                    return Err(Error::ImportFailed(e.to_string()));
                }
                Ok(info)
            }
            Some(info) => {
                let msg = info.error.clone().unwrap_or_default();
                self.remove_entry(engine, clip);
                Err(Error::ImportFailed(msg))
            }
            None => Err(Error::Internal("clip vanished".into())),
        }
    }

    pub fn info(&self, id: &str) -> Option<ClipInfo> {
        let e = self.library.clips.iter().find(|c| c.id == id)?;
        let l = self.clips.get(id);
        Some(ClipInfo {
            bank: e.bank.clone(),
            emoji: e.emoji.clone(),
            id: e.id.clone(),
            name: e.name.clone(),
            file: e.file.clone(),
            gain_db: e.gain_db,
            retrigger: retrigger_name(&e.retrigger),
            board: e.board.clone(),
            hotkey: e.hotkey.clone(),
            color: e.color.clone(),
            duration_secs: l.map_or(0.0, |l| l.duration),
            loaded: l.is_some_and(|l| l.data.is_some() || l.stream.is_some()),
            error: l.and_then(|l| l.error.clone()),
            playing: self.playing.contains_key(id),
            preparing: l.and_then(|l| {
                l.cancel.as_ref().map(|_| {
                    l.preparing.clone().unwrap_or(Preparing {
                        fraction: 0.0,
                        stage: "queued".into(),
                    })
                })
            }),
            streamed: l.is_some_and(|l| l.stream.is_some()),
            favorite: e.favorite,
        })
    }

    /// A loaded clip's waveform overview ([`mico_clip::peaks::POINTS`] peaks, 0–255).
    pub fn waveform(&self, id: &str) -> Option<Arc<[u8]>> {
        let id = self.resolve(id).ok()?;
        self.clips.get(&id)?.peaks.clone()
    }

    pub fn list(&self) -> Vec<ClipInfo> {
        self.library
            .clips
            .iter()
            .filter_map(|c| self.info(&c.id))
            .collect()
    }

    /// Ids of the clips playing now.
    pub fn playing_ids(&self) -> Vec<String> {
        self.playing.keys().cloned().collect()
    }

    pub fn counts(&self) -> Counts {
        Counts {
            total: self.library.clips.len(),
            tracked: self.clips.len(),
            loaded: self
                .clips
                .values()
                .filter(|c| c.data.is_some() || c.stream.is_some())
                .count(),
            failed: self.clips.values().filter(|c| c.error.is_some()).count(),
        }
    }

    fn save(&self) {
        if !self.writable {
            return;
        }
        if let Err(e) = self.write_library(&self.library) {
            tracing::error!(error = %e, "cannot save the clip library");
        }
    }

    fn write_library(&self, library: &Library) -> Result<(), mico_config::ConfigError> {
        if self.clips.values().all(|l| !l.pending_import) {
            return mico_config::save_library(&self.paths.library_file, library);
        }
        let mut on_disk = library.clone();
        on_disk
            .clips
            .retain(|c| self.clips.get(&c.id).is_none_or(|l| !l.pending_import));
        mico_config::save_library(&self.paths.library_file, &on_disk)
    }

    fn id_of(&self, key: &str) -> Result<String, Error> {
        self.library
            .find(key)
            .map(|c| c.id.clone())
            .ok_or_else(|| not_found(key))
    }

    fn remove_entry(&mut self, engine: &mut EngineController, id: &str) {
        if let Some(cancel) = self.clips.get(id).and_then(|l| l.cancel.as_ref()) {
            cancel.store(true, Ordering::Release);
        }
        if let Some(pos) = self.library.clips.iter().position(|c| c.id == id) {
            let e = self.library.clips.remove(pos);
            let path = self.paths.clip_file(&e.file);
            if path.starts_with(&self.paths.clips_dir) {
                let _ = std::fs::remove_file(path);
            }
        }
        if let Some(l) = self.clips.remove(id) {
            let _ = engine.send(Command::Stop { key: l.key });
            self.keys.remove(&l.key);
            // the decoded audio, unless another clip has the same content (playing streams
            // keep their open file)
            if let Some(cache) = l.cache
                && !self
                    .clips
                    .values()
                    .any(|o| o.cache.as_ref() == Some(&cache))
            {
                let _ = std::fs::remove_file(mico_clip::peaks::sidecar(&cache));
                let _ = std::fs::remove_file(cache);
            }
        }
        self.save();
    }

    /// Copies `path` into the clips folder, adds it to the library and starts loading it.
    /// Returns the new clip's id; [`Soundboard::finish_import`] completes it once loaded.
    pub fn import(&mut self, path: &str, name: Option<String>) -> Result<String, Error> {
        self.import_to_bank(path, name, "", None)
    }

    /// Imports a file into `bank` of `board` (the default board when `None`).
    pub fn import_to_bank(
        &mut self,
        path: &str,
        name: Option<String>,
        bank: &str,
        board: Option<&str>,
    ) -> Result<String, Error> {
        self.require_bank(bank)?;
        if let Some(b) = board
            && !valid_board_id(b)
        {
            return Err(Error::BadRequest(format!("'{b}' is not a board id")));
        }
        if !self.writable {
            return Err(Error::BadRequest("clip library is read-only".into()));
        }
        let src = Path::new(path);
        if !src.is_file() {
            return Err(Error::ImportFailed(format!("{path} is not a file")));
        }
        let stem = src
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("clip")
            .to_string();
        let name = self.library.unique_name(name.as_deref().unwrap_or(&stem));
        let ext = src
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("audio")
            .to_lowercase();
        let mut entry = ClipEntry::new(name, String::new());
        entry.bank = bank.into();
        if let Some(b) = board {
            entry.board = b.into();
        }
        entry.file = format!("{}.{}", entry.id, ext);
        let id = entry.id.clone();
        self.library.clips.push(entry);
        self.queue_load(&id, Some(src.to_owned()));
        Ok(id)
    }

    /// Plays a clip (`key`: id, name or unique prefix) with an extra gain and an optional
    /// route instead of the clip's own, as playback instance `playback`. `live` tells whether
    /// a clip (by id) has instances that are not stopping: a toggle clip that has is stopped
    /// instead.
    pub fn play(
        &self,
        engine: &mut EngineController,
        key: &str,
        gain_db: Option<f32>,
        board: Option<&str>,
        playback: PlaybackId,
        live: &dyn Fn(&str) -> bool,
    ) -> Result<PlayOutcome, Error> {
        let entry = self.library.find(key).ok_or_else(|| not_found(key))?;
        let Some(l) = self.clips.get(&entry.id) else {
            return Err(Error::NotFound(format!(
                "clip '{}' is not loaded",
                entry.name
            )));
        };
        let retrigger = retrigger(&entry.retrigger);
        if retrigger == Retrigger::Toggle && live(&entry.id) {
            engine
                .send(Command::Stop { key: l.key })
                .map_err(|_| Error::Busy)?;
            return Ok(PlayOutcome::Toggled(entry.id.clone()));
        }
        let source: Source = match (&l.data, &l.stream) {
            (Some(data), _) => data.clone().into(),
            (None, Some(s)) => {
                mico_clip::stream::open(&s.cache, ClipId(l.key.0), s.norm_gain, DEFAULT_RING_FRAMES)
                    .map_err(|e| {
                        Error::NotPlayable(format!("clip '{}' cannot be read: {e}", entry.name))
                    })?
                    .into()
            }
            (None, None) => {
                let why = if l.cancel.is_some() {
                    "still loading".to_string()
                } else {
                    l.error.clone().unwrap_or_else(|| "still loading".into())
                };
                return Err(Error::NotPlayable(format!(
                    "clip '{}' is not playable: {why}",
                    entry.name
                )));
            }
        };
        let gain_db = entry.gain_db + gain_db.unwrap_or(0.0);
        let (board, slot) = self.board_slot(board.unwrap_or(&entry.board))?;
        let cmd = Command::Play {
            key: l.key,
            playback,
            source,
            gain: db_to_lin(gain_db),
            retrigger,
            board: slot,
        };
        // a refused command is dropped here, off the audio thread (and ends its stream)
        engine.send(cmd).map_err(|_| Error::Busy)?;
        Ok(PlayOutcome::Started(Started {
            clip: entry.id.clone(),
            key: l.key,
            duration_secs: l.duration,
            gain_db,
            board,
            streamed: l.stream.is_some(),
        }))
    }

    /// The per-clip routes the library used before boards (for migrating the patch).
    pub fn legacy_routes(&self) -> mico_graph::LegacyRoutes {
        self.library.legacy_routes()
    }

    /// Tells which engine board slot each Soundboard node of the patch has (in patch order).
    pub fn set_boards(&mut self, boards: Vec<(String, u8)>) {
        self.boards = boards;
    }

    /// The Soundboard nodes of the patch, in patch order.
    pub fn boards(&self) -> impl Iterator<Item = &str> {
        self.boards.iter().map(|(id, _)| id.as_str())
    }

    /// Board `id` and its slot; a board that left the patch plays out of the first one.
    fn board_slot(&self, id: &str) -> Result<(String, u8), Error> {
        self.boards
            .iter()
            .find(|(b, _)| b == id)
            .or(self.boards.first())
            .map(|(b, s)| (b.clone(), *s))
            .ok_or_else(|| Error::NotPlayable("the patch has no Soundboard; add one".into()))
    }

    /// The id of the clip `key` (id, name or unique prefix) refers to.
    pub fn resolve(&self, key: &str) -> Result<String, Error> {
        self.id_of(key)
    }

    /// The clip a voice group belongs to.
    pub fn clip_of(&self, key: VoiceKey) -> Option<&str> {
        self.keys.get(&key).map(String::as_str)
    }

    /// The import settings in use.
    pub fn options(&self) -> &ImportOptions {
        &self.opts
    }

    /// Stops every voice of a clip.
    pub fn stop(&self, engine: &mut EngineController, key: &str) -> Result<(), Error> {
        let id = self.id_of(key)?;
        if let Some(l) = self.clips.get(&id) {
            engine
                .send(Command::Stop { key: l.key })
                .map_err(|_| Error::Busy)?;
        }
        Ok(())
    }

    pub fn stop_all(&self, engine: &mut EngineController) -> Result<(), Error> {
        engine.send(Command::StopAll).map_err(|_| Error::Busy)
    }

    /// Removes a clip from the library (and its copied file).
    pub fn remove(&mut self, engine: &mut EngineController, key: &str) -> Result<(), Error> {
        let id = self.id_of(key)?;
        self.remove_entry(engine, &id);
        Ok(())
    }

    /// Changes a clip's settings.
    pub fn update(&mut self, key: &str, p: ClipPatch) -> Result<ClipInfo, Error> {
        let id = self.id_of(key)?;
        if p.emoji
            .as_ref()
            .and_then(Option::as_ref)
            .is_some_and(|s| s.len() > 128 || s.chars().any(char::is_control))
        {
            return Err(Error::BadRequest("invalid emoji".into()));
        }
        if let Some(n) = &p.name {
            let n = n.trim();
            if n.is_empty() {
                return Err(Error::BadRequest("clip name cannot be empty".into()));
            }
            if self
                .library
                .clips
                .iter()
                .any(|c| c.id != id && c.name.eq_ignore_ascii_case(n))
            {
                return Err(Error::BadRequest(format!(
                    "another clip is already named '{n}'"
                )));
            }
        }
        let e = self
            .library
            .clips
            .iter_mut()
            .find(|c| c.id == id)
            .expect("found above");
        if let Some(n) = p.name {
            e.name = n.trim().to_string();
        }
        if let Some(g) = p.gain_db {
            e.gain_db = g.clamp(-60.0, 24.0);
        }
        if let Some(r) = p.retrigger {
            e.retrigger = retrigger_str(r).into();
        }
        if let Some(b) = p.board {
            if !valid_board_id(&b) {
                return Err(Error::BadRequest(format!("'{b}' is not a board id")));
            }
            e.board = b;
        }
        if let Some(h) = p.hotkey {
            e.hotkey = h;
        }
        if let Some(emoji) = p.emoji {
            e.emoji = emoji;
        }
        if let Some(c) = p.color {
            e.color = c;
        }
        match p.favorite {
            Some(true) if e.favorite.is_none() => {
                let last = self
                    .library
                    .clips
                    .iter()
                    .filter_map(|c| c.favorite)
                    .max()
                    .map_or(0, |r| r + 1);
                if let Some(e) = self.library.clips.iter_mut().find(|c| c.id == id) {
                    e.favorite = Some(last);
                }
            }
            Some(false) => e.favorite = None,
            _ => {}
        }
        self.save();
        self.info(&id)
            .ok_or_else(|| Error::Internal("clip vanished".into()))
    }

    /// Tracks which clips are playing. Returns the clip id and whether it started (true) or
    /// ended (false), for events the clients care about.
    pub fn engine_event(&mut self, e: &EngineEvent) -> Option<(String, bool)> {
        match e {
            EngineEvent::VoiceStarted { key, .. } => {
                let id = self.keys.get(key)?.clone();
                *self.playing.entry(id.clone()).or_default() += 1;
                Some((id, true))
            }
            EngineEvent::VoiceEnded { key, .. } => {
                let id = self.keys.get(key)?.clone();
                if let Some(n) = self.playing.get_mut(&id) {
                    *n = n.saturating_sub(1);
                    if *n == 0 {
                        self.playing.remove(&id);
                        return Some((id, false));
                    }
                }
                None
            }
            EngineEvent::VoiceStolen { .. } | EngineEvent::VoiceDropped { .. } => None,
        }
    }

    /// The engine was replaced: nothing is playing any more.
    pub fn engine_restarted(&mut self) {
        self.playing.clear();
    }
}

/// A Soundboard or Player node id a clip may name.
fn valid_board_id(b: &str) -> bool {
    !b.is_empty()
        && b.len() <= 64
        && b.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}
