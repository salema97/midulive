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


    /// Enumeración real por DXGI (M3): el id es el índice de salida y el
    /// UUID viaja como el id en texto (las fuentes guardadas sin UUID se
    /// reconocen por id, igual que las antiguas en macOS).
    pub fn list_shareable() -> ShareableContent {
        ShareableContent {
            displays: platform::capture::list_displays()
                .into_iter()
                .map(|d| DisplayInfo { id: d.id, uuid: d.id.to_string(), width: d.width, height: d.height })
                .collect(),
            windows: platform::capture::list_windows()
                .into_iter()
                .map(|w| WindowInfo { id: w.id, title: w.title, app: w.app, width: w.width, height: w.height })
                .collect(),
        }
    }


    pub fn display_names() -> HashMap<u32, String> {
        platform::capture::list_displays().into_iter().map(|d| (d.id, d.name)).collect()
    }


    pub fn main_display_id() -> u32 {
        platform::capture::list_displays().first().map(|d| d.id).unwrap_or(0)
    }


    pub fn list_cameras() -> Vec<DeviceInfo> {
        platform::capture::list_media_devices(true)
            .into_iter()
            .map(|d| DeviceInfo { id: d.id, name: d.name })
            .collect()
    }


    pub fn list_microphones() -> Vec<DeviceInfo> {
        platform::capture::list_media_devices(false)
            .into_iter()
            .map(|d| DeviceInfo { id: d.id, name: d.name })
            .collect()
    }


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
        cancelled: Arc<AtomicBool>,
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
            {
                use std::sync::atomic::Ordering;
                if let ScreenTarget::Display { display, cursor } = &target {
                    let display_id = match display {
                        super::capture::DisplayRef::Id(id) => *id,
                        super::capture::DisplayRef::Uuid(uuid) => uuid.parse().unwrap_or(0),
                    };
                    if let Some(slot) = slot.clone() {
                        let show_cursor = *cursor;
                        let cancelled = Arc::new(AtomicBool::new(false));
                        let flag = cancelled.clone();
                        let thread = std::thread::Builder::new().name("midulive-dxgi-capture".into()).spawn(move || {
                            match platform::capture::DesktopCapture::new(display_id) {
                                Ok(mut capture) => {
                                    let mut first = true;
                                    let mut cursor_logged = false;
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
                                                let frame = if show_cursor
                                                    && let Some((cursor_frame, dx, dy)) = capture.cursor_overlay()
                                                {
                                                    if !cursor_logged {
                                                        cursor_logged = true;
                                                        log::info!(
                                                            "Cursor DXGI recibido: {}x{} en ({dx},{dy})",
                                                            cursor_frame.width(),
                                                            cursor_frame.height()
                                                        );
                                                    }
                                                    blend_cursor(&frame, &cursor_frame, dx, dy).unwrap_or(frame)
                                                } else {
                                                    frame
                                                };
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
                                        Ok(Some((samples, channels, rate))) => {
                                            if first {
                                                log::info!("Audio del sistema WASAPI en marcha");
                                                first = false;
                                            }
                                            push_audio_block(&audio, &samples, channels, rate);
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
                if let ScreenTarget::Window(window_id) = &target
                    && let Some(slot) = slot.clone()
                {
                    let window_id = *window_id;
                    let cancelled = Arc::new(AtomicBool::new(false));
                    let flag = cancelled.clone();
                    let thread = std::thread::Builder::new().name("midulive-graphics-capture".into()).spawn(move || {
                        match platform::capture::WindowCapture::new(window_id) {
                            Ok(mut capture) => {
                                let mut first = true;
                                while !flag.load(Ordering::Relaxed) {
                                    match capture.next_frame(100) {
                                        Ok(Some(frame)) => {
                                            if first {
                                                log::info!("Captura de ventana Graphics Capture en marcha: {window_id}");
                                                first = false;
                                            }
                                            slot.publish(frame);
                                        }
                                        Ok(None) => {}
                                        Err(e) => {
                                            log::warn!("Captura de ventana detenida: {e}");
                                            break;
                                        }
                                    }
                                }
                            }
                            Err(e) => log::warn!("No se pudo abrir la captura de la ventana {window_id}: {e}"),
                        }
                    });
                    return Self { cancelled, thread: thread.ok() };
                }
                Self { cancelled: Arc::new(AtomicBool::new(true)), thread: None }
            }
        }
    }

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
        cancelled: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl AvCapture {
        pub fn camera(device_id: &str, slot: Arc<FrameSlot>, _canvas: (u32, u32), _active: Arc<AtomicBool>) -> Self {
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
        }

        pub fn microphone(device_id: Option<&str>, input: Arc<AudioInput>) -> Self {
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
                                    Ok(Some((samples, channels, rate))) => {
                                        if first {
                                            log::info!("Micrófono WASAPI en marcha");
                                            first = false;
                                        }
                                        push_audio_block(&input, &samples, channels, rate);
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
        }

        pub fn is_camera(&self) -> bool {
            self.video
        }

        /// Sin vigilancia de dispositivos calientes todavía (M3b+): no se reabre solo.
        pub fn needs_restart(&self, _follow_default: bool) -> bool {
            false
        }
    }

    impl Drop for AvCapture {
        fn drop(&mut self) {
            self.cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }


    /// Empuja un bloque al mezclador: directo si el endpoint va a 48 kHz,
    /// remuestreado si no (el mezclador trabaja siempre a 48 kHz).
    fn push_audio_block(input: &Arc<AudioInput>, samples: &[f32], channels: usize, rate: u32) {
        if rate == 48_000 {
            input.push_interleaved(samples, channels, None);
        } else {
            let frames = samples.len() / channels.max(1);
            input.push_resampled(frames, rate, None, |i| {
                let base = i * channels.max(1);
                [samples.get(base).copied().unwrap_or(0.0), samples.get(base + 1).copied().unwrap_or(samples.get(base).copied().unwrap_or(0.0))]
            });
        }
    }

    /// Compone la forma del cursor (BGRA con alfa) sobre un frame BGRA,
    /// devolviendo un frame nuevo (el recibido no se modifica).
    fn blend_cursor(
        frame: &crate::engine::sys::PixelBuffer,
        cursor: &crate::engine::sys::PixelBuffer,
        dx: i32,
        dy: i32,
    ) -> Option<crate::engine::sys::PixelBuffer> {
        use crate::engine::sys::{BufferPool, ColorMatrix};
        let (w, h) = (frame.width() as u32, frame.height() as u32);
        let mut pool = BufferPool::new(w, h, platform::cv::FORMAT_BGRA, ColorMatrix::Bt709)?;
        let mut out = pool.next_mut()?;
        {
            let src_lock = frame.lock_read()?;
            let src = src_lock.plane(0)?;
            let clock_lock = cursor.lock_read()?;
            let shape = clock_lock.plane(0)?;
            let mut lock = out.lock()?;
            let plane = lock.plane_mut(0)?;
            for y in 0..h as usize {
                let s = y * src.stride;
                let d = y * plane.stride;
                let n = (w as usize * 4).min(src.data.len().saturating_sub(s)).min(plane.data.len().saturating_sub(d));
                plane.data[d..d + n].copy_from_slice(&src.data[s..s + n]);
            }
            for cy in 0..cursor.height() as i32 {
                for cx in 0..cursor.width() as i32 {
                    let (tx, ty) = (dx + cx, dy + cy);
                    if tx < 0 || ty < 0 || tx as usize >= w as usize || ty as usize >= h as usize {
                        continue;
                    }
                    let si = cy as usize * shape.stride + cx as usize * 4;
                    let sa = shape.data.get(si + 3).copied().unwrap_or(0) as f32 / 255.0;
                    if sa <= 0.0 {
                        continue;
                    }
                    let di = ty as usize * plane.stride + tx as usize * 4;
                    for c in 0..3 {
                        let s = shape.data.get(si + c).copied().unwrap_or(0) as f32;
                        plane.data[di + c] = (s * sa + plane.data[di + c] as f32 * (1.0 - sa)).round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
        }
        Some(out.into_shared())
    }

