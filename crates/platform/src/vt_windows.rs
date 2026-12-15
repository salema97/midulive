//! Codificador H.264 con Media Foundation (Windows): el equivalente a
//! VideoToolbox en macOS. Es un MFT asíncrono (`CLSID_CMSH264EncoderMFT`):
//! se alimenta con muestras NV12 cuando el transform anuncia
//! `METransformNeedInput` y se drenan salidas en `METransformHaveOutput`.
//!
//! La salida es Annex B (start codes), PTS en ms; el llamante (el engine)
//! la convierte a AVCC y construye el AVCDecoderConfigurationRecord, igual
//! que con las muestras de VideoToolbox. HEVC aún no: `new` lo rechaza.

use crate::cv::PixelBuffer;
use std::sync::Once;
use windows::Win32::Media::MediaFoundation::*;
use windows::core::{GUID, Interface};

type Res<T> = Result<T, String>;

fn err(code: windows::core::Error) -> String {
    format!("Media Foundation: {code}")
}

/// `MFStartup` una sola vez por proceso (los llamantes posteriores no lo necesitan).
fn startup() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: MFStartup con la versión del SDK; el proceso la paga una vez.
        let _ = unsafe { MFStartup(MF_VERSION, 0) };
    });
}

fn pack64(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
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

fn variant_bool(value: bool) -> windows::Win32::System::Variant::VARIANT {
    use windows::Win32::System::Variant::{VT_BOOL, VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0};
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_BOOL,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: VARIANT_0_0_0 { boolVal: windows::Win32::Foundation::VARIANT_BOOL(if value { -1 } else { 0 }) },
            }),
        },
    }
}

pub struct MfEncoder {
    transform: IMFTransform,
    codecapi: Option<ICodecAPI>,
    width: u32,
    height: u32,
}

// SAFETY: el MFT se usa solo desde el hilo que llama a `encode` (el engine lo
// serializa tras su Mutex); las interfaces COM de MF son agregables entre
// hilos, pero no se comparte la instancia.
unsafe impl Send for MfEncoder {}

impl MfEncoder {
    pub fn new(width: u32, height: u32, fps: u32, bitrate_kbps: u32, keyframe_sec: u32, hevc: bool) -> Res<Self> {
        if hevc {
            return Err("Media Foundation HEVC encoder not wired yet (H.264 only)".to_string());
        }
        startup();
        // SAFETY: creación del MFT del encoder H.264 del sistema y desbloqueo
        // asíncrono (sin MF_TRANSFORM_ASYNC_UNLOCK no acepta ProcessInput).
        let (transform, codecapi) = unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            // Activación vía MFEnumEx (como los ejemplos oficiales): devuelve
            // un transform inicializado por la propia MF, no un CoCreate a secas.
            let input_info = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
            let output_info = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
            let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count: u32 = 0;
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                MFT_ENUM_FLAG(0),
                Some(&input_info),
                Some(&output_info),
                &mut activates,
                &mut count,
            )
            .map_err(|e| format!("MFTEnumEx video encoder: {e}"))?;
            if activates.is_null() || count == 0 {
                return Err("MFTEnumEx: no H.264 encoder MFT found".to_string());
            }
            let activate = unsafe { (*activates).clone() }.ok_or("MFTEnumEx: null IMFActivate")?;
            windows::Win32::System::Com::CoTaskMemFree(Some(activates as *const core::ffi::c_void));
            let _ = activate.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
            let transform: IMFTransform = activate.ActivateObject().map_err(|e| format!("ActivateObject H264 encoder: {e}"))?;
            // El desbloqueo asíncrono va en los atributos del transform
            // (GetAttributes), no en un cast directo a IMFAttributes.
            if let Ok(attrs) = transform.GetAttributes() {
                let _ = attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
            }
            let codecapi: Option<ICodecAPI> = transform.cast().ok();
            (transform, codecapi)
        };
        if let Some(api) = &codecapi {
            // CBR + baja latencia (sin B-frames en reorden: PTS==DTS en la
            // práctica) + distancia máxima de keyframe del perfil elegido.
            // SAFETY: VARIANT por valor construidos arriba; el MFT los lee en la llamada.
            unsafe {
                let _ = api.SetValue(&CODECAPI_AVEncCommonRateControlMode, &variant_ui4(eAVEncCommonRateControlMode_CBR.0 as u32));
                let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &variant_bool(true));
                let distance = fps.max(1).saturating_mul(keyframe_sec.clamp(1, 10));
                let _ = api.SetValue(&CODECAPI_AVEncVideoMaxKeyframeDistance, &variant_ui4(distance));
            }
        }
        // SAFETY: tipos de entrada/salida y mensajes de streaming; el MFT
        // copia los tipos y queda listo para ProcessInput.
        unsafe {
            // Se parte del tipo que el propio MFT anuncia y se ajustan los
            // campos: construirlo desde cero omite atributos que el encoder
            // exige (MF_E_INVALIDTYPE al fijarlo).
            let output = transform.GetOutputAvailableType(0, 0).map_err(|e| format!("GetOutputAvailableType: {e}"))?;
            output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| format!("output major: {e}"))?;
            output.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).map_err(|e| format!("output subtype: {e}"))?;
            output.SetUINT64(&MF_MT_FRAME_SIZE, pack64(width, height)).map_err(|e| format!("output frame size: {e}"))?;
            output.SetUINT64(&MF_MT_FRAME_RATE, pack64(fps.max(1), 1)).map_err(|e| format!("output frame rate: {e}"))?;
            output.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_kbps.max(100).saturating_mul(1000)).map_err(|e| format!("output bitrate: {e}"))?;
            output.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(|e| format!("output interlace: {e}"))?;
            transform.SetOutputType(0, &output, 0).map_err(|e| format!("SetOutputType H264: {e}"))?;
            let input = transform.GetInputAvailableType(0, 0).map_err(|e| format!("GetInputAvailableType: {e}"))?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| format!("input major: {e}"))?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).map_err(|e| format!("input subtype: {e}"))?;
            input.SetUINT64(&MF_MT_FRAME_SIZE, pack64(width, height)).map_err(|e| format!("input frame size: {e}"))?;
            input.SetUINT64(&MF_MT_FRAME_RATE, pack64(fps.max(1), 1)).map_err(|e| format!("input frame rate: {e}"))?;
            input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(|e| format!("input interlace: {e}"))?;
            transform.SetInputType(0, &input, 0).map_err(|e| format!("SetInputType NV12: {e}"))?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).map_err(|e| format!("NOTIFY_BEGIN_STREAMING: {e}"))?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0).map_err(|e| format!("NOTIFY_START_OF_STREAM: {e}"))?;
        }
        Ok(Self { transform, codecapi, width, height })
    }

    /// Codifica un frame NV12. `sink(annexb, pts_ms)` recibe cada muestra lista.
    pub fn encode(
        &mut self,
        frame: &PixelBuffer,
        pts_ms: i64,
        duration_ms: i64,
        force_keyframe: bool,
        sink: &mut dyn FnMut(&[u8], i64),
    ) -> Res<()> {
        if force_keyframe
            && let Some(api) = &self.codecapi
        {
            // SAFETY: VARIANT escalar por valor, válido durante la llamada.
            let _ = unsafe { api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &variant_ui4(1)) };
        }
        let sample = self.make_sample(frame, pts_ms, duration_ms)?;
        // Modo síncrono (el MFT está desbloqueado con MF_TRANSFORM_ASYNC_UNLOCK):
        // se drena la salida pendiente, se alimenta y se drena hasta que el
        // transform pide más entrada (MF_E_TRANSFORM_NEED_MORE_INPUT).
        self.drain_output(sink)?;
        // SAFETY: la muestra es nuestra y vive hasta que el MFT la consume.
        let fed = unsafe { self.transform.ProcessInput(0, &sample, 0) };
        match fed {
            Ok(()) => {}
            Err(e) if e.code().0 as u32 == 0xC00D_6B5A => {
                // MF_E_NOTACCEPTING: primero había salida pendiente.
                self.drain_output(sink)?;
                // SAFETY: misma muestra, aún válida.
                unsafe { self.transform.ProcessInput(0, &sample, 0).map_err(|e| format!("ProcessInput retry: {e}"))? };
            }
            Err(e) => return Err(format!("ProcessInput: {e}")),
        }
        self.drain_output(sink)
    }

    fn make_sample(&self, frame: &PixelBuffer, pts_ms: i64, duration_ms: i64) -> Res<IMFSample> {
        let (w, h) = (self.width as usize, self.height as usize);
        let total = w * h * 3 / 2;
        // SAFETY: buffer y muestra del SDK; Lock garantiza `total` bytes
        // escribibles y se copia plano a plano respetando el stride de origen.
        unsafe {
            let buffer = MFCreateMemoryBuffer(total as u32).map_err(err)?;
            let (mut ptr, mut max_len, mut cur_len) = (std::ptr::null_mut::<u8>(), 0u32, 0u32);
            buffer.Lock(&mut ptr, Some(&mut max_len), Some(&mut cur_len)).map_err(err)?;
            let dst = std::slice::from_raw_parts_mut(ptr, total);
            let lock = frame.lock_read().ok_or("frame without read lock")?;
            let (sw, sh) = (frame.width(), frame.height());
            // El MFT exige exactamente el tamaño de sesión: si el frame viene
            // de otro lienzo (multipista), se escala con vecino más cercano.
            for index in 0..2usize {
                let Some(src) = lock.plane(index) else { return Err("NV12 frame without chroma plane".to_string()) };
                let rows = if index == 0 { h } else { h / 2 };
                let dest_start = if index == 0 { 0 } else { w * h };
                let srows = if index == 0 { sh } else { sh / 2 };
                let scols = if index == 0 { sw } else { sw / 2 };
                let dcols = if index == 0 { w } else { w / 2 };
                for row in 0..rows {
                    let srow = (row * srows / rows.max(1)).min(srows.saturating_sub(1));
                    let sbase = srow * src.stride;
                    let d = dest_start + row * w;
                    if sw == w && index == 0 {
                        let copy = w.min(src.data.len().saturating_sub(sbase));
                        dst[d..d + copy].copy_from_slice(&src.data[sbase..sbase + copy]);
                    } else {
                        for col in 0..dcols {
                            let scol = (col * scols / dcols.max(1)).min(scols.saturating_sub(1));
                            let si = sbase + scol * (if index == 0 { 1 } else { 2 });
                            if si < src.data.len() {
                                dst[d + col * (if index == 0 { 1 } else { 2 })] = src.data[si];
                            }
                            if index == 1 {
                                let si2 = si + 1;
                                if si2 < src.data.len() {
                                    dst[d + col * 2 + 1] = src.data[si2];
                                }
                            }
                        }
                    }
                }
            }
            buffer.Unlock().map_err(err)?;
            buffer.SetCurrentLength(total as u32).map_err(err)?;
            let sample = MFCreateSample().map_err(err)?;
            sample.AddBuffer(&buffer).map_err(err)?;
            sample.SetSampleTime(pts_ms.saturating_mul(10_000)).map_err(err)?;
            sample.SetSampleDuration(duration_ms.max(1).saturating_mul(10_000)).map_err(err)?;
            Ok(sample)
        }
    }

    fn drain_output(&mut self, sink: &mut dyn FnMut(&[u8], i64)) -> Res<()> {
        // SAFETY: buffer de salida creado por nosotros; ProcessOutput puede
        // devolver MF_E_TRANSFORM_NEED_MORE_INPUT cuando ya no hay salida.
        unsafe {
            loop {
                let sample = MFCreateSample().map_err(err)?;
                sample.AddBuffer(&MFCreateMemoryBuffer((self.width * self.height).saturating_mul(2)).map_err(err)?).map_err(err)?;
                let mut out = MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: std::mem::ManuallyDrop::new(Some(sample)),
                    dwStatus: 0,
                    pEvents: std::mem::ManuallyDrop::new(None),
                };
                let mut status = 0u32;
                let mut outs = [out];
                let result = self.transform.ProcessOutput(0, &mut outs, &mut status);
                match result {
                    Ok(()) => {}
                    Err(e) => {
                        // Sin salida disponible ahora mismo: el bucle de
                        // eventos pedirá más entrada y volverá a despertar.
                        if e.code().0 as u32 == 0xC00D_6B5A || e.code().0 as u32 == 0xC00D_6B7A || e.code().0 as u32 == 0xC00D_6D72 || e.code().0 as u32 == 0x802A_0005 {
                            return Ok(());
                        }
                        return Err(err(e));
                    }
                }
                let Some(done) = std::mem::ManuallyDrop::take(&mut outs[0].pSample) else { return Ok(()) };
                let pts_ms = done.GetSampleTime().unwrap_or(0) / 10_000;
                let buffer = done.ConvertToContiguousBuffer().map_err(err)?;
                let (mut ptr, mut _max, mut cur) = (std::ptr::null_mut::<u8>(), 0u32, 0u32);
                buffer.Lock(&mut ptr, Some(&mut _max), Some(&mut cur)).map_err(err)?;
                let bytes = std::slice::from_raw_parts(ptr, cur as usize).to_vec();
                let _ = buffer.Unlock();
                if !bytes.is_empty() {
                    sink(&bytes, pts_ms);
                }
            }
        }
    }
}
