# Windows port

Based on Midulive by midudev (GPL-3.0-only, see NOTICE.md). Fork:
salema97/midulive. Branch: feature/windows-port. Plan: docs/WINDOWS-PORT.md.
Test runner: cargo test (macOS); cargo check --target x86_64-pc-windows-msvc.

## Specs

- S1: "Quiero copilar y build y ejecutame en windows estas en wsl" — la app debe compilar y ejecutarse en Windows.
- S2: "Creame un plan para que se pueda" — existe docs/WINDOWS-PORT.md con fases M0-M5.
- S3: "Hagamos un fork y comienza con la implementacion del plan" — fork salema97/midulive, rama feature/windows-port, implementación por unidades verificables sin romper macOS.

## Tasks

- T1: Dependencias Apple solo en target macOS (raíz + crates/platform), lib de platform vacía fuera de macOS, build.rs sin flag de enlazador de macOS en Windows. Linked S1, S3. Route: inline (unidad única sin trigger de escritor). Status: done. Evidencia: `cargo check -p midulive-platform --target x86_64-pc-windows-msvc` exit 0; app completa sigue exit 101 bloqueada en build scripts de dependencias GPUI (ver Log).
- T2: Superficie de errores del engine en Windows (imports objc2 directos en src/engine/devices.rs, media.rs, sys.rs) y tipos neutros PixelBuffer/PixelFormat. Linked S1. Status: in-progress (T2a hecha: 56→36 errores; queda T2b).
  - T2a: stubs neutros en platform para Windows (`cv` PixelBuffer en CPU con la misma API, `fs`, `process`), `sys` sin constantes de CoreVideo, fuera Unix en config/main/update, `gpu`/`obs_import` gateados a macOS con stub vacío, stubs de `browser`/`media`/`segment` y AAC en el engine (misma API pública). Verificado en Docker xwin local: `cargo xwin check --target x86_64-pc-windows-msvc` baja de 56 a 36 errores.
  - T2b: stubs/gateo de `compositor.rs` (+chat_feed, twitch_alerts), `devices.rs`, `video_encoder.rs` (tipos y KeyframeClock portables; sesión VT solo macOS) y Waker multiplataforma en `twitch/chat.rs` (par TCP loopback en Windows). Además: pool vía `platform::process::with_autoreleasepool`, stubs `input`/`cg`/`capture` en platform, `paint_surface` solo macOS, `statvfs` solo Unix. Verificado en Docker xwin local: `cargo xwin check --target x86_64-pc-windows-msvc` exit 0 y `cargo xwin build` genera `midulive.exe` (42 MB).
  - Hallazgo de ejecución (M0/M4): al lanzar el `.exe` debug en Windows, GPUI-Windows fallaba creando el renderer («Creating DirectX render pipelines: os error 3»). Causas: (1) el flag DEBUG de D3D11 sin capa de debug instalada (0x887A002D) y (2) en debug los shaders se cargan desde `CARGO_MANIFEST_DIR/src/shaders.hlsl`, ruta del árbol Linux de cross que no existe en Windows. Parche vendorizado `vendor/gpui-pre-windows` (patrón `vendor/*/MIDULIVE.md`): reintento sin DEBUG y búsqueda de `shaders.hlsl` junto al ejecutable (`src/`).
  - Verificado en vivo: `midulive.exe` (debug, cross xwin) copia en `C:\Users\<usuario>\` + `src/*.hlsl` junto al exe abre la ventana completa de Midulive en Windows (captura de pantalla del usuario: escena vacía, mixer, destinos y controles renderizados; proceso vivo). Lo que aún no hace nada, por diseño de esta fase: capturar fuentes (lista vacía), previsualizar (sin `paint_surface` en Windows hasta M4), codificar (stub M2) y grabar/emir.
  - Defecto menor detectado en vivo: faltan iconos `icons/cpu.svg`/`memory-stick.svg` en la barra de estado en debug — los assets se resuelven desde el árbol de compilación igual que los shaders. Arreglo: resolver assets junto al ejecutable en debug o embeberlos (release).
- T3: M2 encoder Media Foundation + selftest headless en Windows. Linked S1. Status: done (H.264; HEVC con fallback avisado a H.264).
  - Encoder de vídeo MF (`crates/platform/src/vt_windows.rs`): MFTEnumEx + ActivateObject, desbloqueo async, tipo de salida primero (con interlace), modo síncrono ProcessInput/ProcessOutput; salida Annex B convertida a AVCC reutilizando `flv::video_sequence_header_track`/`video_frame_track`. Clave: `GetInputAvailableType` falla con MF_E_INVALIDTYPE si no se fija antes el tipo de salida.
  - Encoder AAC MF (`crates/platform/src/aac_windows.rs`): se busca el «Microsoft AAC Audio Encoder MFT» por nombre (el filtro Float→AAC de MFTEnumEx devuelve 0 pese a existir), entrada Float anunciada en el índice 1, marcas de tiempo obligatorias en cada muestra, salida sin ADTS (se recorta si la trae).
  - Compositor stub: frames NV12 sintéticos en CPU (gradiente) para alimentar el pipeline sin GPU (M5) — el selftest no necesita fuentes reales.
  - Verificado en Windows: `--selftest --secs 5` contra mediamtx local publica RTMP (`live/selftest`, tracks H264+MPEG-4 Audio, destino Live ~236 kbps con el gradiente) y graba MP4 válido (avc1/avcC+mp4a/esds, ~150 KB en 5 s).
  - Pendiente dentro de M2: HEVC real (hvcC), `cpu_time_secs` real en Windows (hoy reloj de pared: marca 100%).
- T4: M3a captura de pantalla DXGI en Windows. Linked S1. Status: done. M3b: camara MF (codigo; sin camara en esta maquina) + microfono y audio del sistema WASAPI verificados en vivo (niveles reales mic=0.49 sistema=1.0). Ventana (Graphics Capture) sigue pendiente (M3c).
  - `platform::capture` (Windows): enumeración DXGI de salidas (`list_displays`) y `DesktopCapture` (Desktop Duplication → staging → `PixelBuffer` BGRA en CPU). El hilo vive en el engine (`devices::ScreenCapture`): publica en el `FrameSlot`, respeta cancelación al soltar la sesión.
  - Verificado en Windows: `--selftest --list` enumera 2 pantallas 1920×1080; `--selftest --display` abre la captura («Captura DXGI en marcha: pantalla 0 1920x1080»), la fuente reporta Ok y RTMP sigue en Live. Matiz honesto: el compositor stub aún emite el gradiente sintético (ignora capas), así que el contenido grabado todavía no es la pantalla — eso es M5.
  - Pendiente M3b: cámara/micrófono (Media Foundation), audio del sistema (WASAPI), captura de ventana (Graphics Capture; hoy avisa y no captura), cursor en duplicación.
- T5: M4 preview en Windows + assets. Linked S1. Status: done (con defecto de iconos documentado).
  - `draw_surfaces` del renderer D3D11 de GPUI 0.3.12 es un stub vacío y `PaintSurface` no tiene textura fuera de macOS: no hay superficie externa en Windows. Preview vía `paint_image` con `RenderImage` desde el frame convertido a BGRA en CPU (NV12 con coeficientes 601/709 según `is_bt601`), poda del atlas conservando las últimas 8 imágenes. El compositor stub ya devuelve frames de preview (`render_preview_from_output`).
  - Verificado: la app corre en Windows con el preview activo sin panics en el log (proceso vivo minutos; la captura de pantalla propia quedó tras el navegador del usuario, que estaba en uso).
  - Defecto conocido (preexistente, también en macOS): iconos del catálogo gpui-kit que no están en el set por defecto (`cpu`, `memory-stick`, `settings`, …) aparecen como huecos y el log se llena de «could not find asset». `AllAssets` tampoco los trae en el binario cross (el embed no contiene el SVG). Corrección robusta: añadir los iconos que falte a `resources/icons` propios o actualizar gpui-kit; no bloquea M4.

## Log

- L1: "Quiero copilar y build y ejecutame en windows estas en wsl"
- L2: "Creame un plan para que se pueda"
- L3: "Hagamos un fork y comienza con la implementacion del plan"
- Evidencia previa: `cargo check --target x86_64-pc-windows-msvc` fallaba con ``objc2` only works on Apple platforms` (exit 101) antes de T1.
- T1 verificado: tras gatear deps, ese error desaparece. `cargo check -p midulive-platform --target x86_64-pc-windows-msvc` → exit 0.
- Siguiente bloqueo al compilar la app entera desde WSL, ya en dependencias (antes de llegar al engine): `vendor/gpui-pre/build.rs` necesita `llvm-rc` en cross (resuelto descargando llvm-21 en /tmp, sin sudo) y después `aws-lc-sys` exige NASM + herramientas MSVC (`GNU compiler is not supported for this target`, `NASM command not found`). Conclusión: el build de referencia debe ser Windows nativo con Visual Studio Build Tools; el cross desde WSL solo sirve para `cargo check` de crates sin C/build scripts.
- Pendiente T2: obtener la superficie de errores del engine en Windows (imports objc2 en src/engine/*) compilando en Windows nativo, y crear los tipos neutros PixelBuffer/PixelFormat.
- Fork: salema97/midulive (desde midudev/midulive), remotes: origin=fork, upstream=midudev. Rama feature/windows-port.
- Patrón omnibar-app (verificado en ~/repositorios/omnibar-app): CI windows-latest con MSVC real (fxc.exe/rc.exe del SDK para GPUI), cross desde WSL con imagen Docker omnibar-xwin + cargo xwin + shaders .cso precompilados con fxc (GPUI_SHADERS_DIR; DXC incompatible), crates core/service/gpui por capas con cfg(windows), build-windows.ps1 + Inno Setup/MSIX. Adoptado: .github/workflows/windows-check.yml en este fork (gate: midulive-platform; diagnóstico continue-on-error: app completa).
- Método LOCAL corregido (a petición del usuario, como en omnibar): Docker omnibar-xwin desde WSL funciona para midulive sin fxc previo (el gpui vendorizado 0.3.12 no lo exigió en el check). Comando: mount del repo + nasm extraído en /opt/nasm (la imagen no trae nasm; aws-lc-sys llega vía rustls directo — alternativa futura: proveedor ring) + `cargo xwin check --target x86_64-pc-windows-msvc`. Resultado observado: platform exit 0 (21s, con warning de dep `log` sin uso en Windows, corregido gateándola a macos); app completa exit 101 con 57 errores, todos E0432/E0433 de imports (objc2_*, platform::*, dispatch2, std::os::unix en config.rs). Esa es la superficie de T2: cfg-gatear los imports del engine por módulo.
