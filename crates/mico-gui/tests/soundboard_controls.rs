//! Exercise the soundboard and active playback controls through the accessibility tree.
use std::{cell::RefCell, rc::Rc};

use egui::{Modifiers, PointerButton, Pos2, accesskit::Role};
use egui_kittest::{
    Harness,
    kittest::{By, Queryable},
};
use mico_gui::{DaemonLink, Incoming, LinkState, MicoApp};
use mico_ipc::{
    BoardEdit, ClipInfo, Event, PlaybackInfo, PlaybackState, Request, RetriggerName, Transport,
};

#[derive(Clone, Default)]
struct Link {
    received: Rc<RefCell<Vec<Incoming>>>,
    sent: Rc<RefCell<Vec<Request>>>,
}

impl DaemonLink for Link {
    fn send(&mut self, request: Request) {
        self.sent.borrow_mut().push(request);
    }

    fn poll(&mut self) -> Vec<Incoming> {
        std::mem::take(&mut *self.received.borrow_mut())
    }

    fn state(&self) -> LinkState {
        LinkState::Connected {
            backend: "test".into(),
        }
    }

    fn set_power(&mut self, _on: bool) {}
}

impl Link {
    fn emit(&self, event: Event) {
        self.received.borrow_mut().push(Incoming::Event(event));
    }
}

fn clip(bank: &str) -> ClipInfo {
    ClipInfo {
        id: "bed".into(),
        name: "Night ambience".into(),
        file: "bed.wav".into(),
        gain_db: -6.0,
        retrigger: RetriggerName::Overlap,
        board: "board".into(),
        bank: bank.into(),
        emoji: Some("🌙".into()),
        color: None,
        hotkey: None,
        duration_secs: 3600.0,
        loaded: true,
        error: None,
        playing: false,
        preparing: None,
        streamed: true,
        favorite: None,
    }
}

/// The window on the default Soundboard's tab.
fn workspace(link: &Link) -> Harness<'static, MicoApp> {
    link.emit(Event::Graph(mico_ipc::GraphInfo {
        graph: mico_graph::default_graph(),
        latency_ms: 0.0,
        problems: vec![],
        applications: vec![],
    }));
    let mut app = MicoApp::new(Box::new(link.clone()));
    app.view = mico_gui::shell::View::Board("board".into());
    let mut ui = Harness::builder()
        .with_size(egui::vec2(1280.0, 800.0))
        .build_ui_state(|ui, app: &mut MicoApp| app.draw(ui), app);
    ui.run_steps(3);
    ui
}

fn pointer(ui: &mut Harness<'static, MicoApp>, pos: Pos2, pressed: bool) {
    let events = &mut ui.input_mut().events;
    events.push(egui::Event::PointerMoved(pos));
    events.push(egui::Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    });
    ui.run_steps(2);
}

#[test]
fn creates_a_named_bank_and_drags_a_pad_to_it() {
    let link = Link::default();
    link.emit(Event::Clips {
        clips: vec![clip("")],
    });
    let mut ui = workspace(&link);
    ui.get_by_label("New bank…").click();
    ui.run_steps(2);
    let field = ui.get(
        By::new()
            .role(Role::TextInput)
            .predicate(|n| n.placeholder() == Some("Bank name")),
    );
    field.click();
    field.type_text("Ambience");
    ui.run_steps(2);
    ui.get_by_label("Create bank").click();
    ui.run_steps(2);
    assert!(link.sent.borrow().contains(&Request::EditBoard {
        edit: BoardEdit::Create {
            name: "Ambience".into(),
        },
    }));

    link.emit(Event::Banks {
        names: vec!["Ambience".into()],
    });
    ui.run_steps(2);
    let pad = ui.get_by_label("Night ambience").rect().center();
    let tab = ui.get_by_label("Ambience").rect().center();
    pointer(&mut ui, pad, true);
    for step in [0.25, 0.75, 1.0] {
        let pos = pad.lerp(tab, step);
        ui.input_mut().events.push(egui::Event::PointerMoved(pos));
        ui.run_steps(2);
    }
    pointer(&mut ui, tab, false);
    assert!(link.sent.borrow().contains(&Request::EditBoard {
        edit: BoardEdit::MovePad {
            clip: "bed".into(),
            bank: "Ambience".into(),
            before: None,
        },
    }));
    assert!(
        !link
            .sent
            .borrow()
            .iter()
            .any(|r| matches!(r, Request::Play { .. }))
    );

    link.emit(Event::Clips {
        clips: vec![clip("Ambience")],
    });
    ui.run_steps(2);
    assert!(ui.query_by_label("Night ambience").is_none());
    ui.get_by_label("Ambience").click();
    ui.run_steps(2);
    ui.get_by_label("Night ambience").click();
    ui.run_steps(2);
    assert!(link.sent.borrow().contains(&Request::Play {
        clip: "bed".into(),
        gain_db: None,
        board: None,
    }));
}

#[test]
fn an_overlapping_pad_has_independent_transport_rows() {
    let link = Link::default();
    link.emit(Event::Clips {
        clips: vec![clip("")],
    });
    let voice = PlaybackInfo {
        id: 15,
        clip: "bed".into(),
        duration_secs: 3600.0,
        position_secs: 18.0,
        state: PlaybackState::Playing,
        looping: false,
        gain_db: -6.0,
        board: "board".into(),
        underruns: 0,
    };
    link.emit(Event::Playbacks {
        playbacks: vec![
            voice.clone(),
            PlaybackInfo {
                id: 28,
                position_secs: 1840.0,
                state: PlaybackState::Paused,
                ..voice
            },
        ],
    });
    let mut ui = workspace(&link);
    ui.get_by_label("0:18 / 1:00:00");
    ui.get_by_label("30:40 / 1:00:00");
    ui.get_by_label("Pause").click();
    ui.run_steps(2);
    ui.get_by_label("Resume").click();
    ui.run_steps(2);
    let controls: Vec<_> = link
        .sent
        .borrow()
        .iter()
        .filter(|r| matches!(r, Request::Transport { .. }))
        .cloned()
        .collect();
    assert_eq!(
        controls,
        [
            Request::Transport {
                playback: 15,
                action: Transport::Pause,
            },
            Request::Transport {
                playback: 28,
                action: Transport::Resume,
            },
        ]
    );
}

#[test]
fn the_deck_asks_for_waveforms_seeks_on_them_and_fades_instances() {
    let link = Link::default();
    link.emit(Event::Clips {
        clips: vec![ClipInfo {
            playing: true,
            ..clip("")
        }],
    });
    let voice = PlaybackInfo {
        id: 15,
        clip: "bed".into(),
        duration_secs: 3600.0,
        position_secs: 18.0,
        state: PlaybackState::Playing,
        looping: false,
        gain_db: -6.0,
        board: "board".into(),
        underruns: 0,
    };
    link.emit(Event::Playbacks {
        playbacks: vec![
            voice.clone(),
            PlaybackInfo {
                id: 28,
                ..voice.clone()
            },
            PlaybackInfo {
                id: 40,
                board: "elsewhere".into(),
                ..voice
            },
        ],
    });
    let mut ui = workspace(&link);
    let asked = link
        .sent
        .borrow()
        .iter()
        .filter(|r| matches!(r, Request::Waveform { clip } if clip == "bed"))
        .count();
    assert_eq!(asked, 1, "one request per clip, not per instance or frame");
    link.received
        .borrow_mut()
        .push(Incoming::Reply(mico_ipc::Response::Waveform {
            clip: "bed".into(),
            peaks: vec![128; 256],
        }));
    ui.run_steps(2);

    // the other board's instance is not on this deck
    assert_eq!(ui.get_all_by_label("Seek Night ambience").count(), 2);
    let wave = ui
        .get_all_by_label("Seek Night ambience")
        .next()
        .unwrap()
        .rect();
    pointer(&mut ui, wave.center(), true);
    pointer(&mut ui, wave.center(), false);
    let seeks: Vec<f64> = link
        .sent
        .borrow()
        .iter()
        .filter_map(|r| match r {
            Request::Transport {
                playback: 15,
                action: Transport::Seek { secs },
            } => Some(*secs),
            _ => None,
        })
        .collect();
    assert_eq!(seeks.len(), 1, "{seeks:?}");
    assert!(
        (seeks[0] - 1800.0).abs() < 60.0,
        "seek to the middle: {}",
        seeks[0]
    );

    ui.get_all_by_label("Fade").next().unwrap().click();
    ui.run_steps(2);
    ui.get_by_label("Fade all").click();
    ui.run_steps(2);
    let fades: Vec<_> = link
        .sent
        .borrow()
        .iter()
        .filter_map(|r| match r {
            Request::Transport {
                playback,
                action: Transport::FadeOut { secs },
            } => Some((*playback, *secs)),
            _ => None,
        })
        .collect();
    assert_eq!(fades, [(15, 2.0), (15, 2.0), (28, 2.0)]);
}

#[test]
fn next_play_level_is_added_to_the_pads_played_next() {
    let link = Link::default();
    link.emit(Event::Clips {
        clips: vec![clip("")],
    });
    let mut ui = workspace(&link);
    for _ in 0..10 {
        ui.get_by_label("Next play").decrement_accesskit();
        ui.run_steps(1);
    }
    ui.get_by_label("Night ambience").click();
    ui.run_steps(2);
    let plays: Vec<_> = link
        .sent
        .borrow()
        .iter()
        .filter_map(|r| match r {
            Request::Play { gain_db, .. } => Some(*gain_db),
            _ => None,
        })
        .collect();
    assert_eq!(plays.len(), 1);
    let db = plays[0].expect("a level offset");
    assert!(db < -1.0 && db > -10.0, "{db}");
}

#[test]
fn a_value_bar_takes_a_typed_value_and_resets_with_ctrl_click() {
    let link = Link::default();
    link.emit(Event::Clips {
        clips: vec![clip("")],
    });
    let mut ui = workspace(&link);
    let bar = ui.get_by_label("Next play").rect().center();
    // both clicks in one frame: a double-click
    ui.input_mut().events.push(egui::Event::PointerMoved(bar));
    for pressed in [true, false, true, false] {
        ui.input_mut().events.push(egui::Event::PointerButton {
            pos: bar,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
    }
    ui.run_steps(2);
    for n in ui.query_all(By::new().role(Role::TextInput)) {
        eprintln!(
            "input {:?} focused {}",
            egui_kittest::kittest::NodeT::accesskit_node(&n).label(),
            n.is_focused()
        );
    }
    let field = ui.get_by_label("Next play value");
    assert!(field.is_focused());
    ui.key_press_modifiers(Modifiers::COMMAND, egui::Key::A);
    ui.run_steps(1);
    ui.get_by_label("Next play value").type_text("-4.5");
    ui.run_steps(1);
    ui.key_press(egui::Key::Enter);
    ui.run_steps(2);
    ui.get_by_label("Night ambience").click();
    ui.run_steps(2);
    ui.get_by_label("Next play")
        .click_modifiers(Modifiers::COMMAND);
    ui.run_steps(2);
    ui.get_by_label("Night ambience").click();
    ui.run_steps(2);
    let plays: Vec<_> = link
        .sent
        .borrow()
        .iter()
        .filter_map(|r| match r {
            Request::Play { gain_db, .. } => Some(*gain_db),
            _ => None,
        })
        .collect();
    assert_eq!(plays, [Some(-4.5), None]);
}
