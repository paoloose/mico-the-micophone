use super::*;

fn plugin(id: &str) -> Node {
    Node::new(id, NodeKind::plugin(format!("clap:test.{id}")))
}

fn legacy(ids: &[&str]) -> Vec<LegacyEffect> {
    ids.iter()
        .map(|id| LegacyEffect {
            id: id.to_string(),
            plugin: format!("clap:test.{id}"),
            enabled: *id != "b",
            params: [("threshold".to_string(), -45.0)].into(),
        })
        .collect()
}

fn codes(g: &Graph) -> Vec<ProblemCode> {
    validate(g).into_iter().map(|p| p.code).collect()
}

fn hear_myself() -> LegacyLevels {
    LegacyLevels {
        mic_to_monitor_db: -12.0,
        ..LegacyLevels::default()
    }
}

#[test]
fn default_graph_is_three_cables() {
    let g = default_graph();
    assert_eq!(validate(&g), vec![]);
    assert_eq!(g.links.len(), 3);
    assert!(g.reaches(&Endpoint::new(MIC, "out"), CALL));
    assert!(!g.reaches(&Endpoint::new(MIC, "out"), HEADPHONES));
    assert!(g.reaches(&Endpoint::new(BOARD, "out"), CALL));
    assert!(g.reaches(&Endpoint::new(BOARD, "out"), HEADPHONES));
    assert_eq!(g.node(HEADPHONES).unwrap().title(), "Headphones");
    assert_eq!(mic_chain(&g).unwrap(), Vec::<String>::new());
}

#[test]
fn legacy_profile_keeps_order_params_bypass_levels_and_wet_monitor() {
    let levels = LegacyLevels {
        mic_db: -2.0,
        clips_to_mic_db: -6.0,
        clips_to_monitor_db: -9.0,
        master_db: -1.0,
        monitor_muted: true,
        ..hear_myself()
    };
    let g = from_legacy(&legacy(&["a", "b", "c"]), &levels, LegacyRoutes::default());
    assert_eq!(validate(&g), vec![]);
    assert_eq!(mic_chain(&g).unwrap(), ["a", "b", "c"]);
    let b = g.node("b").unwrap();
    assert!(!b.enabled);
    let NodeKind::Plugin { params, .. } = &b.kind else {
        panic!()
    };
    assert_eq!(params["threshold"], -45.0);
    // no default mixes are left: the outputs sum
    assert!(g.nodes.iter().all(|n| n.kind != NodeKind::Mix));
    assert_eq!(g.node(MIC).unwrap().kind.gain_db(), Some(-2.0));
    assert_eq!(g.node(CALL).unwrap().kind.gain_db(), Some(-1.0));
    assert!(!g.node(HEADPHONES).unwrap().enabled);
    // the call and "hear myself" both leave the last effect
    let hear = g.link("hear-myself").unwrap();
    assert_eq!(hear.from, Endpoint::new("c", "out"));
    assert_eq!(hear.to, Endpoint::new(HEADPHONES, "in"));
    assert_eq!(hear.gain_db, -12.0);
    let call = g.link("mic-call").unwrap();
    assert_eq!(
        (&call.from, &call.to.node),
        (&Endpoint::new("c", "out"), &CALL.into())
    );
    assert_eq!(g.link("board-call").unwrap().gain_db, -6.0);
    let hp = g.link("board-headphones").unwrap();
    assert_eq!((hp.from.port.as_str(), hp.gain_db), ("out", -9.0));
    // TOML round trip keeps it
    let back: Graph = toml::from_str(&toml::to_string(&g).unwrap()).unwrap();
    assert_eq!(back, g);
}

#[test]
fn hear_myself_off_leaves_no_cable() {
    let g = from_legacy(&[], &LegacyLevels::default(), LegacyRoutes::default());
    assert!(g.link("hear-myself").is_none());
    assert_eq!(validate(&g), vec![]);
    // a v0.1 profile with default levels is the fresh-install patch
    assert_eq!(g.structure(), default_graph().structure());
}

#[test]
fn one_sided_clips_get_their_own_boards() {
    let routes = LegacyRoutes {
        mic_only: true,
        monitor_only: true,
    };
    let g = from_legacy(&[], &LegacyLevels::default(), routes);
    assert_eq!(validate(&g), vec![]);
    let private = Endpoint::new(BOARD_PRIVATE, "out");
    assert!(g.reaches(&private, HEADPHONES) && !g.reaches(&private, CALL));
    let call_only = Endpoint::new(BOARD_CALL_ONLY, "out");
    assert!(g.reaches(&call_only, CALL) && !g.reaches(&call_only, HEADPHONES));
    let private_gain = g.links_from(BOARD_PRIVATE).next().unwrap().gain_db;
    assert_eq!(private_gain, -6.0);
    assert_eq!(g.boards().count(), 3);
}

#[test]
fn one_sided_board_feeding_an_effect_sums_into_it() {
    // v1: board:headphones → plugin → headphones mix
    let mut g = v1_default_graph();
    insert_on_link(&mut g, "board-headphones", plugin("fx")).unwrap();
    let routes = LegacyRoutes {
        monitor_only: true,
        ..LegacyRoutes::default()
    };
    migrate_v1(&mut g, &LegacyLevels::default(), routes);
    assert_eq!(validate(&g), vec![]);
    // both boards sum straight into the effect's input
    assert_eq!(g.links_to("fx").count(), 2);
    assert!(g.reaches(&Endpoint::new(BOARD_PRIVATE, "out"), "fx"));
    assert!(g.reaches(&Endpoint::new(BOARD, "out"), "fx"));
}

#[test]
fn a_v1_routing_file_loads_and_migrates() {
    let v1 = r#"
        revision = 7
        [[node]]
        id = "mic"
        kind = "microphone"
        [[node]]
        id = "board"
        kind = "soundboard"
        [[node]]
        id = "gate"
        kind = "plugin"
        plugin = "clap:test.gate"
        enabled = false
        params = { threshold = -40.0 }
        [[node]]
        id = "call-mix"
        kind = "mix"
        label = "Call mix"
        [[node]]
        id = "headphones-mix"
        kind = "mix"
        [[node]]
        id = "call"
        kind = "mico_mic"
        [[node]]
        id = "headphones"
        kind = "headphones"
        [[link]]
        id = "mic-gate"
        from = "mic:out"
        to = "gate:in"
        [[link]]
        id = "mic-call"
        from = "gate:out"
        to = "call-mix:in"
        gain_db = -2.0
        [[link]]
        id = "board-call"
        from = "board:call"
        to = "call-mix:in"
        [[link]]
        id = "call-out"
        from = "call-mix:out"
        to = "call:in"
        [[link]]
        id = "board-headphones"
        from = "board:headphones"
        to = "headphones-mix:in"
        [[link]]
        id = "hear-myself"
        from = "gate:out"
        to = "headphones-mix:in"
        level = "mic_to_monitor"
        [[link]]
        id = "headphones-out"
        from = "headphones-mix:out"
        to = "headphones:in"
    "#;
    let mut g: Graph = toml::from_str(v1).unwrap();
    assert!(codes(&g).contains(&ProblemCode::BadLevel));
    assert!(!g.node("gate").unwrap().enabled);
    migrate_v1(&mut g, &hear_myself(), LegacyRoutes::default());
    assert_eq!(validate(&g), vec![]);
    assert_eq!(g.revision, 7);
    assert_eq!(g.link("mic-call").unwrap().to, Endpoint::new(CALL, "in"));
    assert_eq!(g.link("mic-call").unwrap().gain_db, -2.0);
    assert_eq!(g.link("hear-myself").unwrap().gain_db, -12.0);
    assert!(!toml::to_string(&g).unwrap().contains("level"));
}

#[test]
fn chain_edits_round_trip() {
    let mut g = from_legacy(
        &legacy(&["a", "b", "c"]),
        &hear_myself(),
        LegacyRoutes::default(),
    );
    chain_move(&mut g, "c", 0).unwrap();
    assert_eq!(mic_chain(&g).unwrap(), ["c", "a", "b"]);
    chain_move(&mut g, "c", 9).unwrap();
    assert_eq!(mic_chain(&g).unwrap(), ["a", "b", "c"]);
    chain_insert(&mut g, 1, plugin("x")).unwrap();
    assert_eq!(mic_chain(&g).unwrap(), ["a", "x", "b", "c"]);
    for id in ["a", "x", "b", "c"] {
        chain_remove(&mut g, id).unwrap();
        assert_eq!(validate(&g), vec![], "after removing {id}");
    }
    assert_eq!(
        g.link("hear-myself").unwrap().from,
        Endpoint::new(MIC, "out")
    );
    assert_eq!(g.nodes.len(), default_graph().nodes.len());
}

#[test]
fn branched_chain_is_ambiguous_with_a_way_out() {
    let mut g = from_legacy(
        &legacy(&["a"]),
        &LegacyLevels::default(),
        LegacyRoutes::default(),
    );
    // parallel branch: mic → p → Mico Mic
    g.nodes.push(plugin("p"));
    g.links
        .push(Link::new("branch-in", (MIC, "out"), ("p", "in")));
    g.links
        .push(Link::new("branch-out", ("p", "out"), (CALL, "in")));
    assert_eq!(validate(&g), vec![]);
    let e = mic_chain(&g).unwrap_err();
    assert!(
        matches!(&e, ChainError::Ambiguous(m) if m.contains("--on")),
        "{e}"
    );
    insert_on_link(&mut g, "branch-out", plugin("q")).unwrap();
    assert_eq!(validate(&g), vec![]);
    assert!(g.reaches(&Endpoint::new("q", "out"), CALL));
}

#[test]
fn rejects_cycles_and_missing_endpoints() {
    let mut g = from_legacy(
        &legacy(&["a", "b"]),
        &LegacyLevels::default(),
        LegacyRoutes::default(),
    );
    g.links.push(Link::new("loop", ("b", "out"), ("a", "in")));
    let c = codes(&g);
    assert!(c.contains(&ProblemCode::Cycle), "{c:?}");
    let cyc = validate(&g)
        .into_iter()
        .find(|p| p.code == ProblemCode::Cycle)
        .unwrap();
    assert!(cyc.node.is_some());

    let mut g = default_graph();
    g.links.push(Link::new("x", ("ghost", "out"), (CALL, "in")));
    g.links.push(Link::new("y", (BOARD, "nope"), (CALL, "in")));
    g.links.push(Link::new("z", (CALL, "in"), (MIC, "out")));
    let p = validate(&g);
    for (code, link) in [
        (ProblemCode::UnknownNode, "x"),
        (ProblemCode::UnknownPort, "y"),
        (ProblemCode::UnknownPort, "z"),
    ] {
        assert!(
            p.iter()
                .any(|p| p.code == code && p.link.as_deref() == Some(link)),
            "{code:?} {link}: {p:?}"
        );
    }

    let mut g = default_graph();
    g.nodes.retain(|n| n.id != CALL);
    assert!(codes(&g).contains(&ProblemCode::MissingNode));
}

#[test]
fn outputs_sum_and_fan_out_and_most_nodes_are_optional() {
    let mut g = default_graph();
    let second = g.add_node(NodeKind::soundboard());
    assert_eq!(second, "board-1");
    g.connect(&Endpoint::new(&second, "out"), &Endpoint::new(CALL, "in"));
    g.connect(
        &Endpoint::new(&second, "out"),
        &Endpoint::new(HEADPHONES, "in"),
    );
    let fx = g.add_node(NodeKind::plugin("clap:test.fx"));
    let gain = g.add_node(NodeKind::gain());
    let meter = g.add_node(NodeKind::meter());
    g.add_node(NodeKind::Note {
        text: "hello".into(),
    });
    g.connect(&Endpoint::new(MIC, "out"), &Endpoint::new(&fx, "in"));
    g.connect(&Endpoint::new(&fx, "out"), &Endpoint::new(&gain, "in"));
    g.connect(&Endpoint::new(&gain, "out"), &Endpoint::new(&meter, "in"));
    assert_eq!(validate(&g), vec![]);
    // every input sums: a second cable joins the first
    g.connect(&Endpoint::new(BOARD, "out"), &Endpoint::new(&fx, "in"));
    assert_eq!(g.links_to(&fx).count(), 2);
    assert_eq!(validate(&g), vec![]);
    // the engine runs it with a Mixer in front of the effect
    let run = summed(&g);
    let into: Vec<_> = run.links_to(&fx).collect();
    assert_eq!(into.len(), 1);
    assert_eq!(run.node(&into[0].from.node).unwrap().kind, NodeKind::Mix);
    assert_eq!(run.links_to(&into[0].from.node).count(), 2);
    assert!(run.order().is_ok());
    // removing an effect bridges each of its inputs to what it fed
    g.remove_node(&fx);
    assert!(g.reaches(&Endpoint::new(BOARD, "out"), &meter));
    assert!(g.reaches(&Endpoint::new(MIC, "out"), &meter));
    assert_eq!(validate(&g), vec![]);
    // the Microphone and the Output can go; Mico Mic cannot
    g.remove_node(MIC);
    g.remove_node(HEADPHONES);
    assert_eq!(validate(&g), vec![]);
    assert_eq!(g.add_node(NodeKind::microphone()), MIC);
    assert_eq!(g.add_node(NodeKind::microphone()), "mic-1");
    assert!(codes(&g).contains(&ProblemCode::DuplicateNode));
}

#[test]
fn levels_and_pan_are_checked() {
    let mut g = default_graph();
    g.node_mut(MIC).unwrap().kind.set_gain_db(30.0);
    let pan = g.add_node(NodeKind::Pan { pan: 2.0 });
    let p = codes(&g);
    assert!(p.contains(&ProblemCode::BadGain), "{p:?}");
    assert!(p.contains(&ProblemCode::BadLevel), "{p:?}");
    g.node_mut(MIC).unwrap().kind.set_gain_db(f32::NEG_INFINITY);
    g.node_mut(&pan).unwrap().kind = NodeKind::Pan { pan: -1.0 };
    assert_eq!(validate(&g), vec![]);
}

#[test]
fn structure_ignores_live_settings() {
    let a = default_graph();
    let mut b = a.clone();
    b.revision = 9;
    b.node_mut(MIC).unwrap().enabled = false;
    b.node_mut(BOARD).unwrap().kind.set_gain_db(-4.0);
    b.node_mut(HEADPHONES).unwrap().label = Some("Desk".into());
    assert_eq!(a.structure(), b.structure());
    b.link_mut("board-call").unwrap().gain_db = 0.0;
    assert_ne!(a.structure(), b.structure());
}

#[test]
fn audible_follows_enabled_nodes_and_finite_gains() {
    let mut g = default_graph();
    let mic = Endpoint::new(MIC, "out");
    assert!(g.audible(&mic, CALL));
    let fx = g.add_node(NodeKind::plugin("clap:test.fx"));
    insert_on_link(&mut g, "mic-call", Node::new("g2", NodeKind::gain())).unwrap();
    g.node_mut(&fx).unwrap().enabled = false;
    assert!(g.audible(&mic, CALL));
    // a Gain that is off is bypassed, even at silence; a Mixer that is off is silent
    g.node_mut("g2")
        .unwrap()
        .kind
        .set_gain_db(f32::NEG_INFINITY);
    assert!(!g.audible(&mic, CALL));
    g.node_mut("g2").unwrap().enabled = false;
    assert!(g.audible(&mic, CALL));
    insert_on_link(&mut g, "mic-call", Node::new("m", NodeKind::Mix)).unwrap();
    g.node_mut("m").unwrap().enabled = false;
    assert!(!g.audible(&mic, CALL));
    g.node_mut("m").unwrap().enabled = true;
    g.node_mut("g2").unwrap().enabled = true;
    g.node_mut("g2").unwrap().kind.set_gain_db(0.0);
    g.link_mut("mic-call").unwrap().gain_db = f32::NEG_INFINITY;
    assert!(!g.audible(&mic, CALL));
}

#[test]
fn budget_limits() {
    let mut g = default_graph();
    for i in 0..=MAX_PLUGINS {
        chain_insert(&mut g, i, plugin(&format!("p{i}"))).unwrap();
    }
    assert!(codes(&g).contains(&ProblemCode::TooLarge));
    let mut g = default_graph();
    for _ in 0..MAX_BOARDS {
        g.add_node(NodeKind::soundboard());
    }
    assert!(codes(&g).contains(&ProblemCode::TooLarge));
}

#[test]
fn toml_and_json_round_trip() {
    let mut g = from_legacy(
        &legacy(&["a", "b"]),
        &hear_myself(),
        LegacyRoutes::default(),
    );
    g.link_mut("mic-call").unwrap().gain_db = f32::NEG_INFINITY;
    g.node_mut(MIC).unwrap().kind.set_gain_db(f32::NEG_INFINITY);
    let t = toml::to_string(&g).unwrap();
    assert!(
        t.contains("[[node]]") && t.contains("kind = \"plugin\""),
        "{t}"
    );
    let back: Graph = toml::from_str(&t).unwrap();
    assert_eq!(back.link("mic-call").unwrap().gain_db, f32::NEG_INFINITY);
    assert_eq!(
        back.node(MIC).unwrap().kind.gain_db(),
        Some(f32::NEG_INFINITY)
    );
    assert_eq!(mic_chain(&back).unwrap(), ["a", "b"]);
    assert!(!back.node("b").unwrap().enabled);
    let j = serde_json::to_string(&g).unwrap();
    let back: Graph = serde_json::from_str(&j).unwrap();
    assert_eq!(mic_chain(&back).unwrap(), ["a", "b"]);
    assert!(j.contains("\"from\":\"mic:out\""));
}

#[test]
fn legacy_vocoders_use_default_settings_and_custom_settings_round_trip() {
    let mut node: Node = toml::from_str("id = 'voice-fx'\nkind = 'vocoder'").unwrap();
    assert_eq!(
        node.kind,
        NodeKind::Vocoder {
            settings: VocoderSettings::default(),
        }
    );
    node.kind = NodeKind::Vocoder {
        settings: VocoderSettings {
            bands: 28,
            low_hz: 220,
            high_hz: 9000,
        },
    };
    let mut graph = default_graph();
    graph.nodes.push(node.clone());
    assert!(validate(&graph).is_empty());
    let encoded = toml::to_string(&graph).unwrap();
    assert_eq!(toml::from_str::<Graph>(&encoded).unwrap(), graph);
    let NodeKind::Vocoder { settings } = &mut graph.nodes.last_mut().unwrap().kind else {
        unreachable!();
    };
    settings.low_hz = settings.high_hz;
    assert!(codes(&graph).contains(&ProblemCode::BadVocoder));
}

#[test]
fn send_to_headphones_adds_one_cable() {
    let mut graph = default_graph();
    let source = Endpoint::new(MIC, "out");
    send_to_headphones(&mut graph, &source).unwrap();
    send_to_headphones(&mut graph, &source).unwrap();
    assert_eq!(graph.links_to(HEADPHONES).count(), 2);
    assert!(graph.reaches(&source, HEADPHONES));
    assert!(validate(&graph).is_empty());
}

#[test]
fn notes_cables_join_a_keyboard_to_instruments_only() {
    let mut g = default_graph();
    let keys = g.add_node(NodeKind::Keyboard);
    let mut synth = Node::new(
        "synth",
        NodeKind::Plugin {
            plugin: "clap:mico.test.synth".into(),
            source: Some(true),
            sidechain: false,
            notes: true,
            params: Default::default(),
        },
    );
    synth.label = None;
    g.nodes.push(synth);
    assert_eq!(g.node("synth").unwrap().kind.inputs()[0].name, "notes");
    assert_eq!(g.node("synth").unwrap().kind.group(), Group::Sources);
    g.connect(
        &Endpoint::new(&keys, "notes"),
        &Endpoint::new("synth", "notes"),
    );
    g.connect(&Endpoint::new("synth", "out"), &Endpoint::new(CALL, "in"));
    assert!(
        validate(&g).iter().all(|p| p.severity != Severity::Error),
        "{:?}",
        validate(&g)
    );
    // notes into a sound input, and sound into a notes input, are refused
    let mut bad = g.clone();
    bad.connect(&Endpoint::new(&keys, "notes"), &Endpoint::new(CALL, "in"));
    assert!(
        validate(&bad)
            .iter()
            .any(|p| p.code == ProblemCode::ChannelMismatch)
    );
    let mut bad = g.clone();
    bad.connect(&Endpoint::new(MIC, "out"), &Endpoint::new("synth", "notes"));
    assert!(
        validate(&bad)
            .iter()
            .any(|p| p.code == ProblemCode::ChannelMismatch)
    );
}

#[test]
fn modulators_target_plugins_and_lose_targets_that_go_away() {
    let mut g = default_graph();
    g.nodes.push(plugin("fx-1"));
    let lfo = g.add_node(NodeKind::Lfo {
        target: ModTarget {
            target_node: Some("fx-1".into()),
            target_param: Some("gain".into()),
            min: -20.0,
            max: 0.0,
        },
        rate_hz: 1.0,
        shape: LfoShape::Triangle,
        phase: 0.0,
        skew: 0.5,
    });
    assert!(
        validate(&g).iter().all(|p| p.severity != Severity::Error),
        "{:?}",
        validate(&g)
    );
    // serialized and back
    let text = toml::to_string(&g).unwrap();
    assert_eq!(toml::from_str::<Graph>(&text).unwrap(), g);
    let mut bad = g.clone();
    bad.node_mut(&lfo)
        .unwrap()
        .kind
        .mod_target_mut()
        .unwrap()
        .target_node = Some(MIC.into());
    assert!(validate(&bad).iter().any(|p| p.severity == Severity::Error));
    g.remove_node("fx-1");
    assert_eq!(
        g.node(&lfo).unwrap().kind.mod_target().unwrap().target_node,
        None
    );
    assert!(validate(&g).iter().all(|p| p.severity != Severity::Error));
    assert_eq!(LfoShape::Triangle.at(0.5), 1.0);
    assert_eq!(LfoShape::Sine.at(0.0), 0.0);
}
