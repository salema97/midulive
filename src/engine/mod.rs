pub mod audio;
#[cfg(target_os = "macos")]
pub mod browser;
pub mod capture;
#[cfg(target_os = "macos")]
pub mod compositor;
pub mod core;
#[cfg(target_os = "macos")]
pub mod devices;
pub mod enhanced;
pub mod flv;
pub mod gpu;
#[cfg(target_os = "macos")]
pub mod media;
pub mod output;
pub mod recorder;
pub mod rtmp;
#[cfg(target_os = "macos")]
pub mod segment;
pub mod sys;
pub mod video_encoder;
pub mod voice;

pub use self::core::{DestStats, Engine, FrameHealth, Stats};
pub use self::output::DestState;

use self::audio::AudioInput;
use self::capture::{CaptureKey, FrameSlot};
use crate::config::VideoSettings;
use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

pub(super) fn frame_timings_enabled() -> bool {
    std::env::var_os("MIDULIVE_FRAME_TIMINGS").is_some_and(|v| v == "1")
}

/// Arranca la captura de vídeo para `key`. La sesión se detiene al soltar el valor devuelto.
/// `control` sólo se usa con vídeos: su audio y si se repite. `consuming` indica
/// si alguien usa los frames (las páginas web no se capturan si no).
pub fn start_capture(
    key: &CaptureKey,
    slot: Arc<FrameSlot>,
    video: &VideoSettings,
    control: Option<Arc<media::VideoControl>>,
    consuming: &Arc<AtomicBool>,
) -> Arc<dyn Any + Send + Sync> {
    use devices::{AvCapture, ScreenCapture, ScreenTarget};
    match key {
        CaptureKey::Display { display, cursor } => {
            let target = ScreenTarget::Display { display: display.clone(), cursor: *cursor };
            Arc::new(ScreenCapture::start(target, Some(slot), None, video, Some(consuming.clone())))
        }
        CaptureKey::Window(id) => {
            let target = ScreenTarget::Window(*id);
            Arc::new(ScreenCapture::start(target, Some(slot), None, video, Some(consuming.clone())))
        }
        CaptureKey::Camera(device) => {
            Arc::new(AvCapture::camera(device, slot, (video.height.min(video.width), video.fps), consuming.clone()))
        }
        CaptureKey::Video(path) => {
            Arc::new(media::VideoPlayer::start(path, slot, control.unwrap_or_default(), consuming.clone(), video.fps))
        }
        CaptureKey::Browser(source) => Arc::new(browser::BrowserCapture::start(source, slot, consuming.clone())),
    }
}

pub fn start_mic(device: Option<&str>, input: Arc<AudioInput>) -> Option<Arc<dyn Any + Send + Sync>> {
    Some(Arc::new(devices::AvCapture::microphone(device, input)))
}

pub fn start_system_audio(input: Arc<AudioInput>) -> Option<Arc<dyn Any + Send + Sync>> {
    let video = VideoSettings::default();
    Some(Arc::new(devices::ScreenCapture::start(devices::ScreenTarget::SystemAudio, None, Some(input), &video, None)))
}

// Stubs fuera de macOS (M1/M2 del plan): misma API pública que los módulos
// reales, sin capturar nada. Las fuentes quedan en negro hasta que llegue
// su implementación (WebView2 en M5, Media Foundation en M2, ONNX en M5);
// el resto del engine no cambia según la plataforma.

#[cfg(not(target_os = "macos"))]
pub mod browser {
    use super::capture::FrameSlot;
    use crate::config::BrowserSource;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    /// Fuente web: en Windows llega con WebView2 (M5).
    pub struct BrowserCapture;

    impl BrowserCapture {
        pub fn start(_source: &BrowserSource, _slot: Arc<FrameSlot>, _active: Arc<AtomicBool>) -> Self {
            Self
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub mod media {
    use super::audio::AudioInput;
    use super::capture::FrameSlot;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// Control de una fuente de vídeo: misma forma que en macOS.
    pub struct VideoControl {
        pub audio: Arc<AudioInput>,
        pub looping: AtomicBool,
    }

    impl Default for VideoControl {
        fn default() -> Self {
            Self { audio: Arc::new(AudioInput::default()), looping: AtomicBool::new(true) }
        }
    }

    /// Reproductor de fichero: en Windows llega con Media Foundation (M2).
    pub struct VideoPlayer {
        control: Arc<VideoControl>,
    }

    impl VideoPlayer {
        pub fn start(_path: &str, _slot: Arc<FrameSlot>, control: Arc<VideoControl>, _active: Arc<AtomicBool>, _fps: u32) -> Self {
            // `looping` deja de tener efecto sin reproducción; se conserva
            // el control para que el llamante no dependa de la plataforma.
            let _ = control.looping.load(Ordering::Relaxed);
            Self { control }
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub mod segment {
    use super::capture::{FrameSlot, MaskedSlot};
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    /// Recorte de persona: en Windows llega con ONNX Runtime (M5). La
    /// salida existe (vacía) para que el compositor trate la máscara igual.
    pub struct Segmenter {
        pub output: Arc<MaskedSlot>,
        /// Calidad «rápida» (menos CPU) en vez de «equilibrada».
        pub fast: bool,
    }

    impl Segmenter {
        pub fn start(_input: Arc<FrameSlot>, fast: bool, _active: Arc<AtomicBool>) -> Self {
            Self { output: Arc::new(MaskedSlot::default()), fast }
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub mod devices {
    use super::audio::AudioInput;
    use super::capture::{DisplayRef, FrameSlot};
    use crate::config::VideoSettings;
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    /// Sin TCC en Windows: el permiso real llega con DXGI/Media Foundation
    /// (M3); hasta entonces se anuncia concedido y no se captura nada.
    pub fn screen_permission() -> bool {
        true
    }

    pub fn request_screen_permission() -> bool {
        true
    }

    #[derive(Clone, Debug, PartialEq)]
    pub struct DisplayInfo {
        pub id: u32,
        pub uuid: String,
        pub width: u32,
        pub height: u32,
    }

    #[derive(Clone, Debug, PartialEq)]
    pub struct WindowInfo {
        pub id: u32,
        pub title: String,
        pub app: String,
        pub width: u32,
        pub height: u32,
    }

    #[derive(Clone, Debug, PartialEq)]
    pub struct DeviceInfo {
        pub id: String,
        pub name: String,
    }

    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct ShareableContent {
        pub displays: Vec<DisplayInfo>,
        pub windows: Vec<WindowInfo>,
    }

    #[cfg(not(windows))]
    pub fn list_shareable() -> ShareableContent {
        ShareableContent::default()
    }

    /// Enumeración real por DXGI (M3): el id es el índice de salida y el
    /// UUID viaja como el id en texto (las fuentes guardadas sin UUID se
    /// reconocen por id, igual que las antiguas en macOS).
    #[cfg(windows)]
    pub fn list_shareable() -> ShareableContent {
        ShareableContent {
            displays: platform::capture::list_displays()
                .into_iter()
                .map(|d| DisplayInfo { id: d.id, uuid: d.id.to_string(), width: d.width, height: d.height })
                .collect(),
            windows: Vec::new(),
        }
    }

    #[cfg(not(windows))]
    pub fn display_names() -> HashMap<u32, String> {
        HashMap::new()
    }

    #[cfg(windows)]
    pub fn display_names() -> HashMap<u32, String> {
        platform::capture::list_displays().into_iter().map(|d| (d.id, d.name)).collect()
    }

    #[cfg(not(windows))]
    pub fn main_display_id() -> u32 {
        0
    }

    #[cfg(windows)]
    pub fn main_display_id() -> u32 {
        platform::capture::list_displays().first().map(|d| d.id).unwrap_or(0)
    }

    #[cfg(not(windows))]
    pub fn list_cameras() -> Vec<DeviceInfo> {
        Vec::new()
    }

    #[cfg(windows)]
    pub fn list_cameras() -> Vec<DeviceInfo> {
        platform::capture::list_media_devices(true)
            .into_iter()
            .map(|d| DeviceInfo { id: d.id, name: d.name })
            .collect()
    }

    #[cfg(not(windows))]
    pub fn list_microphones() -> Vec<DeviceInfo> {
        Vec::new()
    }

    #[cfg(windows)]
    pub fn list_microphones() -> Vec<DeviceInfo> {
        platform::capture::list_media_devices(false)
            .into_iter()
            .map(|d| DeviceInfo { id: d.id, name: d.name })
            .collect()
    }

    #[cfg(not(windows))]
    pub fn default_microphone() -> Option<DeviceInfo> {
        None
    }

    #[cfg(windows)]
    pub fn default_microphone() -> Option<DeviceInfo> {
        list_microphones().into_iter().next()
    }

    /// El formato «AppleUSBAudioEngine:…» es de CoreAudio; sin él no hay nombre.
    pub fn name_from_unique_id(_id: &str) -> Option<String> {
        None
    }

    pub fn set_hide_notifications(_on: bool) {}

    #[derive(Clone, Debug)]
    pub enum ScreenTarget {
        Display { display: DisplayRef, cursor: bool },
        Window(u32),
        /// Sólo audio del sistema (vídeo mínimo descartado).
        SystemAudio,
    }

    pub struct ScreenCapture {
        #[cfg(windows)]
        cancelled: Arc<AtomicBool>,
        #[cfg(windows)]
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl ScreenCapture {
        pub fn start(
            target: ScreenTarget,
            slot: Option<Arc<FrameSlot>>,
            audio: Option<Arc<AudioInput>>,
            _video: &VideoSettings,
            _active: Option<Arc<AtomicBool>>,
        ) -> Self {
            #[cfg(windows)]
            {
                use std::sync::atomic::Ordering;
                if let ScreenTarget::Display { display, .. } = &target {
                    let display_id = match display {
                        super::capture::DisplayRef::Id(id) => *id,
                        super::capture::DisplayRef::Uuid(uuid) => uuid.parse().unwrap_or(0),
                    };
                    if let Some(slot) = slot {
                        let cancelled = Arc::new(AtomicBool::new(false));
                        let flag = cancelled.clone();
                        let thread = std::thread::Builder::new().name("midulive-dxgi-capture".into()).spawn(move || {
                            match platform::capture::DesktopCapture::new(display_id) {
                                Ok(mut capture) => {
                                    let mut first = true;
                                    while !flag.load(Ordering::Relaxed) {
                                        match capture.next_frame(100) {
                                            Ok(Some(frame)) => {
                                                if first {
                                                    log::info!(
                                                        "Captura DXGI en marcha: pantalla {display_id} {}x{}",
                                                        capture.width(),
                                                        capture.height()
                                                    );
                                                    first = false;
                                                }
                                                slot.publish(frame);
                                            }
                                            Ok(None) => {}
                                            Err(e) => {
                                                log::warn!("Captura DXGI detenida ({e})");
                                                break;
                                            }
                                        }
                                    }
                                }
                                Err(e) => log::warn!("No se pudo abrir la captura DXGI de la pantalla {display_id}: {e}"),
                            }
                        });
                        return Self { cancelled, thread: thread.ok() };
                    }
                }
                if matches!(target, ScreenTarget::SystemAudio)
                    && let Some(audio) = audio
                {
                    let cancelled = Arc::new(AtomicBool::new(false));
                    let flag = cancelled.clone();
                    let thread = std::thread::Builder::new().name("midulive-wasapi-loopback".into()).spawn(move || {
                        match platform::capture::WasapiCapture::system_audio() {
                            Ok(mut capture) => {
                                let mut first = true;
                                while !flag.load(Ordering::Relaxed) {
                                    match capture.read_block() {
                                        Ok(Some((samples, channels, _rate))) => {
                                            if first {
                                                log::info!("Audio del sistema WASAPI en marcha");
                                                first = false;
                                            }
                                            audio.push_interleaved(&samples, channels, None);
                                        }
                                        Ok(None) => std::thread::sleep(std::time::Duration::from_millis(5)),
                                        Err(e) => {
                                            log::warn!("Audio del sistema detenido: {e}");
                                            break;
                                        }
                                    }
                                }
                            }
                            Err(e) => log::warn!("No se pudo abrir el audio del sistema (WASAPI loopback): {e}"),
                        }
                    });
                    return Self { cancelled, thread: thread.ok() };
                }
                if matches!(target, ScreenTarget::Window(_)) {
                    log::warn!("La captura de ventana en Windows llega con Graphics Capture (M3b); esta fuente no capturará nada");
                }
                Self { cancelled: Arc::new(AtomicBool::new(true)), thread: None }
            }
            #[cfg(not(windows))]
            {
                let _ = (target, slot, audio);
                Self {}
            }
        }
    }

    #[cfg(windows)]
    impl Drop for ScreenCapture {
        fn drop(&mut self) {
            self.cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    pub struct AvCapture {
        video: bool,
        #[cfg(windows)]
        cancelled: Arc<AtomicBool>,
        #[cfg(windows)]
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl AvCapture {
        pub fn camera(device_id: &str, slot: Arc<FrameSlot>, _canvas: (u32, u32), _active: Arc<AtomicBool>) -> Self {
            #[cfg(windows)]
            {
                use std::sync::atomic::Ordering;
                let cancelled = Arc::new(AtomicBool::new(false));
                let flag = cancelled.clone();
                let wanted = device_id.to_string();
                let thread = std::thread::Builder::new().name("midulive-mf-camera".into()).spawn(move || {
                    match platform::capture::DeviceCapture::camera(Some(&wanted)) {
                        Ok(mut capture) => {
                            let mut first = true;
                            while !flag.load(Ordering::Relaxed) {
                                match capture.read_video_frame() {
                                    Ok(Some(frame)) => {
                                        if first {
                                            log::info!("Captura de cámara MF en marcha: {wanted}");
                                            first = false;
                                        }
                                        slot.publish(frame);
                                    }
                                    Ok(None) => break,
                                    Err(e) => {
                                        log::warn!("Captura de cámara detenida: {e}");
                                        break;
                                    }
                                }
                            }
                        }
                        Err(e) => log::warn!("No se pudo abrir la cámara ({wanted}): {e}"),
                    }
                });
                return Self { video: true, cancelled, thread: thread.ok() };
            }
            #[cfg(not(windows))]
            {
                let _ = (device_id, slot);
                Self { video: true }
            }
        }

        pub fn microphone(device_id: Option<&str>, input: Arc<AudioInput>) -> Self {
            #[cfg(windows)]
            {
                use std::sync::atomic::Ordering;
                let cancelled = Arc::new(AtomicBool::new(false));
                let flag = cancelled.clone();
                let wanted = device_id.map(str::to_string);
                let _ = &wanted;
                let thread = std::thread::Builder::new().name("midulive-wasapi-microphone".into()).spawn(move || {
                    match platform::capture::WasapiCapture::microphone() {
                        Ok(mut capture) => {
                            let mut first = true;
                            while !flag.load(Ordering::Relaxed) {
                                match capture.read_block() {
                                    Ok(Some((samples, channels, _rate))) => {
                                        if first {
                                            log::info!("Micrófono WASAPI en marcha");
                                            first = false;
                                        }
                                        input.push_interleaved(&samples, channels, None);
                                    }
                                    Ok(None) => std::thread::sleep(std::time::Duration::from_millis(5)),
                                    Err(e) => {
                                        log::warn!("Micrófono detenido: {e}");
                                        break;
                                    }
                                }
                            }
                        }
                        Err(e) => log::warn!("No se pudo abrir el micrófono (WASAPI): {e}"),
                    }
                });
                return Self { video: false, cancelled, thread: thread.ok() };
            }
            #[cfg(not(windows))]
            {
                let _ = (device_id, input);
                Self { video: false }
            }
        }

        pub fn is_camera(&self) -> bool {
            self.video
        }

        /// Sin vigilancia de dispositivos calientes todavía (M3b+): no se reabre solo.
        pub fn needs_restart(&self, _follow_default: bool) -> bool {
            false
        }
    }

    #[cfg(windows)]
    impl Drop for AvCapture {
        fn drop(&mut self) {
            self.cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub mod compositor {
    use super::sys::{BufferPool, ColorMatrix, PixelBuffer};
    use crate::config::{ChatHighlight, ChatMessage, ChatOverlayStyle, Countdown, Scene, TwitchAlert};
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64};

    pub(crate) static MEASURE_METAL: AtomicBool = AtomicBool::new(false);
    pub(crate) static METAL_NS: AtomicU64 = AtomicU64::new(0);
    pub(crate) static SCALED_PREVIEWS: AtomicU64 = AtomicU64::new(0);

    pub struct SourceFrame {
        pub stamp: u64,
        pub frame: PixelBuffer,
        pub person: Option<PixelBuffer>,
    }

    /// Capa ya resuelta: opaca fuera de macOS (el stub no compone nada).
    #[derive(Clone)]
    pub struct Layer;

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Target {
        Program,
        Preview(u32, u32),
    }

    /// Trabajo en curso: en el stub guarda el frame ya compuesto en CPU.
    pub struct PendingRender {
        frame: Option<PixelBuffer>,
        preview: Option<PixelBuffer>,
    }

    pub struct TwitchLayers {
        pub layers: Vec<Layer>,
        /// Es una prueba del editor: sólo para el preview.
        pub preview_only: bool,
    }

    /// Recursos GPU: en Windows llegan con D3D11/wgpu (M5). `Clone` como el
    /// real (referencias compartidas a dispositivo y colas).
    #[derive(Clone)]
    pub struct MetalResources;

    impl MetalResources {
        pub fn prepare() -> Option<Self> {
            Some(Self)
        }
    }

    pub struct Compositor {
        /// Tamaño nativo de cada fuente (según el último frame o recurso cargado).
        pub native_sizes: HashMap<u64, (f32, f32)>,
        /// Dónde queda la tarjeta del chat en el lienzo, ya reposada.
        pub chat_rect: Option<(f32, f32, f32, f32)>,
        sizes_changed: bool,
        canvas: (u32, u32),
    }

    impl Compositor {
        pub fn new(_metal: MetalResources) -> Self {
            Self { native_sizes: HashMap::new(), chat_rect: None, sizes_changed: false, canvas: (0, 0) }
        }

        pub fn renderer(&self) -> super::gpu::Renderer {
            super::gpu::Renderer::Metal { name: "Windows (stub)".to_string(), registry_id: 0 }
        }

        pub fn set_canvas(&mut self, width: u32, height: u32) { self.canvas = (width, height); }
        pub fn release_unused_pools(&mut self, _program: bool, _preview: bool) {}
        pub fn finish_transition(&self) {}
        pub fn share_images(&mut self, _other: &Compositor) {}
        pub fn trim_hidden(&self, _now: std::time::Instant) {}
        pub fn clear_images(&self) {}

        pub fn retain_sources(&mut self, _keep: &HashMap<u64, bool>, _chat: Option<Arc<ChatHighlight>>) {}

        pub fn take_sizes_changed(&mut self) -> bool {
            std::mem::take(&mut self.sizes_changed)
        }

        pub fn compose(&mut self, _scene: &Scene, _frame_for: impl FnMut(usize) -> Option<SourceFrame>) -> Vec<Layer> {
            Vec::new()
        }

        pub fn compose_at(
            &mut self,
            _scene: &Scene,
            _now_ms: u64,
            _frame_for: impl FnMut(usize) -> Option<SourceFrame>,
        ) -> Vec<Layer> {
            Vec::new()
        }

        pub fn recycle_layers(&mut self, _layers: Vec<Layer>) {}
        pub fn recycle_alert_layers(&mut self, _layers: Vec<Layer>) {}
        pub fn poll_images(&self) {}
        pub fn waiting_for_images(&self) -> bool {
            false
        }
        pub fn has_fresh_images(&self) -> bool {
            false
        }
        pub fn set_clock(&mut self, _tick: std::time::Instant) {}
        pub fn animating(&self) -> bool {
            false
        }

        pub fn update_feeds(&mut self, _messages: &Arc<Vec<ChatMessage>>, _live: bool) -> bool {
            false
        }

        pub fn needs_chat_settle(&self) -> bool {
            false
        }

        pub fn render(&mut self, _layers: &[Layer], target: Target) -> Option<PixelBuffer> {
            self.make_frame(target)
        }

        /// Frame sintético NV12 en CPU (gradiente) del tamaño del destino:
        /// sin GPU todavía (M5) el pipeline necesita frames reales para
        /// llegar al encoder; las capas se ignoran de momento.
        fn make_frame(&self, target: Target) -> Option<PixelBuffer> {
            let (w, h) = match target {
                Target::Program => {
                    if self.canvas == (0, 0) { (1280, 720) } else { self.canvas }
                }
                Target::Preview(w, h) => (w.max(16), h.max(16)),
            };
            let pool = BufferPool::new(w, h, platform::cv::FORMAT_NV12_VIDEO, ColorMatrix::Bt709)?;
            let mut frame = pool.next_mut()?;
            let mut lock = frame.lock()?;
            let luma = lock.plane_mut(0)?;
            for y in 0..luma.height {
                let row = &mut luma.data[y * luma.stride..(y + 1) * luma.stride];
                for (x, px) in row.iter_mut().take(luma.width).enumerate() {
                    *px = 16 + (x * 200 / luma.width.max(1)) as u8;
                }
            }
            if let Some(chroma) = lock.plane_mut(1) {
                chroma.data.fill(128);
            }
            Some(frame.into_shared())
        }

        pub fn render_frame(
            &mut self,
            _layers: &[Layer],
            target: Target,
            _preview_size: Option<(u32, u32)>,
        ) -> Option<(PixelBuffer, Option<PixelBuffer>)> {
            self.make_frame(target).map(|frame| (frame, None))
        }

        pub fn submit_frame(
            &mut self,
            _layers: &[Layer],
            target: Target,
            _preview_size: Option<(u32, u32)>,
        ) -> Option<PendingRender> {
            self.make_frame(target).map(|frame| PendingRender { frame: Some(frame), preview: None })
        }

        #[cfg(test)]
        pub fn render_transition(
            &mut self,
            _first: &[Layer],
            _second: Option<&[Layer]>,
            _opacity: f32,
            _target: Target,
            _preview_size: Option<(u32, u32)>,
        ) -> Option<(PixelBuffer, Option<PixelBuffer>)> {
            None
        }

        pub fn submit_transition(
            &mut self,
            _first: &[Layer],
            _second: Option<&[Layer]>,
            _opacity: f32,
            _target: Target,
            _preview_size: Option<(u32, u32)>,
        ) -> Option<PendingRender> {
            None
        }

        pub fn complete_render(&mut self, mut pending: PendingRender) -> Option<(PixelBuffer, Option<PixelBuffer>)> {
            Some((pending.frame.take()?, pending.preview.take()))
        }

        pub fn full_layer(&self, _frame: PixelBuffer, _opacity: f32) -> Layer {
            Layer
        }

        pub fn render_preview_from_output(&mut self, output: &PixelBuffer, pw: u32, ph: u32) -> Option<PixelBuffer> {
            // Igual que en macOS se devuelve directo si el programa ya es
            // grande; si no, el stub genera el frame del tamaño pedido.
            if direct_preview(output, pw, ph) {
                return Some(output.clone());
            }
            self.make_frame(Target::Preview(pw, ph))
        }

        pub fn set_twitch_alert(&mut self, _alert: Option<Arc<TwitchAlert>>) {}

        pub fn take_twitch_layers(&mut self) -> Option<TwitchLayers> {
            None
        }

        pub fn append_live_alert(&mut self, _layers: &mut Vec<Layer>) {}

        pub fn needs_alert_variant(&self, _twitch_only: bool) -> bool {
            false
        }
    }

    /// GPUI puede leer directamente el programa: mismo umbral lineal que en macOS.
    pub fn direct_preview(frame: &PixelBuffer, w: u32, h: u32) -> bool {
        frame.width() * 4 <= w as usize * 5 && frame.height() * 4 <= h as usize * 5
    }

    /// Tamaño en píxeles de una imagen en disco: llega con el rasterizador de M5.
    pub fn image_size(_path: &str) -> Option<(f32, f32)> {
        None
    }

    pub fn chat_size(_chat: &ChatHighlight, _style: &ChatOverlayStyle, _max_width: f32) -> Option<(f32, f32)> {
        None
    }

    pub fn countdown_size(_countdown: &Countdown) -> Option<(f32, f32)> {
        None
    }
}
