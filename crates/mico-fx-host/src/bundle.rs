//! Where plugins live on each platform, and the binary inside a plugin bundle.
//!
//! Pure path logic, kept apart from loading so both platforms' rules are tested on any of them.
//!
//! | | Linux | macOS |
//! |---|---|---|
//! | CLAP | `.clap` file | `.clap` bundle, binary in `Contents/MacOS` |
//! | VST3 | bundle, `Contents/<arch>-linux/<name>.so` | bundle, binary in `Contents/MacOS` |
//! | LV2 | bundle (lilv loads it) | the same (Mico.app ships its own lilv) |
//! | LADSPA | `.so` file | the same |

use std::path::{Path, PathBuf};

use mico_ipc::PluginFormat;

/// The platforms Mico knows plugin conventions for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Linux,
    MacOs,
}

impl Os {
    /// The platform this host runs on (Linux rules for other Unix systems).
    pub const fn current() -> Os {
        if cfg!(target_os = "macos") {
            Os::MacOs
        } else {
            Os::Linux
        }
    }
}

/// The folder name each format uses under the plugin roots.
fn format_folder(os: Os, format: PluginFormat) -> &'static str {
    match (os, format) {
        (Os::MacOs, PluginFormat::Clap) => "CLAP",
        (Os::MacOs, PluginFormat::Vst3) => "VST3",
        (Os::MacOs, PluginFormat::Lv2) => "LV2",
        (Os::MacOs, PluginFormat::Ladspa) => "LADSPA",
        (Os::Linux, PluginFormat::Clap) => "clap",
        (Os::Linux, PluginFormat::Vst3) => "vst3",
        (Os::Linux, PluginFormat::Lv2) => "lv2",
        (Os::Linux, PluginFormat::Ladspa) => "ladspa",
    }
}

/// The standard folders for `format`, the user's first. Environment variables
/// (`CLAP_PATH`, `LV2_PATH`, …) and Mico's own folders are added by the caller.
pub fn default_dirs(os: Os, format: PluginFormat, home: Option<&Path>) -> Vec<PathBuf> {
    let name = format_folder(os, format);
    let mut dirs = Vec::new();
    match os {
        Os::MacOs => {
            if let Some(h) = home {
                dirs.push(h.join("Library/Audio/Plug-Ins").join(name));
            }
            dirs.push(Path::new("/Library/Audio/Plug-Ins").join(name));
        }
        Os::Linux => {
            if let Some(h) = home {
                dirs.push(h.join(format!(".{name}")));
            }
            let roots: &[&str] = match format {
                PluginFormat::Lv2 => &["/usr/local/lib", "/usr/lib", "/usr/lib64"],
                _ => &["/usr/lib", "/usr/local/lib", "/usr/lib64"],
            };
            dirs.extend(roots.iter().map(|r| Path::new(r).join(name)));
            if matches!(format, PluginFormat::Lv2 | PluginFormat::Ladspa) {
                dirs.push(Path::new("/usr/lib/x86_64-linux-gnu").join(name));
            }
        }
    }
    dirs
}

/// Whether `path` is something to scan as one `format` plugin: a CLAP file (Linux) or bundle
/// (macOS), a VST3 bundle (or single-file module), a LADSPA library.
pub fn is_candidate(os: Os, format: PluginFormat, path: &Path) -> bool {
    let ext = |e: &str| path.extension().is_some_and(|x| x == e);
    match format {
        PluginFormat::Clap => ext("clap") && (path.is_file() || os == Os::MacOs && path.is_dir()),
        PluginFormat::Vst3 => ext("vst3"),
        PluginFormat::Ladspa => path.is_file() && (ext("so") || os == Os::MacOs && ext("dylib")),
        PluginFormat::Lv2 => ext("lv2") && path.is_dir(),
    }
}

/// The executable a macOS bundle names in `Contents/Info.plist` (`CFBundleExecutable`), read
/// from the XML form. Binary property lists are not parsed: the bundle's own name is used then.
fn plist_executable(bundle: &Path) -> Option<String> {
    let text = std::fs::read_to_string(bundle.join("Contents/Info.plist")).ok()?;
    let after = &text[text.find("<key>CFBundleExecutable</key>")? + 29..];
    let start = after.find("<string>")? + 8;
    let end = after[start..].find("</string>")? + start;
    let name = after[start..end].trim();
    (!name.is_empty() && !name.contains('/')).then(|| name.to_string())
}

/// The library to load for a CLAP or VST3 plugin at `path`: the path itself for a single file,
/// otherwise the binary inside the bundle.
pub fn binary_path(os: Os, format: PluginFormat, path: &Path) -> Result<PathBuf, String> {
    if path.is_file() {
        return Ok(path.to_owned());
    }
    let stem = path
        .file_stem()
        .ok_or_else(|| format!("{} bundle has no name", format.label()))?;
    let binary = match os {
        Os::MacOs => {
            let exe = plist_executable(path).unwrap_or_else(|| stem.to_string_lossy().into());
            path.join("Contents/MacOS").join(exe)
        }
        Os::Linux => {
            let mut name = stem.to_os_string();
            name.push(".so");
            path.join("Contents")
                .join(format!("{}-linux", std::env::consts::ARCH))
                .join(name)
        }
    };
    if binary.is_file() {
        Ok(binary)
    } else {
        Err(format!(
            "missing native {} binary at {}",
            format.label(),
            binary.display()
        ))
    }
}

/// The lilv Mico.app ships (`Contents/Frameworks`), for a host binary `exe` in
/// `Contents/MacOS`. Tried before any other copy.
pub fn bundled_lilv(os: Os, exe: &Path) -> Option<PathBuf> {
    match os {
        Os::MacOs => Some(exe.parent()?.parent()?.join("Frameworks/liblilv-0.0.dylib")),
        Os::Linux => None,
    }
}

/// Library names to try for lilv, most specific first.
pub fn lilv_names(os: Os) -> &'static [&'static str] {
    match os {
        Os::Linux => &["liblilv-0.so.0"],
        // Homebrew (Apple silicon, then Intel), then whatever the loader finds
        Os::MacOs => &[
            "/opt/homebrew/lib/liblilv-0.0.dylib",
            "/usr/local/lib/liblilv-0.0.dylib",
            "liblilv-0.0.dylib",
            "liblilv-0.dylib",
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(p: &Path) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"").unwrap();
    }

    #[test]
    fn the_app_s_own_lilv_comes_from_its_frameworks() {
        let exe = Path::new("/Applications/Mico.app/Contents/MacOS/mico-fx-host");
        assert_eq!(
            bundled_lilv(Os::MacOs, exe).unwrap(),
            Path::new("/Applications/Mico.app/Contents/Frameworks/liblilv-0.0.dylib")
        );
        assert_eq!(bundled_lilv(Os::Linux, exe), None);
    }

    #[test]
    fn macos_folders_are_under_library() {
        let home = Path::new("/Users/me");
        assert_eq!(
            default_dirs(Os::MacOs, PluginFormat::Vst3, Some(home)),
            [
                PathBuf::from("/Users/me/Library/Audio/Plug-Ins/VST3"),
                PathBuf::from("/Library/Audio/Plug-Ins/VST3"),
            ]
        );
        assert_eq!(
            default_dirs(Os::MacOs, PluginFormat::Clap, None),
            [PathBuf::from("/Library/Audio/Plug-Ins/CLAP")]
        );
    }

    #[test]
    fn linux_folders_keep_their_order() {
        let home = Path::new("/home/me");
        assert_eq!(
            default_dirs(Os::Linux, PluginFormat::Clap, Some(home)),
            [
                "/home/me/.clap",
                "/usr/lib/clap",
                "/usr/local/lib/clap",
                "/usr/lib64/clap"
            ]
            .map(PathBuf::from)
        );
        assert_eq!(
            default_dirs(Os::Linux, PluginFormat::Lv2, None),
            [
                "/usr/local/lib/lv2",
                "/usr/lib/lv2",
                "/usr/lib64/lv2",
                "/usr/lib/x86_64-linux-gnu/lv2"
            ]
            .map(PathBuf::from)
        );
    }

    #[test]
    fn macos_bundles_name_their_binary() {
        let dir = tempfile::tempdir().unwrap();
        // the plist names an executable that differs from the bundle
        let vital = dir.path().join("Vital.vst3");
        touch(&vital.join("Contents/MacOS/VitalPlugin"));
        std::fs::write(
            vital.join("Contents/Info.plist"),
            "<?xml version=\"1.0\"?><plist><dict>\n\
             <key>CFBundleExecutable</key>\n\t<string>VitalPlugin</string>\n</dict></plist>",
        )
        .unwrap();
        assert_eq!(
            binary_path(Os::MacOs, PluginFormat::Vst3, &vital).unwrap(),
            vital.join("Contents/MacOS/VitalPlugin")
        );
        // no plist: the bundle's name
        let surge = dir.path().join("Surge XT.clap");
        touch(&surge.join("Contents/MacOS/Surge XT"));
        assert_eq!(
            binary_path(Os::MacOs, PluginFormat::Clap, &surge).unwrap(),
            surge.join("Contents/MacOS/Surge XT")
        );
        assert!(is_candidate(Os::MacOs, PluginFormat::Clap, &surge));
        assert!(!is_candidate(Os::Linux, PluginFormat::Clap, &surge));
        // a missing binary is reported with its path
        let broken = dir.path().join("Broken.vst3");
        std::fs::create_dir_all(broken.join("Contents")).unwrap();
        let err = binary_path(Os::MacOs, PluginFormat::Vst3, &broken).unwrap_err();
        assert!(err.contains("Contents/MacOS/Broken"), "{err}");
    }

    #[test]
    fn linux_vst3_binary_is_per_architecture() {
        let dir = tempfile::tempdir().unwrap();
        let b = dir.path().join("Thing.vst3");
        let so = b
            .join("Contents")
            .join(format!("{}-linux", std::env::consts::ARCH))
            .join("Thing.so");
        touch(&so);
        assert_eq!(binary_path(Os::Linux, PluginFormat::Vst3, &b).unwrap(), so);
        // a single-file plugin is its own binary
        let file = dir.path().join("one.clap");
        touch(&file);
        assert_eq!(
            binary_path(Os::MacOs, PluginFormat::Clap, &file).unwrap(),
            file
        );
        assert!(is_candidate(Os::Linux, PluginFormat::Clap, &file));
    }
}
