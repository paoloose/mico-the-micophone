//! Where Mico keeps its files: the XDG base directories on Linux; on macOS
//! `~/Library/Application Support`, `~/Library/Caches` and `$TMPDIR` unless XDG variables are
//! set.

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

fn uid() -> u32 {
    // SAFETY: getuid has no preconditions.
    #[allow(unsafe_code)]
    unsafe {
        libc::getuid()
    }
}

/// The base directories used when no XDG variable says otherwise.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Defaults {
    config: PathBuf,
    data: PathBuf,
    cache: PathBuf,
    state: PathBuf,
    runtime: PathBuf,
}

impl Defaults {
    fn for_os(macos: bool, home: &Path, tmpdir: Option<PathBuf>, uid: u32) -> Defaults {
        if macos {
            let support = home.join("Library/Application Support");
            Defaults {
                config: support.clone(),
                data: support.clone(),
                cache: home.join("Library/Caches"),
                state: support,
                // $TMPDIR is private to the user on macOS
                runtime: tmpdir.unwrap_or_else(|| PathBuf::from(format!("/tmp/mico-{uid}"))),
            }
        } else {
            Defaults {
                config: home.join(".config"),
                data: home.join(".local/share"),
                cache: home.join(".cache"),
                state: home.join(".local/state"),
                runtime: PathBuf::from(format!("/run/user/{uid}")),
            }
        }
    }
}

impl Paths {
    /// Resolves locations from the environment (see the module documentation).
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
        let base = |var: &str, default: PathBuf| env_dir(var).unwrap_or(default);
        let d = Defaults::for_os(cfg!(target_os = "macos"), &h, env_dir("TMPDIR"), uid());
        Self::under(
            &base("XDG_CONFIG_HOME", d.config),
            &base("XDG_DATA_HOME", d.data),
            &base("XDG_CACHE_HOME", d.cache),
            &base("XDG_STATE_HOME", d.state),
            &base("XDG_RUNTIME_DIR", d.runtime),
        )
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
    fn macos_keeps_files_in_library_and_the_socket_in_tmpdir() {
        let d = Defaults::for_os(
            true,
            Path::new("/Users/me"),
            Some("/var/folders/ab/xyz/T".into()),
            501,
        );
        let p = Paths::under(&d.config, &d.data, &d.cache, &d.state, &d.runtime);
        assert_eq!(
            p.config_file,
            Path::new("/Users/me/Library/Application Support/mico/config.toml")
        );
        assert_eq!(p.cache_dir, Path::new("/Users/me/Library/Caches/mico/pcm"));
        assert_eq!(
            p.socket(),
            Path::new("/var/folders/ab/xyz/T/mico/micod.sock")
        );
        // a Unix socket path must stay under 104 bytes on macOS
        assert!(p.socket().as_os_str().len() < 104);
        let no_tmp = Defaults::for_os(true, Path::new("/Users/me"), None, 501);
        assert_eq!(no_tmp.runtime, Path::new("/tmp/mico-501"));
        // Linux is unchanged
        let l = Defaults::for_os(false, Path::new("/home/me"), None, 1000);
        assert_eq!(l.config, Path::new("/home/me/.config"));
        assert_eq!(l.runtime, Path::new("/run/user/1000"));
    }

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
