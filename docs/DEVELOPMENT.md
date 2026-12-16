# Development (Windows)

This fork is **Windows-only**: Windows 10/11 x64, MSVC toolchain. There is
no macOS build in this fork — the code lives behind the `windows` crate,
`wgpu`, WebView2 and Media Foundation bindings. See
[`WINDOWS-PORT.md`](WINDOWS-PORT.md) for the port plan and its history.

## Build from source

On Windows (native, recommended):

```powershell
# Rust (MSVC toolchain) + Visual Studio Build Tools (C++ workload + Windows SDK)
cargo run --release            # run
cargo build --release --target x86_64-pc-windows-msvc
cargo test                     # tests (the suite runs on Windows)
.\scripts\build-windows.ps1    # portable zip in target\package\Midulive-windows.zip
```

From WSL/Linux (cross-compile with Docker xwin, like omnibar-app):

```bash
docker run -d --name midulive-xwin -v "$PWD:/work" -w /work omnibar-xwin:latest sleep infinity
docker exec midulive-xwin apt-get update -qq && docker exec midulive-xwin apt-get install -y -qq nasm
docker exec -e PATH="/usr/local/cargo/bin:$PATH" midulive-xwin cargo xwin build --target x86_64-pc-windows-msvc
# target/x86_64-pc-windows-msvc/debug/midulive.exe — debug builds load
# GPUI shaders from src/*.hlsl next to the exe (see vendor/gpui-pre-windows).
```

Release builds embed the GPUI D3D11 shaders compiled by `fxc.exe` from the
Windows SDK (present on a native build machine / `windows-latest` runners).

## Installer

`packaging/midulive.iss` is an Inno Setup script (per-user install, x64).
Stage the portable package with `scripts\build-windows.ps1`, then compile
with `ISCC.exe`. The installer is currently **unsigned** (Authenticode is
still pending) — Windows SmartScreen may warn on first run.

## Tests

```powershell
cargo test
```

The suite also runs in CI on `windows-latest`
(`.github/workflows/windows-check.yml`). Known Windows failures are
tracked in `odd/tasks/windows-port.md` (assistant: kept current there).

## Diagnostics

- Log: `%LOCALAPPDATA%\Midulive\logs\midulive.log`
  (`MIDULIVE_LOG_DIR` to change it).
- Self-test without the UI (composites, encodes, records and streams):

```powershell
.\target\x86_64-pc-windows-msvc\release\midulive.exe --selftest --list
.\target\x86_64-pc-windows-msvc\release\midulive.exe --selftest --secs 5 rtmp://127.0.0.1:1935/live
.\target\x86_64-pc-windows-msvc\release\midulive.exe --selftest --display --secs 5 rtmp://127.0.0.1:1935/live
```

## Platform credentials

Twitch and YouTube sign-in need OAuth apps of your own. They are not in the
code; put them in `.env.local` (ignored by git) — `build.rs` embeds them at
compile time:

```sh
MIDULIVE_TWITCH_CLIENT_ID=...
MIDULIVE_YOUTUBE_CLIENT_ID=...
MIDULIVE_YOUTUBE_CLIENT_SECRET=...
```

Environment variables with the same names work too, at build time or run
time. If you create `.env.local` after a build, `touch build.rs`.

## Architecture (Windows)

```
src/
  engine/   capture (DXGI duplication, Graphics Capture, MF devices, WASAPI),
            compositor (wgpu GPU + CPU fallback/raster for text),
            Media Foundation encoders (H.264/HEVC/AAC), RTMP/MP4/FLV muxers
  ui/       GPUI interface (D3D11 renderer via vendor/gpui-pre-windows)
  twitch/   OAuth (device code), Helix API, IRC chat
  youtube/  OAuth (PKCE, local port), Data API, chat polling
crates/platform/  safe wrappers over Windows APIs: capture, MF encoders,
                  WASAPI audio, WebView2, DXGI devices, process info.
                  All `unsafe` FFI lives here (the app crate has
                  `#![forbid(unsafe_code)]`).
vendor/gpui-pre/         GPUI 0.3.12 with performance patches
vendor/gpui-pre-windows/ GPUI Windows platform with Midulive patches
                         (see its MIDULIVE.md)
```

The app crate has no `unsafe` code. Every Windows API call goes through
`midulive-platform` safe wrappers, with a `SAFETY` comment on every block.

## Translations

Every visible string carries both languages next to the code that uses it:
`tr("Escenas", "Scenes")` for fixed text and `trf!("{n} fuentes", "{n} sources")`
for formatted text. Tests run in Spanish. Logs and the `--selftest` output
are not translated.

## Third-party licenses

[`THIRD_PARTY_LICENSES.md`](../THIRD_PARTY_LICENSES.md) lists the licenses of
every Rust crate in the app. Regenerate it with `./scripts/licenses.sh`
(needs `cargo install --locked cargo-about --features=cli`). The two GPUI
crates in `vendor/` use Apache-2.0. Each has a `MIDULIVE.md` describing the
local changes.
