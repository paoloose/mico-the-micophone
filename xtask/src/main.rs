mod build;

use std::path::Path;

fn main() -> anyhow::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [group, command] if group == "picks" && command == "check" => {
            let catalog = mico_fx::picks::bundled();
            println!("Validated {} Mico Picks.", catalog.picks.len());
        }
        [group, command, output] if group == "picks" && command == "export" => {
            let output = Path::new(output);
            if let Some(parent) = output
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
            {
                std::fs::create_dir_all(parent)?;
            }
            let catalog = mico_fx::picks::bundled();
            std::fs::write(
                output,
                format!("{}\n", serde_json::to_string_pretty(catalog)?),
            )?;
        }
        [group, kind, output, rest @ ..] if group == "build" => {
            let release = match rest {
                [] => false,
                [flag] if flag == "--release" => true,
                _ => anyhow::bail!("expected optional --release"),
            };
            build::run(kind, Path::new(output), release)?;
        }
        _ => anyhow::bail!(
            "usage: cargo xtask picks check | picks export <file> | build <plugins|app> <dir> [--release]"
        ),
    }
    Ok(())
}
