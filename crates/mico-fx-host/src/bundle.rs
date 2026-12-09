//! Where plugins live on each platform, and the binary inside a plugin bundle.
//!
//! Pure path logic, kept apart from loading so both platforms' rules are tested on any of them.
//!
//! | | Linux | macOS | Windows |
//! |---|---|---|---|
//! | CLAP | `.clap` file | `.clap` bundle, binary in `Contents/MacOS` | `.clap` file |
//! | VST3 | bundle, `Contents/<arch>-linux/<name>.so` | bundle, binary in `Contents/MacOS` | bundle, `Contents/<arch>-win/<name>.vst3`, or a `.vst3` file |
//! | LV2 | bundle (lilv loads it) | the same (Mico.app ships its own lilv) | the same (Mico ships `lilv-0.dll`) |
//! | LADSPA | `.so` file | the same, or `.dylib` | `.dll` file |

use std::path::{Path, PathBuf};

use mico_ipc::PluginFormat;

/// The platforms Mico knows plugin conventions for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Linux,
    MacOs,
    Windows,
}

impl Os {
    /// The platform this host runs on (Linux rules for other Unix systems).
    pub const fn current() -> Os {
        if cfg!(target_os = "macos") {
            Os::MacOs
        } else if cfg!(windows) {
            Os::Windows
        } else {
            Os::Linux
        }
    }
}

/// The folder name each format uses under the plugin roots.
fn format_folder(os: Os, format: PluginFormat) -> &'static str {
    match (os, format) {
        (Os::MacOs | Os::Windows, PluginFormat::Clap) => "CLAP",
        (Os::MacOs | Os::Windows, PluginFormat::Vst3) => "VST3",
        (Os::MacOs | Os::Windows, PluginFormat::Lv2) => "LV2",
        (Os::MacOs | Os::Windows, PluginFormat::Ladspa) => "LADSPA",
        (Os::Linux, PluginFormat::Clap) => "clap",
        (Os::Linux, PluginFormat::Vst3) => "vst3",
        (Os::Linux, PluginFormat::Lv2) => "lv2",
        (Os::Linux, PluginFormat::Ladspa) => "ladspa",
    }
}

/// `C:\Program Files\Common Files`, where Windows installers put shared plugins.
pub const WINDOWS_COMMON_FILES: &str = r"C:\Program Files\Common Files";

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
        Os::Windows => {
            if let Some(h) = home {
                // per-user installs: `%APPDATA%\LV2` for LV2, `%LOCALAPPDATA%\Programs\Common`
                // for the others
                dirs.push(match format {
                    PluginFormat::Lv2 => h.join("AppData").join("Roaming").join(name),
                    _ => h
                        .join("AppData")
                        .join("Local")
                        .join("Programs")
                        .join("Common")
                        .join(name),
                });
            }
            dirs.push(Path::new(WINDOWS_COMMON_FILES).join(name));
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
        PluginFormat::Ladspa => {
            path.is_file()
                && match os {
                    Os::Windows => ext("dll"),
                    _ => ext("so") || os == Os::MacOs && ext("dylib"),
                }
        }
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
        Os::Windows => {
            let mut name = stem.to_os_string();
            name.push(".vst3");
            let contents = path.join("Contents");
            if cfg!(target_arch = "aarch64") {
                let hybrid = contents.join("arm64x-win").join(&name);
                if hybrid.is_file() {
                    return Ok(hybrid);
                }
                contents.join("arm64-win").join(name)
            } else {
                contents.join("x86_64-win").join(name)
            }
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
        // installed next to the host
        Os::Windows => Some(exe.parent()?.join("lilv-0.dll")),
        Os::Linux => None,
    }
}

/// Library names to try for lilv, most specific first.
pub fn lilv_names(os: Os) -> &'static [&'static str] {
    match os {
        Os::Linux => &["liblilv-0.so.0"],
        Os::Windows => &["lilv-0.dll"],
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
    fn windows_folders_are_per_user_then_common_files() {
        let home = Path::new("/C/Users/me");
        assert_eq!(
            default_dirs(Os::Windows, PluginFormat::Vst3, Some(home)),
            [
                PathBuf::from("/C/Users/me/AppData/Local/Programs/Common/VST3"),
                Path::new(WINDOWS_COMMON_FILES).join("VST3"),
            ]
        );
        assert_eq!(
            default_dirs(Os::Windows, PluginFormat::Lv2, Some(home))[0],
            PathBuf::from("/C/Users/me/AppData/Roaming/LV2")
        );
        assert_eq!(
            default_dirs(Os::Windows, PluginFormat::Clap, None),
            [Path::new(WINDOWS_COMMON_FILES).join("CLAP")]
        );
    }

    #[test]
    fn windows_vst3_bundles_keep_their_binary_in_the_native_directory() {
        let d = tempfile::tempdir().unwrap();
        let bundle = d.path().join("Surge XT.vst3");
        let folder = if cfg!(target_arch = "aarch64") {
            "arm64-win"
        } else {
            "x86_64-win"
        };
        let binary = bundle.join("Contents").join(folder).join("Surge XT.vst3");
        touch(&binary);
        assert_eq!(
            binary_path(Os::Windows, PluginFormat::Vst3, &bundle).unwrap(),
            binary
        );
        if cfg!(target_arch = "aarch64") {
            let hybrid = bundle.join("Contents/arm64x-win/Surge XT.vst3");
            touch(&hybrid);
            assert_eq!(
                binary_path(Os::Windows, PluginFormat::Vst3, &bundle).unwrap(),
                hybrid
            );
        }
        let lib = d.path().join("plate.dll");
        touch(&lib);
        assert!(is_candidate(Os::Windows, PluginFormat::Ladspa, &lib));
        assert!(!is_candidate(Os::Linux, PluginFormat::Ladspa, &lib));
        let exe = Path::new("/C/Program Files/Mico/mico-fx-host.exe");
        assert_eq!(
            bundled_lilv(Os::Windows, exe).unwrap(),
            Path::new("/C/Program Files/Mico/lilv-0.dll")
        );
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
        let shown = broken.join("Contents/MacOS").join("Broken");
        assert!(err.contains(&shown.display().to_string()), "{err}");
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
