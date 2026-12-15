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

pub struct AacEncoder {
    transform: IMFTransform,
    pending: VecDeque<Vec<u8>>,
    last: Vec<u8>,
    expected: usize,
    next_pts: i64,
    duration: i64,
}

// SAFETY: el MFT se crea, se mueve una vez al hilo del mezclador y solo se
// usa desde ahí (como el AudioConverter de macOS, que también es Send).
unsafe impl Send for AacEncoder {}

impl AacEncoder {
    pub fn new(sample_rate: u32, rate: u32, channels: u32, frames_per_packet: u32, bitrate: u32) -> Result<Self, i32> {
        Self::crear(sample_rate, rate, channels, bitrate).map(|transform| Self {
            transform,
            pending: VecDeque::new(),
            last: Vec::new(),
            expected: frames_per_packet as usize * channels as usize,
            next_pts: 0,
            duration: (frames_per_packet as i64 * 10_000_000) / sample_rate.max(1) as i64,
        })
        .map_err(|e| { eprintln!("[aac] {e}"); -1 })
    }

    fn crear(sample_rate: u32, rate: u32, channels: u32, bitrate: u32) -> Res<IMFTransform> {
        // SAFETY: activación del encoder AAC del sistema y ajustes de tipos;
        // la MF copia los tipos al fijarlos. Los errores salen con etapa.
        unsafe {
            // La enumeración filtrada Float->AAC devuelve 0 en este sistema
            // aunque el MFT existe y anuncia Float: se busca por nombre en
            // la enumeración general de encoders de audio.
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
            let output = transform.GetOutputAvailableType(0, 0).map_err(|e| format!("GetOutputAvailableType AAC: {e}"))?;
            output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).map_err(|e| format!("output major: {e}"))?;
            output.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC).map_err(|e| format!("output subtype: {e}"))?;
            output.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels).map_err(|e| format!("output channels: {e}"))?;
            output.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate).map_err(|e| format!("output sample rate: {e}"))?;
            output.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bitrate / 8).map_err(|e| format!("output bitrate: {e}"))?;
            transform.SetOutputType(0, &output, 0).map_err(|e| format!("SetOutputType AAC: {e}"))?;
            let mut input = None;
            for idx in 0..16u32 {
                match transform.GetInputAvailableType(0, idx) {
                    Ok(ty) => {
                        if ty.GetGUID(&MF_MT_SUBTYPE).map(|g| g == MFAudioFormat_Float).unwrap_or(false) {
                            input = Some(ty);
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let input = input.ok_or("AAC encoder has no Float input type")?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).map_err(|e| format!("input major: {e}"))?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float).map_err(|e| format!("input subtype: {e}"))?;
            input.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels).map_err(|e| format!("input channels: {e}"))?;
            input.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate).map_err(|e| format!("input sample rate: {e}"))?;
            transform.SetInputType(0, &input, 0).map_err(|e| format!("SetInputType float: {e}"))?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).map_err(|e| err(e))?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0).map_err(|e| err(e))?;
            Ok(transform)
        }
    }

    pub fn encode(&mut self, pcm: &[f32]) -> Result<Option<&[u8]>, i32> {
        if pcm.len() != self.expected {
            return Err(-50); // paramErr, como AudioToolbox
        }
        self.feed(pcm).map_err(|e| { eprintln!("[aac] {e}"); -1 })?;
        self.last = self.pending.pop_front().unwrap_or_default();
        Ok((!self.last.is_empty()).then_some(self.last.as_slice()))
    }

    fn feed(&mut self, pcm: &[f32]) -> Res<()> {
        self.drain()?;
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
                Ok(()) => {}
                Err(e) if e.code().0 as u32 == 0xC00D_36B5 => {
                    // MF_E_NOTACCEPTING en este SDK: drenar y reintentar una vez.
                    self.drain()?;
                    self.transform.ProcessInput(0, &sample, 0).map_err(|e| format!("AAC ProcessInput retry: {e}"))?;
                }
                Err(e) => return Err(format!("AAC ProcessInput: {e}")),
            }
        }
        self.drain()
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
                    self.pending.push_back(packet);
                }
            }
        }
    }

    /// El codificador empieza de cero (lo que retenía se pierde).
    pub fn reset(&mut self) {
        self.pending.clear();
        self.last.clear();
        self.next_pts = 0;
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
