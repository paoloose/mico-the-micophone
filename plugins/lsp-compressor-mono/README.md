A compressor turns down the loud parts of your voice and lets you bring everything up, so a
laugh does not clip and a quiet sentence still carries. LSP's Compressor Mono is a clean,
precise one, measured on Mico's test bench at 0.04 % of one CPU core.

## Install

LSP publishes its Linux builds as 7-Zip archives that depend on your system's libraries, so
install it from your distribution:

```sh
sudo apt install lsp-plugins-clap   # Debian, Ubuntu
sudo dnf install lsp-plugins        # Fedora
```

Then run `mico plugins --rescan` and drop **Compressor Mono** after your noise suppression.

## A starting point

The bundle contains all of LSP's plugins, about 200 of them. Mico lists every one. Many of
its controls are plain 0–1 values: start with a low threshold and a moderate ratio, and
compare with the module's light off.
