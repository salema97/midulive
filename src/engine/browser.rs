    use super::capture::FrameSlot;
    use crate::config::BrowserSource;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    /// Fuente web: en Windows se captura con WebView2 (módulo `web` de
    /// platform) en un hilo STA propio; aquí solo se publica en el slot.
    pub struct BrowserCapture {
        cancelled: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl BrowserCapture {
        pub fn start(source: &BrowserSource, slot: Arc<FrameSlot>, active: Arc<AtomicBool>) -> Self {
            {
                let cancelled = Arc::new(AtomicBool::new(false));
                let flag = cancelled.clone();
                let url = source.resolved_url().unwrap_or_else(|| source.url.clone());
                let (w, h) = (source.width, source.height);
                let thread = std::thread::Builder::new().name("midulive-webview2".into()).spawn(move || {
                    if let Err(e) = platform::web::run_web_capture(&url, w, h, &flag, &active, |frame| {
                        slot.publish(frame);
                    }) {
                        log::warn!("Fuente web detenida: {e}");
                    }
                });
                return Self { cancelled, thread: thread.ok() };
            }
        }
    }

    impl Drop for BrowserCapture {
        fn drop(&mut self) {
            self.cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }
