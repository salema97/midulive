//! Encoder AAC con Media Foundation (Windows): el equivalente a
//! AudioToolbox en macOS. Misma API segura que el encoder de macOS:
//! entra PCM `f32` entrelazado a la frecuencia de mezcla (48 kHz) en
//! bloques de `frames_per_packet` y salen paquetes AAC crudos (sin ADTS),
//! listos para el muxer FLV/MP4.
//!
//! Es un MFT asíncrono desbloqueado y usado en síncrono (igual que el
//! encoder H.264 de `vt_windows`): enumerar y fijar primero el tipo de
//! salida, después el de entrada.

use std::collections::VecDeque;
use windows::Win32::Media::MediaFoundation::*;
use windows::core::{GUID, Interface};

type Res<T> = Result<T, String>;

fn err(code: windows::core::Error) -> String {
    format!("Media Foundation AAC: {code}")
}


fn variant_ui4(value: u32) -> windows::Win32::System::Variant::VARIANT {
    use windows::Win32::System::Variant::{VT_UI4, VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0};
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_UI4,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: VARIANT_0_0_0 { ulVal: value },
            }),
        },
    }
}

pub struct AacEncoder {
    transform: IMFTransform,
    pending: VecDeque<(Vec<u8>, i64)>,
    out_acc: i64,
    out_rate: u32,
    last: Vec<u8>,
    expected: usize,
    next_pts: i64,
    duration: i64,
    in_rate: u32,
    src_rate: u32,
    channels: usize,
    in_buffer: Vec<f32>,
    frame_samples: usize,
}

// SAFETY: el MFT se crea, se mueve una vez al hilo del mezclador y solo se
// usa desde ahí (como el AudioConverter de macOS, que también es Send).
unsafe impl Send for AacEncoder {}

impl AacEncoder {
    pub fn new(sample_rate: u32, rate: u32, channels: u32, frames_per_packet: u32, bitrate: u32) -> Result<Self, i32> {
        Self::crear(sample_rate, rate, channels, bitrate).map(|(transform, in_rate)| Self {
            transform,
            in_rate,
            src_rate: sample_rate,
            channels: channels as usize,
            in_buffer: Vec::new(),
            frame_samples: frames_per_packet as usize * channels as usize,
            pending: VecDeque::new(),
            out_acc: 0,
            out_rate: rate,
            last: Vec::new(),
            expected: frames_per_packet as usize * channels as usize,
            next_pts: 0,
            duration: (frames_per_packet as i64 * 10_000_000) / sample_rate.max(1) as i64,
        })
        .map_err(|_| -1)
    }

    fn crear(_sample_rate: u32, rate: u32, channels: u32, bitrate: u32) -> Res<(IMFTransform, u32)> {
        // SAFETY: activación del encoder AAC del sistema y ajustes de tipos;
        // la MF copia los tipos al fijarlos. Los errores salen con etapa.
        unsafe {
            // La enumeración filtrada Float->AAC devuelve 0 en este sistema
            // aunque el MFT existe y anuncia Float: se busca por nombre en
            // la enumeración general de encoders de audio.
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            let _ = MFStartup(MF_VERSION, 0);
            let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count: u32 = 0;
            MFTEnumEx(MFT_CATEGORY_AUDIO_ENCODER, MFT_ENUM_FLAG(0), None, None, &mut activates, &mut count)
                .map_err(|e| format!("MFTEnumEx audio encoders: {e}"))?;
            if activates.is_null() || count == 0 {
                return Err("MFTEnumEx: no audio encoder MFT found".to_string());
            }
            let mut chosen: Option<IMFActivate> = None;
            for i in 0..count {
                if let Some(act) = (*activates.add(i as usize)).clone() {
                    let mut name = String::new();
                    if let Ok(len) = act.GetStringLength(&MFT_FRIENDLY_NAME_Attribute) {
                        let mut buf = vec![0u16; len as usize + 1];
                        let _ = act.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buf, None);
                        name = String::from_utf16_lossy(&buf).trim_matches('\0').to_string();
                    }
                    if name.contains("AAC Audio") {
                        chosen = Some(act);
                        break;
                    }
                }
            }
            windows::Win32::System::Com::CoTaskMemFree(Some(activates as *const core::ffi::c_void));
            let activate = chosen.ok_or("MFTEnumEx: Microsoft AAC Audio Encoder not found")?;
            let _ = activate.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
            let transform: IMFTransform = activate.ActivateObject().map_err(|e| format!("ActivateObject AAC: {e}"))?;
            if let Ok(attrs) = transform.GetAttributes() {
                let _ = attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
            }
            // El tipo de medio solo no fija el bitrate en este encoder: hay
            // que decirlo por CODECAPI (CBR + tasa media), como en vídeo.
            if let Ok(api) = transform.cast::<ICodecAPI>() {
                let _ = api.SetValue(&CODECAPI_AVEncCommonRateControlMode, &variant_ui4(eAVEncCommonRateControlMode_CBR.0 as u32));
                let _ = api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &variant_ui4(bitrate / channels.max(1)));
            }
            // El tipo de salida anunciado a la frecuencia pedida (el primero
            // puede ser otro sample rate y SetOutputType lo rechaza).
            let mut output = None;
            for idx in 0..64u32 {
                match transform.GetOutputAvailableType(0, idx) {
                    Ok(ty) => {
                        if ty.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).map(|r| r == rate).unwrap_or(false) {
                            output = Some(ty);
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let output = match output {
                Some(ty) => ty,
                None => transform.GetOutputAvailableType(0, 0).map_err(|e| format!("GetOutputAvailableType AAC: {e}"))?,
            };
            output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).map_err(|e| format!("output major: {e}"))?;
            output.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC).map_err(|e| format!("output subtype: {e}"))?;
            output.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels).map_err(|e| format!("output channels: {e}"))?;
            output.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate).map_err(|e| format!("output sample rate: {e}"))?;
            output.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bitrate / 8).map_err(|e| format!("output bitrate: {e}"))?;
            transform.SetOutputType(0, &output, 0).map_err(|e| format!("SetOutputType AAC: {e}"))?;
            // Plantillas cerradas por (subtipo, frecuencia, canales): se elige
            // la exacta Float/frecuencia de salida/canales sin modificarla
            // (tocarla produce MF_E_INVALIDMEDIATYPE al fijarla).
            let mut input: Option<IMFMediaType> = None;
            let mut fallback: Option<IMFMediaType> = None;
            for idx in 0..64u32 {
                match transform.GetInputAvailableType(0, idx) {
                    Ok(ty) => {
                        let is_float = ty.GetGUID(&MF_MT_SUBTYPE).map(|g| g == MFAudioFormat_Float).unwrap_or(false);
                        if !is_float {
                            continue;
                        }
                        if fallback.is_none() {
                            fallback = Some(ty.clone());
                        }
                        let t_rate = ty.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).unwrap_or(0);
                        let t_ch = ty.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).unwrap_or(0);
                        if t_rate == rate && t_ch == channels {
                            input = Some(ty);
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let (input, in_rate) = match input {
                Some(ty) => {
                    let r = ty.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).unwrap_or(rate);
                    (ty, r)
                }
                None => {
                    let ty = fallback.ok_or("AAC encoder has no Float input type")?;
                    ty.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels).map_err(|e| format!("input channels: {e}"))?;
                    let r = ty.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).unwrap_or(rate);
                    (ty, r)
                }
            };
            transform.SetInputType(0, &input, 0).map_err(|e| format!("SetInputType float: {e}"))?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).map_err(|e| err(e))?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0).map_err(|e| err(e))?;
            Ok((transform, in_rate))
        }
    }

    pub fn encode(&mut self, pcm: &[f32]) -> Result<Option<&[u8]>, i32> {
        if pcm.len() != self.expected {
            return Err(-50); // paramErr, como AudioToolbox
        }
        self.feed(pcm).map_err(|_| -1)?;
        // A 48 kHz el MFT ya emite paquetes de 1024 muestras (este es el
        // camino que el mezclador espera tal cual). A otras tasas emite
        // paquetes de 512: se juntan hasta cubrir la duración de un
        // paquete de `frames_per_packet` antes de devolverlo. (No se usa
        // la duración reportada para decidir a 48 kHz: MF la da partida.)
        if self.out_rate == 48_000 {
            self.last = self.pending.pop_front().map(|(packet, _)| packet).unwrap_or_default();
            self.out_acc = 0;
            return Ok((!self.last.is_empty()).then_some(self.last.as_slice()));
        }
        self.last.clear();
        while self.out_acc >= self.target_duration() {
            let Some((packet, dur)) = self.pending.pop_front() else { break };
            self.out_acc -= dur;
            self.last.extend_from_slice(&packet);
        }
        Ok((!self.last.is_empty()).then_some(self.last.as_slice()))
    }

    fn feed(&mut self, pcm: &[f32]) -> Res<()> {
        self.drain()?;
        // El encoder MF emite un paquete por cada ProcessInput aunque le des
        // menos muestras de las que dura un paquete AAC: hay que acumular
        // hasta completar uno (a la frecuencia de entrada del MFT) y solo
        // entonces alimentar. Así el reloj del mezclador (que espera un
        // paquete por frame a la frecuencia de salida) no deriva.
        let resampled: Vec<f32>;
        let pcm: &[f32] = if self.in_rate != self.src_rate && self.src_rate > 0 {
            let channels = self.channels.max(1);
            let in_frames = pcm.len() / channels;
            let out_frames = in_frames * self.in_rate as usize / self.src_rate as usize;
            resampled = (0..out_frames)
                .flat_map(|frame| {
                    let pos = frame as f32 * self.src_rate as f32 / self.in_rate as f32;
                    let (i0, frac) = (pos.floor() as usize, pos.fract());
                    let i1 = (i0 + 1).min(in_frames - 1);
                    (0..channels).map(move |c| {
                        let a = pcm[i0 * channels + c];
                        let b = pcm[i1 * channels + c];
                        a + (b - a) * frac
                    })
                })
                .collect();
            &resampled
        } else {
            pcm
        };
        self.in_buffer.extend_from_slice(pcm);
        while self.in_buffer.len() >= self.frame_samples {
            let chunk: Vec<f32> = self.in_buffer.drain(..self.frame_samples).collect();
            self.feed_chunk(&chunk)?;
            self.drain()?;
        }
        Ok(())
    }

    fn feed_chunk(&mut self, pcm: &[f32]) -> Res<()> {
        // SAFETY: muestra propia con el bloque PCM copiado tal cual (f32 nativo).
        unsafe {
            let bytes = std::slice::from_raw_parts(pcm.as_ptr() as *const u8, pcm.len() * 4);
            let buffer = MFCreateMemoryBuffer(bytes.len() as u32).map_err(err)?;
            let (mut ptr, mut max_len, mut cur_len) = (std::ptr::null_mut::<u8>(), 0u32, 0u32);
            buffer.Lock(&mut ptr, Some(&mut max_len), Some(&mut cur_len)).map_err(err)?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
            buffer.Unlock().map_err(err)?;
            buffer.SetCurrentLength(bytes.len() as u32).map_err(err)?;
            let sample = MFCreateSample().map_err(err)?;
            sample.AddBuffer(&buffer).map_err(err)?;
            // El encoder AAC exige marcas de tiempo en cada muestra.
            sample.SetSampleTime(self.next_pts).map_err(err)?;
            sample.SetSampleDuration(self.duration).map_err(err)?;
            self.next_pts += self.duration;
            match self.transform.ProcessInput(0, &sample, 0) {
                Ok(()) => Ok(()),
                Err(e) if e.code().0 as u32 == 0xC00D_36B5 => {
                    // MF_E_NOTACCEPTING en este SDK: drenar y reintentar una vez.
                    self.drain()?;
                    self.transform.ProcessInput(0, &sample, 0).map_err(|e| format!("AAC ProcessInput retry: {e}"))
                }
                Err(e) => Err(format!("AAC ProcessInput: {e}")),
            }
        }
    }

    fn drain(&mut self) -> Res<()> {
        // SAFETY: buffer de salida propio; MF_E_TRANSFORM_NEED_MORE_INPUT
        // significa que no hay más paquetes hasta el siguiente bloque.
        unsafe {
            loop {
                let sample = MFCreateSample().map_err(err)?;
                sample.AddBuffer(&MFCreateMemoryBuffer(8192).map_err(err)?).map_err(err)?;
                let out = MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: std::mem::ManuallyDrop::new(Some(sample)),
                    dwStatus: 0,
                    pEvents: std::mem::ManuallyDrop::new(None),
                };
                let mut outs = [out];
                let mut status = 0u32;
                match self.transform.ProcessOutput(0, &mut outs, &mut status) {
                    Ok(()) => {}
                    Err(e) if e.code().0 as u32 == 0xC00D_6B7A || e.code().0 as u32 == 0xC00D_6D72 || e.code().0 as u32 == 0xC00D_6B5A => return Ok(()),
                    Err(e) => return Err(format!("AAC ProcessOutput: {e}")),
                }
                let Some(done) = std::mem::ManuallyDrop::take(&mut outs[0].pSample) else { return Ok(()) };
                let buffer = done.ConvertToContiguousBuffer().map_err(err)?;
                let (mut ptr, mut _max, mut cur) = (std::ptr::null_mut::<u8>(), 0u32, 0u32);
                buffer.Lock(&mut ptr, Some(&mut _max), Some(&mut cur)).map_err(err)?;
                let raw = std::slice::from_raw_parts(ptr, cur as usize);
                let packet = strip_adts(raw).to_vec();
                let _ = buffer.Unlock();
                if !packet.is_empty() {
                    let dur = done.GetSampleDuration().unwrap_or(0);
                    self.out_acc += dur;
                    self.pending.push_back((packet, dur));
                }
            }
        }
    }

    fn target_duration(&self) -> i64 {
        (self.frame_samples as i64 / self.channels.max(1) as i64 * 10_000_000) / self.out_rate.max(1) as i64
    }

    /// El codificador empieza de cero (lo que retenía se pierde).
    pub fn reset(&mut self) {
        self.pending.clear();
        self.last.clear();
        self.next_pts = 0;
        self.in_buffer.clear();
        self.out_acc = 0;
        // SAFETY: FLUSH descarta el PCM retenido; el error se ignora porque
        // el siguiente bloque vuelve a drenar y realimentar el transform.
        let _ = unsafe { self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0) };
        let _ = unsafe { self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0) };
    }

    /// Muestras que retiene el encoder (priming de AAC-LC: un paquete).
    pub fn leading_frames(&self) -> u32 {
        1024
    }
}

/// Quita la cabecera ADTS si la salida la trae: el muxer quiere AAC crudo.
fn strip_adts(packet: &[u8]) -> &[u8] {
    if packet.len() >= 7 && packet[0] == 0xFF && (packet[1] & 0xF6) == 0xF0 {
        let protection_absent = packet[1] & 0x01;
        let header = if protection_absent == 1 { 7 } else { 9 };
        if packet.len() > header {
            return &packet[header..];
        }
    }
    packet
}
