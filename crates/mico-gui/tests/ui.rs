//! UI tests: the window is driven through AccessKit (like a screen reader would) against a
//! mock daemon connection that records the requests it is asked to send.
//!
//! Controls on the Patch canvas are activated through their accessibility actions: the canvas
//! zooms, and egui reports their positions before its transform.
//!
//! The Patch is the default tab: modules with their controls, an on/off light each, the
//! add menu, cables between ports. Each Soundboard has its own tab with its pads.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use egui_kittest::Harness;
use egui_kittest::kittest::{By, NodeT, Queryable};
use mico_graph::{Endpoint, Graph, Node, NodeKind};
use mico_gui::{DaemonLink, Incoming, LinkState, MicoApp};
use mico_ipc::{
    ClipInfo, Device, EffectInfo, EffectStatus, Event, GraphInfo, Level, NodePatch, ParamInfo,
    ParamKind, Request, Response, RetriggerName, Status, Target, Widget,
};

#[derive(Clone, Default)]
struct Mock {
    sent: Rc<RefCell<Vec<Request>>>,
    inbox: Rc<RefCell<VecDeque<Incoming>>>,
    state: Rc<RefCell<Option<LinkState>>>,
}

impl DaemonLink for Mock {
    fn send(&mut self, req: Request) {
        self.sent.borrow_mut().push(req);
    }
    fn poll(&mut self) -> Vec<Incoming> {
        self.inbox.borrow_mut().drain(..).collect()
    }
    fn state(&self) -> LinkState {
        self.state.borrow().clone().unwrap_or(LinkState::Connected {
            backend: "mock".into(),
        })
    }
    fn set_power(&mut self, on: bool) {
        *self.state.borrow_mut() = Some(if on {
            LinkState::Connecting
        } else {
            LinkState::Off
        });
    }
}

impl Mock {
    fn push(&self, i: Incoming) {
        self.inbox.borrow_mut().push_back(i);
    }
    fn sent(&self) -> Vec<Request> {
        self.sent.borrow().clone()
    }
}

fn dev(name: &str, desc: &str, class: &str, api: &str) -> Device {
    Device {
        name: name.into(),
        description: desc.into(),
        class: class.into(),
        api: api.into(),
        is_default: false,
    }
}

fn status(consumers: u32, warnings: Vec<String>) -> Status {
    Status {
        daemon_version: "0.1.0".into(),
        backend: "pipewire".into(),
        server: "PipeWire 1.6.9".into(),
        virtual_mic: "Mico Mic".into(),
        virtual_mic_node: "mico_mic".into(),
        virtual_mic_available: None,
        mic: Some(dev(
            "alsa_input.snowball",
            "Blue Snowball",
            "source",
            "alsa",
        )),
        monitor: Some(dev("bluez_output.q30", "soundcore Q30", "sink", "bluez5")),
        mic_muted: false,
        clips_muted: false,
        monitor_muted: false,
        levels: Target::ALL
            .iter()
            .map(|t| Level {
                target: *t,
                db: 0.0,
            })
            .collect(),
        consumers,
        latency_ms: 6.8,
        playing: vec![],
        warnings,
        mic_held: false,
    }
}

fn clip(id: &str, name: &str) -> ClipInfo {
    ClipInfo {
        bank: String::new(),
        emoji: None,
        id: id.into(),
        name: name.into(),
        file: format!("{id}.wav"),
        gain_db: 0.0,
        retrigger: RetriggerName::Restart,
        board: "board".into(),
        hotkey: Some("Ctrl+Alt+1".into()),
        color: Some("#ff8800".into()),
        duration_secs: 1.5,
        loaded: true,
        error: None,
        playing: false,
        preparing: None,
        streamed: false,
        favorite: None,
    }
}

/// The reference laptop size.
const LAPTOP: egui::Vec2 = egui::Vec2::new(1280.0, 800.0);

fn harness(mock: &Mock) -> Harness<'static, MicoApp> {
    harness_with(MicoApp::new(Box::new(mock.clone())), LAPTOP)
}

fn harness_with(app: MicoApp, size: egui::Vec2) -> Harness<'static, MicoApp> {
    let mut h = Harness::builder()
        .with_size(size)
        .build_ui_state(|ui, app: &mut MicoApp| app.draw(ui), app);
    h.run_steps(2);
    h
}

/// Mico's Input Sensitivity, as the daemon describes an instance of it.
fn gate(id: &str, threshold: f32, enabled: bool) -> EffectInfo {
    let p = |key: &str, name: &str, min: f32, max: f32, kind| ParamInfo {
        slider_max: None,
        key: key.into(),
        name: name.into(),
        min,
        max,
        default: min,
        unit: String::new(),
        kind,
        choices: vec![],
        widget: None,
        log: false,
    };
    let mut thr = p("0", "Threshold", -80.0, 0.0, ParamKind::Float);
    thr.widget = Some(Widget::Threshold);
    EffectInfo {
        note_input: false,
        native_editor: false,
        id: id.into(),
        plugin: "clap:site.paoloose.apps.mico.input-sensitivity".into(),
        name: "Input Sensitivity".into(),
        enabled,
        status: EffectStatus::Running,
        held_notes: vec![],
        params: vec![thr, p("1", "Automatic", 0.0, 1.0, ParamKind::Toggle)],
        values: vec![threshold, 0.0],
        meters: vec![],
    }
}

/// Two Input Sensitivity instances: B at −38 dB, C at −50 dB and bypassed.
fn with_gates(mock: &Mock) {
    mock.push(Incoming::Event(Event::Effects {
        effects: vec![gate("B", -38.0, true), gate("C", -50.0, false)],
    }));
}

/// The threshold bars (not their row labels).
fn thresholds() -> By<'static> {
    By::new()
        .label("Threshold")
        .role(egui::accesskit::Role::Slider)
}

/// The default patch with the two gates on the mic (Gate, then Gate 2, which is off).
fn patch() -> Graph {
    let mut g = mico_graph::default_graph();
    for (i, (id, name, on)) in [("B", "Gate", true), ("C", "Gate 2", false)]
        .into_iter()
        .enumerate()
    {
        let mut n = Node::new(
            id,
            NodeKind::plugin("clap:site.paoloose.apps.mico.input-sensitivity"),
        )
        .labelled(name);
        n.enabled = on;
        mico_graph::chain_insert(&mut g, i, n).unwrap();
    }
    g
}

fn graph_info(graph: Graph) -> GraphInfo {
    GraphInfo {
        graph,
        latency_ms: 6.8,
        problems: vec![],
        applications: vec![],
    }
}

fn loaded_with(
    mock: &Mock,
    consumers: u32,
    graph: Graph,
    clips: Vec<ClipInfo>,
) -> Harness<'static, MicoApp> {
    mock.push(Incoming::Event(Event::Status(status(consumers, vec![]))));
    mock.push(Incoming::Event(Event::Clips { clips }));
    mock.push(Incoming::Event(Event::Devices {
        devices: vec![
            dev("alsa_input.snowball", "Blue Snowball", "source", "alsa"),
            dev("bluez_output.q30", "soundcore Q30", "sink", "bluez5"),
        ],
    }));
    mock.push(Incoming::Event(Event::Graph(graph_info(graph))));
    with_gates(mock);
    harness(mock)
}

fn loaded(mock: &Mock, consumers: u32) -> Harness<'static, MicoApp> {
    loaded_with(
        mock,
        consumers,
        patch(),
        vec![clip("A1", "airhorn"), clip("B2", "bruh")],
    )
}

/// Shows the Soundboard tab called `name`.
fn tab(h: &mut Harness<'static, MicoApp>, name: &str) {
    h.get(By::new().role(egui::accesskit::Role::Tab).label(name))
        .click();
    h.run_steps(3);
}

/// The last `apply_graph` sent.
fn applied(mock: &Mock) -> Graph {
    mock.sent()
        .into_iter()
        .rev()
        .find_map(|r| match r {
            Request::ApplyGraph { graph, .. } => Some(graph),
            _ => None,
        })
        .expect("an apply_graph was sent")
}

/// Answers the last `apply_graph` as the daemon would.
fn accept(mock: &Mock, h: &mut Harness<'static, MicoApp>) {
    let mut g = applied(mock);
    g.revision += 1;
    mock.push(Incoming::GraphApplied(Ok(graph_info(g))));
    h.run_steps(3);
}

fn set_nodes(mock: &Mock) -> Vec<(String, NodePatch)> {
    mock.sent()
        .into_iter()
        .filter_map(|r| match r {
            Request::SetNode { node, patch } => Some((node, patch)),
            _ => None,
        })
        .collect()
}

// ------------------------------------------------------------------ patch

#[test]
fn the_patch_shows_every_node_as_a_module() {
    let mock = Mock::default();
    let h = loaded(&mock, 0);
    for name in [
        "Microphone",
        "Gate",
        "Gate 2",
        "Soundboard",
        "Mico Mic",
        "Headphones",
    ] {
        h.get_by_label(&format!("{name} module"));
    }
    // plugin controls are inside their modules
    assert_eq!(h.query_all(thresholds()).count(), 2);
    // cables end at labelled ports
    h.get_by_label("Microphone output");
    h.get_by_label("Mico Mic input");
}

#[test]
fn a_control_an_lfo_moves_is_locked_until_the_lfo_is_off() {
    let mock = Mock::default();
    let mut g = patch();
    let mut lfo = Node::new(
        "lfo-1",
        NodeKind::Lfo {
            target: mico_graph::ModTarget {
                target_node: Some("B".into()),
                target_param: Some("0".into()),
                min: -60.0,
                max: -30.0,
            },
            rate_hz: 1.0,
            shape: mico_graph::LfoShape::Sine,
            phase: 0.0,
            skew: 0.5,
        },
    );
    g.nodes.push(lfo.clone());
    let mut h = loaded_with(&mock, 0, g.clone(), vec![]);
    h.get_by_label("moved by LFO");
    let locked = |h: &Harness<'static, MicoApp>| {
        h.query_all(thresholds())
            .filter(|n| n.accesskit_node().is_disabled())
            .count()
    };
    // Gate 2 is off, so its threshold is disabled too; Gate's is now the LFO's
    assert_eq!(locked(&h), 2);
    h.get_by_label("LFO curve");
    // an LFO that is off lets go
    lfo.enabled = false;
    g.nodes.retain(|n| n.id != "lfo-1");
    g.nodes.push(lfo);
    mock.push(Incoming::Event(Event::Graph(graph_info(g))));
    h.run_steps(3);
    assert!(h.query_by_label("moved by LFO").is_none());
    assert_eq!(locked(&h), 1);
}

#[test]
fn the_light_turns_a_node_off_and_on() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
    h.get_by_label("Headphones on").click_accesskit();
    h.run_steps(2);
    assert_eq!(
        set_nodes(&mock),
        vec![(
            "headphones".to_string(),
            NodePatch {
                enabled: Some(false),
                ..NodePatch::default()
            }
        )]
    );
    // the bypassed gate shows as off and turns on
    let gate2 = h.get_by_label("Gate 2 on");
    assert_eq!(
        gate2.accesskit_node().toggled(),
        Some(egui::accesskit::Toggled::False)
    );
    gate2.click_accesskit();
    h.run_steps(2);
    assert!(set_nodes(&mock).contains(&(
        "C".to_string(),
        NodePatch {
            enabled: Some(true),
            ..NodePatch::default()
        }
    )));
}

#[test]
fn a_level_changes_live_and_undo_restores_it() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
    // the first Level bar is the microphone's
    // canvas controls are used through their accessibility actions (as a screen reader does)
    h.get_all_by_label("Level")
        .next()
        .unwrap()
        .increment_accesskit();
    h.run_steps(2);
    let sent = set_nodes(&mock);
    let (node, patch) = sent.last().expect("a level was sent");
    assert_eq!(node, "mic");
    assert!(patch.gain_db.unwrap() > 0.5, "{patch:?}");
    h.get_by_label("Undo").click();
    h.run_steps(2);
    assert_eq!(
        set_nodes(&mock).last().unwrap(),
        &(
            "mic".to_string(),
            NodePatch {
                gain_db: Some(0.0),
                ..NodePatch::default()
            }
        )
    );
}

#[test]
fn the_add_menu_adds_any_module_and_undo_takes_it_away() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
    h.get_by_label("Add").click();
    h.run_steps(3);
    assert!(mock.sent().contains(&Request::ListPlugins));
    h.get_by_label("Search modules").type_text("gain");
    h.run_steps(2);
    h.key_press(egui::Key::Enter);
    h.run_steps(3);
    let g = applied(&mock);
    let gain = g
        .nodes
        .iter()
        .find(|n| matches!(n.kind, NodeKind::Gain { .. }))
        .expect("a Gain node");
    assert!(g.links_to(&gain.id).next().is_none(), "added unconnected");
    accept(&mock, &mut h);
    h.get_by_label("Gain module");
    // the module has a position (desktop.toml), so it stays where it was added
    assert!(h.state().desktop.routing.contains_key(&gain.id));
    h.get_by_label("Undo").click();
    h.run_steps(2);
    assert!(
        applied(&mock)
            .nodes
            .iter()
            .all(|n| !matches!(n.kind, NodeKind::Gain { .. }))
    );
}

#[test]
fn the_add_menu_scrolls_freely_with_the_wheel() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
    // a long list: thirty installed plugins
    let plugin = |i: usize| mico_ipc::PluginInfo {
        reference: format!("clap:test.fx{i}"),
        format: mico_ipc::PluginFormat::Clap,
        name: format!("Effect {i:02}"),
        vendor: "Test".into(),
        path: format!("/x/fx{i}.clap"),
        note_input: false,
        native_editor: false,
        audio_inputs: 2,
        sidechain_inputs: 0,
        audio_outputs: 2,
        params: vec![],
        meters: vec![],
        unsupported: None,
    };
    mock.push(Incoming::Reply(Response::Plugins(mico_ipc::PluginList {
        plugins: (0..30).map(plugin).collect(),
        ..Default::default()
    })));
    h.get_by_label("Add").click();
    h.run_steps(3);
    let entry = || {
        By::new()
            .role(egui::accesskit::Role::Button)
            .predicate(|n| n.label().is_some_and(|l| l.starts_with("Keyboard")))
    };
    let top = h.get(entry()).rect();
    h.hover_at(top.center());
    h.event(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, -400.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Wheel,
        modifiers: egui::Modifiers::NONE,
    });
    h.run_steps(10);
    let scrolled = h.get(entry()).rect();
    assert!(
        scrolled.top() < top.top() - 200.0,
        "the list stays where the wheel put it: {top:?} then {scrolled:?}"
    );
}

#[test]
fn a_renamed_module_keeps_its_name_on_enter_or_a_click_elsewhere() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
    let rename = |h: &mut Harness<'static, MicoApp>, module: &str| {
        h.get_by_label(&format!("{module} actions"))
            .click_accesskit();
        h.run_steps(3);
        h.get_by_label("Rename").click();
        h.run_steps(3);
        let field = h.get(By::new().role(egui::accesskit::Role::TextInput));
        assert!(field.is_focused(), "the name field takes the keyboard");
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        h.run_steps(1);
    };
    let labels = |mock: &Mock| -> Vec<(String, Option<String>)> {
        set_nodes(mock)
            .into_iter()
            .filter_map(|(id, p)| p.label.map(|l| (id, l)))
            .collect()
    };

    rename(&mut h, "Gate");
    h.get(By::new().role(egui::accesskit::Role::TextInput))
        .type_text("Voice gate");
    h.run_steps(2);
    h.key_press(egui::Key::Enter);
    h.run_steps(3);
    assert_eq!(labels(&mock), [("B".into(), Some("Voice gate".into()))]);
    assert!(
        h.query(By::new().role(egui::accesskit::Role::TextInput))
            .is_none()
    );

    rename(&mut h, "Soundboard");
    h.get(By::new().role(egui::accesskit::Role::TextInput))
        .type_text("Jingles");
    h.run_steps(2);
    // a click on empty canvas ends the edit and keeps the name
    h.get_by_label("Mico Mic module").click();
    h.run_steps(3);
    assert_eq!(
        labels(&mock).last(),
        Some(&("board".into(), Some("Jingles".into())))
    );
}

#[test]
fn several_instances_of_one_plugin_are_added_with_their_own_names() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
    mock.push(Incoming::Reply(Response::Plugins(mico_ipc::PluginList {
        plugins: vec![mico_ipc::PluginInfo {
            reference: "clap:test.delay".into(),
            format: mico_ipc::PluginFormat::Clap,
            name: "Delay".into(),
            vendor: "Test".into(),
            path: "/x/delay.clap".into(),
            note_input: false,
            native_editor: false,
            audio_inputs: 2,
            sidechain_inputs: 0,
            audio_outputs: 2,
            params: vec![],
            meters: vec![],
            unsupported: None,
        }],
        ..Default::default()
    })));
    for expected in ["Delay", "Delay 2"] {
        h.get_by_label("Add").click();
        h.run_steps(3);
        h.get_by_label("Search modules").type_text("delay");
        h.run_steps(2);
        h.key_press(egui::Key::Enter);
        h.run_steps(3);
        let g = applied(&mock);
        assert!(g.nodes.iter().any(|n| n.title() == expected), "{expected}");
        accept(&mock, &mut h);
    }
}

#[test]
fn clicking_an_output_then_an_input_connects_them() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
    h.get_by_label("Microphone output").click_accesskit();
    h.run_steps(2);
    h.get_by_label("Headphones input").click_accesskit();
    h.run_steps(2);
    let g = applied(&mock);
    assert!(g.reaches(&Endpoint::new("mic", "out"), "headphones"));
    assert!(
        g.links
            .iter()
            .any(|l| l.from == Endpoint::new("mic", "out") && l.to.node == "headphones")
    );
}

#[test]
fn delete_removes_the_selected_module_and_bridges_its_cables() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
    h.get_by_label("Gate 2 module").click_accesskit();
    h.run_steps(2);
    h.key_press(egui::Key::Delete);
    h.run_steps(2);
    let g = applied(&mock);
    assert!(g.node("C").is_none());
    assert!(
        g.reaches(&Endpoint::new("B", "out"), "call"),
        "the voice still reaches Mico Mic"
    );
    // Mico Mic cannot be deleted
    let before = mock.sent().len();
    accept(&mock, &mut h);
    h.get_by_label("Mico Mic module").click_accesskit();
    h.run_steps(2);
    h.key_press(egui::Key::Delete);
    h.run_steps(2);
    assert!(
        !mock.sent()[before..]
            .iter()
            .any(|r| matches!(r, Request::ApplyGraph { .. })),
        "{:?}",
        &mock.sent()[before..]
    );
}

#[test]
fn a_collapsed_module_is_remembered() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("desktop.toml");
    let mock = Mock::default();
    mock.push(Incoming::Event(Event::Status(status(0, vec![]))));
    mock.push(Incoming::Event(Event::Graph(graph_info(patch()))));
    with_gates(&mock);
    let app = MicoApp::new(Box::new(mock.clone())).with_desktop_file(path.clone());
    let mut h = harness_with(app, LAPTOP);
    h.get_by_label("Collapse Gate").click_accesskit();
    h.run_steps(2);
    assert_eq!(
        h.query_all(thresholds()).count(),
        1,
        "its controls are hidden"
    );
    let saved = mico_gui::desktop::Desktop::load(&path);
    assert!(saved.collapsed.contains("B"));
    h.get_by_label("Expand Gate");
}

#[test]
fn a_refused_edit_shows_the_daemon_patch_again() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
    h.get_by_label("Gate 2 module").click_accesskit();
    h.run_steps(2);
    h.key_press(egui::Key::Delete);
    h.run_steps(2);
    mock.push(Incoming::GraphApplied(Err("the routing changed".into())));
    h.run_steps(3);
    assert!(mock.sent().contains(&Request::GetGraph));
    h.get_by_label("Gate 2 module");
    h.get_by_label_contains("the routing changed");
}

// ------------------------------------------------------------------ soundboards

#[test]
fn favorites_are_starred_on_pads_and_played_from_the_module() {
    let mock = Mock::default();
    let mut horn = clip("A1", "airhorn");
    horn.favorite = Some(0);
    let mut h = loaded_with(&mock, 0, patch(), vec![horn, clip("B2", "bruh")]);
    // the module plays a favorite
    h.get_by_label("airhorn").click_accesskit();
    h.run_steps(2);
    assert!(mock.sent().iter().any(|r| matches!(
        r,
        Request::Play { clip, .. } if clip == "A1"
    )));
    assert!(
        h.query_by_label("bruh").is_none(),
        "only favorites are in the module"
    );
    // a pad's star marks it
    tab(&mut h, "Soundboard");
    h.get_by_label("Favorite bruh").click_accesskit();
    h.run_steps(2);
    assert!(mock.sent().iter().any(|r| matches!(
        r,
        Request::UpdateClip { clip, patch } if clip == "B2" && patch.favorite == Some(true)
    )));
    h.get_by_label("Favorite airhorn").click_accesskit();
    h.run_steps(2);
    assert!(mock.sent().iter().any(|r| matches!(
        r,
        Request::UpdateClip { clip, patch } if clip == "A1" && patch.favorite == Some(false)
    )));
}

#[test]
fn each_soundboard_has_a_tab_with_its_own_pads() {
    let mock = Mock::default();
    let mut g = patch();
    g.nodes
        .push(Node::new("private", NodeKind::soundboard()).labelled("Private"));
    let mut secret = clip("P1", "whisper");
    secret.board = "private".into();
    let mut h = loaded_with(&mock, 0, g, vec![clip("A1", "airhorn"), secret]);
    tab(&mut h, "Private");
    h.get_by_label("whisper");
    assert!(h.query_by_label("airhorn").is_none());
    tab(&mut h, "Soundboard");
    h.get_by_label("airhorn");
    assert!(h.query_by_label("whisper").is_none());
}

#[test]
fn empty_library_explains_how_to_add_clips() {
    let mock = Mock::default();
    let mut h = loaded_with(&mock, 0, patch(), vec![]);
    tab(&mut h, "Soundboard");
    h.get_by_label_contains("No clips yet");
    h.get_by_label("Add clips…");
}

#[test]
fn clicking_a_pad_plays_the_clip() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
    tab(&mut h, "Soundboard");
    h.get_by_label("airhorn").click();
    h.run_steps(2);
    assert!(
        mock.sent().contains(&Request::Play {
            clip: "A1".into(),
            gain_db: None,
            board: None
        }),
        "{:?}",
        mock.sent()
    );
}

#[test]
fn stop_all_button_stops_everything() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
    tab(&mut h, "Soundboard");
    h.get_by_label("Stop all").click();
    h.run_steps(2);
    assert!(mock.sent().contains(&Request::StopAll));
}

#[test]
fn shows_whether_apps_are_using_the_virtual_mic() {
    let mock = Mock::default();
    let h = loaded(&mock, 0);
    h.get_by_label("Ready");
    drop(h);
    let mock = Mock::default();
    let h = loaded(&mock, 2);
    h.get_by_label("On air");
    h.get_by_label_contains("On air · 2 apps");
}

#[test]
fn the_status_opens_session_details() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 1);
    h.get_by_label("On air").click();
    h.run_steps(3);
    h.get_by_label("Session details");
    h.get_by_label("1 app is using Mico Mic");
    h.get_by_label("6.8 ms engine latency");
    assert!(mock.sent().contains(&Request::Doctor));
    h.get_by_label("Close").click();
    h.run_steps(2);
    assert!(!h.state().session_open);
}

#[test]
fn settings_has_the_session_details() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 1);
    tab(&mut h, "Settings");
    h.get_by_label("Session details");
    assert!(h.query_by_label("Close").is_none(), "a tab, not a window");
}

#[test]
fn daemon_warnings_are_shown() {
    let mock = Mock::default();
    mock.push(Incoming::Event(Event::Status(status(
        0,
        vec!["Monitor output 'soundcore Q30' is Bluetooth".into()],
    ))));
    let h = harness(&mock);
    h.get_by_label_contains("is Bluetooth");
}

#[test]
fn disconnected_state_is_visible() {
    let mock = Mock::default();
    *mock.state.borrow_mut() = Some(LinkState::Disconnected(
        "the Mico daemon is not running".into(),
    ));
    let h = harness(&mock);
    h.get_by_label("Not connected");
}

#[test]
fn current_devices_are_shown_in_their_modules() {
    let mock = Mock::default();
    let h = loaded(&mock, 0);
    for name in ["Blue Snowball", "soundcore Q30"] {
        assert!(
            h.query_by_value(name).is_some() || h.query_by_label_contains(name).is_some(),
            "{name} not shown"
        );
    }
}

#[test]
fn playing_clips_are_tracked() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
    mock.push(Incoming::Event(Event::ClipStarted { clip: "B2".into() }));
    h.run_steps(2);
    assert!(
        h.state()
            .clips
            .iter()
            .find(|c| c.id == "B2")
            .unwrap()
            .playing
    );
    h.get_by_label_contains("1 playing");
    mock.push(Incoming::Event(Event::ClipEnded { clip: "B2".into() }));
    h.run_steps(2);
    assert!(!h.state().clips.iter().any(|c| c.playing));
}

#[test]
fn editing_a_clip_sends_an_update() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
    tab(&mut h, "Soundboard");
    h.get_by_label("bruh").click_secondary();
    h.run_steps(2);
    h.get_by_label("Edit…").click();
    h.run_steps(2);
    h.ctx
        .set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
    h.get_by_label("Choose emoji…").click();
    h.run_steps(2);
    let search = h.get(
        By::new()
            .role(egui::Role::TextInput)
            .predicate(|node| node.placeholder() == Some("Search emoji by name")),
    );
    search.click();
    search.type_text("woman singer: medium skin tone");
    h.run_steps(2);
    h.key_press(egui::Key::Enter);
    h.run_steps(2);
    h.get_by_label("Save").click();
    h.run_steps(2);
    let update = mock
        .sent()
        .into_iter()
        .find(|r| matches!(r, Request::UpdateClip { .. }))
        .expect("update sent");
    match update {
        Request::UpdateClip { clip, patch } => {
            assert_eq!(clip, "B2");
            assert_eq!(patch.name.as_deref(), Some("bruh"));
            assert_eq!(patch.emoji, Some(Some("👩🏽‍🎤".into())));
            assert_eq!(patch.board.as_deref(), Some("board"));
        }
        _ => unreachable!(),
    }
    assert!(h.state().editor.is_none());
}

#[test]
fn removing_a_clip_asks_for_confirmation() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
    tab(&mut h, "Soundboard");
    h.get_by_label("airhorn").click_secondary();
    h.run_steps(2);
    h.get_by_label("Remove clip…").click();
    h.run_steps(2);
    assert!(
        !mock
            .sent()
            .iter()
            .any(|r| matches!(r, Request::RemoveClip { .. })),
        "removed without asking"
    );
    h.get_by_label("Remove").click();
    h.run_steps(2);
    assert!(
        mock.sent()
            .contains(&Request::RemoveClip { clip: "A1".into() })
    );
    assert_eq!(h.state().clips.len(), 1);
}

#[test]
fn only_audio_files_are_imported() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
    h.state_mut()
        .import(vec!["/tmp/song.mp3".into(), "/tmp/notes.txt".into()]);
    h.run_steps(2);
    let imports: Vec<_> = mock
        .sent()
        .into_iter()
        .filter(|r| matches!(r, Request::ImportClip { .. }))
        .collect();
    assert_eq!(
        imports,
        vec![Request::ImportClip {
            path: "/tmp/song.mp3".into(),
            name: None,
            board: None,
        }]
    );
    h.get_by_label_contains("not a supported audio file");
}

#[test]
fn imported_clip_reply_adds_a_pad() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
    tab(&mut h, "Soundboard");
    mock.push(Incoming::Reply(Response::Clip(clip("C3", "applause"))));
    h.run_steps(2);
    h.get_by_label("applause");
    h.get_by_label_contains("Added 'applause'");
}

#[test]
fn daemon_errors_are_reported() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
    mock.push(Incoming::Error(
        "clip 'x' is not playable: still loading".into(),
    ));
    h.run_steps(2);
    h.get_by_label_contains("still loading");
}

#[test]
fn a_plugin_opens_in_its_own_window() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
    h.get_by_label("Gate actions").click_accesskit();
    h.run_steps(2);
    h.get_by_label("Open in a window").click();
    h.run_steps(3);
    assert!(h.state().fx.inspectors.contains("B"));
    assert_eq!(h.query_all(thresholds()).count(), 3);
}

#[test]
fn settings_change_the_mic_rescan_plugins_and_reset_the_layout() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
    h.state_mut()
        .desktop
        .routing
        .insert("mic".into(), mico_gui::desktop::NodePos { x: 9.0, y: 9.0 });
    tab(&mut h, "Settings");
    let sent = mock.sent();
    assert!(sent.contains(&Request::GetSettings), "{sent:?}");
    assert!(sent.contains(&Request::ListPlugins), "{sent:?}");
    mock.push(Incoming::Reply(Response::Settings(mico_ipc::Settings {
        mic_open: "on-demand".into(),
        mic_channel_mode: "mono-mix".into(),
        log_level: "info".into(),
        config_file: "/home/u/.config/mico/config.toml".into(),
        log_file: None,
        tempo_bpm: 120.0,
        beats_per_bar: 4,
        beat_unit: 4,
    })));
    mock.push(Incoming::Reply(Response::Plugins(mico_ipc::PluginList {
        folders: [("clap".to_string(), vec!["/home/u/.clap".to_string()])].into(),
        ..Default::default()
    })));
    h.run_steps(3);

    h.get_by_label("Always").click();
    h.run_steps(2);
    assert!(mock.sent().contains(&Request::SetSettings {
        patch: mico_ipc::SettingsPatch {
            mic_open: Some("always".into()),
            ..Default::default()
        },
    }));
    h.get(By::new().role(egui::accesskit::Role::Slider).label("Tempo"))
        .increment_accesskit();
    h.run_steps(2);
    assert!(
        mock.sent().iter().any(|r| matches!(r,
            Request::SetSettings { patch } if patch.tempo_bpm.is_some_and(|t| t > 120.0))),
        "{:?}",
        mock.sent()
    );
    h.get_by_label("Rescan").click();
    h.run_steps(2);
    assert!(mock.sent().contains(&Request::RescanPlugins));
    h.get_by_label("Folders searched").click();
    h.run_steps(2);
    h.get_by_label("/home/u/.clap");

    // below the fold at laptop size: activated as a screen reader would
    h.get_by_label("Reset patch layout").click_accesskit();
    h.run_steps(2);
    assert!(h.state().desktop.routing.is_empty());
}

#[test]
fn a_value_can_be_typed_into_a_level_bar() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
    // the first Level bar is the microphone's
    h.get_all_by_label("Level").next().unwrap().focus();
    h.run_steps(1);
    h.key_press(egui::Key::Enter);
    h.run_steps(2);
    let field = h.get_by_label("Level value");
    assert!(field.is_focused());
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.run_steps(1);
    h.get_by_label("Level value").type_text("-12 dB");
    h.run_steps(1);
    h.key_press(egui::Key::Enter);
    h.run_steps(2);
    let sent = set_nodes(&mock);
    let (node, patch) = sent.last().expect("a level was sent");
    assert_eq!(node, "mic");
    assert_eq!(patch.gain_db, Some(-12.0));
    assert!(h.query_by_label("Level value").is_none(), "typing ended");
}

#[test]
fn a_keyboard_module_sends_notes_from_its_keys() {
    let mock = Mock::default();
    let mut g = mico_graph::default_graph();
    g.nodes.push(Node::new("keys-1", NodeKind::Keyboard));
    let mut h = loaded_with(&mock, 0, g, vec![]);
    h.get_by_label("Keyboard module");
    // tapped as a screen reader would: a short note
    h.get_by_label("Keyboard C4").click_accesskit();
    h.run_steps(2);
    let notes: Vec<_> = mock
        .sent()
        .into_iter()
        .filter_map(|r| match r {
            Request::KeyboardNote {
                keyboard,
                pitch,
                velocity,
            } => Some((keyboard, pitch, velocity)),
            _ => None,
        })
        .collect();
    assert_eq!(
        notes,
        [
            ("keys-1".to_string(), 60, 100),
            ("keys-1".to_string(), 60, 0)
        ]
    );
}

#[test]
fn a_player_has_a_transport_and_a_playlist_to_play_from() {
    let mock = Mock::default();
    let mut g = patch();
    g.nodes.push(Node::new("player-1", NodeKind::player()));
    let mut song = clip("S1", "first song");
    song.board = "player-1".into();
    let mut other = clip("S2", "second song");
    other.board = "player-1".into();
    let mut h = loaded_with(&mock, 0, g, vec![song, other]);
    let sent_player = |mock: &Mock| {
        mock.sent()
            .into_iter()
            .filter_map(|r| match r {
                Request::Player { player, action } => Some((player, action)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    h.get_by_label("Player play").click_accesskit();
    h.get_by_label("Player next").click_accesskit();
    h.run_steps(2);
    assert_eq!(
        sent_player(&mock),
        [
            (
                "player-1".into(),
                mico_ipc::PlayerAction::Play { clip: None }
            ),
            ("player-1".into(), mico_ipc::PlayerAction::Next),
        ]
    );
    // repeat goes through its modes as a patch edit
    h.get_by_label("Repeat all").click_accesskit();
    h.run_steps(2);
    assert!(matches!(
        applied(&mock).node("player-1").unwrap().kind,
        NodeKind::Player { settings, .. } if settings.repeat == mico_graph::Repeat::One
    ));
    // its tab lists the tracks; a click plays one
    tab(&mut h, "Player");
    h.get_by_label("second song").click_accesskit();
    h.run_steps(2);
    assert_eq!(
        sent_player(&mock).last().unwrap(),
        &(
            "player-1".to_string(),
            mico_ipc::PlayerAction::Play {
                clip: Some("S2".into())
            }
        )
    );
}
