//! Rules every registry entry follows. A published index is checked again by each client.

use std::collections::HashSet;
use std::path::Path;

use mico_bridge::split_reference;
use mico_ipc::fx::{Archive, PluginDownload, PluginPick, https_url};

use crate::{CATEGORIES, Error, Kind, Manifest};

fn err<T>(message: String) -> Result<T, Error> {
    Err(Error(message))
}

/// Rules about where a manifest's binaries come from.
pub(crate) fn manifest(m: &Manifest) -> Result<(), Error> {
    let id = &m.id;
    if !CATEGORIES.contains(&m.category.as_str()) {
        return err(format!(
            "{id}: unknown category '{}' (one of {})",
            m.category,
            CATEGORIES.join(", ")
        ));
    }
    if m.license.trim().is_empty() || https_url(&m.homepage).is_none() {
        return err(format!("{id}: needs a license and an https homepage"));
    }
    if m.tags.iter().any(|t| !valid_id(t)) {
        return err(format!("{id}: tags are lowercase words joined by '-'"));
    }
    match m.source.kind {
        Kind::Crate => {
            if !m.artifacts.is_empty() {
                return err(format!("{id}: CI builds a crate plugin's artifacts"));
            }
            if m.source.crate_name.as_deref().is_none_or(str::is_empty) {
                return err(format!("{id}: a crate plugin names its Cargo package"));
            }
            for p in &m.source.platforms {
                if !PluginDownload::PLATFORMS.contains(&p.as_str()) {
                    return err(format!("{id}: unknown platform '{p}'"));
                }
            }
            if !m.bundled && m.source.platforms.is_empty() {
                return err(format!("{id}: list the platforms CI builds it for"));
            }
        }
        Kind::Mirror => {
            if m.bundled || m.artifacts.is_empty() {
                return err(format!(
                    "{id}: a mirror lists its artifacts and is not bundled"
                ));
            }
        }
        Kind::External => {
            if m.bundled || !m.artifacts.is_empty() || m.links.is_empty() {
                return err(format!(
                    "{id}: an external plugin has links and no artifacts"
                ));
            }
        }
    }
    if m.source.kind != Kind::Crate
        && (m.source.crate_name.is_some() || !m.source.platforms.is_empty())
    {
        return err(format!(
            "{id}: only crate plugins name a crate or platforms"
        ));
    }
    let prefix = format!("{id}-{}-", m.version);
    for a in &m.artifacts {
        // Versioned names keep every published URL pointing at the same bytes.
        if !a.asset.starts_with(&prefix)
            || !a.asset.contains(&a.platform)
            || !safe_member(&a.asset)
            || a.asset.contains('/')
        {
            return err(format!(
                "{id}: asset '{}' must be named {prefix}<platform>…",
                a.asset
            ));
        }
        if https_url(&a.upstream).is_none() {
            return err(format!(
                "{id}: upstream '{}' is not an https URL",
                a.upstream
            ));
        }
    }
    Ok(())
}

/// Rules for the entries clients act on.
pub(crate) fn picks(picks: &[PluginPick]) -> Result<(), Error> {
    let mut references = HashSet::new();
    let mut pick_ids = HashSet::new();
    for pick in picks {
        if !valid_id(&pick.id) || !pick_ids.insert(&pick.id) {
            return err(format!("invalid or duplicate plugin id '{}'", pick.id));
        }
        let mut platforms = HashSet::new();
        for download in &pick.downloads {
            if !platforms.insert(&download.platform) {
                return err(format!(
                    "two {} downloads for {}",
                    download.platform, pick.id
                ));
            }
            download_ok(pick, download)?;
        }
        if split_reference(&pick.reference).is_none()
            || pick.reference.chars().any(char::is_whitespace)
        {
            return err(format!("invalid plugin reference '{}'", pick.reference));
        }
        if !references.insert(&pick.reference) {
            return err(format!("duplicate plugin reference '{}'", pick.reference));
        }
        if [
            &pick.name,
            &pick.publisher,
            &pick.description,
            &pick.tested_version,
        ]
        .iter()
        .any(|s| s.trim().is_empty())
        {
            return err(format!("missing metadata for {}", pick.reference));
        }
        if !pick.bundled && pick.sources.is_empty() {
            return err(format!("missing install source for {}", pick.reference));
        }
        for source in &pick.sources {
            if source.label.trim().is_empty()
                || source.https_url().is_none()
                || source
                    .command
                    .as_ref()
                    .is_some_and(|c| c.trim().is_empty() || c.contains('\n'))
            {
                return err(format!("invalid install source for {}", pick.reference));
            }
        }
        let mut ids = HashSet::new();
        for preset in &pick.presets {
            if !valid_id(&preset.id)
                || !ids.insert(&preset.id)
                || preset.name.trim().is_empty()
                || preset.values.is_empty()
                || preset
                    .values
                    .iter()
                    .any(|(key, value)| key.trim().is_empty() || !value.is_finite())
            {
                return err(format!(
                    "invalid preset '{}' for {}",
                    preset.id, pick.reference
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn valid_id(id: &str) -> bool {
    id.starts_with(|c: char| c.is_ascii_lowercase())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Paths double as literal archive member names: no traversal, option prefixes or globs.
pub fn safe_member(path: &str) -> bool {
    path.split('/').all(|part| {
        part.starts_with(|c: char| c.is_ascii_alphanumeric())
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b))
    })
}

fn download_ok(pick: &PluginPick, d: &PluginDownload) -> Result<(), Error> {
    let ext = Path::new(&d.path).extension().and_then(|s| s.to_str());
    let macos = d.platform == "macos";
    let windows = d.platform.starts_with("windows-");
    let layout_ok = match (pick.reference.split(':').next(), ext) {
        (Some("clap"), Some("clap")) => d.files.is_empty(),
        (Some("ladspa"), Some("so")) => !macos && !windows && d.files.is_empty(),
        (Some("ladspa"), Some("dll")) => windows && d.files.is_empty(),
        (Some("ladspa"), Some("dylib")) => macos && d.files.is_empty(),
        (Some("lv2"), Some("lv2")) => {
            let mut names = HashSet::new();
            d.archive != Archive::None
                && d.files.iter().any(|s| s == "manifest.ttl")
                && d.files.iter().all(|s| safe_member(s) && names.insert(s))
        }
        (Some("vst3"), Some("vst3")) => d.archive != Archive::None,
        _ => false,
    };
    // A bare file is installed under its own name: the path is just that name.
    let bare_ok = d.archive != Archive::None || !d.path.contains('/');
    if pick.bundled
        || !PluginDownload::PLATFORMS.contains(&d.platform.as_str())
        || https_url(&d.url).is_none()
        || d.upstream
            .as_deref()
            .is_some_and(|u| https_url(u).is_none())
        || d.sha256.len() != 64
        || !d.sha256.bytes().all(|b| b.is_ascii_hexdigit())
        || !safe_member(&d.path)
        || !layout_ok
        || !bare_ok
    {
        return err(format!("invalid {} download for {}", d.platform, pick.id));
    }
    Ok(())
}
