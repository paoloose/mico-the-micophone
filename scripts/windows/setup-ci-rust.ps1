# Use native Rust on the ARM64 image even if its preinstalled toolchain runs under emulation.
$ErrorActionPreference = 'Stop'
$channel = (Select-String -Path rust-toolchain.toml -Pattern '^channel = "([^"]+)"$').Matches.Groups[1].Value
if (-not $channel) { throw 'Could not read the pinned Rust channel' }
$toolchain = "$channel-aarch64-pc-windows-msvc"
rustup toolchain install $toolchain --profile minimal --component clippy --component rustfmt
if ($LASTEXITCODE -ne 0) { throw 'Installing native ARM64 Rust failed' }
"RUSTUP_TOOLCHAIN=$toolchain" | Out-File -Append -Encoding utf8 $env:GITHUB_ENV
