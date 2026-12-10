//! `mico plugin …`: Mico's plugin registry and local plugin directory. Works without the
//! daemon; a running Mico picks up changes to its plugin directory by itself.

use std::path::Path;

use mico_config::{Paths, plugins};
use mico_ipc::PluginPick;
use serde::Serialize;

use crate::args::{PluginCmd, RegistryArgs};
use crate::registry::{self, Installed, Options, Origin};
use crate::{Failure, Res, print_json};

fn usage(e: impl std::fmt::Display) -> Failure {
    Failure::Usage(e.to_string())
}

fn opts(r: RegistryArgs) -> Options {
    Options {
        offline: r.offline,
        refresh: r.refresh,
    }
}

fn index(paths: &Paths, r: RegistryArgs) -> std::sync::Arc<mico_registry::Index> {
    index_from(paths, r).0
}

fn index_from(paths: &Paths, r: RegistryArgs) -> (std::sync::Arc<mico_registry::Index>, Origin) {
    let (index, origin) = registry::index(&paths.cache_dir, &opts(r));
    if matches!(origin, Origin::Bundled) && !r.offline {
        eprintln!("mico: using the plugin registry built into this Mico");
    }
    (index, origin)
}

fn find<'a>(index: &'a mico_registry::Index, id: &str) -> Res<&'a PluginPick> {
    index.get(id).ok_or_else(|| {
        usage(format!(
            "no plugin '{id}' in Mico's registry (try `mico plugin search {id}`)"
        ))
    })
}

/// "available", "installed 1.22", "update 1.22 → 1.23", "ships with Mico" or "external".
fn status(pick: &PluginPick, installed: &Installed) -> String {
    if pick.bundled {
        return "ships with Mico".into();
    }
    match installed.plugins.get(&pick.id) {
        Some(r) if registry::newer(&pick.tested_version, &r.version) => {
            format!("update {} → {}", r.version, pick.tested_version)
        }
        Some(r) => format!("installed {}", r.version),
        None if pick.download().is_some() => "available".into(),
        None if pick.downloads.is_empty() => "install it yourself".into(),
        None => "not for this computer".into(),
    }
}

#[derive(Serialize)]
struct Row<'a> {
    #[serde(flatten)]
    pick: &'a PluginPick,
    status: String,
    /// bundled, installed, update, available, external or unavailable
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    installed_version: Option<String>,
}

impl<'a> Row<'a> {
    fn new(pick: &'a PluginPick, installed: &Installed) -> Self {
        let record = installed.plugins.get(&pick.id);
        let state = if pick.bundled {
            "bundled"
        } else {
            match record {
                Some(r) if registry::newer(&pick.tested_version, &r.version) => "update",
                Some(_) => "installed",
                None if pick.download().is_some() => "available",
                None if pick.downloads.is_empty() => "external",
                None => "unavailable",
            }
        };
        Row {
            pick,
            status: status(pick, installed),
            state,
            installed_version: record.map(|r| r.version.clone()),
        }
    }
}

fn print_list(picks: &[&PluginPick], installed: &Installed, json: bool) {
    if json {
        let rows: Vec<_> = picks.iter().map(|pick| Row::new(pick, installed)).collect();
        print_json(&rows);
        return;
    }
    if picks.is_empty() {
        println!("No plugins match. `mico plugin catalog` lists them all.");
    }
    let width = picks.iter().map(|p| p.id.len()).max().unwrap_or(0);
    for pick in picks {
        println!(
            "{:width$}  {}: {} ({})",
            pick.id,
            pick.name,
            pick.description,
            status(pick, installed)
        );
    }
}

fn matches(pick: &PluginPick, query: &str) -> bool {
    let q = query.to_lowercase();
    [
        &pick.id,
        &pick.name,
        &pick.publisher,
        &pick.category,
        &pick.description,
    ]
    .into_iter()
    .chain(&pick.tags)
    .any(|field| field.to_lowercase().contains(&q))
}

pub fn run(paths: &Paths, action: PluginCmd, json: bool) -> Res<()> {
    let root = &paths.plugins_dir;
    let state = &paths.state_dir;
    let print_path = |path: &Path| {
        if json {
            print_json(&path.to_string_lossy());
        } else {
            println!("{}", path.display());
        }
    };
    match action {
        PluginCmd::Dir => print_path(root),
        PluginCmd::List { registry: r } => {
            let files = plugins::artifacts(root).map_err(usage)?;
            let installed = Installed::load(state);
            let by_file = |file: &str| {
                installed
                    .plugins
                    .iter()
                    .find(|(_, rec)| rec.artifact == file)
            };
            if json {
                #[derive(Serialize)]
                struct File {
                    path: String,
                    id: Option<String>,
                    version: Option<String>,
                }
                let rows: Vec<_> = files
                    .iter()
                    .map(|p| {
                        let name = p.file_name().unwrap_or_default().to_string_lossy();
                        let rec = by_file(&name);
                        File {
                            path: p.to_string_lossy().into_owned(),
                            id: rec.map(|(id, _)| id.clone()),
                            version: rec.map(|(_, r)| r.version.clone()),
                        }
                    })
                    .collect();
                print_json(&rows);
                return Ok(());
            }
            if files.is_empty() {
                println!(
                    "No plugins in {}. Try `mico plugin catalog`.",
                    root.display()
                );
                return Ok(());
            }
            let index = (!installed.plugins.is_empty()).then(|| index(paths, r));
            for p in files {
                let name = p.file_name().unwrap_or_default().to_string_lossy();
                match by_file(&name) {
                    Some((id, rec)) => {
                        let update = index
                            .as_ref()
                            .and_then(|i| i.get(id))
                            .filter(|pick| registry::newer(&pick.tested_version, &rec.version))
                            .map(|pick| {
                                format!(
                                    ", update to {}: mico plugin update {id}",
                                    pick.tested_version
                                )
                            })
                            .unwrap_or_default();
                        println!("{}  ({id} {}{update})", p.display(), rec.version);
                    }
                    None => println!("{}", p.display()),
                }
            }
        }
        PluginCmd::Catalog { registry: r } => {
            let (index, origin) = index_from(paths, r);
            let installed = Installed::load(state);
            let all: Vec<_> = index.plugins.iter().collect();
            if json {
                // With where it came from, for the window's plugin library.
                #[derive(Serialize)]
                struct Catalog<'a> {
                    source: &'static str,
                    generated_at: &'a str,
                    plugins: Vec<Row<'a>>,
                }
                print_json(&Catalog {
                    source: match origin {
                        Origin::Fetched => "github",
                        Origin::Cached => "cache",
                        Origin::Bundled => "bundled",
                    },
                    generated_at: &index.generated_at,
                    plugins: all.iter().map(|p| Row::new(p, &installed)).collect(),
                });
            } else {
                print_list(&all, &installed, false);
            }
        }
        PluginCmd::Search { query, registry: r } => {
            let index = index(paths, r);
            let found: Vec<_> = index
                .plugins
                .iter()
                .filter(|p| matches(p, &query))
                .collect();
            print_list(&found, &Installed::load(state), json);
        }
        PluginCmd::Info { id, registry: r } => {
            let index = index(paths, r);
            let pick = find(&index, &id)?;
            if json {
                print_json(&Row::new(pick, &Installed::load(state)));
                return Ok(());
            }
            println!("{} · {}", pick.name, pick.publisher);
            println!("{}", pick.description);
            println!();
            println!("  id        {}", pick.id);
            println!("  version   {}", pick.tested_version);
            println!("  category  {}", pick.category);
            println!("  license   {}", pick.license);
            println!("  reference {}", pick.reference);
            println!("  status    {}", status(pick, &Installed::load(state)));
            if !pick.homepage.is_empty() {
                println!("  homepage  {}", pick.homepage);
            }
            for d in &pick.downloads {
                println!("  build     {} · sha256 {}", d.platform, d.sha256);
            }
            for s in &pick.sources {
                match &s.command {
                    Some(c) => println!("  get       {c}   ({})", s.label),
                    None => println!("  get       {}: {}", s.label, s.url),
                }
            }
            for p in &pick.presets {
                println!("  preset    {} ({})", p.id, p.name);
            }
            if pick.bundled {
                println!("\nShips with Mico: add it on the Patch.");
            } else if pick.download().is_some() {
                println!("\nmico plugin install {}", pick.id);
            }
        }
        PluginCmd::Install {
            plugin,
            registry: r,
        } => {
            let arg = plugin.to_string_lossy();
            // An id is a bare word; anything else is a local file.
            let name = arg.split('@').next().unwrap_or_default();
            let id_like = plugin.components().count() == 1
                && !plugin.exists()
                && !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
            if id_like {
                print_path(&install_id(paths, &arg, r)?);
            } else {
                print_path(&plugins::install(root, &plugin).map_err(usage)?);
            }
        }
        PluginCmd::Get { id, registry: r } => print_path(&install_id(paths, &id, r)?),
        PluginCmd::Update { id, registry: r } => {
            let installed = Installed::load(state);
            let ids: Vec<String> = match id {
                Some(id) if installed.plugins.contains_key(&id) => vec![id],
                Some(id) => {
                    return Err(usage(format!(
                        "{id} was not installed from the registry (see `mico plugin list`)"
                    )));
                }
                None => installed.plugins.keys().cloned().collect(),
            };
            let index = index(
                paths,
                RegistryArgs {
                    refresh: !r.offline,
                    ..r
                },
            );
            let mut updated = Vec::new();
            for id in ids {
                let Some(pick) = index.get(&id) else {
                    eprintln!("mico: {id} is no longer in the registry; keeping it");
                    continue;
                };
                let current = &installed.plugins[&id];
                if !registry::newer(&pick.tested_version, &current.version) {
                    continue;
                }
                registry::install(root, state, &index, pick)
                    .map_err(|e| usage(format!("{e:#}")))?;
                if !json {
                    println!("{id}: {} → {}", current.version, pick.tested_version);
                }
                updated.push(id);
            }
            if json {
                print_json(&updated);
            } else if updated.is_empty() {
                println!("Every registry plugin is up to date.");
            }
        }
        PluginCmd::Remove { name } => {
            let mut installed = Installed::load(state);
            let key = name.to_string_lossy().into_owned();
            let file = match installed.plugins.remove(&key) {
                Some(rec) => rec.artifact.into(),
                None => {
                    let is_file = [".clap", ".so", ".dylib", ".dll", ".lv2"]
                        .iter()
                        .any(|ext| key.ends_with(ext));
                    if !is_file {
                        return Err(usage(format!(
                            "{key} is not installed (see `mico plugin list`)"
                        )));
                    }
                    installed.plugins.retain(|_, rec| rec.artifact != key);
                    name.clone()
                }
            };
            plugins::remove(root, &file).map_err(usage)?;
            installed.save(state).map_err(|e| usage(format!("{e:#}")))?;
            if json {
                print_json(&file.to_string_lossy());
            }
        }
    }
    Ok(())
}

fn install_id(paths: &Paths, id: &str, r: RegistryArgs) -> Res<std::path::PathBuf> {
    let (id, version) = id.split_once('@').map_or((id, None), |(i, v)| (i, Some(v)));
    let index = index(paths, r);
    let pick = find(&index, id)?;
    if let Some(v) = version
        && v != pick.tested_version
    {
        return Err(usage(format!(
            "the registry has {id} {}, not {v}",
            pick.tested_version
        )));
    }
    registry::install(&paths.plugins_dir, &paths.state_dir, &index, pick)
        .map_err(|e| usage(format!("{e:#}")))
}
