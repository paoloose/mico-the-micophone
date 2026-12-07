//! Routing: the graph of what the call and headphones hear (see [`mico_graph`]).
//!
//! `get_graph` returns the active graph with its revision. Clients edit a draft and send it
//! with `apply_graph { base_revision, … }`; the daemon refuses it with `conflict` when the
//! active revision moved on (another client or the CLI changed it), and with `invalid_graph`
//! (problems attached, pointing at nodes and cables) when it does not validate. A refused
//! apply leaves the active graph playing. A graph with warnings only (headphones-only clips
//! reaching the call) is applied when `accept_warnings` is set.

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
