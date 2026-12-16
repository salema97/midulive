//! Codificador de vídeo: VideoToolbox en macOS (H.264 / HEVC, hardware o
//! software). Fuera de macOS solo están los tipos y el reloj de keyframes
//! (lógica pura, misma en todas las plataformas) y un `VideoEncoder` stub
//! cuyo `new` falla: el encoder real de Windows es Media Foundation (M2).

use super::flv::{self, MediaPacket};
#[cfg(target_os = "macos")]
use super::sys::{BufferPool, ColorMatrix, PixelBuffer, as_cfdict, dict, set_bool};
#[cfg(not(target_os = "macos"))]
use super::sys::PixelBuffer;
use crate::config::{EncoderKind, H264Profile, RateControl};
use anyhow::Result;
#[cfg(target_os = "macos")]
use anyhow::bail;
#[cfg(target_os = "macos")]
use objc2_core_foundation::{CFArray, CFBoolean, CFNumber, CFType};
#[cfg(target_os = "macos")]
use objc2_core_media::{CMSampleBuffer, CMTime, CMTimeFlags, kCMVideoCodecType_H264, kCMVideoCodecType_HEVC};
#[cfg(target_os = "macos")]
use objc2_core_video::kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
use parking_lot::Mutex;
#[cfg(target_os = "macos")]
use platform::cm::SampleBufferExt;
#[cfg(target_os = "macos")]
use platform::consts::*;
#[cfg(target_os = "macos")]
use platform::vt::CompressionSession;
use std::sync::Arc;
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64};
#[cfg(not(target_os = "macos"))]
use std::sync::atomic::{AtomicU32, AtomicU64};
use std::sync::atomic::Ordering;
#[cfg(target_os = "macos")]
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct VideoEncoderConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub keyframe_sec: u32,
    pub kind: EncoderKind,
    pub profile: H264Profile,
    pub rate_control: RateControl,
    /// `true` en directo (baja latencia); `false` en grabación local (más margen de calidad).
    pub real_time: bool,
    /// Calidad constante (0.0..=1.0) en VideoToolbox: cuando se indica, reemplaza
    /// CBR/ABR para mantener un QP bajo constante incluso en pantallas estáticas.
    pub quality: Option<f32>,
}

pub type PacketSink = Box<dyn Fn(MediaPacket) + Send + Sync>;

/// Para qué hace falta un keyframe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyframeNeed {
    /// Un destino o una grabación empieza (o se resincroniza): en el siguiente frame.
    Now,
    /// Un destino descartó frames por congestión. Basta el siguiente GOP: un
    /// keyframe forzado lo pagarían en calidad todos los destinos del codificador.
    Recovery,
}

/// Pide un keyframe en la pista indicada (`None`: todas).
pub type KeyframeRequester = Arc<dyn Fn(Option<u8>, KeyframeNeed) + Send + Sync>;

/// Momento del lienzo de un frame. Los GOP se cuentan en ticks del lienzo,
/// así todas las calidades de un lienzo ponen el keyframe en el mismo frame
/// (Twitch Enhanced las corta a la vez para cambiar de calidad).
#[derive(Clone, Copy, Debug)]
pub struct FrameTick {
    /// Tick del lienzo desde que empezó la codificación.
    pub index: u64,
    /// Ticks por segundo del lienzo.
    pub fps: u32,
    /// Un GOP sólo empieza en ticks múltiplos de este valor: los que reciben
    /// todos los codificadores del lienzo (mcm de sus divisores).
    pub align: u64,
}

/// Una petición de recuperación sólo adelanta el keyframe si el siguiente GOP
/// tardaría más que esto (intervalos de keyframe largos).
const RECOVERY_MAX_WAIT_SEC: u64 = 3;
/// Sin GOP previo.
const NO_GOP: u64 = u64::MAX;

/// Cuándo va cada keyframe. Las calidades de Twitch Enhanced comparten uno: el
/// primer codificador que pasa por un tick decide por todos. Si no, una
/// petición que llega mientras se codifica un tick (desde el hilo de un
/// destino) caería en ese tick en unas calidades y en el siguiente en otras.
pub struct KeyframeClock(Mutex<ClockState>);

struct ClockState {
    now: bool,
    recovery: bool,
    /// GOP (tick / ticks por GOP) del último keyframe programado.
    last_gop: u64,
    last_key_tick: u64,
    /// Último tick decidido y si llevaba keyframe.
    decided: Option<(u64, bool)>,
}

impl KeyframeClock {
    pub fn new() -> Arc<Self> {
        Arc::new(Self(Mutex::new(ClockState {
            now: true,
            recovery: false,
            last_gop: NO_GOP,
            last_key_tick: NO_GOP,
            decided: None,
        })))
    }

    fn request(&self, need: KeyframeNeed) {
        let mut state = self.0.lock();
        match need {
            KeyframeNeed::Now => state.now = true,
            KeyframeNeed::Recovery => state.recovery = true,
        }
    }

    /// ¿Va un keyframe en este tick? Al empezar cada GOP, cuando se pidió uno
    /// para ya o cuando una recuperación esperaría demasiado al siguiente GOP.
    fn decide(&self, tick: FrameTick, keyframe_sec: u32) -> bool {
        let mut state = self.0.lock();
        if let Some((index, keyframe)) = state.decided
            && index == tick.index
        {
            return keyframe;
        }
        if !tick.index.is_multiple_of(tick.align.max(1)) {
            return false;
        }
        let fps = u64::from(tick.fps.max(1));
        let gop_ticks = (fps * u64::from(keyframe_sec.clamp(1, 10))).max(1);
        let gop = tick.index / gop_ticks;
        let scheduled = std::mem::replace(&mut state.last_gop, gop) != gop;
        let now = std::mem::take(&mut state.now);
        let recovery = state.recovery && {
            let max_wait = RECOVERY_MAX_WAIT_SEC * fps;
            let until_next = gop_ticks - tick.index % gop_ticks;
            let last = state.last_key_tick;
            until_next > max_wait && (last == NO_GOP || tick.index.saturating_sub(last) >= max_wait)
        };
        let keyframe = scheduled || now || recovery;
        if keyframe {
            state.recovery = false;
            state.last_key_tick = tick.index;
        }
        state.decided = Some((tick.index, keyframe));
        keyframe
    }
}

/// Lo que comparte el callback de VideoToolbox con el codificador.
#[cfg(target_os = "macos")]
struct CallbackCtx {
    sink: PacketSink,
    hevc: bool,
    /// Pista de vídeo de los paquetes (Enhanced RTMP multipista; 0 normalmente).
    track: u8,
    last_config: Mutex<Vec<u8>>,
    encoded: AtomicU64,
    failed: AtomicU64,
    /// Sesión vigente: lo que entregue una sesión ya sustituida se descarta
    /// (iría detrás del keyframe de la nueva con tiempos anteriores).
    generation: AtomicU64,
    /// Errores seguidos que devuelve VideoToolbox en el callback.
    failing: AtomicU32,
    /// Última vez (`sys::now_ns`) que la sesión vigente llamó al callback.
    last_output_ns: AtomicU64,
}

/// La sesión de VideoToolbox en uso y lo que se averiguó al crearla.
#[cfg(target_os = "macos")]
struct Live {
    session: Arc<CompressionSession>,
    /// La sesión acepta `ConstantBitRate` (si no, va por bitrate medio con límites).
    cbr: bool,
    /// VideoToolbox confirma que codifica el chip (`None`: no lo informa).
    hardware: Option<bool>,
}

#[cfg(target_os = "macos")]
pub struct VideoEncoder {
    shared: Arc<Shared>,
    cfg: VideoEncoderConfig,
    input_size: (u32, u32),
    ctx: Arc<CallbackCtx>,
    bitrate_kbps: AtomicU32,
}

/// Lo que comparte el codificador con el hilo que recrea su sesión.
#[cfg(target_os = "macos")]
struct Shared {
    live: Mutex<Live>,
    keyframes: Arc<KeyframeClock>,
    /// Envíos seguidos que VideoToolbox ha rechazado.
    rejected: AtomicU32,
    /// Hay un hilo creando la sesión de reemplazo.
    rebuilding: AtomicBool,
    last_rebuild: Mutex<Option<Instant>>,
    rebuilds: AtomicU64,
    /// Lo que informa la sesión vigente (ver `Live::hardware`): 0 no lo dice,
    /// 1 software, 2 hardware. Fuera del cerrojo de la sesión, que se mantiene
    /// durante cada envío: la interfaz lo consulta cada segundo.
    hardware: AtomicU8,
    /// Último envío (`sys::now_ns`) y desde cuándo se cuenta un silencio del
    /// callback (se reinicia al instalar una sesión o tras un hueco de envíos).
    last_submit_ns: AtomicU64,
    stall_from_ns: AtomicU64,
}

/// `kVTInvalidSessionErr`: la sesión ya no sirve (p. ej. el sistema reinició el Media Engine).
#[cfg(target_os = "macos")]
const INVALID_SESSION: i32 = -12903;
/// `kVTVideoEncoderMalfunctionErr`.
#[cfg(target_os = "macos")]
const ENCODER_MALFUNCTION: i32 = -12911;
/// Entre dos intentos de recrear la sesión.
#[cfg(target_os = "macos")]
const REBUILD_COOLDOWN: Duration = Duration::from_secs(2);
/// Una sesión que acepta frames pero no entrega nada durante este tiempo está
/// colgada. Si dejan de enviarse frames más de la mitad, la cuenta vuelve a
/// empezar (ver `stall_reference`).
#[cfg(target_os = "macos")]
const OUTPUT_STALL_NS: u64 = 3_000_000_000;

/// Desde cuándo se cuenta el silencio del callback al enviar en `now` (el
/// envío anterior fue en `previous`): tras un hueco de envíos, desde ahora.
#[cfg(target_os = "macos")]
fn stall_reference(now: u64, previous: u64, from: u64) -> u64 {
    if now.saturating_sub(previous) > OUTPUT_STALL_NS / 2 { now } else { from }
}

#[cfg(target_os = "macos")]
fn hardware_code(hardware: Option<bool>) -> u8 {
    match hardware {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    }
}

/// Bitrate medio con un límite duro por ventana de 1 s.
#[cfg(target_os = "macos")]
fn set_average(s: &CompressionSession, bps: i32, rate_control: RateControl, real_time: bool) -> bool {
    let ok = s.set(kVTCompressionPropertyKey_AverageBitRate(), &CFNumber::new_i32(bps)) == 0;
    let factor = match (rate_control, real_time) {
        (RateControl::Cbr, _) => 1.15,
        (RateControl::Abr, true) => 1.5,
        (RateControl::Abr, false) => 2.0,
    };
    let bytes = CFNumber::new_i64(((bps as f64 * factor / 8.0).max(1.0)) as i64);
    let secs = CFNumber::new_f64(1.0);
    let limits = CFArray::<CFType>::from_objects(&[&**bytes, &**secs]);
    s.set(kVTCompressionPropertyKey_DataRateLimits(), &limits);
    ok
}

/// Lo que VideoToolbox dice que usa de verdad la sesión.
#[cfg(target_os = "macos")]
fn using_hardware(s: &CompressionSession) -> Option<bool> {
    let value = s.get(kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder())?;
    value.downcast_ref::<CFBoolean>().map(|b| b.as_bool())
}

/// Crea y configura una sesión que publica con `ctx`. Pasa a ser la vigente
/// cuando se publica su generación (la devuelta) con [`install`].
#[cfg(target_os = "macos")]
fn open_session(cfg: &VideoEncoderConfig, input_size: (u32, u32), kbps: u32, ctx: &Arc<CallbackCtx>) -> Result<(Live, u64)> {
    let trace_timings = super::frame_timings_enabled();
    let start = trace_timings.then(std::time::Instant::now);
    let hevc = cfg.kind.is_hevc();
    let codec = if hevc { kCMVideoCodecType_HEVC } else { kCMVideoCodecType_H264 };
    let spec = dict();
    match cfg.kind {
        EncoderKind::H264Hardware | EncoderKind::HevcHardware => {
            set_bool(&spec, kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder(), true);
            set_bool(&spec, kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder(), true);
        }
        EncoderKind::H264Software => {
            set_bool(&spec, kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder(), false);
        }
    }
    let generation = ctx.generation.load(Ordering::Acquire) + 1;
    let callback_ctx = ctx.clone();
    let session = CompressionSession::new(
        cfg.width as i32,
        cfg.height as i32,
        codec,
        Some(as_cfdict(&spec)),
        // Los frames salen del pool NV12 del compositor con este tamaño.
        Some((input_size.0, input_size.1, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange)),
        move |sample| on_output(&callback_ctx, generation, sample),
    );
    let session = match session {
        Ok(session) => session,
        Err(status) => bail!(
            "{}",
            trf!(
                "No se pudo crear el codificador {} (VideoToolbox {status})",
                "Could not create the {} encoder (VideoToolbox {status})",
                cfg.kind.label()
            )
        ),
    };
    let s = &session;
    let bps = (u64::from(kbps.clamp(100, 500_000)) * 1000).min(i32::MAX as u64) as i32;
    let fps = cfg.fps.clamp(1, 1000) as i32;
    s.set(kVTCompressionPropertyKey_RealTime(), CFBoolean::new(cfg.real_time));
    // Evita que VideoToolbox sacrifique nitidez por velocidad o ahorro de energía.
    s.set(kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality(), CFBoolean::new(false));
    s.set(kVTCompressionPropertyKey_MaximizePowerEfficiency(), CFBoolean::new(false));
    s.set(kVTCompressionPropertyKey_AllowFrameReordering(), CFBoolean::new(false));
    let profile = if hevc {
        kVTProfileLevel_HEVC_Main_AutoLevel()
    } else {
        match cfg.profile {
            H264Profile::Baseline => kVTProfileLevel_H264_Baseline_AutoLevel(),
            H264Profile::Main => kVTProfileLevel_H264_Main_AutoLevel(),
            H264Profile::High => kVTProfileLevel_H264_High_AutoLevel(),
        }
    };
    s.set(kVTCompressionPropertyKey_ProfileLevel(), profile);
    if !hevc && cfg.profile != H264Profile::Baseline {
        s.set(kVTCompressionPropertyKey_H264EntropyMode(), kVTH264EntropyMode_CABAC());
    }
    s.set(kVTCompressionPropertyKey_ExpectedFrameRate(), &CFNumber::new_i32(fps));
    // Los keyframes los pide `VideoEncoder::keyframe_at` en ticks del lienzo.
    // VideoToolbox sólo pone uno si pasa un segundo más sin ninguno (p. ej. si
    // el lienzo deja de componer un rato): con su propia cuenta, cada calidad
    // lo pondría en un frame distinto o repetiría el nuestro un frame antes.
    let key_sec = cfg.keyframe_sec.clamp(1, 10) as i32 + 1;
    s.set(kVTCompressionPropertyKey_MaxKeyFrameInterval(), &CFNumber::new_i32(fps * key_sec));
    s.set(kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration(), &CFNumber::new_f64(key_sec as f64));
    s.set(kVTCompressionPropertyKey_ColorPrimaries(), kCVImageBufferColorPrimaries_ITU_R_709_2());
    // Coincide con los buffers del compositor (sRGB) para que VideoToolbox no
    // aplique una conversión de transferencia y QuickTime conserve el contraste original.
    s.set(kVTCompressionPropertyKey_TransferFunction(), kCVImageBufferTransferFunction_sRGB());
    s.set(kVTCompressionPropertyKey_YCbCrMatrix(), kCVImageBufferYCbCrMatrix_ITU_R_709_2());

    let quality_ok = cfg.quality.is_some_and(|q| {
        s.set(kVTCompressionPropertyKey_Quality(), &CFNumber::new_f32(q.clamp(0.1, 1.0))) == 0
    });
    let cbr = !quality_ok
        && cfg.rate_control == RateControl::Cbr
        && s.set(kVTCompressionPropertyKey_ConstantBitRate(), &CFNumber::new_i32(bps)) == 0;
    if !quality_ok && !cbr {
        set_average(s, bps, cfg.rate_control, cfg.real_time);
    }
    s.prepare();
    let hardware = using_hardware(s);
    if cfg.kind != EncoderKind::H264Software && hardware == Some(false) {
        log::warn!("VideoToolbox: {} no usa el codificador por hardware", cfg.kind.label());
    }
    let ready = trace_timings.then(std::time::Instant::now);
    warm_up(s, input_size, fps);
    if let (Some(start), Some(ready)) = (start, ready) {
        log::info!(
            "VideoToolbox {}×{}: preparar={:.2} ms precalentar={:.2} ms",
            cfg.width,
            cfg.height,
            ready.saturating_duration_since(start).as_secs_f64() * 1000.0,
            ready.elapsed().as_secs_f64() * 1000.0,
        );
    }
    Ok((Live { session: Arc::new(session), cbr, hardware }, generation))
}

/// Hace vigente la sesión `live`: desde aquí se descarta lo que entregue la anterior.
#[cfg(target_os = "macos")]
fn install(shared: &Shared, ctx: &CallbackCtx, (live, generation): (Live, u64)) -> Live {
    let mut current = shared.live.lock();
    shared.hardware.store(hardware_code(live.hardware), Ordering::Relaxed);
    shared.stall_from_ns.store(super::sys::now_ns(), Ordering::Relaxed);
    ctx.failing.store(0, Ordering::Relaxed);
    ctx.generation.store(generation, Ordering::Release);
    shared.rejected.store(0, Ordering::Relaxed);
    // La sesión nueva empieza en keyframe (y, en un grupo, todas las calidades con ella).
    shared.keyframes.request(KeyframeNeed::Now);
    std::mem::replace(&mut *current, live)
}

#[cfg(target_os = "macos")]
impl VideoEncoder {
    pub fn new(cfg: &VideoEncoderConfig, sink: PacketSink) -> Result<Self> {
        Self::new_track(cfg, 0, (cfg.width, cfg.height), sink)
    }

    /// Codificador cuyos paquetes van a la pista `track` de una conexión
    /// multipista. Acepta frames de cualquier tamaño: VideoToolbox los escala
    /// al de la sesión (así cada calidad sale del mismo frame compuesto).
    pub fn new_track(cfg: &VideoEncoderConfig, track: u8, input_size: (u32, u32), sink: PacketSink) -> Result<Self> {
        Self::new_in_group(cfg, track, input_size, sink, KeyframeClock::new())
    }

    /// Como [`Self::new_track`], con los keyframes de `keyframes` (compartido por
    /// las calidades de una misma conexión).
    pub fn new_in_group(
        cfg: &VideoEncoderConfig,
        track: u8,
        input_size: (u32, u32),
        sink: PacketSink,
        keyframes: Arc<KeyframeClock>,
    ) -> Result<Self> {
        let ctx = Arc::new(CallbackCtx {
            sink,
            hevc: cfg.kind.is_hevc(),
            track,
            last_config: Mutex::new(Vec::new()),
            encoded: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            generation: AtomicU64::new(0),
            failing: AtomicU32::new(0),
            last_output_ns: AtomicU64::new(0),
        });
        let kbps = cfg.bitrate_kbps.max(100);
        let (live, generation) = open_session(cfg, input_size, kbps, &ctx)?;
        ctx.generation.store(generation, Ordering::Release);
        let hardware = AtomicU8::new(hardware_code(live.hardware));
        Ok(Self {
            shared: Arc::new(Shared {
                hardware,
                last_submit_ns: AtomicU64::new(0),
                stall_from_ns: AtomicU64::new(super::sys::now_ns()),
                live: Mutex::new(live),
                keyframes,
                rejected: AtomicU32::new(0),
                rebuilding: AtomicBool::new(false),
                last_rebuild: Mutex::new(None),
                rebuilds: AtomicU64::new(0),
            }),
            cfg: cfg.clone(),
            input_size,
            ctx,
            bitrate_kbps: AtomicU32::new(kbps),
        })
    }

    /// ¿Codifica el chip? (`None`: VideoToolbox no lo informa).
    pub fn hardware(&self) -> Option<bool> {
        match self.shared.hardware.load(Ordering::Relaxed) {
            0 => None,
            code => Some(code == 2),
        }
    }

    /// Bitrate de vídeo actual (kbps).
    pub fn bitrate_kbps(&self) -> u32 {
        self.bitrate_kbps.load(Ordering::Relaxed)
    }

    /// Cambia el bitrate sin reiniciar la sesión (bitrate dinámico).
    /// Suelta el cerrojo antes de llamar a VideoToolbox para no frenar `encode`.
    pub fn set_bitrate(&self, kbps: u32) -> bool {
        let kbps = kbps.clamp(100, 500_000);
        let bps = (u64::from(kbps) * 1000).min(i32::MAX as u64) as i32;
        let (session, cbr) = {
            let live = self.shared.live.lock();
            (live.session.clone(), live.cbr)
        };
        let ok = if cbr {
            session.set(kVTCompressionPropertyKey_ConstantBitRate(), &CFNumber::new_i32(bps)) == 0
        } else {
            set_average(&session, bps, self.cfg.rate_control, self.cfg.real_time)
        };
        if ok {
            self.bitrate_kbps.store(kbps, Ordering::Relaxed);
        }
        ok
    }

    /// Pide un keyframe (a todo su grupo, si comparte reloj).
    pub fn request(&self, need: KeyframeNeed) {
        self.shared.keyframes.request(need);
    }

    fn keyframe_at(&self, tick: FrameTick) -> bool {
        self.shared.keyframes.decide(tick, self.cfg.keyframe_sec)
    }

    /// Codifica un frame con su tiempo de medios como reloj del GOP (sin lienzo).
    #[cfg(test)]
    pub fn encode(&self, frame: &PixelBuffer, pts_ms: u64, duration_ms: u64) -> bool {
        let fps = self.cfg.fps.max(1);
        let tick = FrameTick { index: pts_ms * u64::from(fps) / 1000, fps, align: 1 };
        self.encode_at(frame, pts_ms, duration_ms, tick)
    }

    pub fn encode_at(&self, frame: &PixelBuffer, pts_ms: u64, duration_ms: u64, tick: FrameTick) -> bool {
        let pts = CMTime { value: pts_ms as i64, timescale: 1000, flags: CMTimeFlags::Valid, epoch: 0 };
        let duration =
            CMTime { value: duration_ms as i64, timescale: 1000, flags: CMTimeFlags::Valid, epoch: 0 };
        let shared = &self.shared;
        let keyframe = self.keyframe_at(tick);
        let props = keyframe.then(|| {
            let d = dict();
            set_bool(&d, kVTEncodeFrameOptionKey_ForceKeyFrame(), true);
            d
        });
        let session = shared.live.lock().session.clone();
        let status = session.encode(&frame.0, pts, duration, props.as_ref().map(as_cfdict));
        let stalled = status == 0 && self.output_stalled();
        let rejected = if status == 0 {
            shared.rejected.store(0, Ordering::Relaxed);
            0
        } else {
            if keyframe {
                shared.keyframes.request(KeyframeNeed::Now);
            }
            self.ctx.failed.fetch_add(1, Ordering::Relaxed);
            shared.rejected.fetch_add(1, Ordering::Relaxed) + 1
        };
        if let Some(reason) = self.lost(status, rejected, stalled) {
            self.recover(reason);
        }
        status == 0
    }

    /// ¿Lleva la sesión `OUTPUT_STALL_NS` aceptando frames sin llamar al
    /// callback (ni con un frame descartado)? Un hueco de envíos (la composición
    /// falló un rato) vuelve a empezar la cuenta: no es culpa de la sesión.
    fn output_stalled(&self) -> bool {
        let shared = &self.shared;
        let now = super::sys::now_ns();
        let previous = shared.last_submit_ns.swap(now, Ordering::Relaxed);
        let from = stall_reference(now, previous, shared.stall_from_ns.load(Ordering::Relaxed));
        shared.stall_from_ns.store(from, Ordering::Relaxed);
        now.saturating_sub(from.max(self.ctx.last_output_ns.load(Ordering::Relaxed))) > OUTPUT_STALL_NS
    }

    /// Si la sesión ya no codifica, por qué.
    fn lost(&self, status: i32, rejected: u32, stalled: bool) -> Option<String> {
        if matches!(status, INVALID_SESSION | ENCODER_MALFUNCTION) {
            return Some(format!("VideoToolbox {status}"));
        }
        if stalled {
            return Some(format!("sin salida en {} s", OUTPUT_STALL_NS / 1_000_000_000));
        }
        // Un segundo de frames (mínimo 10) seguidos con error. Un chip sólo
        // saturado responde tarde, pero responde: no es motivo para recrearla.
        let limit = self.cfg.fps.max(10);
        if rejected >= limit {
            return Some(format!("{rejected} envíos rechazados (VideoToolbox {status})"));
        }
        let failing = self.ctx.failing.load(Ordering::Relaxed);
        (failing >= limit).then(|| format!("{failing} frames seguidos con error"))
    }

    /// Sustituye la sesión por otra igual, creada en otro hilo: crearla y
    /// precalentarla no debe parar el hilo de composición (ni los demás
    /// lienzos y calidades). Quien usa este codificador no nota el cambio.
    fn recover(&self, reason: String) {
        let shared = &self.shared;
        {
            let mut last = shared.last_rebuild.lock();
            let now = Instant::now();
            if last.is_some_and(|t| now.saturating_duration_since(t) < REBUILD_COOLDOWN) {
                return;
            }
            if shared.rebuilding.swap(true, Ordering::AcqRel) {
                return;
            }
            *last = Some(now);
        }
        let (w, h) = (self.cfg.width, self.cfg.height);
        log::warn!("Codificador {} {w}×{h} sin respuesta ({reason}): se recrea la sesión", self.cfg.kind.label());
        let (shared, ctx, cfg, input_size) = (self.shared.clone(), self.ctx.clone(), self.cfg.clone(), self.input_size);
        let kbps = self.bitrate_kbps();
        let rebuild = move || {
            platform::process::set_thread_qos(platform::process::ThreadQos::UserInitiated);
            let opened = objc2::rc::autoreleasepool(|_| open_session(&cfg, input_size, kbps, &ctx));
            match opened {
                Ok(opened) => {
                    let old = install(&shared, &ctx, opened);
                    shared.rebuilds.fetch_add(1, Ordering::Relaxed);
                    log::info!("Codificador {w}×{h} recreado");
                    // La anterior está dañada o colgada: invalidarla evita que su
                    // Drop espere indefinidamente en `complete_frames`.
                    old.session.invalidate();
                    *shared.last_rebuild.lock() = Some(Instant::now());
                    shared.rebuilding.store(false, Ordering::Release);
                    drop(old);
                }
                Err(e) => {
                    log::error!("No se pudo recrear el codificador {w}×{h}: {e:#}");
                    *shared.last_rebuild.lock() = Some(Instant::now());
                    shared.rebuilding.store(false, Ordering::Release);
                }
            }
        };
        if let Err(e) = std::thread::Builder::new().name("midulive-vt-rebuild".into()).spawn(rebuild) {
            log::error!("No se pudo lanzar la recreación del codificador: {e}");
            self.shared.rebuilding.store(false, Ordering::Release);
        }
    }

    pub fn frames_encoded(&self) -> u64 {
        self.ctx.encoded.load(Ordering::Relaxed)
    }

    pub fn frames_failed(&self) -> u64 {
        self.ctx.failed.load(Ordering::Relaxed)
    }

    /// Veces que se ha recreado la sesión de VideoToolbox.
    #[cfg(test)]
    fn rebuilds(&self) -> u64 {
        self.shared.rebuilds.load(Ordering::Relaxed)
    }

    /// Simula que el sistema pierde la sesión.
    #[cfg(test)]
    fn invalidate_session(&self) {
        self.shared.live.lock().session.invalidate();
    }
}

/// El primer envío puede inicializar el Media Engine incluso después de
/// PrepareToEncodeFrames. Lo hacemos antes de publicar la sesión al compositor.
#[cfg(target_os = "macos")]
fn warm_up(session: &CompressionSession, (w, h): (u32, u32), fps: i32) {
    let frame = BufferPool::new(w, h, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, ColorMatrix::Bt709)
        .and_then(|pool| pool.next());
    let Some(frame) = frame else {
        log::warn!("No se pudo reservar el frame de precalentamiento de VideoToolbox");
        return;
    };
    // Precede a cualquier PTS real; su salida no llega al callback. El primer
    // envío real seguirá forzando un keyframe.
    let pts = CMTime { value: -1, timescale: fps, flags: CMTimeFlags::Valid, epoch: 0 };
    let duration = CMTime { value: 1, ..pts };
    let status = session.warm_up(&frame.0, pts, duration);
    if status != 0 {
        log::warn!("VideoToolbox no pudo precalentar el codificador ({status})");
    }
}

/// Cada muestra codificada (o fallida) de VideoToolbox.
#[cfg(target_os = "macos")]
fn on_output(ctx: &CallbackCtx, generation: u64, sample: Result<&CMSampleBuffer, i32>) {
    if ctx.generation.load(Ordering::Acquire) != generation {
        return;
    }
    // La sesión responde (aunque sea con un error o un frame descartado).
    ctx.last_output_ns.store(super::sys::now_ns(), Ordering::Relaxed);
    let sample = match sample {
        Ok(sample) => sample,
        Err(status) => {
            ctx.failed.fetch_add(1, Ordering::Relaxed);
            // Estado 0 sin muestra: VideoToolbox descartó el frame (no es un fallo de la sesión).
            if status != 0 {
                ctx.failing.fetch_add(1, Ordering::Relaxed);
            }
            return;
        }
    };
    ctx.failing.store(0, Ordering::Relaxed);
    let len = sample.data_len();
    let pts_ms = time_ms(sample.pts());
    let dts = sample.dts();
    let dts_ms = if dts.flags.contains(CMTimeFlags::Valid) { time_ms(dts) } else { pts_ms };
    let ts_ms = dts_ms.max(0) as u32;
    let keyframe = sample.is_keyframe();
    if keyframe
        && let Some(config) = sample.format_atom(if ctx.hevc { "hvcC" } else { "avcC" })
    {
        let mut last = ctx.last_config.lock();
        if *last != config {
            let mut header = flv::video_sequence_header_track(&config, ctx.hevc, ctx.track);
            header.ts_ms = ts_ms;
            (ctx.sink)(header);
            *last = config;
        }
    }
    if len == 0 {
        return;
    }
    let cts = (pts_ms - dts_ms).clamp(0, 10_000) as i32;
    let packet = flv::video_frame_track(len, keyframe, ts_ms, cts, ctx.hevc, ctx.track, |body| {
        sample.append_data(body, len)
    });
    if let Some(packet) = packet {
        ctx.encoded.fetch_add(1, Ordering::Relaxed);
        (ctx.sink)(packet);
    }
}

#[cfg(target_os = "macos")]
fn time_ms(t: CMTime) -> i64 {
    if t.timescale <= 0 {
        return 0;
    }
    (t.value as i128 * 1000 / t.timescale as i128) as i64
}


/// Fuera de macOS: encoder real con Media Foundation en Windows (M2) y
/// fallo explícito en el resto (sin VideoToolbox ni Media Foundation el
/// encoder no existe; nada de fingir que se emite).
#[cfg(not(target_os = "macos"))]
pub struct VideoEncoder {
    #[allow(dead_code)]
    cfg: VideoEncoderConfig,
    #[cfg(windows)]
    encoder: parking_lot::Mutex<platform::vt::MfEncoder>,
    #[cfg(windows)]
    sink: PacketSink,
    #[cfg(windows)]
    track: u8,
    #[cfg(windows)]
    last_config: Mutex<Vec<u8>>,
    keyframes: Arc<KeyframeClock>,
    bitrate_kbps: AtomicU32,
    encoded: AtomicU64,
    failed: AtomicU64,
}

#[cfg(not(target_os = "macos"))]
impl VideoEncoder {
    pub fn new(cfg: &VideoEncoderConfig, sink: PacketSink) -> Result<Self> {
        Self::new_in_group(cfg, 0, (cfg.width, cfg.height), sink, KeyframeClock::new())
    }

    pub fn new_track(cfg: &VideoEncoderConfig, track: u8, input_size: (u32, u32), sink: PacketSink) -> Result<Self> {
        Self::new_in_group(cfg, track, input_size, sink, KeyframeClock::new())
    }

    #[cfg(windows)]
    pub fn new_in_group(
        cfg: &VideoEncoderConfig,
        track: u8,
        _input_size: (u32, u32),
        sink: PacketSink,
        keyframes: Arc<KeyframeClock>,
    ) -> Result<Self> {
        let encoder = platform::vt::MfEncoder::new(cfg.width, cfg.height, cfg.fps, cfg.bitrate_kbps.max(100), cfg.keyframe_sec, cfg.kind.is_hevc())
            .map_err(|e| anyhow::anyhow!(e))?;
        log::info!(
            "Encoder MF: {} ({})",
            encoder.name(),
            if encoder.is_hardware() { "hardware" } else { "software" }
        );
        Ok(Self {
            cfg: cfg.clone(),
            encoder: parking_lot::Mutex::new(encoder),
            sink,
            track,
            last_config: Mutex::new(Vec::new()),
            keyframes,
            bitrate_kbps: AtomicU32::new(cfg.bitrate_kbps.max(100)),
            encoded: AtomicU64::new(0),
            failed: AtomicU64::new(0),
        })
    }

    #[cfg(not(windows))]
    pub fn new_in_group(
        _cfg: &VideoEncoderConfig,
        _track: u8,
        _input_size: (u32, u32),
        _sink: PacketSink,
        _keyframes: Arc<KeyframeClock>,
    ) -> Result<Self> {
        anyhow::bail!("VideoEncoder requires macOS or Windows (Media Foundation)")
    }

    pub fn hardware(&self) -> Option<bool> {
        #[cfg(windows)]
        return Some(self.encoder.lock().is_hardware());
        #[cfg(not(windows))]
        None
    }

    pub fn bitrate_kbps(&self) -> u32 {
        self.bitrate_kbps.load(Ordering::Relaxed)
    }

    pub fn set_bitrate(&self, kbps: u32) -> bool {
        self.bitrate_kbps.store(kbps, Ordering::Relaxed);
        true
    }

    pub fn request(&self, need: KeyframeNeed) {
        self.keyframes.request(need);
    }

    #[cfg(test)]
    pub fn encode(&self, frame: &PixelBuffer, pts_ms: u64, duration_ms: u64) -> bool {
        let fps = self.cfg.fps.max(1);
        let tick = FrameTick { index: pts_ms * u64::from(fps) / 1000, fps, align: 1 };
        self.encode_at(frame, pts_ms, duration_ms, tick)
    }

    pub fn encode_at(&self, frame: &PixelBuffer, pts_ms: u64, duration_ms: u64, tick: FrameTick) -> bool {
        #[cfg(not(windows))]
        {
            let _ = (frame, pts_ms, duration_ms, tick);
            self.failed.fetch_add(1, Ordering::Relaxed);
            false
        }
        #[cfg(windows)]
        {
            let keyframe = self.keyframes.decide(tick, self.cfg.keyframe_sec);
            let mut chunks: Vec<(Vec<u8>, i64)> = Vec::new();
            let result = {
                let mut encoder = self.encoder.lock();
                encoder.encode(frame, pts_ms as i64, duration_ms.max(1) as i64, keyframe, &mut |annexb, pts| {
                    chunks.push((annexb.to_vec(), pts));
                })
            };
            match result {
                Ok(()) => {
                    for (bytes, pts) in &chunks {
                        self.emit_annexb(bytes, *pts);
                    }
                    true
                }
                Err(e) => {
                    self.failed.fetch_add(1, Ordering::Relaxed);
                    log::warn!("Error del encoder Media Foundation: {e}");
                    false
                }
            }
        }
    }

    pub fn frames_encoded(&self) -> u64 {
        self.encoded.load(Ordering::Relaxed)
    }

    pub fn frames_failed(&self) -> u64 {
        self.failed.load(Ordering::Relaxed)
    }

    /// Convierte una muestra Annex B de Media Foundation en paquetes FLV
    /// (AVCC/HVCC), igual que `on_output` con las muestras de VideoToolbox:
    /// SPS/PPS (y VPS en HEVC) de un keyframe forman el registro de
    /// configuración y solo viajan los NAL de slice.
    #[cfg(windows)]
    fn emit_annexb(&self, annexb: &[u8], pts_ms: i64) {
        let hevc = self.cfg.kind.is_hevc();
        let nals = split_annexb(annexb, hevc);
        let find = |kind: u8| nals.iter().find(|(t, _)| *t == kind).map(|(_, n)| *n);
        let keyframe = if hevc {
            nals.iter().any(|(t, _)| matches!(t, 16 | 17 | 19 | 20 | 21))
        } else {
            nals.iter().any(|(t, _)| *t == 5)
        };
        let ts_ms = pts_ms.max(0) as u32;
        if keyframe {
            let config = if hevc {
                match (find(32), find(33), find(34)) {
                    (Some(vps), Some(sps), Some(pps)) => build_hvcc(vps, sps, pps),
                    _ => None,
                }
            } else if let (Some(sps), Some(pps)) = (find(7), find(8)) {
                (sps.len() >= 4).then(|| {
                    let mut config = Vec::with_capacity(7 + 2 + sps.len() + 2 + pps.len());
                    config.extend_from_slice(&[0x01, sps[1], sps[2], sps[3], 0xFF, 0xE1]);
                    config.extend_from_slice(&(sps.len() as u16).to_be_bytes());
                    config.extend_from_slice(sps);
                    config.push(1);
                    config.extend_from_slice(&(pps.len() as u16).to_be_bytes());
                    config.extend_from_slice(pps);
                    config
                })
            } else {
                None
            };
            if let Some(config) = config {
                let mut last = self.last_config.lock();
                if *last != config {
                    let mut header = flv::video_sequence_header_track(&config, hevc, self.track);
                    header.ts_ms = ts_ms;
                    (self.sink)(header);
                    *last = config;
                }
            }
        }
        let mut payload = Vec::with_capacity(annexb.len() + 8 * nals.len());
        for (kind, nal) in &nals {
            let is_slice = if hevc { *kind <= 21 } else { *kind == 1 || *kind == 5 };
            if is_slice {
                payload.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                payload.extend_from_slice(nal);
            }
        }
        if payload.is_empty() {
            return;
        }
        let len = payload.len();
        if let Some(packet) = flv::video_frame_track(len, keyframe, ts_ms, 0, hevc, self.track, |body| {
            body.extend_from_slice(&payload);
            true
        }) {
            self.encoded.fetch_add(1, Ordering::Relaxed);
            (self.sink)(packet);
        }
    }
}

/// Trocea Annex B en `(tipo, bytes sin start code)` por `00 00 01`/`00 00 00 01`.
/// El tipo es de 5 bits en H.264 y de 6 bits (primeros dos bytes) en HEVC.
#[cfg(windows)]
fn split_annexb(data: &[u8], hevc: bool) -> Vec<(u8, &[u8])> {
    let mut starts: Vec<(usize, usize)> = Vec::new(); // (inicio datos, inicio start code)
    let mut i = 0;
    while i + 2 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push((i + 3, i));
            i += 3;
        } else if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 0 && i + 3 < data.len() && data[i + 3] == 1 {
            starts.push((i + 4, i));
            i += 4;
        } else {
            i += 1;
        }
    }
    starts
        .iter()
        .enumerate()
        .filter_map(|(index, &(from, _))| {
            let to = starts.get(index + 1).map(|&(_, code)| code).unwrap_or(data.len());
            let nal = &data[from..to];
            let kind = if hevc {
                if nal.len() < 2 {
                    return None;
                }
                (nal[0] >> 1) & 0x3F
            } else {
                if nal.is_empty() {
                    return None;
                }
                nal[0] & 0x1F
            };
            (!nal.is_empty()).then(|| (kind, nal))
        })
        .collect()
}

/// Lector de bits sobre el RBSP (sin bytes de prevención de emulación).
struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl BitReader<'_> {
    fn read(&mut self, n: usize) -> u32 {
        let mut value = 0u32;
        for _ in 0..n {
            let byte = self.data.get(self.pos / 8).copied().unwrap_or(0);
            let bit = (byte >> (7 - (self.pos % 8))) & 1;
            value = (value << 1) | bit as u32;
            self.pos += 1;
        }
        value
    }

    fn ue(&mut self) -> u32 {
        let mut zeros = 0usize;
        while self.read(1) == 0 {
            zeros += 1;
            if zeros > 31 {
                break;
            }
        }
        if zeros == 0 {
            return 0;
        }
        (1u32 << zeros) - 1 + self.read(zeros)
    }
}

/// Construye el HEVCDecoderConfigurationRecord desde VPS/SPS/PPS: perfil y
/// nivel salen del SPS (profile_tier_level) y el chroma del parseo Exp-Golomb.
/// Devuelve `None` si el SPS no se puede leer (los slices siguen sin par).
#[cfg(windows)]
fn build_hvcc(vps: &[u8], sps: &[u8], pps: &[u8]) -> Option<Vec<u8>> {
    if sps.len() < 4 {
        return None;
    }
    // RBSP sin prevención de emulación, tras el header de 2 bytes.
    let mut rbsp = Vec::with_capacity(sps.len());
    let mut i = 2;
    while i < sps.len() {
        if i + 2 < sps.len() && sps[i] == 0 && sps[i + 1] == 0 && sps[i + 2] == 3 {
            rbsp.extend_from_slice(&sps[i..i + 2]);
            i += 3;
        } else {
            rbsp.push(sps[i]);
            i += 1;
        }
    }
    let mut br = BitReader { data: &rbsp, pos: 0 };
    let _vps_id = br.read(4);
    let max_sub_layers = br.read(3) as usize;
    let _nesting = br.read(1);
    let profile_space = br.read(2);
    let tier = br.read(1);
    let profile_idc = br.read(5);
    let compat = br.read(32);
    let constraint = ((br.read(16) as u64) << 32) | br.read(32) as u64;
    let level_idc = br.read(8);
    // profile_tier_level: banderas por subcapa, zerocillos y campos condicionales.
    let mut present: Vec<(u32, u32)> = Vec::new();
    for _ in 0..max_sub_layers {
        present.push((br.read(1), br.read(1)));
    }
    for _ in 0..max_sub_layers {
        br.read(2);
    }
    for &(profile_present, level_present) in &present {
        if profile_present == 1 {
            br.read(2 + 1 + 5 + 32 + 48);
        }
        if level_present == 1 {
            br.read(8);
        }
    }
    let _sps_id = br.ue();
    let chroma_format_idc = br.ue();
    let mut config = Vec::with_capacity(23 + vps.len() + sps.len() + pps.len() + 9);
    config.push(1);
    config.push(((profile_space << 6) | (tier << 5) | profile_idc) as u8);
    config.extend_from_slice(&compat.to_be_bytes());
    for shift in [40, 32, 24, 16, 8, 0] {
        config.push((constraint >> shift) as u8);
    }
    config.push(level_idc as u8);
    config.extend_from_slice(&[0xF0, 0x00]); // min_spatial_segmentation_idc = 0
    config.push(0xFC | 2); // parallelismType = 2 (slices independientes)
    config.push(0xFC | (chroma_format_idc & 3) as u8);
    config.push(0xF8); // bitDepthLumaMinus8 = 0
    config.push(0xF8); // bitDepthChromaMinus8 = 0
    config.extend_from_slice(&0u16.to_be_bytes()); // avgFrameRate = 0 (desconocido)
    config.push(0xFF); // reserved + lengthSizeMinusOne = 3 (longitudes de 4 bytes)
    config.push(3); // numOfArrays: VPS, SPS, PPS
    for (kind, nal) in [(32u8, vps), (33u8, sps), (34u8, pps)] {
        config.push(0x80 | kind);
        config.extend_from_slice(&1u16.to_be_bytes());
        config.extend_from_slice(&(nal.len() as u16).to_be_bytes());
        config.extend_from_slice(nal);
    }
    Some(config)
}


#[cfg(all(test, target_os = "macos"))]
#[test]
fn warmup_never_publishes_a_sample_or_consumes_the_first_keyframe() {
    let cfg = VideoEncoderConfig {
        width: 640, height: 360, fps: 60, bitrate_kbps: 2500, keyframe_sec: 2,
        kind: EncoderKind::H264Hardware, profile: H264Profile::High, rate_control: RateControl::Cbr,
        real_time: true, quality: None,
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let encoder = VideoEncoder::new(&cfg, Box::new(move |pkt| tx.send(pkt).unwrap())).unwrap();
    assert_eq!((encoder.frames_encoded(), encoder.frames_failed()), (0, 0));
    assert!(rx.try_recv().is_err());

    let pool = BufferPool::new(640, 360, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, ColorMatrix::Bt709).unwrap();
    assert!(encoder.encode(&pool.next().unwrap(), 123, 17));
    drop(encoder); // drena los callbacks pendientes
    let packets: Vec<_> = rx.into_iter().collect();
    assert_eq!(packets.len(), 2);
    assert!(packets[0].header);
    assert!(packets[1].keyframe && !packets[1].header);
    assert_eq!(packets[1].ts_ms, 123);
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn encoders_emit_periodic_keyframes_in_media_time() {
    let pool = BufferPool::new(320, 180, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, ColorMatrix::Bt709).unwrap();
    let frame = pool.next().unwrap();
    for kind in [EncoderKind::H264Hardware, EncoderKind::HevcHardware] {
        let cfg = VideoEncoderConfig {
            width: 320, height: 180, fps: 4, bitrate_kbps: 400, keyframe_sec: 1,
            kind, profile: H264Profile::High, rate_control: RateControl::Cbr,
            real_time: true, quality: None,
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let encoder = VideoEncoder::new(&cfg, Box::new(move |pkt| tx.send(pkt).unwrap())).unwrap();
        for pts in [0, 250, 500, 750, 1000] {
            assert!(encoder.encode(&frame, pts, 250));
        }
        drop(encoder);
        let keyframes: Vec<_> = rx.into_iter().filter(|p| !p.header && p.keyframe).map(|p| p.ts_ms).collect();
        assert!(keyframes.starts_with(&[0]) && keyframes.len() >= 2, "{kind:?}: {keyframes:?}");
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn a_lost_session_is_recreated_and_resumes_with_a_keyframe() {
    let cfg = VideoEncoderConfig {
        width: 320, height: 180, fps: 30, bitrate_kbps: 800, keyframe_sec: 2,
        kind: EncoderKind::H264Hardware, profile: H264Profile::High, rate_control: RateControl::Cbr,
        real_time: true, quality: None,
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let encoder = VideoEncoder::new(&cfg, Box::new(move |pkt| tx.send(pkt).unwrap())).unwrap();
    let pool = BufferPool::new(320, 180, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, ColorMatrix::Bt709).unwrap();
    let frame = pool.next().unwrap();
    for i in 0..5 {
        assert!(encoder.encode(&frame, i * 33, 33));
    }
    encoder.invalidate_session();
    // El primer envío tras perder la sesión falla y la recrea en otro hilo.
    assert!(!encoder.encode(&frame, 5 * 33, 33));
    let deadline = Instant::now() + Duration::from_secs(5);
    while encoder.rebuilds() == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(encoder.rebuilds(), 1);
    for i in 6..12 {
        assert!(encoder.encode(&frame, i * 33, 33));
    }
    drop(encoder);
    let frames: Vec<_> = rx.into_iter().filter(|p| !p.header).collect();
    let times: Vec<_> = frames.iter().map(|p| p.ts_ms).collect();
    assert!(times.windows(2).all(|w| w[0] < w[1]), "{times:?}");
    let resumed = frames.iter().position(|p| p.ts_ms >= 6 * 33).unwrap();
    assert!(frames[resumed].keyframe, "{times:?}");
    assert_eq!(frames.len(), 11);
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn a_session_that_accepts_frames_but_never_answers_is_lost() {
    const S: u64 = 1_000_000_000;
    let stalled = |now: u64, previous: u64, from: u64, output: u64| {
        let from = stall_reference(now, previous, from);
        now.saturating_sub(from.max(output)) > OUTPUT_STALL_NS
    };
    // Envíos cada 33 ms y el callback calla desde hace más de 3 s.
    assert!(stalled(100 * S, 100 * S - S / 30, 90 * S, 96 * S));
    // Responde (aunque sea descartando frames): sigue viva.
    assert!(!stalled(100 * S, 100 * S - S / 30, 90 * S, 99 * S));
    // Tras un hueco de envíos (la composición falló un rato) la cuenta vuelve a empezar.
    assert!(!stalled(100 * S, 98 * S, 90 * S, 50 * S));
    // Recién creada, antes de su primera respuesta.
    assert!(!stalled(100 * S, 0, 0, 0));
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn keyframes_align_across_tracks_and_recovery_waits_for_the_next_gop() {
    let open = |fps, keyframe_sec, clock: &Arc<KeyframeClock>| {
        let cfg = VideoEncoderConfig {
            width: 320, height: 180, fps, bitrate_kbps: 400, keyframe_sec,
            kind: EncoderKind::H264Hardware, profile: H264Profile::High, rate_control: RateControl::Cbr,
            real_time: true, quality: None,
        };
        VideoEncoder::new_in_group(&cfg, 0, (320, 180), Box::new(|_| {}), clock.clone()).unwrap()
    };
    // Lienzo a 60 fps: una calidad a 60 y otra a 30 (divisor 2), GOP de 2 s.
    // Empiezan en un tick impar y se salta el tick del GOP: las dos lo ponen en el mismo.
    let clock = KeyframeClock::new();
    let (full, half) = (open(60, 2, &clock), open(30, 2, &clock));
    let mut keys: [Vec<u64>; 2] = [vec![], vec![]];
    for index in (1001..1500).filter(|&i| i != 1080) {
        let tick = FrameTick { index, fps: 60, align: 2 };
        if full.keyframe_at(tick) { keys[0].push(index); }
        if index == 1300 {
            full.request(KeyframeNeed::Recovery);
        }
        // Una petición urgente llega (desde otro hilo) entre la primera calidad y la
        // segunda del mismo tick: las dos la atienden en el siguiente, no cada una en uno.
        if index == 1402 {
            half.request(KeyframeNeed::Now);
        }
        if index % 2 == 0 && half.keyframe_at(tick) { keys[1].push(index); }
    }
    // La recuperación de 1300 espera al GOP de 1320; la petición urgente, al tick 1404.
    assert_eq!(keys[0], [1002, 1082, 1200, 1320, 1404, 1440]);
    assert_eq!(keys[0], keys[1]);

    // Con un GOP de 10 s, una recuperación no espera al siguiente: va en cuanto
    // han pasado 3 s desde el último keyframe.
    let long = open(30, 10, &KeyframeClock::new());
    let mut keys = vec![];
    for index in 0..400 {
        if index == 30 { long.request(KeyframeNeed::Recovery); }
        if long.keyframe_at(FrameTick { index, fps: 30, align: 1 }) { keys.push(index); }
    }
    assert_eq!(keys, [0, 90, 300]);
}
