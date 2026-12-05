//! Reviewed metadata for effects that Mico can recommend.

use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

use mico_bridge::split_reference;
use mico_ipc::{ParamKind, PluginInfo, PluginPick};
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Picks {
    pub version: u32,
    pub picks: Vec<PluginPick>,
}

static BUNDLED: LazyLock<Picks> = LazyLock::new(|| {
    Picks::parse(include_str!("../../../plugins/picks.toml")).expect("valid bundled Mico Picks")
});

pub fn bundled() -> &'static Picks {
    &BUNDLED
}

impl Picks {
    pub fn parse(source: &str) -> Result<Self, String> {
        let catalog: Self = toml::from_str(source).map_err(|e| e.to_string())?;
        if catalog.version != 1 {
            return Err(format!("unsupported catalog version {}", catalog.version));
        }
        let mut references = HashSet::new();
        for pick in &catalog.picks {
            if split_reference(&pick.reference).is_none()
                || pick.reference.chars().any(char::is_whitespace)
            {
                return Err(format!("invalid plugin reference '{}'", pick.reference));
            }
            if !references.insert(&pick.reference) {
                return Err(format!("duplicate plugin reference '{}'", pick.reference));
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
                return Err(format!("missing metadata for {}", pick.reference));
            }
            if !pick.bundled && pick.sources.is_empty() {
                return Err(format!("missing install source for {}", pick.reference));
            }
            for source in &pick.sources {
                if source.label.trim().is_empty() || source.https_url().is_none() {
                    return Err(format!("invalid install source for {}", pick.reference));
                }
            }
            let mut ids = HashSet::new();
            for preset in &pick.presets {
                if preset.id.is_empty()
                    || !preset
                        .id
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                    || !ids.insert(&preset.id)
                    || preset.name.trim().is_empty()
                    || preset.values.is_empty()
                    || preset
                        .values
                        .iter()
                        .any(|(key, value)| key.trim().is_empty() || !value.is_finite())
                {
                    return Err(format!(
                        "invalid preset '{}' for {}",
                        preset.id, pick.reference
                    ));
                }
            }
        }
        Ok(catalog)
    }

    /// Resolve a preset's stable control keys against the locally scanned plugin.
    pub(crate) fn preset_values(
        &self,
        plugin: &PluginInfo,
        id: &str,
    ) -> Result<BTreeMap<String, f32>, String> {
        let preset = self
            .picks
            .iter()
            .find(|pick| pick.reference == plugin.reference)
            .and_then(|pick| pick.presets.iter().find(|preset| preset.id == id))
            .ok_or_else(|| format!("{} has no Mico Picks preset '{id}'", plugin.name))?;
        for (key, &value) in &preset.values {
            let compatible = plugin.param(key).is_some_and(|param| {
                (param.min..=param.max).contains(&value)
                    && match param.kind {
                        ParamKind::Float => true,
                        ParamKind::Int | ParamKind::Enum => value.fract() == 0.0,
                        ParamKind::Toggle => value == 0.0 || value == 1.0,
                    }
            });
            if !compatible {
                return Err(format!(
                    "preset '{id}' is incompatible with {}: control '{key}' cannot use {value}",
                    plugin.name
                ));
            }
        }
        Ok(preset.values.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = include_str!("../../../plugins/picks.toml");

    #[test]
    fn rejects_invalid_metadata() {
        assert!(Picks::parse(SOURCE).is_ok());
        for (from, to) in [
            ("version = 1", "version = 2"),
            ("1.0 }", "nan }"),
            ("https://packages.debian.org", "file:///tmp"),
            (
                "https://packages.debian.org",
                "https://someone@packages.debian.org",
            ),
            ("clap:in.lsp-plug.compressor_mono", "ladspa:9354877"),
        ] {
            assert!(Picks::parse(&SOURCE.replacen(from, to, 1)).is_err(), "{to}");
        }
    }

    #[test]
    fn stale_preset_cannot_insert_an_effect() {
        let pick = &bundled().picks[0];
        let mut fx = crate::Fx::new("unused-host".into(), None).unwrap();
        fx.set_catalog(mico_bridge::Catalog {
            plugins: vec![PluginInfo {
                reference: pick.reference.clone(),
                format: mico_ipc::PluginFormat::Clap,
                name: pick.name.clone(),
                vendor: pick.publisher.clone(),
                path: String::new(),
                audio_inputs: 1,
                audio_outputs: 1,
                params: vec![],
                meters: vec![],
                unsupported: None,
            }],
            ..Default::default()
        });
        let error = fx
            .add_with_preset(&pick.reference, Some("automatic"))
            .unwrap_err();
        assert!(error.contains("incompatible"), "{error}");
        assert!(fx.specs().is_empty());
    }
}
