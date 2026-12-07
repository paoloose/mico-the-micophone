//! `routing.toml`: the patch, versioned separately from presentation.
//!
//! Older profiles kept parts of the sound elsewhere: v0.1 its mic effects in `config.toml`
//! (`[[effects.mic]]`), and every profile before routing version 2 its mixer levels
//! (`[mix]`) and per-clip routes (`library.toml`). [`load_routing`] builds the patch that
//! sounds the same from a [`LegacyProfile`]: without a file through
//! [`mico_graph::from_legacy`], from a version-1 file through [`mico_graph::migrate_v1`].
//! The daemon then saves `routing.toml` and clears the legacy settings, so the patch is the
//! only place they live.

use std::path::Path;

use mico_graph::{Graph, LegacyLevels, LegacyRoutes, ROUTING_VERSION};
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

// 1 → 2 needs the levels and routes, which live in other files: see `load_routing`.
const ROUTING_STEPS: &[Step] = &[|_t| {}, |_t| {}];

/// What older profiles kept outside `routing.toml`.
#[derive(Debug, Clone, Copy, Default)]
pub struct LegacyProfile<'a> {
    /// v0.1 mic effects (`config.toml` `[[effects.mic]]`).
    pub effects: &'a [EffectEntry],
    /// Mixer levels (`config.toml` `[mix]`; defaults when absent).
    pub levels: LegacyLevels,
    /// Per-clip routes ([`crate::Library::legacy_routes`]).
    pub routes: LegacyRoutes,
}

fn file_version(path: &Path) -> Option<i64> {
    let text = std::fs::read_to_string(path).ok()?;
    let table: toml::Table = toml::from_str(&text).ok()?;
    table.get("routing_version")?.as_integer()
}

/// Loads the patch. Without a file, builds it from `legacy` and reports `created` (and
/// `migrated` when there was something to migrate); a version-1 file is migrated with
/// `legacy`'s levels and routes. Save it when `created` or `migrated`.
pub fn load_routing(path: &Path, legacy: &LegacyProfile<'_>) -> Result<Loaded<Graph>, ConfigError> {
    let was_v1 = file_version(path) == Some(1);
    let l: Loaded<RoutingFile> =
        load_versioned(path, "routing_version", ROUTING_VERSION, ROUTING_STEPS)?;
    if l.created {
        let effects: Vec<mico_graph::LegacyEffect> = legacy
            .effects
            .iter()
            .map(|e| mico_graph::LegacyEffect {
                id: e.id.clone(),
                plugin: e.plugin.clone(),
                enabled: e.enabled,
                params: e.params.clone(),
            })
            .collect();
        let graph = mico_graph::from_legacy(&effects, &legacy.levels, legacy.routes);
        return Ok(Loaded {
            migrated: graph != mico_graph::default_graph(),
            value: graph,
            created: true,
        });
    }
    let mut graph = l.value.graph;
    if was_v1 {
        mico_graph::migrate_v1(&mut graph, &legacy.levels, legacy.routes);
    }
    Ok(Loaded {
        value: graph,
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
        let effects = [fx("A1", true), fx("B2", false)];
        let legacy = LegacyProfile {
            effects: &effects,
            ..LegacyProfile::default()
        };
        let l = load_routing(&p, &legacy).unwrap();
        assert!(l.created && l.migrated);
        assert_eq!(mico_graph::mic_chain(&l.value).unwrap(), ["A1", "B2"]);
        save_routing(&p, &l.value).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.starts_with("routing_version = 2"), "{text}");
        let back = load_routing(&p, &LegacyProfile::default()).unwrap();
        assert!(!back.created);
        assert_eq!(back.value, l.value);
    }

    #[test]
    fn fresh_install_gets_the_default_graph() {
        let dir = tempfile::tempdir().unwrap();
        let l = load_routing(&dir.path().join("routing.toml"), &LegacyProfile::default()).unwrap();
        assert!(l.created && !l.migrated);
        assert_eq!(l.value, mico_graph::default_graph());
    }

    #[test]
    fn a_version_1_file_is_migrated_with_the_old_levels() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("routing.toml");
        std::fs::write(
            &p,
            "routing_version = 1\nrevision = 3\n\
             [[node]]\nid = \"mic\"\nkind = \"microphone\"\n\
             [[node]]\nid = \"board\"\nkind = \"soundboard\"\n\
             [[node]]\nid = \"call\"\nkind = \"mico_mic\"\n\
             [[node]]\nid = \"headphones\"\nkind = \"headphones\"\n\
             [[link]]\nid = \"a\"\nfrom = \"mic:out\"\nto = \"call:in\"\n\
             [[link]]\nid = \"b\"\nfrom = \"board:headphones\"\nto = \"headphones:in\"\n",
        )
        .unwrap();
        let legacy = LegacyProfile {
            levels: LegacyLevels {
                master_db: -4.0,
                ..LegacyLevels::default()
            },
            ..LegacyProfile::default()
        };
        let l = load_routing(&p, &legacy).unwrap();
        assert!(l.migrated && !l.created);
        assert_eq!(mico_graph::validate(&l.value), vec![]);
        assert_eq!(l.value.node("call").unwrap().kind.gain_db(), Some(-4.0));
        assert_eq!(l.value.link("b").unwrap().gain_db, -6.0);
        // once saved, the levels are not applied again
        save_routing(&p, &l.value).unwrap();
        let again = load_routing(&p, &legacy).unwrap();
        assert!(!again.migrated);
        assert_eq!(again.value, l.value);
    }

    #[test]
    fn newer_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("routing.toml");
        std::fs::write(&p, "routing_version = 99\n").unwrap();
        assert!(matches!(
            load_routing(&p, &LegacyProfile::default()),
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
        let legacy = LegacyProfile {
            effects: &cfg.value.effects.mic,
            levels: cfg.value.mix.as_ref().unwrap().into(),
            routes: lib.value.legacy_routes(),
        };
        let g = load_routing(&dir.path().join("routing.toml"), &legacy).unwrap();
        assert!(g.migrated);
        let g = g.value;
        assert_eq!(
            mico_graph::mic_chain(&g).unwrap(),
            ["01JFXEFX00000000000000GATE", "01JFXEFX0000000000000GATE2"]
        );
        let gate2 = g.node("01JFXEFX0000000000000GATE2").unwrap();
        let mico_graph::NodeKind::Plugin { params, .. } = &gate2.kind else {
            panic!("plugin")
        };
        assert!(!gate2.enabled);
        assert_eq!(params["0"], -6.0);
        assert_eq!(mico_graph::validate(&g), vec![]);
        // the whisper (headphones only) and ambience (call only) clips got their boards
        let boards: Vec<&str> = lib.value.clips.iter().map(|c| c.board.as_str()).collect();
        assert_eq!(boards, ["board", "board-private", "board-call"]);
        for b in &boards {
            assert!(g.node(b).is_some(), "{b}");
        }
        let private = mico_graph::Endpoint::new("board-private", "out");
        assert!(!g.reaches(&private, mico_graph::CALL));
        assert_eq!(g.link("hear-myself").unwrap().gain_db, -12.0);
        assert_eq!(g.link("board-call").unwrap().gain_db, -6.0);
    }
}
