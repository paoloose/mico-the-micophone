use super::*;

fn plugin(id: &str) -> Node {
    Node::new(
        id,
        NodeKind::Plugin {
            plugin: format!("clap:test.{id}"),
            source: None,
            sidechain: false,
            enabled: true,
            params: BTreeMap::new(),
        },
    )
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

#[test]
fn default_graph_is_valid_and_private() {
    let g = default_graph();
    assert_eq!(validate(&g), vec![]);
    assert!(!g.reaches(&Endpoint::new(BOARD, "headphones"), CALL));
    assert!(g.reaches(&Endpoint::new(BOARD, "call"), CALL));
    assert!(g.reaches(&Endpoint::new(MIC, "out"), HEADPHONES));
    assert_eq!(mic_chain(&g).unwrap(), Vec::<String>::new());
}

#[test]
fn legacy_chain_keeps_order_params_bypass_and_wet_monitor() {
    let g = from_legacy(&legacy(&["a", "b", "c"]));
    assert_eq!(validate(&g), vec![]);
    assert_eq!(mic_chain(&g).unwrap(), ["a", "b", "c"]);
    let NodeKind::Plugin {
        enabled, params, ..
    } = &g.node("b").unwrap().kind
    else {
        panic!()
    };
    assert!(!enabled);
    assert_eq!(params["threshold"], -45.0);
    // the call and "hear myself" both leave the last effect
    let hear = g.link(HEAR_MYSELF).unwrap();
    assert_eq!(hear.from, Endpoint::new("c", "out"));
    assert_eq!(hear.level, Some(LinkLevel::MicToMonitor));
    assert_eq!(g.link("mic-call").unwrap().from, Endpoint::new("c", "out"));
}

#[test]
fn chain_edits_round_trip() {
    let mut g = from_legacy(&legacy(&["a", "b", "c"]));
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
    let d = default_graph();
    assert_eq!(g.link(HEAR_MYSELF).unwrap().from, Endpoint::new(MIC, "out"));
    assert_eq!(g.nodes.len(), d.nodes.len());
    assert_eq!(g.links.len(), d.links.len());
}

#[test]
fn branched_chain_is_ambiguous_with_a_way_out() {
    let mut g = from_legacy(&legacy(&["a"]));
    // parallel branch: mic → p → call mix
    g.nodes.push(plugin("p"));
    g.links
        .push(Link::new("branch-in", (MIC, "out"), ("p", "in")));
    g.links
        .push(Link::new("branch-out", ("p", "out"), (CALL_MIX, "in")));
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
fn rejects_cycles_missing_endpoints_and_double_inputs() {
    let mut g = from_legacy(&legacy(&["a", "b"]));
    g.links.push(Link::new("loop", ("b", "out"), ("a", "in")));
    let c = codes(&g);
    assert!(c.contains(&ProblemCode::InputTaken), "{c:?}");
    assert!(c.contains(&ProblemCode::Cycle), "{c:?}");
    let cyc = validate(&g)
        .into_iter()
        .find(|p| p.code == ProblemCode::Cycle)
        .unwrap();
    assert!(cyc.node.is_some());

    let mut g = default_graph();
    g.links
        .push(Link::new("x", ("ghost", "out"), (CALL_MIX, "in")));
    g.links
        .push(Link::new("y", (BOARD, "nope"), (CALL_MIX, "in")));
    g.links
        .push(Link::new("z", (CALL_MIX, "out"), (MIC, "out")));
    let p = validate(&g);
    assert!(
        p.iter()
            .any(|p| p.code == ProblemCode::UnknownNode && p.link.as_deref() == Some("x"))
    );
    assert!(
        p.iter()
            .any(|p| p.code == ProblemCode::UnknownPort && p.link.as_deref() == Some("y"))
    );
    assert!(
        p.iter()
            .any(|p| p.code == ProblemCode::UnknownPort && p.link.as_deref() == Some("z"))
    );

    let mut g = default_graph();
    g.nodes.retain(|n| n.id != HEADPHONES);
    assert!(codes(&g).contains(&ProblemCode::MissingNode));
}

#[test]
fn private_clips_to_call_is_a_warning() {
    let mut g = default_graph();
    g.links
        .push(Link::new("leak", (BOARD, "headphones"), (CALL_MIX, "in")));
    let p = validate(&g);
    assert_eq!(p.len(), 1);
    assert_eq!(p[0].severity, Severity::Warning);
    assert_eq!(p[0].code, ProblemCode::PrivateToCall);
    assert_eq!(p[0].link.as_deref(), Some("leak"));
    assert!(!applicable(&p, false));
    assert!(applicable(&p, true));
}

#[test]
fn budget_limits() {
    let mut g = default_graph();
    for i in 0..=MAX_PLUGINS {
        chain_insert(&mut g, i, plugin(&format!("p{i}"))).unwrap();
    }
    assert!(codes(&g).contains(&ProblemCode::TooLarge));
}

#[test]
fn toml_and_json_round_trip() {
    let mut g = from_legacy(&legacy(&["a", "b"]));
    g.link_mut_for_test("mic-call").gain_db = f32::NEG_INFINITY;
    let t = toml::to_string(&g).unwrap();
    assert!(
        t.contains("[[node]]") && t.contains("kind = \"plugin\""),
        "{t}"
    );
    let back: Graph = toml::from_str(&t).unwrap();
    assert_eq!(back.link("mic-call").unwrap().gain_db, f32::NEG_INFINITY);
    assert_eq!(mic_chain(&back).unwrap(), ["a", "b"]);
    let j = serde_json::to_string(&g).unwrap();
    let back: Graph = serde_json::from_str(&j).unwrap();
    assert_eq!(mic_chain(&back).unwrap(), ["a", "b"]);
    assert!(j.contains("\"from\":\"mic:out\""));
}

impl Graph {
    fn link_mut_for_test(&mut self, id: &str) -> &mut Link {
        self.links.iter_mut().find(|l| l.id == id).unwrap()
    }
}
