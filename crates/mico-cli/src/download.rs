//! Install only artifacts pinned in this Mico release's reviewed catalog.
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use mico_ipc::fx::PluginDownload;

pub fn get(root: &Path, id: &str) -> Result<PathBuf> {
    let pick = mico_fx::picks::bundled()
        .picks
        .iter()
        .find(|pick| pick.id == id)
        .with_context(|| format!("unknown pick '{id}'; run mico plugin catalog"))?;
    if pick.bundled {
        bail!("{} ships with Mico; add it in the effect picker", pick.name);
    }
    let d = pick.download.as_ref().with_context(|| {
        format!(
            "{} uses its upstream package: {}",
            pick.name, pick.sources[0].url
        )
    })?;
    ensure!(
        cfg!(all(target_os = "linux", target_arch = "x86_64")),
        "this download requires x86-64 Linux"
    );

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
    let hash = Command::new("sha256sum")
        .stdin(File::open(archive)?)
        .output()
        .context("run sha256sum to verify the plugin")?;
    let stdout = std::str::from_utf8(&hash.stdout)?;
    ensure!(
        hash.status.success()
            && stdout
                .split_whitespace()
                .next()
                .is_some_and(|hash| hash.eq_ignore_ascii_case(&d.sha256)),
        "plugin archive SHA-256 mismatch"
    );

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
        let download = mico_fx::picks::bundled()
            .picks
            .iter()
            .find_map(|p| p.download.as_ref())
            .unwrap();
        let root = tmp.path().join("profile");
        let error = install_verified(&root, tmp.path(), &archive, download).unwrap_err();
        assert!(error.to_string().contains("SHA-256 mismatch"));
        assert!(!root.exists());
    }
}
