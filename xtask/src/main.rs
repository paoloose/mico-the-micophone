mod build;
mod registry;

use std::path::Path;

fn main() -> anyhow::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [group, rest @ ..] if group == "registry" => registry::run(rest)?,
        [group, kind, output, rest @ ..] if group == "build" => {
            let release = match rest {
                [] => false,
                [flag] if flag == "--release" => true,
                _ => anyhow::bail!("expected optional --release"),
            };
            build::run(kind, Path::new(output), release)?;
        }
        _ => anyhow::bail!(
            "usage: cargo xtask registry <check|index|mirror> … | build <plugins|app> <dir> [--release]"
        ),
    }
    Ok(())
}
