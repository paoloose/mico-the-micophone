//! Install only artifacts pinned in this Mico release's reviewed catalog.
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use mico_ipc::fx::PluginDownload;

pub fn get(root: &Path, id: &str) -> Result<PathBuf> {
    let picks = mico_fx::picks::bundled();
    let pick = picks
        .plugins
        .iter()
        .find(|pick| pick.id == id)
        .with_context(|| format!("unknown pick '{id}'; run mico plugin catalog"))?;
    if pick.bundled {
        bail!("{} ships with Mico; add it in the effect picker", pick.name);
    }
    let d = pick.download().with_context(|| {
        format!(
            "{} has no reviewed download for this computer; get it from {}",
            pick.name, pick.sources[0].url
        )
    })?;

    let temp = tempfile::tempdir()?;
    let archive = temp.path().join("download.zip");
    let status = Command::new("curl")
        .args([
            "--disable",
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "15",
            "--max-time",
            "120",
            "--max-filesize",
            "67108864",
            "--output",
        ])
        .arg(&archive)
        .arg("--")
        .arg(&d.url)
        .status()
        .context("run curl to download the plugin")?;
    ensure!(status.success(), "download of {} failed ({status})", d.url);
    install_verified(root, temp.path(), &archive, d)
}

fn install_verified(
    root: &Path,
    staging: &Path,
    archive: &Path,
    d: &PluginDownload,
) -> Result<PathBuf> {
    // macOS has no sha256sum; its shasum prints the same line; Windows has certutil, which
    // prints the hash on the line after a heading
    if cfg!(windows) {
        let out = Command::new("certutil")
            .arg("-hashfile")
            .arg(archive)
            .arg("SHA256")
            .output()
            .context("run certutil to verify the plugin")?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        let hash: String = stdout
            .lines()
            .nth(1)
            .unwrap_or_default()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        ensure!(
            out.status.success() && hash.eq_ignore_ascii_case(&d.sha256),
            "plugin archive SHA-256 mismatch"
        );
        return unpack(root, staging, archive, d);
    }
    let mut hasher = if cfg!(target_os = "macos") {
        let mut c = Command::new("shasum");
        c.args(["-a", "256"]);
        c
    } else {
        Command::new("sha256sum")
    };
    let hash = hasher
        .stdin(File::open(archive)?)
        .output()
        .context("run sha256sum (shasum on macOS) to verify the plugin")?;
    let stdout = std::str::from_utf8(&hash.stdout)?;
    ensure!(
        hash.status.success()
            && stdout
                .split_whitespace()
                .next()
                .is_some_and(|hash| hash.eq_ignore_ascii_case(&d.sha256)),
        "plugin archive SHA-256 mismatch"
    );
    unpack(root, staging, archive, d)
}

/// Extracts the verified artifact and installs it.
fn unpack(root: &Path, staging: &Path, archive: &Path, d: &PluginDownload) -> Result<PathBuf> {
    let name = Path::new(&d.path)
        .file_name()
        .context("empty artifact path")?;
    let artifact = staging.join(name);
    if d.files.is_empty() {
        extract(archive, &d.path, &artifact)?;
    } else {
        for member in &d.files {
            let dest = artifact.join(member);
            fs::create_dir_all(dest.parent().context("missing bundle parent")?)?;
            extract(archive, &format!("{}/{member}", d.path), &dest)?;
        }
    }
    Ok(mico_config::plugins::install(root, &artifact)?)
}

fn extract(archive: &Path, member: &str, destination: &Path) -> Result<()> {
    // Stream one explicit member to a new regular file. The archiver never creates paths.
    // Windows' tar (bsdtar) reads zip archives.
    if cfg!(windows) {
        let status = Command::new("tar")
            .arg("-xOf")
            .arg(archive)
            .arg(member)
            .stdout(File::create_new(destination)?)
            .status()
            .context("run tar to read the plugin archive")?;
        ensure!(status.success(), "could not extract {member} ({status})");
        return Ok(());
    }
    let status = Command::new("unzip")
        .env_remove("UNZIP")
        .env_remove("UNZIPOPT")
        .arg("-p")
        .arg(archive)
        .arg(member)
        .stdout(File::create_new(destination)?)
        .status()
        .context("run unzip to read the plugin archive")?;
    ensure!(status.success(), "could not extract {member} ({status})");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_changed_archives_before_writing_to_the_profile() {
        let tmp = tempfile::tempdir().unwrap();
        let archive = tmp.path().join("archive");
        fs::write(&archive, b"changed archive").unwrap();
        let picks = mico_fx::picks::bundled();
        let download = picks
            .plugins
            .iter()
            .find_map(|p| p.downloads.first())
            .unwrap();
        let root = tmp.path().join("profile");
        let error = install_verified(&root, tmp.path(), &archive, download).unwrap_err();
        assert!(error.to_string().contains("SHA-256 mismatch"));
        assert!(!root.exists());
    }
}
