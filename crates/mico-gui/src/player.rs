//! Player modules and tabs: a board whose clips play one after another.

use egui::Ui;
use mico_graph::{Graph, Node};

use crate::app::MicoApp;

impl MicoApp {
    /// The Player module on the Patch.
    pub(crate) fn player_body(&mut self, ui: &mut Ui, graph: &Graph, node: &Node) {
        self.gain_bar(ui, node, "Level", 12.0);
        self.port_meter(ui, graph, node, "out", true, "level");
    }
}
