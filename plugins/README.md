# Mico plugins

Every plugin you can install with `mico plugin install` lives here, one folder each. There
are no accounts and no server: this folder is the registry. CI publishes the binaries and
an `index.json` to the [`plugins` release](https://github.com/paoloose/mico-the-micophone/releases/tag/plugins),
and the website builds a page for each folder.

```sh
mico plugin search noise
mico plugin info rnnoise-lv2
mico plugin install rnnoise-lv2
```

## Add a plugin

1. Fork the repository and create `plugins/<id>/`. The id is lowercase words joined by `-`,
   and the folder has the same name.
2. Add a `plugin.toml` (below) and a `README.md`. The README is the plugin's page on the
   website: say what it does for a voice, its controls, and a starting setting.
3. Choose where the binaries come from:
   - **crate**: the plugin's source, a CLAP plugin built with `crates/mico-clap`, as
     [`mico-delay`](mico-delay/) shows. Add the crate to the workspace members in
     `Cargo.toml` and to `PLUGINS` in `xtask/src/build.rs`. Mico's CI builds it for every
     platform you list.
   - **mirror**: a publisher's release that may be redistributed. Add its `LICENSE` file.
     CI downloads each `upstream` URL, checks its SHA-256 and copies it to Mico's release.
     Users only download from GitHub.
   - **external**: a plugin that cannot be redistributed. Give links, and package commands
     where they exist.
4. Run `cargo xtask registry check --upstream` and open a pull request. Include the
   reference that `mico plugins --json` prints and how you tested it with Mico.

## `plugin.toml`

```toml
schema = 2
id = "rnnoise-lv2"
name = "RNNoise"
reference = "lv2:https://github.com/werman/noise-suppression-for-voice#mono"
publisher = "werman"
summary = "Reduce background noise while keeping speech clear."
category = "noise"   # noise, gate, dynamics, eq, time, modulation, pitch, instrument, utility
version = "1.22"     # the version you reviewed
license = "GPL-3.0"
homepage = "https://github.com/werman/noise-suppression-for-voice"
tags = ["voice", "denoise"]
featured = false     # shown on the website's home page

[source]
kind = "mirror"      # crate | mirror | external
# crate only:
# crate = "mico-delay"
# platforms = ["linux-x86_64", "macos", "windows-x86_64", "windows-arm64"]

[[links]]            # release pages, package pages; `command` installs it
label = "RNNoise v1.22 release"
url = "https://github.com/werman/noise-suppression-for-voice/releases/tag/v1.22"

[[artifacts]]        # mirror only, at most one per platform
platform = "linux-x86_64"
upstream = "https://github.com/werman/noise-suppression-for-voice/releases/download/v1.22/linux-rnnoise.zip"
asset = "rnnoise-lv2-1.22-linux-x86_64.zip"   # <id>-<version>-<platform>…
sha256 = "df97df45a4ce81709ec20db75d3f771e4fcad33c5b863d1c29a87e9a49f186aa"
archive = "zip"      # zip, tar.gz, or none for a bare .so, .dll, .dylib or .clap
path = "linux-rnnoise/rnnoise_mono.lv2"        # the plugin inside the archive
files = ["manifest.ttl", "dsp.ttl", "ui.ttl", "librnnoise_mono.so"]  # LV2 bundles only

[[presets]]          # optional; keys and values from `mico fx --json`
id = "lower-latency"
name = "Lower latency"
values = { "4" = 0.0 }
```

For `archive = "none"`, `path` is the name the file is installed under.

## Rules

- A published asset name never changes its bytes. To ship a new build, raise `version`;
  the asset names follow it, and older Mico versions keep working with the old files.
- Installs verify the SHA-256 from the index before anything touches your plugin folder,
  and only the files named in `path` and `files` are extracted.
- Plugins run in Mico's crash-isolated effects host. A plugin that crashes three times
  within a minute is turned off, and your voice keeps reaching the call.
