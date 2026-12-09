//! Local plugin files. The manager copies only explicitly supplied artifacts.

#[cfg(unix)]
use std::ffi::CString;
use std::ffi::OsStr;
use std::fs;
use std::io;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn bundle(name: &OsStr) -> io::Result<bool> {
    match Path::new(name).extension().and_then(OsStr::to_str) {
        // .dylib: LADSPA on macOS
        Some("clap" | "so" | "dylib") => Ok(false),
        // .dll: LADSPA on Windows
        Some("dll") if cfg!(windows) => Ok(false),
        Some("lv2") => Ok(true),
        _ => Err(invalid(
            "expected a .clap file, .so or .dylib file, or .lv2 bundle",
        )),
    }
}

fn copy(source: &Path, destination: &Path) -> io::Result<()> {
    let ty = source.symlink_metadata()?.file_type();
    if ty.is_file() {
        fs::copy(source, destination)?;
    } else if ty.is_dir() {
        fs::create_dir(destination)?;
        for entry in source.read_dir()? {
            let entry = entry?;
            copy(&entry.path(), &destination.join(entry.file_name()))?;
        }
    } else {
        return Err(invalid(
            "plugin artifacts must contain regular files and directories",
        ));
    }
    Ok(())
}

/// Complete directory-entry changes are visible to the running daemon.
pub fn revision(root: &Path) -> Option<SystemTime> {
    root.metadata().ok()?.modified().ok()
}

pub fn artifacts(root: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match root.read_dir() {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry?;
        if let Ok(is_bundle) = bundle(&entry.file_name()) {
            let ty = entry.file_type()?;
            if (is_bundle && ty.is_dir()) || (!is_bundle && ty.is_file()) {
                paths.push(entry.path());
            }
        }
    }
    paths.sort();
    Ok(paths)
}

fn stage(root: &Path) -> io::Result<tempfile::TempDir> {
    let parent = root
        .parent()
        .ok_or_else(|| invalid("invalid plugin directory"))?;
    tempfile::Builder::new()
        .prefix(".mico-plugin-")
        .tempdir_in(parent)
}

pub fn install(root: &Path, source: &Path) -> io::Result<PathBuf> {
    let name = source
        .file_name()
        .ok_or_else(|| invalid("missing artifact name"))?;
    let ty = source.symlink_metadata()?.file_type();
    let is_bundle = bundle(name)?;
    if (is_bundle && (!ty.is_dir() || !source.join("manifest.ttl").is_file()))
        || (!is_bundle && !ty.is_file())
    {
        return Err(invalid(
            "expected a regular plugin file or an LV2 bundle with manifest.ttl",
        ));
    }
    fs::create_dir_all(root)?;
    let staging = stage(root)?;
    let complete = staging.path().join(name);
    copy(source, &complete)?;
    let destination = root.join(name);
    #[cfg(windows)]
    {
        // Windows cannot exchange two names: the old bundle moves aside first, so for a moment
        // neither is installed (a scan then simply does not list it).
        if is_bundle && destination.exists() {
            let aside = stage(root)?;
            fs::rename(&destination, aside.path().join(name))?;
        }
        fs::rename(&complete, &destination)?;
    }
    #[cfg(unix)]
    match fs::rename(&complete, &destination) {
        Err(err)
            if is_bundle && matches!(err.raw_os_error(), Some(libc::ENOTEMPTY | libc::EEXIST)) =>
        {
            let complete = CString::new(complete.as_os_str().as_bytes())?;
            let destination = CString::new(destination.as_os_str().as_bytes())?;
            // SAFETY: both paths are valid C strings. Exchange keeps a complete bundle visible.
            #[cfg(target_os = "linux")]
            let result = unsafe {
                libc::renameat2(
                    libc::AT_FDCWD,
                    complete.as_ptr(),
                    libc::AT_FDCWD,
                    destination.as_ptr(),
                    libc::RENAME_EXCHANGE,
                )
            };
            // SAFETY: as above.
            #[cfg(target_os = "macos")]
            let result = unsafe {
                libc::renamex_np(complete.as_ptr(), destination.as_ptr(), libc::RENAME_SWAP)
            };
            if result != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        result => result?,
    }
    Ok(destination)
}

pub fn remove(root: &Path, name: &OsStr) -> io::Result<()> {
    if Path::new(name).file_name() != Some(name) {
        return Err(invalid("use the installed artifact's filename"));
    }
    bundle(name)?;
    let staging = stage(root)?;
    fs::rename(root.join(name), staging.path().join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installs_replaces_and_removes_complete_artifacts() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("plugins");
        let source = dir.path().join("filter.lv2");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("manifest.ttl"), "old").unwrap();
        let installed = install(&root, &source).unwrap();
        fs::write(source.join("manifest.ttl"), "new").unwrap();
        install(&root, &source).unwrap();
        assert_eq!(
            fs::read_to_string(installed.join("manifest.ttl")).unwrap(),
            "new"
        );
        assert_eq!(artifacts(&root).unwrap(), std::slice::from_ref(&installed));
        assert!(remove(&root, OsStr::new("../filter.lv2")).is_err());
        remove(&root, installed.file_name().unwrap()).unwrap();
        assert!(artifacts(&root).unwrap().is_empty());
    }
}
