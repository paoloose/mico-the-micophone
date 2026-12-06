//! `routing.toml`: the routing graph, versioned separately from presentation.
//!
//! v0.1 kept the mic effects in `config.toml` (`[[effects.mic]]`). The first time a newer
//! daemon starts without `routing.toml`, [`load_routing`] builds the graph that sounds the
//! same ([`mico_graph::from_legacy`]): the effects in order with their controls and on/off
//! states, and "hear myself" taken after them. The daemon then saves `routing.toml` and
//! clears `effects.mic` (config version 3), so the graph is the only place effects live.

use std::path::Path;

use mico_graph::{Graph, ROUTING_VERSION};
use serde::{Deserialize, Serialize};

use crate::{ConfigError, EffectEntry, Loaded, Step, load_versioned, to_toml, write_atomic};

/// The file as written: a version and the graph.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct RoutingFile {
    routing_version: u32,
    #[serde(flatten)]
    graph: Graph,
}

impl Default for RoutingFile {
    fn default() -> Self {
        Self {
            routing_version: ROUTING_VERSION,
            graph: mico_graph::default_graph(),
        }
    }
}

const ROUTING_STEPS: &[Step] = &[|_t| {}];

/// Loads the routing graph. Without a file, migrates `legacy` (the v0.1 mic effects) into
/// the default graph and reports `created` (and `migrated` if there were effects): save it.
pub fn load_routing(path: &Path, legacy: &[EffectEntry]) -> Result<Loaded<Graph>, ConfigError> {
    let l: Loaded<RoutingFile> =
        load_versioned(path, "routing_version", ROUTING_VERSION, ROUTING_STEPS)?;
    if l.created {
        let effects: Vec<mico_graph::LegacyEffect> = legacy
            .iter()
            .map(|e| mico_graph::LegacyEffect {
                id: e.id.clone(),
                plugin: e.plugin.clone(),
                enabled: e.enabled,
                params: e.params.clone(),
            })
            .collect();
        return Ok(Loaded {
            value: mico_graph::from_legacy(&effects),
            created: true,
            migrated: !legacy.is_empty(),
        });
    }
    Ok(Loaded {
        value: l.value.graph,
        created: false,
        migrated: l.migrated,
    })
}

pub fn save_routing(path: &Path, g: &Graph) -> Result<(), ConfigError> {
    let f = RoutingFile {
        routing_version: ROUTING_VERSION,
        graph: g.clone(),
    };
    write_atomic(path, &to_toml(&f), true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn fx(id: &str, enabled: bool) -> EffectEntry {
        EffectEntry {
            id: id.into(),
            plugin: format!("clap:test.{id}"),
            enabled,
            params: BTreeMap::from([("threshold".to_string(), -40.0)]),
        }
    }

    #[test]
    fn missing_file_migrates_legacy_effects_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("routing.toml");
        let l = load_routing(&p, &[fx("A1", true), fx("B2", false)]).unwrap();
        assert!(l.created && l.migrated);
        assert_eq!(mico_graph::mic_chain(&l.value).unwrap(), ["A1", "B2"]);
        save_routing(&p, &l.value).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.starts_with("routing_version = 1"), "{text}");
        let back = load_routing(&p, &[]).unwrap();
        assert!(!back.created);
        assert_eq!(back.value, l.value);
    }

    #[test]
    fn fresh_install_gets_the_default_graph() {
        let dir = tempfile::tempdir().unwrap();
        let l = load_routing(&dir.path().join("routing.toml"), &[]).unwrap();
        assert!(l.created && !l.migrated);
        assert_eq!(l.value, mico_graph::default_graph());
    }

    #[test]
    fn newer_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("routing.toml");
        std::fs::write(&p, "routing_version = 99\n").unwrap();
        assert!(matches!(
            load_routing(&p, &[]),
            Err(ConfigError::TooNew { .. })
        ));
    }
}

#[cfg(test)]
mod v0_1_profile {
    use super::*;

    /// The shared v0.1 fixture loads, and its effects migrate in order with their states.
    #[test]
    fn migrates_the_v0_1_fixture() {
        let dir = tempfile::tempdir().unwrap();
        let fixtures =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../mico-testkit/fixtures/profile-v0.1");
        for f in ["config.toml", "library.toml"] {
            std::fs::copy(fixtures.join(f), dir.path().join(f)).unwrap();
        }
        let cfg = crate::load_config(&dir.path().join("config.toml")).unwrap();
        assert!(cfg.migrated);
        let lib = crate::load_library(&dir.path().join("library.toml")).unwrap();
        assert!(lib.migrated);
        assert_eq!(lib.value.clips.len(), 3);
        assert!(
            lib.value
                .clips
                .iter()
                .all(|c| c.bank.is_empty() && c.emoji.is_none())
        );
        let g = load_routing(&dir.path().join("routing.toml"), &cfg.value.effects.mic).unwrap();
        assert!(g.migrated);
        assert_eq!(
            mico_graph::mic_chain(&g.value).unwrap(),
            ["01JFXEFX00000000000000GATE", "01JFXEFX0000000000000GATE2"]
        );
        let mico_graph::NodeKind::Plugin {
            enabled, params, ..
        } = &g.value.node("01JFXEFX0000000000000GATE2").unwrap().kind
        else {
            panic!("plugin")
        };
        assert!(!enabled);
        assert_eq!(params["threshold"], -6.0);
        assert_eq!(mico_graph::validate(&g.value), vec![]);
    }
}
