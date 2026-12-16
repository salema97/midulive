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
