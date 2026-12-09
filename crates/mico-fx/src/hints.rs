//! Richer widgets for well-known parameters. The GUI only sees the resulting `widget` field.

use mico_ipc::{ParamInfo, PluginInfo, Widget};

/// Mico's own Input Sensitivity plugin.
pub const INPUT_SENSITIVITY: &str = "clap:site.paoloose.apps.mico.input-sensitivity";
const MICO_DELAY: &str = "clap:site.paoloose.apps.mico.delay";
/// The end of Mico Delay's slider, in ms (the plugin takes up to ten minutes).
const DELAY_SLIDER_MS: f32 = 5000.0;

fn is_threshold(plugin: &PluginInfo, p: &ParamInfo) -> bool {
    if plugin.reference == INPUT_SENSITIVITY {
        return p.key == "0";
    }
    // best effort for third-party gates (LSP, x42, Calf…): a "threshold" control in decibels
    // (or with a negative range, which in practice means dB) on a plugin called a gate
    let name = plugin.name.to_lowercase();
    let pname = p.name.to_lowercase();
    (name.contains("gate") || name.contains("expander"))
        && pname.contains("threshold")
        && (p.unit == "dB" || (p.min < 0.0 && p.max <= 6.0))
}

/// Fills in `widget` hints.
pub fn apply(plugin: &mut PluginInfo) {
    if plugin.reference == MICO_DELAY {
        for p in &mut plugin.params {
            p.unit = "ms".into();
            // the slider covers useful delays; longer ones are typed
            p.slider_max = Some(DELAY_SLIDER_MS.min(p.max));
        }
        return;
    }
    let snapshot = plugin.clone();
    for p in &mut plugin.params {
        if p.widget.is_none() && is_threshold(&snapshot, p) {
            p.widget = Some(Widget::Threshold);
            if p.unit.is_empty() {
                p.unit = "dB".into();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mico_ipc::{ParamKind, PluginFormat};

    fn plugin(reference: &str, name: &str, params: Vec<ParamInfo>) -> PluginInfo {
        PluginInfo {
            reference: reference.into(),
            format: PluginFormat::Lv2,
            name: name.into(),
            vendor: String::new(),
            path: String::new(),
            note_input: false,
            native_editor: false,
            sidechain_inputs: 0,
            audio_inputs: 1,
            audio_outputs: 1,
            params,
            meters: vec![],
            unsupported: None,
        }
    }

    fn param(key: &str, name: &str, min: f32, max: f32, unit: &str) -> ParamInfo {
        ParamInfo {
            slider_max: None,
            key: key.into(),
            name: name.into(),
            min,
            max,
            default: min,
            unit: unit.into(),
            kind: ParamKind::Float,
            choices: vec![],
            widget: None,
            log: false,
        }
    }

    #[test]
    fn our_plugin_and_third_party_gates_get_a_threshold_bar() {
        let mut ours = plugin(
            INPUT_SENSITIVITY,
            "Input sensitivity",
            vec![
                param("0", "Threshold", -80.0, 0.0, ""),
                param("1", "Automatic", 0.0, 1.0, ""),
            ],
        );
        apply(&mut ours);
        assert_eq!(ours.params[0].widget, Some(Widget::Threshold));
        assert_eq!(ours.params[0].unit, "dB");
        assert_eq!(ours.params[1].widget, None);

        let mut lsp = plugin(
            "lv2:http://lsp-plug.in/plugins/lv2/gate_mono",
            "Gate Mono",
            vec![
                param("gt", "Threshold", -60.0, 0.0, "dB"),
                param("at", "Attack", 0.0, 2000.0, "ms"),
            ],
        );
        apply(&mut lsp);
        assert_eq!(lsp.params[0].widget, Some(Widget::Threshold));
        assert_eq!(lsp.params[1].widget, None);

        let mut comp = plugin(
            "lv2:x",
            "Compressor",
            vec![param("t", "Threshold", -60.0, 0.0, "dB")],
        );
        apply(&mut comp);
        assert_eq!(comp.params[0].widget, None, "only gates");
    }
}
