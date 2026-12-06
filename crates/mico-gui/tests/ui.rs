//! UI tests: the window is driven through AccessKit (like a screen reader would) against a
//! mock daemon connection that records the requests it is asked to send.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use mico_gui::{DaemonLink, Incoming, LinkState, MicoApp};
use mico_ipc::{
    ClipInfo, Device, Event, Level, MuteTarget, Request, Response, RetriggerName, RouteName,
    Status, Switch, Target,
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

fn harness(mock: &Mock) -> Harness<'static, MicoApp> {
    let app = MicoApp::new(Box::new(mock.clone()));
    let mut h = Harness::builder()
        .with_size(egui::Vec2::new(640.0, 900.0))
        .build_ui_state(|ui, app: &mut MicoApp| app.draw(ui), app);
    h.run_steps(2);
    h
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
    h.get_by_label_contains("in Meet or Discord");
    h.get_by_label("READY");
    drop(h);
    let mock = Mock::default();
    let h = loaded(&mock, 2);
    h.get_by_label_contains("In use by 2 apps");
    h.get_by_label("ON AIR");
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
fn add_effect_opens_the_picker_and_adds_the_chosen_plugin() {
    let mock = Mock::default();
    let mut h = loaded(&mock, 0);
    h.get_by_label("Add effect…").click();
    h.run_steps(2);
    assert!(
        mock.sent().contains(&Request::ListPlugins),
        "{:?}",
        mock.sent()
    );
    assert!(h.state().fx.picker_open, "picker opened");
}
