//! Reviewed metadata for effects that Mico can recommend: the plugin registry
//! (`mico-registry`), as cached by `mico plugin` or bundled in this build.

use std::collections::BTreeMap;
use std::sync::Arc;

use mico_ipc::{ParamKind, PluginInfo};

pub use mico_registry::Index as Picks;

/// The registry compiled into this build.
pub fn bundled() -> Arc<Picks> {
    mico_registry::bundled()
}

/// The newest registry this process knows: the cached published index, or [`bundled`].
pub fn current() -> Arc<Picks> {
    mico_registry::current()
}

/// Lets [`current`] read the index `mico plugin` caches under Mico's cache directory.
pub fn set_cache_dir(cache_dir: std::path::PathBuf) {
    mico_registry::set_cache_dir(cache_dir);
}

/// Resolve a preset's stable control keys against the locally scanned plugin.
pub(crate) fn preset_values(
    picks: &Picks,
    plugin: &PluginInfo,
    id: &str,
) -> Result<BTreeMap<String, f32>, String> {
    let preset = picks
        .plugins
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_preset_cannot_insert_an_effect() {
        let picks = bundled();
        let pick = &picks.plugins[0];
        let mut fx = crate::Fx::new("unused-host".into(), None).unwrap();
        fx.set_catalog(mico_bridge::Catalog {
            plugins: vec![PluginInfo {
                reference: pick.reference.clone(),
                format: mico_ipc::PluginFormat::Clap,
                name: pick.name.clone(),
                vendor: pick.publisher.clone(),
                path: String::new(),
                note_input: false,
                native_editor: false,
                sidechain_inputs: 0,
                audio_inputs: 1,
                audio_outputs: 1,
                params: vec![],
                meters: vec![],
                unsupported: None,
            }],
            ..Default::default()
        });
        let error = fx.new_spec(&pick.reference, Some("automatic")).unwrap_err();
        assert!(error.contains("incompatible"), "{error}");
        assert!(fx.specs().is_empty());
    }
}
