//! The plugin library window, end to end with the real `mico` CLI: it reads a registry (a
//! local copy laid out like Mico's GitHub release), installs a plugin into the profile and
//! removes it again, driven through AccessKit like a person would.
#![cfg(unix)]

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use egui_kittest::Harness;
use egui_kittest::kittest::{By, Queryable};
use mico_gui::{DaemonLink, Incoming, LinkState, MicoApp};
use mico_ipc::Request;
use sha2::Digest;

#[derive(Clone, Default)]
struct Mock {
    sent: Rc<RefCell<Vec<Request>>>,
}

impl DaemonLink for Mock {
    fn send(&mut self, req: Request) {
        self.sent.borrow_mut().push(req);
    }
    fn poll(&mut self) -> Vec<Incoming> {
        Vec::new()
    }
    fn state(&self) -> LinkState {
        LinkState::Connected {
            backend: "mock".into(),
        }
    }
    fn set_power(&mut self, _on: bool) {}
}

fn run_until(
    h: &mut Harness<'static, MicoApp>,
    secs: u64,
    what: &str,
    mut done: impl FnMut(&Harness<'static, MicoApp>) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        h.step();
        if done(h) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for: {what}; toasts: {:?}",
            h.state().toasts
        );
        std::thread::sleep(Duration::from_millis(30));
    }
}

fn button(label: &str) -> By<'static> {
    let label = label.to_string();
    By::new()
        .role(egui::accesskit::Role::Button)
        .predicate(move |n| n.label().is_some_and(|l| l == label))
}

/// Builds the CLI, and a registry with one more plugin than Mico ships with.
fn setup(dir: &Path) -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let st = std::process::Command::new(env!("CARGO"))
        .args(["build", "-q", "-p", "mico-cli"])
        .current_dir(&root)
        .status()
        .unwrap();
    assert!(st.success());
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target"));

    let mirror = dir.join("mirror");
    std::fs::create_dir_all(&mirror).unwrap();
    let asset = "mico-tests-0.1.0-linux-x86_64.clap";
    let bytes = b"a reviewed build".to_vec();
    std::fs::write(mirror.join(asset), &bytes).unwrap();
    let mut index = (*mico_registry::bundled()).clone();
    let mut pick = index.get("mico-delay").unwrap().clone();
    pick.id = "mico-tests".into();
    pick.name = "Mico Tests".into();
    pick.reference = "clap:mico.test.library".into();
    pick.description = "A plugin that only exists in this test's registry.".into();
    pick.bundled = false;
    pick.presets.clear();
    pick.sources = vec![mico_ipc::PluginSource {
        label: "Mico".into(),
        url: "https://github.com/paoloose/mico-the-micophone".into(),
        command: None,
    }];
    pick.downloads = vec![mico_ipc::fx::PluginDownload {
        platform: mico_ipc::fx::PluginDownload::THIS_PLATFORM.into(),
        url: format!("{}{asset}", mico_registry::RELEASE_BASE),
        upstream: None,
        sha256: sha2::Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
        archive: mico_ipc::fx::Archive::None,
        path: "mico-tests.clap".into(),
        files: vec![],
    }];
    index.plugins.push(pick);
    index.generated_at = "2026-12-10T00:00:00Z".into();
    index.validate().unwrap();
    std::fs::write(
        mirror.join("index.json"),
        serde_json::to_string(&index).unwrap(),
    )
    .unwrap();

    // SAFETY: this test binary runs one test, before any other thread reads the environment.
    unsafe {
        std::env::set_var("MICO_HOME", dir.join("home"));
        std::env::set_var(
            "MICO_REGISTRY_URL",
            format!("file://{}", mirror.join("index.json").display()),
        );
        std::env::set_var(
            "MICO_REGISTRY_MIRROR",
            format!("file://{}", mirror.display()),
        );
        std::env::set_var("MICO_CLI_BIN", target.join("debug/mico"));
    }
    dir.join("home/plugins/mico-tests.clap")
}

#[test]
fn the_library_window_installs_and_removes_registry_plugins() {
    let dir = tempfile::tempdir().unwrap();
    let installed = setup(dir.path());
    let mock = Mock::default();
    let app = MicoApp::new(Box::new(mock.clone()));
    let mut h = Harness::builder()
        .with_size(egui::Vec2::new(1280.0, 900.0))
        .build_ui_state(|ui, app: &mut MicoApp| app.draw(ui), app);

    h.get_by_label("Plugin library").click();
    run_until(&mut h, 30, "the registry", |h| {
        h.state().library.catalog.is_some()
    });
    let catalog = h.state().library.catalog.clone().unwrap();
    assert_eq!(
        catalog.source, "github",
        "read from the registry URL, not the built-in copy"
    );
    assert!(h.query_by_label_contains("published 2026-12-10").is_some());
    assert!(h.query(button("Install RNNoise")).is_some());
    assert_eq!(h.query_all_by_label("Ships with Mico").count(), 2);

    // search narrows the list
    h.get_by_label("Search plugins").click();
    h.step();
    h.get_by_label("Search plugins").type_text("noise");
    run_until(&mut h, 5, "search", |h| {
        h.query(button("Install Mico Tests")).is_none()
    });
    assert!(h.query(button("Install RNNoise")).is_some());
    h.get_by_label("Search plugins").focus();
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.key_press(egui::Key::Backspace);
    run_until(&mut h, 5, "the whole list", |h| {
        h.query(button("Install Mico Tests")).is_some()
    });

    h.get(button("Install Mico Tests")).click_accesskit();
    run_until(&mut h, 30, "the install", |h| {
        installed.exists() && h.query(button("Remove Mico Tests")).is_some()
    });
    assert!(mock.sent.borrow().contains(&Request::RescanPlugins));

    h.get(button("Remove Mico Tests")).click_accesskit();
    run_until(&mut h, 30, "the removal", |h| {
        !installed.exists() && h.query(button("Install Mico Tests")).is_some()
    });
    assert!(
        h.state()
            .toasts
            .iter()
            .any(|(t, _)| t == "Removed Mico Tests")
    );
}
