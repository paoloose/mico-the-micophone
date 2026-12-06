//! The soundboard: the clip library, loading clips in the background, and playing them
//! through the engine.
//!
//! [`Soundboard`] is owned by the daemon's controller, which turns its [`Error`]s into
//! protocol replies and broadcasts the clip list when it changes. The engine is passed into
//! the calls that use it (the controller replaces the engine when the backend restarts).

mod banks;

use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::sync::{Arc, mpsc};

use mico_clip::ImportOptions;
use mico_config::{ClipEntry, Library, Paths};
use mico_core::clip::{ClipData, ClipId};
use mico_core::dsp::db_to_lin;
use mico_core::engine::{
    Command, EngineController, Event as EngineEvent, Retrigger, Route, VoiceKey,
};
use mico_ipc::{ClipInfo, ClipPatch, RetriggerName, RouteName};

/// The outcome of loading one clip in the background.
pub type LoadResult = Result<(ClipData, mico_clip::ClipInfo), String>;

/// Called on the loader thread when a clip has loaded (or failed to); the receiver hands the
/// result back to [`Soundboard::clip_loaded`] on the controller thread.
pub type OnLoaded = Box<dyn Fn(String, LoadResult) -> bool + Send>;

/// Why a soundboard request failed.
#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// No clip matches the key, or it is not loaded at all.
    NotFound(String),
    /// The clip exists but cannot play (still loading or failed to load).
    NotPlayable(String),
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

pub fn route(s: &str) -> Route {
    match s {
        "mic" => Route::MIC_ONLY,
        "monitor" => Route::MONITOR_ONLY,
        _ => Route::BOTH,
    }
}

pub fn route_name(s: &str) -> RouteName {
    match s {
        "mic" => RouteName::Mic,
        "monitor" => RouteName::Monitor,
        _ => RouteName::Both,
    }
}

pub fn route_str(r: RouteName) -> &'static str {
    match r {
        RouteName::Both => "both",
        RouteName::Mic => "mic",
        RouteName::Monitor => "monitor",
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
    duration: f64,
    error: Option<String>,
}

struct LoadJob {
    clip: String,
    path: std::path::PathBuf,
}

fn spawn_loader(
    cache: std::path::PathBuf,
    opts: ImportOptions,
    done: OnLoaded,
) -> mpsc::Sender<LoadJob> {
    let (job_tx, job_rx) = mpsc::channel::<LoadJob>();
    std::thread::Builder::new()
        .name("mico-loader".into())
        .spawn(move || {
            while let Ok(job) = job_rx.recv() {
                let result = mico_clip::load(&job.path, ClipId(0), Some(&cache), &opts)
                    .map_err(|e| e.to_string());
                if !done(job.clip, result) {
                    break;
                }
            }
        })
        .expect("spawn loader");
    job_tx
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
            loader: spawn_loader(paths.cache_dir.clone(), opts, on_loaded),
        };
        let ids: Vec<String> = sb.library.clips.iter().map(|e| e.id.clone()).collect();
        for id in ids {
            sb.queue_load(&id);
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
                duration: 0.0,
                error: None,
            },
        );
        key
    }

    fn queue_load(&mut self, clip: &str) {
        let Some(entry) = self.library.clips.iter().find(|e| e.id == clip) else {
            return;
        };
        let path = self.paths.clip_file(&entry.file);
        self.key_for(clip);
        let _ = self.loader.send(LoadJob {
            clip: clip.to_string(),
            path,
        });
    }

    /// Stores the result of a background load.
    pub fn clip_loaded(&mut self, clip: &str, result: LoadResult) {
        let key = self.key_for(clip);
        let entry = self.clips.get_mut(clip).expect("inserted by key_for");
        match result {
            Ok((mut data, info)) => {
                data.id = ClipId(key.0);
                entry.duration = info.duration_secs;
                entry.data = Some(Arc::new(data));
                entry.error = None;
            }
            Err(e) => {
                tracing::warn!(clip, error = %e, "clip failed to load");
                entry.error = Some(e);
                entry.data = None;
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
            Some(info) if info.loaded => Ok(info),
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
            route: route_name(&e.route),
            hotkey: e.hotkey.clone(),
            color: e.color.clone(),
            duration_secs: l.map_or(0.0, |l| l.duration),
            loaded: l.is_some_and(|l| l.data.is_some()),
            error: l.and_then(|l| l.error.clone()),
            playing: self.playing.contains_key(id),
            preparing: None,
            streamed: false,
        })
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
            loaded: self.clips.values().filter(|c| c.data.is_some()).count(),
            failed: self.clips.values().filter(|c| c.error.is_some()).count(),
        }
    }

    fn save(&self) {
        if !self.writable {
            return;
        }
        if let Err(e) = mico_config::save_library(&self.paths.library_file, &self.library) {
            tracing::error!(error = %e, "cannot save the clip library");
        }
    }

    fn id_of(&self, key: &str) -> Result<String, Error> {
        self.library
            .find(key)
            .map(|c| c.id.clone())
            .ok_or_else(|| not_found(key))
    }

    fn remove_entry(&mut self, engine: &mut EngineController, id: &str) {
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
        }
        self.save();
    }

    /// Copies `path` into the clips folder, adds it to the library and starts loading it.
    /// Returns the new clip's id; [`Soundboard::finish_import`] completes it once loaded.
    pub fn import(&mut self, path: &str, name: Option<String>) -> Result<String, Error> {
        self.import_to_bank(path, name, "")
    }

    pub fn import_to_bank(
        &mut self,
        path: &str,
        name: Option<String>,
        bank: &str,
    ) -> Result<String, Error> {
        self.require_bank(bank)?;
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
        entry.file = format!("{}.{}", entry.id, ext);
        let dest = self.paths.clip_file(&entry.file);
        if let Err(e) =
            std::fs::create_dir_all(&self.paths.clips_dir).and_then(|_| std::fs::copy(src, &dest))
        {
            return Err(Error::ImportFailed(format!("cannot copy {path}: {e}")));
        }
        let id = entry.id.clone();
        self.library.clips.push(entry);
        self.save();
        self.queue_load(&id);
        Ok(id)
    }

    /// Plays a clip (`key`: id, name or unique prefix) with an extra gain and an optional
    /// route instead of the clip's own.
    pub fn play(
        &self,
        engine: &mut EngineController,
        key: &str,
        gain_db: Option<f32>,
        route_override: Option<RouteName>,
    ) -> Result<(), Error> {
        let entry = self.library.find(key).ok_or_else(|| not_found(key))?;
        let Some(l) = self.clips.get(&entry.id) else {
            return Err(Error::NotFound(format!(
                "clip '{}' is not loaded",
                entry.name
            )));
        };
        let Some(data) = l.data.clone() else {
            let why = l.error.clone().unwrap_or_else(|| "still loading".into());
            return Err(Error::NotPlayable(format!(
                "clip '{}' is not playable: {why}",
                entry.name
            )));
        };
        let cmd = Command::Play {
            key: l.key,
            playback: 0,
            source: data.into(),
            gain: db_to_lin(entry.gain_db + gain_db.unwrap_or(0.0)),
            retrigger: retrigger(&entry.retrigger),
            route: route_override
                .map(|r| route(route_str(r)))
                .unwrap_or_else(|| route(&entry.route)),
        };
        engine.send(cmd).map_err(|_| Error::Busy)
    }

    /// Stops every voice of a clip.
    pub fn stop(&self, engine: &mut EngineController, key: &str) -> Result<(), Error> {
        let id = self.id_of(key)?;
        if let Some(l) = self.clips.get(&id) {
            let _ = engine.send(Command::Stop { key: l.key });
        }
        Ok(())
    }

    pub fn stop_all(&self, engine: &mut EngineController) {
        let _ = engine.send(Command::StopAll);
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
        if let Some(r) = p.route {
            e.route = route_str(r).into();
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
                    }
                }
                Some((id, false))
            }
            EngineEvent::VoiceStolen { .. } | EngineEvent::VoiceDropped { .. } => None,
        }
    }

    /// The engine was replaced: nothing is playing any more.
    pub fn engine_restarted(&mut self) {
        self.playing.clear();
    }
}
