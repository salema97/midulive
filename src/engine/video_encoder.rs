//! Codificador de vídeo con Media Foundation (H.264 / HEVC, hardware o
//! software): los tipos y el reloj de keyframes son lógica pura compartida
//! y la sesión la pone `platform::vt` (Windows).

use super::flv::{self, MediaPacket};
use super::sys::PixelBuffer;
use crate::config::{EncoderKind, H264Profile, RateControl};
use anyhow::Result;
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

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

/// Encoder con Media Foundation (Windows): la sesión vive en
/// `platform::vt` y este tipo solo empaqueta los paquetes FLV.
pub struct VideoEncoder {
    #[allow(dead_code)]
    cfg: VideoEncoderConfig,
    encoder: parking_lot::Mutex<platform::vt::MfEncoder>,
    sink: PacketSink,
    track: u8,
    last_config: Mutex<Vec<u8>>,
    keyframes: Arc<KeyframeClock>,
    bitrate_kbps: AtomicU32,
    encoded: AtomicU64,
    failed: AtomicU64,
}

impl VideoEncoder {
    pub fn new(cfg: &VideoEncoderConfig, sink: PacketSink) -> Result<Self> {
        Self::new_in_group(cfg, 0, (cfg.width, cfg.height), sink, KeyframeClock::new())
    }

    pub fn new_track(cfg: &VideoEncoderConfig, track: u8, input_size: (u32, u32), sink: PacketSink) -> Result<Self> {
        Self::new_in_group(cfg, track, input_size, sink, KeyframeClock::new())
    }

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

    pub fn hardware(&self) -> Option<bool> {
        Some(self.encoder.lock().is_hardware())
    }

    #[cfg(test)]
    fn keyframe_at(&self, tick: FrameTick) -> bool {
        self.keyframes.decide(tick, self.cfg.keyframe_sec)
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


#[cfg(test)]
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
