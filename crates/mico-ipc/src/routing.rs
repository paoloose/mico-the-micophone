//! Routing: the graph of what the call and headphones hear (see [`mico_graph`]).
//!
//! `get_graph` returns the active graph with its revision. Clients edit a draft and send it
//! with `apply_graph { base_revision, … }`; the daemon refuses it with `conflict` when the
//! active revision moved on (another client or the CLI changed it), and with `invalid_graph`
//! (problems attached, pointing at nodes and cables) when it does not validate. A refused
//! apply leaves the active graph playing. A graph with warnings only is applied when
//! `accept_warnings` is set. Live settings change with `set_node` ([`NodePatch`]) and keep
//! the revision.

use serde::{Deserialize, Serialize};

pub use mico_graph::{Application, Graph, Problem};

/// The active graph and how it runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GraphInfo {
    pub graph: Graph,
    /// Delay from the microphone to Mico Mic through the graph, in ms.
    #[serde(default)]
    pub latency_ms: f32,
    /// Problems found while running it (e.g. a plugin that failed to load).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<Problem>,
    /// Applications with playback streams that can be used as sources.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub applications: Vec<Application>,
}

/// Live settings of a node (`set_node`); absent fields are kept.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NodePatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// dB; `null` in JSON for silence (-inf). For nodes with a level.
    #[serde(skip_serializing_if = "Option::is_none", with = "opt_db")]
    pub gain_db: Option<f32>,
    /// -1 (left) to 1 (right). For Pan nodes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pan: Option<f32>,
    /// `Some(None)` goes back to the kind's name.
    #[serde(skip_serializing_if = "Option::is_none", with = "crate::double_option")]
    pub label: Option<Option<String>>,
    /// For Notes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

mod opt_db {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &Option<f32>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(v) if v.is_finite() => s.serialize_f32(*v),
            _ => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<f32>, D::Error> {
        Ok(Some(
            Option::<f32>::deserialize(d)?.unwrap_or(f32::NEG_INFINITY),
        ))
    }
}
