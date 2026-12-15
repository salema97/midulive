# Plan de porte a Windows

Objetivo: que Midulive compile, se ejecute y emita en Windows 10/11 x64
(`midulive.exe`), sin romper macOS. Este documento es el plan; no autoriza
por sí solo la implementación.

## Diagnóstico (verificado, no supuesto)

- `cargo check --target x86_64-pc-windows-msvc` falla en el primer crate:
  ``objc2` only works on Apple platforms` (exit 101). No hay ningún
  `cfg(windows)` en el proyecto.
- El repo tiene ~44.500 líneas. El acoplamiento a macOS está concentrado en
  cinco capas sustituibles, no repartido por todo el código:
  captura (`src/engine/devices.rs`, 997 líneas), compositor GPU
  (`src/engine/compositor.rs`, 3.202), encoder (`video_encoder.rs`, 803),
  navegador (`browser.rs`, WKWebView) y segmentación (`segment.rs`, Vision),
  más el crate `crates/platform` (FFI macOS: Metal, AVFoundation,
  ScreenCaptureKit, VideoToolbox, AudioToolbox, CoreGraphics, IOKit).
- Ya es portable y no se toca: cliente RTMP/RTMPS propio (`rtmp.rs`),
  muxers FLV/MP4 (`flv.rs`, `recorder.rs`), fan-out multistream con
  reconexión (`output.rs`), OAuth y chats de Twitch/YouTube por polling,
  `config.rs`, `i18n.rs` y la mayor parte de la UI GPUI.
- Buena noticia: `vendor/gpui-pre` (el GPUI parcheado) ya declara
  dependencia de `windows` y trae implementación para Windows. El parche
  `vendor/gpui-pre-apple` (renderer Metal con NV12/BT.709) es solo de macOS:
  en Windows se usa el renderer DirectX/Direct3D de GPUI tal cual.

## Principio rector

No se porta archivo a archivo. Se definen fronteras neutras primero y
después se implementa Windows detrás de cada frontera, manteniendo macOS
compilando en cada paso (`cargo check` en ambas plataformas como puerta).

La fuga más importante hoy es el tipo de frame: `src/engine/sys.rs` reexporta
`platform::cv::PixelBuffer`, que *es* un `CVPixelBuffer`, y ese tipo llega
hasta captura, compositor, encoder y `capture.rs` (`FrameSlot`). Mientras
exista, nada de eso compila fuera de macOS.

## Fases

### M0 — Spike de viabilidad (antes de tocar la app)

- Instalar toolchain en Windows: Rust MSVC (`rustup`), Visual Studio Build
  Tools (C++ workload) y Windows SDK. Compilar **en Windows** (p. ej.
  `C:\src\midulive`), no sobre `\\wsl.localhost`: el E/S sobre el sistema de
  archivos de WSL es lento y cmd.exe rechaza rutas UNC (verificado arriba).
  Desde WSL se puede lanzar `cargo.exe` vía `/mnt/c/...` para desarrollo, pero
  el build de referencia es nativo.
- Programa mínimo aparte con `gpui-pre` en Windows: ventana, texto y una
  imagen. Pregunta a responder: ¿cómo entrega GPUI-Windows una textura de
  vídeo externa a la UI? (Ahí vive el riesgo nº 1 del porte.)
- Criterio de salida: ventana GPUI-Windows ejecutándose y decisión escrita
  sobre la vía de preview (textura compartida D3D11 vs copia a buffer CPU).

### M1 — Desacoplar el núcleo (sin funcionalidad nueva)

- Dependencias `objc2*`/`dispatch2` del `Cargo.toml` raíz y del crate
  `platform`: pasar a `[target.'cfg(target_os = "macos")'.dependencies]`.
- `crates/platform`: misma API segura pública, dos implementaciones
  (`macos` con lo que hay hoy, `windows` con stubs que devuelven
  "no soportado" en vez de romper tipos).
- Tipos neutros que sustituyen a los de Apple en el engine:
  `PixelFormat` como enum propio (`Bgra8`, `Nv12Video709`, `Nv12Full601`…)
  en lugar de constantes `OSType` de CoreVideo; `PixelBuffer` deja de ser
  `CVPixelBuffer` y pasa a ser un buffer con planos accedido por una API
  mínima (`width`, `height`, `format`, `plane(i)`, `lock_read`).
- `main.rs`: aislar el `relaunch_with_env` con `exec` Unix y el runloop de
  `--selftest` (macOS) tras `#[cfg(target_os = "macos")]`; en Windows el
  selftest no necesita hilo principal con runloop para WKWebView.
- Criterio de salida: `cargo check --target x86_64-pc-windows-msvc` pasa en
  WSL (los targets ya están instalados en esta máquina) y macOS sigue
  compilando y pasando sus tests.

### M2 — MVP end-to-end sin captura (el primer corte útil)

- Encoder de vídeo: Media Foundation — transformador H.264 (hardware si lo
  hay) que consume NV12, en sustitución de VideoToolbox
  (`crates/platform/src/vt.rs` + `src/engine/video_encoder.rs`).
- Audio: encoder AAC de Media Foundation en sustitución de AudioToolbox
  (`crates/platform/src/aac.rs`).
- Descodificación de ficheros de vídeo: Media Foundation Source Reader en
  lugar de AVFoundation (`src/engine/media.rs`).
- Decisión MVP: frames en CPU (`Vec<u8>` por plano, `Arc` al publicar).
  Pierde el zero-copy GPU→GPU que hace ligero a Midulive en Mac, pero llega
  antes a emitir. El compositor en esta fase solo escala/mezcla lo mínimo.
- Reutilizar tal cual el `--selftest` existente contra un servidor RTMP
  local: es la prueba de que motor, encoder, muxer y salida funcionan en
  Windows sin UI.
- Criterio de salida: `--selftest --secs 5` emite a un RTMP local, se
  graba un MP4 reproducible con `ffprobe`, y la suite de tests portable
  pasa en Windows.

### M3 — Captura y dispositivos en Windows

- Pantalla y ventana: DXGI Desktop Duplication (API `windows` crate),
  sustituye a ScreenCaptureKit. Incluir duplicación de escritorio con
  cursor como primera versión; ventanas por `Graphics Capture` después si
  Desktop Duplication no basta.
- Cámara y micrófono: Media Foundation (`MFSourceReader` / capture source).
  Equivalente a `AVCaptureSession` en `devices.rs`.
- Audio de sistema (mezcla): WASAPI loopback.
- Enumeración de dispositivos y "permisos": Windows no tiene TCC; mapear a
  los ajustes de privacidad de Windows y tratar la ausencia como error
  legible, no como crash.
- Criterio de salida: fuentes de pantalla y cámara alimentando el pipeline
  de M2 con recuperación ante desconexión (reapertura de dispositivo, hoy
  implementada en `devices.rs`, se porta con la misma semántica).

### M4 — UI en Windows

- GPUI-Windows con el renderer propio de GPUI (sin el parche Metal).
  La lógica de `src/ui/` es en su mayoría portable; lo que se adapta es la
  entrega de texturas de preview (decidido en M0) y los detalles de menú/
  bandeja/teclas.
- Texto: rasterización con `DirectWrite` o una crate Rust de fuentes
  (`ab_glyph`/`fontdue`) en lugar de CoreGraphics (`platform::text`).
- Criterio de salida: la app abre, se añaden fuentes, se emite desde la UI
  y se paran/recuperan destinos igual que en macOS.

### M5 — GPU de verdad, navegador y resto (paridad)

- Compositor GPU en D3D11 (HLSL) o, preferible si se quiere una sola base
  para ambas plataformas, reescribir `compositor.rs` en **wgpu**. Es la
  fase cara: 3.202 líneas con máscaras, transiciones, bordes, sombras,
  recorte de persona y doble lienzo 9:16.
  - Alternativa D3D11: duplica la lógica (Metal en Mac, D3D11 en Windows),
    más rápido de entregar, doble mantenimiento.
  - Alternativa wgpu: una sola implementación, pero también hay que portar
    macOS a wgpu (riesgo de regresión en la plataforma actual).
- Fuentes web: WebView2 (crate `webview2`) en lugar de WKWebView, con
  captura offscreen de frames; hasta entonces, fuente deshabilitada con
  aviso en Windows.
- Segmentación de persona: ONNX Runtime (o MediaPipe) en lugar de Vision;
  WebRTC/... queda fuera de alcance. Hasta entonces: fuente/función
  deshabilitada con aviso.
- Actualizador: el de macOS (`renamex_np`, firma/notarización) no aplica.
  Windows: binario sin auto-update primero; después, instalador (MSIX o
  NSIS) y firma Authenticode.
- Estadísticas GPU (`src/engine/gpu.rs`, Metal/thermal): equivalente con
  `DXGI`/`PDH` o `unknown` honesto en la primera versión.

## Build y CI

- `scripts/bundle.sh` es macOS (codesign, `.app`). Añadir `build.ps1` /
  `cargo build --release --target x86_64-pc-windows-msvc` y, a la larga,
  GitHub Actions en `windows-latest` (hoy no hay CI de releases: se compila
  en el Mac del mantenedor).
- Cross-compilar desde WSL con `cargo-xwin` sirve para `cargo check`
  rápido, pero el build y la prueba reales son en Windows nativo (MSVC +
  SDK + WebView2 runtime). En esta máquina falta además el linker: no hay
  MinGW ni `cargo.exe` en el lado Windows (verificado).

### Cómo lo hacíamos en omnibar-app (patrón a reutilizar)

Verificado en `~/repositorios/omnibar-app` (`docs/quickstart.md`,
`.github/workflows/ci.yml`, `scripts/build-windows.ps1`):

- **CI en `windows-latest`**: toolchain MSVC real, donde el build script
  de GPUI ejecuta `fxc.exe` (shaders HLSL/DXBC del renderer D3D11) y
  `rc.exe` por sí mismo. Lo adopta `.github/workflows/windows-check.yml`
  de este repo.
- **Cross desde WSL con Docker xwin (método local por defecto)**: imagen
  `omnibar-xwin:latest` (ya presente en esta máquina, con `cargo-xwin`,
  clang y `llvm-rc`). Comando usado para este repo (monta además `nasm`
  extraído —la imagen no lo trae— porque `aws-lc-sys` llega vía el
  `rustls` directo; alternativa futura: proveedor `ring`):
  `docker run --rm -v "$PWD:/work" -v /opt/midulive-nasm:/opt/nasm:ro -e PATH="/opt/nasm:/usr/local/cargo/bin:$PATH" -w /work omnibar-xwin:latest cargo xwin check --target x86_64-pc-windows-msvc`.
  Ojo: GPUI exige shaders compilados con **`fxc.exe`** — la salida de
  DXC (DXIL) es incompatible. En cross se precompilan los `.cso` una vez
  en Windows y se pasan con `GPUI_SHADERS_DIR=<dir>` al contenedor.
- **Estructura por capas**: `crates/core` portable y testeable headless en
  cualquier OS, `crates/service`, y el shell GPUI con dependencias
  `cfg(windows)` (`windows` crate 0.101). En Midulive el equivalente
  natural es el futuro núcleo neutro de M1 separado del shell.
- **Empaquetado**: `build-windows.ps1` deja un zip portable
  (exe + README + LICENSE) e Inno Setup (`packaging/*.iss`) compila el
  instalador; MSIX con `AppxManifest.xml.template` si se publica en Store.
- Ejecutar la `.exe` generada: copiar `target/release/midulive.exe` a
  `C:\…` y lanzarla desde Windows/Explorador; una binaria Linux o macOS no
  se ejecuta en Windows ni con Wine en este contexto.

## Estimación y riesgos (honesta)

- M0+M1: semanas. M2: el primer "emite en Windows" creíble para una sola
  persona a tiempo completo: ~6–10 semanas en total.
- Paridad con macOS (compositor GPU, navegador, segmentación, instalador):
  6–12 meses.
- Riesgo 1: madurez del renderer de GPUI en Windows y la interop de
  texturas de preview (se resuelve en M0 o el plan cambia).
- Riesgo 2: el compositor es ~70 % del esfuerzo; sin GPU, la app pierde su
  razón de ser ("light by design"), por eso M5 no es opcional a largo plazo.
- Riesgo 3: Media Foundation es más verboso y asíncrono que VideoToolbox;
  presupuestar tiempo de depuración de encoder más que de captura.

## Fuera de alcance de este plan

Linux. ARM64 en Windows. Publicar en tiendas. Cambiar el modelo de
licencia o de actualización de macOS.
