//! XDG base directories used by Mico.

use std::path::{Path, PathBuf};

/// Every location Mico reads or writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// `$XDG_CONFIG_HOME/mico/config.toml`
    pub config_file: PathBuf,
    /// `$XDG_CONFIG_HOME/mico/routing.toml`: the routing graph (written by the daemon).
    pub routing_file: PathBuf,
    /// `$XDG_CONFIG_HOME/mico/desktop.toml`: window layout and canvas positions (written by
    /// the window only; presentation, never sound).
    pub desktop_file: PathBuf,
    /// `$XDG_DATA_HOME/mico/library.toml`
    pub library_file: PathBuf,
    /// `$XDG_DATA_HOME/mico/clips/` — imported clip files are copied here.
    pub clips_dir: PathBuf,
    /// Native effects installed by the user through Mico.
    pub plugins_dir: PathBuf,
    /// `$XDG_CACHE_HOME/mico/pcm/` — decoded audio, safe to delete.
    pub cache_dir: PathBuf,
    /// `$XDG_STATE_HOME/mico/` — logs and hosted plugin state.
    pub state_dir: PathBuf,
    /// `$XDG_RUNTIME_DIR/mico/` — socket and lock (mode 0700).
    pub runtime_dir: PathBuf,
}

fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

fn home() -> PathBuf {
    env_dir("HOME").unwrap_or_else(|| PathBuf::from("/tmp"))
}

impl Paths {
    /// Resolves locations from the XDG environment variables.
    pub fn from_env() -> Self {
        if let Some(root) = env_dir("MICO_HOME") {
            return Self {
                config_file: root.join("config.toml"),
                routing_file: root.join("routing.toml"),
                desktop_file: root.join("desktop.toml"),
                library_file: root.join("library.toml"),
                clips_dir: root.join("clips"),
                plugins_dir: root.join("plugins"),
                cache_dir: root.join("cache"),
                state_dir: root.join("state"),
                runtime_dir: root.join("run"),
            };
        }
        let h = home();
        let config = env_dir("XDG_CONFIG_HOME").unwrap_or_else(|| h.join(".config"));
        let data = env_dir("XDG_DATA_HOME").unwrap_or_else(|| h.join(".local/share"));
        let cache = env_dir("XDG_CACHE_HOME").unwrap_or_else(|| h.join(".cache"));
        let state = env_dir("XDG_STATE_HOME").unwrap_or_else(|| h.join(".local/state"));
        let runtime = env_dir("XDG_RUNTIME_DIR").unwrap_or_else(|| {
            // SAFETY: getuid has no preconditions.
            #[allow(unsafe_code)]
            let uid = unsafe { libc::getuid() };
            PathBuf::from(format!("/run/user/{uid}"))
        });
        Self::under(&config, &data, &cache, &state, &runtime)
    }

    /// Builds paths below explicit base directories (used by tests).
    pub fn under(config: &Path, data: &Path, cache: &Path, state: &Path, runtime: &Path) -> Self {
        Self {
            config_file: config.join("mico").join("config.toml"),
            routing_file: config.join("mico").join("routing.toml"),
            desktop_file: config.join("mico").join("desktop.toml"),
            library_file: data.join("mico").join("library.toml"),
            clips_dir: data.join("mico").join("clips"),
            plugins_dir: data.join("mico").join("plugins"),
            cache_dir: cache.join("mico").join("pcm"),
            state_dir: state.join("mico"),
            runtime_dir: runtime.join("mico"),
        }
    }

    /// Everything below one directory (handy for tests and portable setups).
    pub fn rooted(root: &Path) -> Self {
        Self::under(
            &root.join("config"),
            &root.join("data"),
            &root.join("cache"),
            &root.join("state"),
            &root.join("runtime"),
        )
    }

    pub fn socket(&self) -> PathBuf {
        self.runtime_dir.join("micod.sock")
    }

    /// The daemon's log (also collects the effects host and its plugins).
    pub fn log_file(&self) -> PathBuf {
        self.state_dir.join("micod.log")
    }

    pub fn lock_file(&self) -> PathBuf {
        self.runtime_dir.join("micod.lock")
    }

    /// Resolves a library `file` entry against the clips directory.
    pub fn clip_file(&self, file: &str) -> PathBuf {
        let p = Path::new(file);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.clips_dir.join(p)
        }
    }

    /// Creates the runtime directory with mode 0700.
    pub fn ensure_runtime_dir(&self) -> std::io::Result<()> {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.runtime_dir)?;
        std::fs::set_permissions(&self.runtime_dir, std::fs::Permissions::from_mode(0o700))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rooted_layout() {
        let p = Paths::rooted(Path::new("/r"));
        assert_eq!(p.config_file, Path::new("/r/config/mico/config.toml"));
        assert_eq!(p.socket(), Path::new("/r/runtime/mico/micod.sock"));
        assert_eq!(p.clip_file("a.wav"), Path::new("/r/data/mico/clips/a.wav"));
        assert_eq!(p.clip_file("/abs/b.wav"), Path::new("/abs/b.wav"));
    }

    #[test]
    fn runtime_dir_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let p = Paths::rooted(d.path());
        p.ensure_runtime_dir().unwrap();
        let mode = std::fs::metadata(&p.runtime_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
    }
}
