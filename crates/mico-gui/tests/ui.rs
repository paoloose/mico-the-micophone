//! UI tests: the window is driven through AccessKit (like a screen reader would) against a
//! mock daemon connection that records the requests it is asked to send.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use egui_kittest::Harness;
use egui_kittest::kittest::{By, NodeT, Queryable};
use mico_gui::desktop::{Cell, Desktop, Layout, SectionId};
use mico_gui::{DaemonLink, Incoming, LinkState, MicoApp};
use mico_ipc::{
    ClipInfo, Device, EffectInfo, EffectStatus, Event, Level, MuteTarget, ParamInfo, ParamKind,
    Request, Response, RetriggerName, RouteName, Status, Switch, Target, Widget,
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
        route: RouteName::Both,
        hotkey: Some("Ctrl+Alt+1".into()),
        color: Some("#ff8800".into()),
        duration_secs: 1.5,
        loaded: true,
        error: None,
        playing: false,
        preparing: None,
        streamed: false,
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

fn plugin(id: &str) -> SectionId {
    SectionId::Plugin(id.into())
}

fn loaded(mock: &Mock, consumers: u32) -> Harness<'static, MicoApp> {
    mock.push(Incoming::Event(Event::Status(status(consumers, vec![]))));
    mock.push(Incoming::Event(Event::Clips {
        clips: vec![clip("A1", "airhorn"), clip("B2", "bruh")],
    }));
    mock.push(Incoming::Event(Event::Devices {
        devices: vec![
            dev("alsa_input.snowball", "Blue Snowball", "source", "alsa"),
            dev("bluez_output.q30", "soundcore Q30", "sink", "bluez5"),
        ],
    }));
    harness(mock)
}

#[test]
fn empty_library_explains_how_to_add_clips() {
    let mock = Mock::default();
    mock.push(Incoming::Event(Event::Status(status(0, vec![]))));
    let h = harness(&mock);
    h.get_by_label_contains("No clips yet");
    h.get_by_label("Add clips…");
}

#[test]
fn clicking_a_pad_plays_the_clip() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
    h.get_by_label("airhorn").click();
    h.run_steps(2);
    assert!(
        mock.sent().contains(&Request::Play {
            clip: "A1".into(),
            gain_db: None,
            route: None
        }),
        "{:?}",
        mock.sent()
    );
}

#[test]
fn stop_all_button_stops_everything() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
    h.get_by_label("Stop all").click();
    h.run_steps(2);
    assert!(mock.sent().contains(&Request::StopAll));
}

#[test]
fn mute_button_toggles_the_microphone() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
    h.get_by_label("Mute mic").click();
    h.run_steps(2);
    assert!(mock.sent().contains(&Request::SetMute {
        target: MuteTarget::Mic,
        state: Switch::Toggle
    }));
    // the daemon confirms: the button flips to "Unmute"
    let mut s = status(0, vec![]);
    s.mic_muted = true;
    mock.push(Incoming::Event(Event::Status(s)));
    h.run_steps(2);
    h.get_by_label("Unmute mic");
}

#[test]
fn hear_clips_checkbox_mutes_the_monitor() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
    h.get_by_label("Hear clips in my headphones").click();
    h.run_steps(2);
    assert!(mock.sent().contains(&Request::SetMute {
        target: MuteTarget::Monitor,
        state: Switch::On
    }));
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
}

#[test]
fn the_status_opens_session_details() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 1);
    h.get_by_label("On air").click();
    h.run_steps(3);
    h.get_by_label("Session details");
    h.get_by_label("1 app is using Mico Mic");
    h.get_by_label("Blue Snowball");
    h.get_by_label("6.8 ms engine latency");
    // the diagnostics moved here
    assert!(mock.sent().contains(&Request::Doctor));
    h.get_by_label("Close").click();
    h.run_steps(2);
    assert!(!h.state().session_open);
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
fn current_devices_are_shown() {
    let mock = Mock::default();
    let h = loaded(&mock, 0);
    // combo boxes expose the selection as their value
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
    mock.push(Incoming::Event(Event::ClipEnded { clip: "B2".into() }));
    h.run_steps(2);
    assert!(!h.state().clips.iter().any(|c| c.playing));
}

#[test]
fn editing_a_clip_sends_an_update() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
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
            assert_eq!(patch.hotkey, Some(Some("Ctrl+Alt+1".into())));
        }
        _ => unreachable!(),
    }
    assert!(h.state().editor.is_none());
}

#[test]
fn removing_a_clip_asks_for_confirmation() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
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
            name: None
        }]
    );
    h.get_by_label_contains("not a supported audio file");
}

#[test]
fn imported_clip_reply_adds_a_pad() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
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
fn add_section_opens_the_plugin_picker() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
    h.get_by_label("Add section").click();
    h.run_steps(2);
    h.get_by_label("Plugin…").click();
    h.run_steps(2);
    assert!(
        mock.sent().contains(&Request::ListPlugins),
        "{:?}",
        mock.sent()
    );
    assert!(h.state().fx.picker_open, "picker opened");
}

#[test]
fn default_layout_shows_the_four_sections() {
    let mock = Mock::default();
    let h = loaded(&mock, 0);
    for title in ["Microphone", "Output", "Soundboard", "Now Playing"] {
        h.get_by_label(title);
    }
    assert!(!h.state().ws.stacked, "1280×800 shows the grid");
    assert_eq!(h.state().layout(), &Layout::default());
    // transport and the footer are on screen too
    h.get_by_label("Stop all");
    h.get_by_label("Turn off");
}

#[test]
fn section_headers_move_and_resize_without_a_mode_and_persist() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("desktop.toml");
    let mock = Mock::default();
    mock.push(Incoming::Event(Event::Status(status(0, vec![]))));
    let app = MicoApp::new(Box::new(mock.clone())).with_desktop_file(file.clone());
    let mut h = harness_with(app, LAPTOP);
    h.get_by_label("Microphone").click();
    h.run_steps(2);
    assert_eq!(h.state().ws.focus, Some(SectionId::Microphone));
    let original = Layout::default();
    let board = original.get(&SectionId::Soundboard).unwrap().cell;
    let previous_mic = original.get(&SectionId::Microphone).unwrap().cell;
    h.key_press(egui::Key::ArrowRight);
    h.run_steps(2);
    let mic = |h: &Harness<'static, MicoApp>| {
        h.state().layout().get(&SectionId::Microphone).unwrap().cell
    };
    assert_eq!(mic(&h), board);
    assert_eq!(
        h.state().layout().get(&SectionId::Soundboard).unwrap().cell,
        previous_mic
    );
    // Enlarge the top-left section into occupied rows. The output should make room.
    h.get_by_label("Soundboard").click();
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::ArrowDown);
    h.run_steps(2);
    let saved = Desktop::load(&file);
    let resized = saved.workspace.get(&SectionId::Soundboard).unwrap().cell;
    assert_eq!(resized.h, previous_mic.h + 1);
    assert!(!resized.overlaps(&saved.workspace.get(&SectionId::Output).unwrap().cell));
    // a new window starts from the saved layout; Reset layout restores the default
    drop(h);
    let app = MicoApp::new(Box::new(mock.clone())).with_desktop_file(file.clone());
    let mut h = harness_with(app, LAPTOP);
    assert_eq!(h.state().layout(), &saved.workspace);
    h.get_by_label("Add section").click();
    h.run_steps(2);
    h.get_by_label("Reset layout").click();
    h.run_steps(2);
    assert_eq!(h.state().layout(), &Layout::default());
    assert_eq!(Desktop::load(&file).workspace, Layout::default());
}

#[test]
fn dragging_a_section_title_swaps_two_occupied_slots() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
    let from = h.get_by_label("Microphone").rect().center();
    let to = h.get_by_label("Soundboard").rect().center();
    h.hover_at(from);
    h.run_steps(1);
    h.drag_at(from);
    h.run_steps(1);
    h.hover_at(from.lerp(to, 0.35));
    h.run_steps(2);
    h.hover_at(to);
    h.run_steps(2);
    h.drop_at(to);
    h.run_steps(2);
    let before = Layout::default();
    let after = h.state().layout();
    assert_eq!(
        after.get(&SectionId::Microphone).unwrap().cell,
        before.get(&SectionId::Soundboard).unwrap().cell,
    );
    assert_eq!(
        after.get(&SectionId::Soundboard).unwrap().cell,
        before.get(&SectionId::Microphone).unwrap().cell,
    );
    assert!(mock.sent().is_empty());
}

#[test]
fn escape_cancels_a_section_drag_without_changing_layout() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
    let from = h.get_by_label("Microphone").rect().right_center() - egui::vec2(8.0, 0.0);
    let to = h.get_by_label("Soundboard").rect().center();
    h.hover_at(from);
    h.step();
    h.drag_at(from);
    h.step();
    h.hover_at(to);
    h.run_steps(2);
    h.key_press(egui::Key::Escape);
    h.step();
    h.drop_at(to);
    h.run_steps(2);
    assert_eq!(h.state().layout(), &Layout::default());
    assert!(mock.sent().is_empty());
}

#[test]
fn narrow_section_menu_reorders_without_changing_panel_sizes() {
    let mock = Mock::default();
    mock.push(Incoming::Event(Event::Status(status(0, vec![]))));
    let mut h = harness_with(
        MicoApp::new(Box::new(mock.clone())),
        egui::vec2(480.0, 800.0),
    );
    let original = h.state().layout().clone();
    h.get_by_label("Microphone actions").click();
    h.run_steps(2);
    h.get_by_label("Move later").click();
    h.run_steps(2);
    let layout = h.state().layout();
    let order = layout.reading_order();
    assert_eq!(order[0].section, SectionId::Soundboard);
    assert_eq!(order[1].section, SectionId::Microphone);
    for section in order {
        let before = original.get(&section.section).unwrap().cell;
        assert_eq!((section.cell.w, section.cell.h), (before.w, before.h));
    }
    assert!(mock.sent().is_empty());
}

#[test]
fn a_narrow_window_stacks_sections_and_keeps_the_stored_layout() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("desktop.toml");
    let mut stored = Desktop::default();
    stored.workspace.sections[0].cell = Cell::new(0, 0, 4, 7);
    stored.save(&file).unwrap();
    let mock = Mock::default();
    mock.push(Incoming::Event(Event::Status(status(0, vec![]))));
    let app = MicoApp::new(Box::new(mock.clone())).with_desktop_file(file.clone());
    let mut h = harness_with(app, egui::Vec2::new(600.0, 800.0));
    assert!(h.state().ws.stacked);
    for title in ["Microphone", "Output", "Soundboard", "Now Playing"] {
        h.get_by_label(title);
    }
    // Scrolling the narrow workspace does not rewrite the saved wide layout.
    h.key_press(egui::Key::ArrowDown);
    h.run_steps(2);
    assert_eq!(h.state().layout(), &stored.workspace);
    assert_eq!(Desktop::load(&file), stored);
    // widening brings the grid back as stored
    h.set_size(LAPTOP);
    h.run_steps(2);
    assert!(!h.state().ws.stacked);
    assert_eq!(h.state().layout(), &stored.workspace);
}

#[test]
fn two_plugin_instances_have_independent_sections() {
    let mock = Mock::default();
    with_gates(&mock);
    let mut h = loaded(&mock, 0);
    let (b, c) = {
        let l = h.state().layout();
        (
            l.get(&plugin("B")).expect("B placed").clone(),
            l.get(&plugin("C")).expect("C placed").clone(),
        )
    };
    assert!(!b.hidden && !c.hidden);
    assert!(!b.cell.overlaps(&c.cell));
    for p in &h.state().layout().sections {
        for q in &h.state().layout().sections {
            assert!(
                p.section == q.section || !p.cell.overlaps(&q.cell),
                "{p:?} / {q:?}"
            );
        }
    }
    // in chain order, top-down
    assert!(b.cell.y < c.cell.y);
    h.get_by_label("Input Sensitivity");
    h.get_by_label("Input Sensitivity 2");
    let mut values: Vec<f64> = h
        .query_all(thresholds())
        .map(|n| n.accesskit_node().numeric_value().unwrap())
        .collect();
    values.sort_by(f64::total_cmp);
    assert_eq!(values, vec![-50.0, -38.0]);
    // clicking the second one's threshold changes only that instance
    let second = h
        .query_all(thresholds())
        .find(|n| n.accesskit_node().numeric_value() == Some(-50.0))
        .unwrap();
    second.click();
    h.run_steps(2);
    let params: Vec<String> = mock
        .sent()
        .into_iter()
        .filter_map(|r| match r {
            Request::SetEffectParam { effect, .. } => Some(effect),
            _ => None,
        })
        .collect();
    assert!(
        !params.is_empty() && params.iter().all(|e| e == "C"),
        "{params:?}"
    );
}

#[test]
fn section_actions_hide_bypass_and_remove_are_distinct() {
    let mock = Mock::default();
    with_gates(&mock);
    let mut h = loaded(&mock, 0);
    let actions = |h: &mut Harness<'static, MicoApp>, section: &str, item: &str| {
        h.get_by_label(&format!("{section} actions")).click();
        h.run_steps(2);
        h.get_by_label(item).click();
        h.run_steps(2);
    };

    // Bypass: only the enabled switch, nothing about the layout
    actions(&mut h, "Input Sensitivity", "Bypass plugin");
    assert!(mock.sent().contains(&Request::SetEffectEnabled {
        effect: "B".into(),
        on: false
    }));
    actions(&mut h, "Input Sensitivity 2", "Turn plugin on");
    assert!(mock.sent().contains(&Request::SetEffectEnabled {
        effect: "C".into(),
        on: true
    }));
    assert!(h.state().layout().sections.iter().all(|p| !p.hidden));

    // Hide: layout only, no request
    let before = mock.sent().len();
    actions(&mut h, "Input Sensitivity", "Hide section");
    assert_eq!(mock.sent().len(), before, "{:?}", &mock.sent()[before..]);
    assert!(h.state().layout().get(&plugin("B")).unwrap().hidden);
    assert!(h.query_by_label("Input Sensitivity").is_none());
    // and back from Add section
    h.get_by_label("Add section").click();
    h.run_steps(2);
    h.get_by_label("Show Input Sensitivity").click();
    h.run_steps(2);
    assert!(!h.state().layout().get(&plugin("B")).unwrap().hidden);

    // fixed sections hide the same way
    actions(&mut h, "Now Playing", "Hide section");
    assert!(
        h.state()
            .layout()
            .get(&SectionId::NowPlaying)
            .unwrap()
            .hidden
    );

    // Remove: the graph edit, and the section goes with it
    actions(&mut h, "Input Sensitivity 2", "Remove plugin");
    assert!(
        mock.sent()
            .contains(&Request::RemoveEffect { effect: "C".into() })
    );
    mock.push(Incoming::Event(Event::Effects {
        effects: h
            .state()
            .fx
            .effects
            .iter()
            .filter(|effect| effect.id != "C")
            .cloned()
            .collect(),
    }));
    h.run_steps(2);
    assert!(h.state().layout().get(&plugin("C")).is_none());
    assert!(h.query_by_label("Input Sensitivity 2").is_none());
}

#[test]
fn a_plugin_opens_in_its_own_window() {
    let mock = Mock::default();
    with_gates(&mock);
    let mut h = loaded(&mock, 0);
    h.get_by_label("Input Sensitivity 2 actions").click();
    h.run_steps(2);
    h.get_by_label("Open in window").click();
    h.run_steps(3);
    assert!(h.state().fx.inspectors.contains("C"));
    assert!(h.query_by_label("Input Sensitivity 2 actions").is_none());
    assert_eq!(h.query_all(thresholds()).count(), 2);
    h.get_by_label("Close").click();
    h.run_steps(2);
    assert!(h.state().fx.inspectors.is_empty());
}

#[test]
fn the_picker_shows_where_a_plugin_goes() {
    let mock = Mock::default();
    with_gates(&mock);
    let mut h = loaded(&mock, 0);
    h.get_by_label("Add section").click();
    h.run_steps(2);
    h.get_by_label("Plugin…").click();
    h.run_steps(2);
    assert!(h.state().fx.picker_open);
    h.get_by_label("Adds after Input Sensitivity 2, before Mico Mic");
}

#[test]
fn routing_view_has_a_slot_and_detaches() {
    let mock = Mock::default();
    mock.push(Incoming::Event(Event::Graph(mico_ipc::GraphInfo {
        graph: mico_graph::default_graph(),
        latency_ms: 0.0,
        problems: Vec::new(),
        applications: Vec::new(),
    })));
    let mut h = loaded(&mock, 0);
    h.get_by_label("Routing").click();
    h.run_steps(2);
    h.get_by_label("Active routing");
    h.get_by_label("Open in window").click();
    h.run_steps(3);
    assert!(h.state().routing_detached);
    assert_eq!(h.state().view, mico_gui::shell::View::Workspace);
    h.get_by_label("Bring back").click();
    h.run_steps(2);
    assert!(!h.state().routing_detached);
}

#[test]
fn routing_adds_an_output_only_application_and_renames_it() {
    use mico_graph::{Application, NodeKind};

    let mock = Mock::default();
    mock.push(Incoming::Event(Event::Graph(mico_ipc::GraphInfo {
        graph: mico_graph::default_graph(),
        latency_ms: 0.0,
        problems: vec![],
        applications: vec![Application {
            id: "app:Player".into(),
            name: "Player".into(),
            title: None,
        }],
    })));
    let mut h = loaded(&mock, 0);
    h.get_by_label("Routing").click();
    h.run_steps(2);
    h.get_by_label("Add application…").click();
    h.run_steps(2);
    h.get_by_label("Player").click();
    h.run_steps(2);
    h.get_by_label("Apply the draft to capture playback");
    let name = h.get_by_role(egui::Role::TextInput);
    name.click();
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.get_by_role(egui::Role::TextInput)
        .type_text("Music player");
    h.key_press(egui::Key::Enter);
    h.run_steps(2);
    h.get_by_label("Apply").click();
    h.run_steps(2);
    assert!(
        mock.sent()
            .iter()
            .any(|req| matches!(req, Request::ApplyGraph { graph, .. }
        if graph.nodes.iter().any(|node| matches!(&node.kind, NodeKind::Application { application }
            if application.id == "app:Player") && node.title() == "Music player"
                && node.kind.inputs().is_empty() && node.kind.outputs()[0].channels == 2)))
    );
}

#[test]
fn routing_shortcuts_undo_and_redo_a_draft_before_apply() {
    let mock = Mock::default();
    let graph = mico_graph::default_graph();
    mock.push(Incoming::Event(Event::Graph(mico_ipc::GraphInfo {
        graph: graph.clone(),
        latency_ms: 0.0,
        problems: Vec::new(),
        applications: Vec::new(),
    })));
    let mut h = loaded(&mock, 0);
    h.get_by_label("Routing").click();
    h.run_steps(2);
    h.get_by_label("Add mix").click();
    h.run_steps(2);
    h.get_by_label("Editing draft");
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Z);
    h.run_steps(2);
    h.get_by_label("Active routing");
    h.key_press_modifiers(
        egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
        egui::Key::Z,
    );
    h.run_steps(2);
    h.get_by_label("Editing draft");
    assert!(
        !mock
            .sent()
            .iter()
            .any(|r| matches!(r, Request::ApplyGraph { .. }))
    );
    h.get_by_label("Apply").click();
    h.run_steps(2);
    assert!(mock.sent().iter().any(|r| matches!(r,
        Request::ApplyGraph { base_revision, graph: draft, accept_warnings: false }
        if *base_revision == graph.revision && draft.nodes.len() == graph.nodes.len() + 1
    )));
    mock.push(Incoming::Reply(Response::Graph(mico_ipc::GraphInfo {
        graph,
        latency_ms: 0.0,
        problems: Vec::new(),
        applications: Vec::new(),
    })));
    mock.push(Incoming::Error("Unrelated request failed".into()));
    h.run_steps(2);
    h.get_by_label("Applying changes…");

    mock.push(Incoming::GraphApplied(Err("Routing changed".into())));
    h.run_steps(2);
    h.get_by_label("Editing draft");
    h.get_by_label("Changes are waiting to be applied");
}

#[test]
fn reset_routing_stages_defaults_and_requires_apply_even_with_live_apply_enabled() {
    let mock = Mock::default();
    let mut graph = mico_graph::default_graph();
    graph.revision = 17;
    let default = graph.clone();
    graph.links[0].gain_db = -12.0;
    graph
        .nodes
        .push(mico_graph::Node::new("extra", mico_graph::NodeKind::Mix));
    mock.push(Incoming::Event(Event::Graph(mico_ipc::GraphInfo {
        graph,
        latency_ms: 0.0,
        problems: Vec::new(),
        applications: Vec::new(),
    })));
    let mut h = loaded(&mock, 0);
    h.get_by_label("Routing").click();
    h.run_steps(2);
    h.get_by_label("Live apply").click();
    h.get_by_label("Reset routing").click();
    h.run_steps(2);
    h.get_by_label("Editing draft");
    h.get_by_label("Undo").click();
    h.run_steps(2);
    h.get_by_label("Active routing");
    h.get_by_label("Redo").click();
    h.run_steps(2);
    h.get_by_label("Editing draft");
    assert!(
        !mock
            .sent()
            .iter()
            .any(|req| matches!(req, Request::ApplyGraph { .. }))
    );

    h.get_by_label("Apply").click();
    h.run_steps(2);
    assert!(mock.sent().iter().any(|req| matches!(
        req, Request::ApplyGraph { base_revision: 17, graph, accept_warnings: false }
        if *graph == default
    )));
}
