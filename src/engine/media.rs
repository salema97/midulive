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

    /// Reproductor de fichero: en Windows decodifica con `IMFSourceReader`
    /// (DXVA del sistema, GPU incluida). Dos lectores del mismo archivo,
    /// uno para el vídeo (publica en el slot) y otro para el audio.
    pub struct VideoPlayer {
        control: Arc<VideoControl>,
        cancelled: Arc<AtomicBool>,
        threads: Vec<std::thread::JoinHandle<()>>,
    }

    impl VideoPlayer {
        /// `active`: si alguien usa los frames (preview visible o emisión).
        pub fn start(
            path: &str,
            slot: Arc<FrameSlot>,
            control: Arc<VideoControl>,
            active: Arc<AtomicBool>,
            _fps: u32,
        ) -> Self {
            {
                let cancelled = Arc::new(AtomicBool::new(false));
                let mut threads = Vec::new();
                // Vídeo: el lector bloquea a su ritmo; al acabar, reabre si
                // el control pide bucle.
                {
                    let flag = cancelled.clone();
                    let path = path.to_string();
                    let slot = slot.clone();
                    let active = active.clone();
                    let looping = control.clone();
                    if let Ok(thread) = std::thread::Builder::new().name("midulive-mf-video".into()).spawn(move || {
                        loop {
                            if flag.load(Ordering::Relaxed) {
                                break;
                            }
                            let mut reader = match platform::capture::FileReader::open(&path) {
                                Ok(reader) => reader,
                                Err(e) => {
                                    log::warn!("No se pudo abrir el vídeo {path}: {e}");
                                    break;
                                }
                            };
                            if !reader.has_video() {
                                log::warn!("El archivo {path} no tiene pista de vídeo");
                                break;
                            }
                            let mut first = true;
                            // El lector entrega todo lo decodificado sin ritmo:
                            // se publica a la cadencia pedida (fps del lienzo).
                            let interval = std::time::Duration::from_secs_f64(1.0 / _fps.max(1) as f64);
                            let mut deadline = std::time::Instant::now();
                            loop {
                                if flag.load(Ordering::Relaxed) {
                                    break;
                                }
                                match reader.read_video() {
                                    Ok(Some(frame)) => {
                                        if first {
                                            log::info!("Vídeo MF en marcha: {path}");
                                            first = false;
                                        }
                                        if active.load(Ordering::Relaxed) {
                                            slot.publish(frame);
                                        }
                                        let now = std::time::Instant::now();
                                        deadline += interval;
                                        if deadline > now {
                                            std::thread::sleep(deadline - now);
                                        } else if now - deadline > std::time::Duration::from_secs(1) {
                                            deadline = now;
                                        }
                                    }
                                    Ok(None) => break,
                                    Err(e) => {
                                        log::warn!("Vídeo detenido ({path}): {e}");
                                        break;
                                    }
                                }
                            }
                            if flag.load(Ordering::Relaxed) || !looping.looping.load(Ordering::Relaxed) {
                                break;
                            }
                        }
                    }) {
                        threads.push(thread);
                    }
                }
                // Audio: segundo lector del mismo archivo hacia VideoControl.
                {
                    let flag = cancelled.clone();
                    let path = path.to_string();
                    let audio = control.audio.clone();
                    let looping = control.clone();
                    if let Ok(thread) = std::thread::Builder::new().name("midulive-mf-audio".into()).spawn(move || {
                        loop {
                            if flag.load(Ordering::Relaxed) {
                                break;
                            }
                            let mut reader = match platform::capture::FileReader::open(&path) {
                                Ok(reader) => reader,
                                Err(_) => break,
                            };
                            if !reader.has_audio() {
                                break;
                            }
                            loop {
                                if flag.load(Ordering::Relaxed) {
                                    break;
                                }
                                match reader.read_audio() {
                                    Ok(Some((samples, channels))) => {
                                        let frames = samples.len() / channels.max(1);
                                        audio.push_interleaved(&samples, channels, None);
                                        std::thread::sleep(std::time::Duration::from_secs_f64(
                                            frames as f64 / 48_000.0,
                                        ));
                                    }
                                    Ok(None) => break,
                                    Err(e) => {
                                        log::warn!("Audio del vídeo detenido ({path}): {e}");
                                        break;
                                    }
                                }
                            }
                            if flag.load(Ordering::Relaxed) || !looping.looping.load(Ordering::Relaxed) {
                                break;
                            }
                        }
                    }) {
                        threads.push(thread);
                    }
                }
                Self { control, cancelled, threads }
            }
        }
    }

    impl Drop for VideoPlayer {
        fn drop(&mut self) {
            self.cancelled.store(true, Ordering::Relaxed);
            for thread in self.threads.drain(..) {
                let _ = thread.join();
            }
        }
    }
