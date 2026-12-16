//! Stub de `capture` fuera de macOS: solo la matemática pura que el import
//! de OBS y el engine comparten (la misma fórmula que en macOS). La captura
//! real (DXGI) llega en M3.

/// Escala con la que se captura una pantalla: el lienzo manda, con techo en
/// la resolución de la pantalla y en 16K.
pub fn capture_scale(pixels: (f64, f64), canvas: (f64, f64)) -> f64 {
    let cw = if canvas.0.is_finite() { canvas.0.clamp(3840.0, 16384.0) } else { 3840.0 };
    let ch = if canvas.1.is_finite() { canvas.1.clamp(2160.0, 16384.0) } else { 2160.0 };
    (cw / pixels.0.max(1.0)).min(ch / pixels.1.max(1.0)).min(1.0)
}

/// Captura de pantalla con DXGI Desktop Duplication (solo Windows).
/// La enumeración y la duplicación viven aquí (FFI); el hilo que publica
/// frames en el `FrameSlot` vive en el engine (`devices`).
#[cfg(windows)]
pub use dxgi::{DesktopCapture, DisplayDesc, list_displays};

#[cfg(windows)]
mod dxgi {
    use crate::cv::{BufferPool, ColorMatrix, PixelBuffer};
    use windows::Win32::Graphics::{
        Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1},
        Direct3D11::*,
        Dxgi::*,
    };
    use windows::core::Interface;

    pub struct DisplayDesc {
        pub id: u32,
        pub name: String,
        pub width: u32,
        pub height: u32,
    }

    fn utf16_lossy(values: &[u16]) -> String {
        let end = values.iter().position(|&v| v == 0).unwrap_or(values.len());
        String::from_utf16_lossy(&values[..end]).trim().to_string()
    }

    /// Pantallas conectadas (salidas DXGI con escritorio), en orden estable:
    /// el `id` es el índice en esta enumeración.
    pub fn list_displays() -> Vec<DisplayDesc> {
        // SAFETY: enumeración DXGI de solo lectura del sistema.
        unsafe {
            let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else { return Vec::new() };
            let mut out = Vec::new();
            let mut adapter_index = 0u32;
            while let Ok(adapter) = factory.EnumAdapters(adapter_index) {
                adapter_index += 1;
                let adapter_name = adapter.GetDesc().map(|d| utf16_lossy(&d.Description)).unwrap_or_default();
                let mut output_index = 0u32;
                while let Ok(output) = adapter.EnumOutputs(output_index) {
                    output_index += 1;
                    let Ok(desc) = output.GetDesc() else { continue };
                    if !desc.AttachedToDesktop.as_bool() {
                        continue;
                    }
                    let coords = desc.DesktopCoordinates;
                    out.push(DisplayDesc {
                        id: out.len() as u32,
                        name: format!("{} ({})", utf16_lossy(&desc.DeviceName), adapter_name),
                        width: (coords.right - coords.left).max(0) as u32,
                        height: (coords.bottom - coords.top).max(0) as u32,
                    });
                }
            }
            out
        }
    }

    /// Sesión de duplicación sobre una salida. `next_frame` bloquea hasta
    /// `timeout_ms` esperando un frame nuevo del escritorio.
    pub struct DesktopCapture {
        duplication: IDXGIOutputDuplication,
        context: ID3D11DeviceContext,
        staging: Option<ID3D11Texture2D>,
        width: u32,
        height: u32,
        cursor: Option<(crate::cv::PixelBuffer, i32, i32)>,
        cursor_pos: (i32, i32),
        cursor_visible: bool,
    }

    // SAFETY: la sesión se crea, se usa y se suelta en un solo hilo (el de
    // captura del engine); las interfaces D3D11/DXGI no se comparten.
    unsafe impl Send for DesktopCapture {}

    impl DesktopCapture {
        pub fn new(display_id: u32) -> Result<Self, String> {
            // SAFETY: creación del dispositivo para el adaptador de la salida
            // pedida y DuplicateOutput sobre ella; todo prestado por el SDK.
            unsafe {
                let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(|e| format!("CreateDXGIFactory1: {e}"))?;
                let mut found = None;
                let mut flat = 0u32;
                let mut adapter_index = 0u32;
                'outer: while let Ok(adapter) = factory.EnumAdapters(adapter_index) {
                    adapter_index += 1;
                    let mut output_index = 0u32;
                    while let Ok(output) = adapter.EnumOutputs(output_index) {
                        output_index += 1;
                        let Ok(desc) = output.GetDesc() else { continue };
                        if !desc.AttachedToDesktop.as_bool() {
                            continue;
                        }
                        if flat == display_id {
                            found = Some((adapter, output, desc));
                            break 'outer;
                        }
                        flat += 1;
                    }
                }
                let (adapter, output, desc) = found.ok_or_else(|| format!("display {display_id} not found"))?;
                let mut device: Option<ID3D11Device> = None;
                let mut context: Option<ID3D11DeviceContext> = None;
                let mut feature = windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL::default();
                D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    windows::Win32::Foundation::HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1]),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    Some(&mut feature),
                    Some(&mut context),
                )
                .map_err(|e| format!("D3D11CreateDevice: {e}"))?;
                let device = device.ok_or("D3D11CreateDevice returned no device")?;
                let output1: IDXGIOutput1 = output.cast().map_err(|e| format!("IDXGIOutput1: {e}"))?;
                let duplication = output1.DuplicateOutput(&device).map_err(|e| format!("DuplicateOutput: {e}"))?;
                let coords = desc.DesktopCoordinates;
                Ok(Self {
                    duplication,
                    context: context.ok_or("D3D11CreateDevice returned no context")?,
                    staging: None,
                    width: (coords.right - coords.left).max(0) as u32,
                    height: (coords.bottom - coords.top).max(0) as u32,
                    cursor: None,
                    cursor_pos: (0, 0),
                    cursor_visible: false,
                })
            }
        }

        /// Siguiente frame del escritorio, o `None` si no hubo cambio nuevo
        /// en `timeout_ms`. El frame es BGRA en CPU (textura staging).
        pub fn next_frame(&mut self, timeout_ms: u32) -> Result<Option<PixelBuffer>, String> {
            // SAFETY: AcquireNextFrame/ReleaseFrame emparejados; la textura
            // se copia a staging y se lee con Map mientras está mapeada.
            unsafe {
                let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
                let mut resource: Option<IDXGIResource> = None;
                let acquired = self.duplication.AcquireNextFrame(timeout_ms, &mut info, &mut resource);
                match acquired {
                    Ok(()) => {}
                    Err(e) if e.code().0 as u32 == 0x887A_0027 => return Ok(None), // WAIT_TIMEOUT
                    Err(e) => return Err(format!("AcquireNextFrame: {e}")),
                }
                self.cursor_visible = info.PointerPosition.Visible.as_bool();
                self.cursor_pos = (info.PointerPosition.Position.x, info.PointerPosition.Position.y);
                if info.PointerShapeBufferSize > 0 {
                    self.update_cursor_shape(info.PointerShapeBufferSize);
                }
                let result = self.copy_frame(resource);
                let _ = self.duplication.ReleaseFrame();
                result
            }
        }

        /// Cursor actual para componer sobre el frame: (forma, x, y) ya con
        /// el hotspot descontado. `None` si no hay forma o no está visible.
        pub fn cursor_overlay(&self) -> Option<(crate::cv::PixelBuffer, i32, i32)> {
            if !self.cursor_visible {
                return None;
            }
            let (frame, hot_x, hot_y) = self.cursor.as_ref()?;
            Some((frame.clone(), self.cursor_pos.0 - hot_x, self.cursor_pos.1 - hot_y))
        }

        fn update_cursor_shape(&mut self, buffer_size: u32) {
            // SAFETY: el buffer lo pasamos nosotros con el tamaño que anuncia
            // el frame; GetFramePointerShape lo rellena si sigue vigente.
            unsafe {
                let mut buffer = vec![0u8; buffer_size as usize];
                let mut required: u32 = 0;
                let mut info = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
                let handshake = self.duplication.GetFramePointerShape(
                    buffer_size,
                    buffer.as_mut_ptr() as *mut core::ffi::c_void,
                    &mut required,
                    &mut info,
                );
                if handshake.is_err() || info.Width == 0 || info.Height == 0 {
                    return;
                }
                let (w, h, pitch) = (info.Width as usize, info.Height as usize, info.Pitch as usize);
                let mut bgra = vec![0u8; w * h * 4];
                match info.Type {
                    1 => {
                        // MONO: plano AND y plano XOR de 1 bpp, de `pitch` bytes.
                        let bit = |plane_row: usize, x: usize| -> bool {
                            let byte = buffer.get(plane_row * pitch + x / 8).copied().unwrap_or(0);
                            (byte >> (7 - (x % 8))) & 1 == 1
                        };
                        for y in 0..h {
                            for x in 0..w {
                                let (and, xor) = (bit(y, x), bit(y + h, x));
                                let px = match (and, xor) {
                                    (false, false) => [255, 255, 255, 255],
                                    (false, true) => [0, 0, 0, 255],
                                    (true, _) => [0, 0, 0, 0],
                                };
                                bgra[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&px);
                            }
                        }
                    }
                    4 => {
                        // MASKED_COLOR: BGRA con el alfa como máscara.
                        for y in 0..h {
                            for x in 0..w {
                                let s = y * pitch + x * 4;
                                let d = (y * w + x) * 4;
                                if s + 3 < buffer.len() {
                                    bgra[d] = buffer[s];
                                    bgra[d + 1] = buffer[s + 1];
                                    bgra[d + 2] = buffer[s + 2];
                                    bgra[d + 3] = if buffer[s + 3] == 0 { 0 } else { 255 };
                                }
                            }
                        }
                    }
                    _ => {
                        // COLOR (2) y cualquier otro: BGRA directo por filas.
                        for y in 0..h {
                            let s = y * pitch;
                            let copy = (w * 4).min(buffer.len().saturating_sub(s));
                            bgra[y * w * 4..y * w * 4 + copy].copy_from_slice(&buffer[s..s + copy]);
                        }
                    }
                }
                let Some(mut pool) = crate::cv::BufferPool::new(info.Width, info.Height, crate::cv::FORMAT_BGRA, crate::cv::ColorMatrix::Bt709) else { return };
                let Some(mut frame) = pool.next_mut() else { return };
                let copied = (|| {
                    let mut lock = frame.lock()?;
                    let plane = lock.plane_mut(0)?;
                    for y in 0..h {
                        let s = y * w * 4;
                        let d = y * plane.stride;
                        let n = (w * 4).min(plane.stride);
                        plane.data[d..d + n].copy_from_slice(&bgra[s..s + n]);
                    }
                    Some(())
                })();
                if copied.is_some() {
                    self.cursor = Some((frame.into_shared(), info.HotSpot.x, info.HotSpot.y));
                }
            }
        }

        fn copy_frame(&mut self, resource: Option<IDXGIResource>) -> Result<Option<PixelBuffer>, String> {
            // SAFETY: la textura del escritorio se lee copiándola a otra en
            // staging (lectura CPU) con el mismo tamaño/formato.
            unsafe {
                let Some(resource) = resource else { return Ok(None) };
                let texture: ID3D11Texture2D = resource.cast().map_err(|e| format!("frame texture: {e}"))?;
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                texture.GetDesc(&mut desc);
                if self.staging.is_none() {
                    // El dispositivo sale de la propia textura vía el contexto
                    // guardado: staging comparte dispositivo por construcción.
                    // El dispositivo se recupera del contexto (su hijo).
                    let device = self.context.GetDevice().ok();
                    let Some(device) = device else { return Err("no D3D11 device".to_string()) };
                    let staging_desc = D3D11_TEXTURE2D_DESC {
                        Width: desc.Width,
                        Height: desc.Height,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: desc.Format,
                        SampleDesc: desc.SampleDesc,
                        Usage: D3D11_USAGE_STAGING,
                        BindFlags: 0,
                        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                        MiscFlags: 0,
                    };
                    let mut tex: Option<ID3D11Texture2D> = None;
                    device.CreateTexture2D(&staging_desc, None, Some(&mut tex)).map_err(|e| format!("staging texture: {e}"))?;
                    self.staging = tex;
                }
                let staging = self.staging.as_ref().expect("staging just created");
                self.context.CopyResource(staging, &texture);
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                self.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).map_err(|e| format!("Map staging: {e}"))?;
                let pool = BufferPool::new(desc.Width, desc.Height, crate::cv::FORMAT_BGRA, ColorMatrix::Bt709)
                    .ok_or("cannot allocate BGRA frame")?;
                let mut frame = pool.next_mut().ok_or("cannot allocate BGRA frame")?;
                let copied = (|| {
                    let mut lock = frame.lock()?;
                    let plane = lock.plane_mut(0)?;
                    let row_bytes = (desc.Width as usize * 4).min(plane.stride);
                    for y in 0..desc.Height as usize {
                        let src = (mapped.pData as *const u8).add(y * mapped.RowPitch as usize);
                        let dst = &mut plane.data[y * plane.stride..y * plane.stride + row_bytes];
                        std::ptr::copy_nonoverlapping(src, dst.as_mut_ptr(), row_bytes);
                    }
                    Some(())
                })();
                self.context.Unmap(staging, 0);
                match copied {
                    Some(()) => Ok(Some(frame.into_shared())),
                    None => Err("BGRA frame plane unavailable".to_string()),
                }
            }
        }

        pub fn width(&self) -> u32 {
            self.width
        }
        pub fn height(&self) -> u32 {
            self.height
        }
    }
}

/// Cámara y micrófono con Media Foundation (solo Windows): enumeración de
/// dispositivos y lectura con `IMFSourceReader`, convirtiendo cada muestra
/// a lo que el engine ya entiende (BGRA para vídeo, f32 entrelazado para
/// audio). El hilo de lectura vive en el engine (`devices`).
#[cfg(windows)]
pub use mf::{DeviceCapture, FileReader, MediaDeviceDesc, list_media_devices, video_size};

#[cfg(windows)]
mod mf {
    use crate::cv::{BufferPool, ColorMatrix, PixelBuffer};
    use windows::Win32::Media::MediaFoundation::*;
    use windows::core::{GUID, Interface};

    pub struct MediaDeviceDesc {
        pub id: String,
        pub name: String,
    }

    fn err(stage: &str, e: windows::core::Error) -> String {
        format!("{stage}: {e}")
    }

    fn startup() {
        // SAFETY: MFStartup es contable por proceso; llamarlo por apertura
        // mantiene el conteo sin emparejarshutdown en esta fase.
        let _ = unsafe { MFStartup(MF_VERSION, 0) };
    }

    fn friendly_name(act: &IMFActivate) -> String {
        // SAFETY: lectura de atributo de texto del activate que acabamos de enumerar.
        unsafe {
            let mut name = String::new();
            if let Ok(len) = act.GetStringLength(&MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME) {
                let mut buf = vec![0u16; len as usize + 1];
                let _ = act.GetString(&MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, &mut buf, None);
                name = String::from_utf16_lossy(&buf).trim_matches('\0').to_string();
            }
            name
        }
    }

    fn enum_devices(video: bool) -> Result<Vec<(IMFActivate, String)>, String> {
        startup();
        // SAFETY: enumeración de dispositivos del sistema; los activates se
        // liberan con CoTaskMemFree tras clonar los que se quedan.
        unsafe {
            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 0).map_err(|e| err("MFCreateAttributes", e))?;
            let attrs = attrs.ok_or("MFCreateAttributes returned null")?;
            let kind = if video {
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID
            } else {
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_AUDCAP_GUID
            };
            attrs.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, kind).map_err(|e| err("device source type", e))?;
            let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count: u32 = 0;
            MFEnumDeviceSources(&attrs, &mut activates, &mut count).map_err(|e| err("MFEnumDeviceSources", e))?;
            if activates.is_null() || count == 0 {
                return Ok(Vec::new());
            }
            let mut out = Vec::new();
            for i in 0..count {
                if let Some(act) = (*activates.add(i as usize)).clone() {
                    let name = friendly_name(&act);
                    out.push((act, name));
                }
            }
            windows::Win32::System::Com::CoTaskMemFree(Some(activates as *const core::ffi::c_void));
            Ok(out)
        }
    }

    pub fn list_media_devices(video: bool) -> Vec<MediaDeviceDesc> {
        match enum_devices(video) {
            Ok(devices) => devices
                .into_iter()
                .map(|(_, name)| MediaDeviceDesc { id: name.clone(), name })
                .collect(),
            Err(e) => {
                eprintln!("[mf] list devices failed: {e}");
                Vec::new()
            }
        }
    }

    #[derive(Clone, Copy, PartialEq)]
    enum VideoKind {
        Yuy2,
        Nv12,
        Rgb24,
    }

    #[derive(Clone, Copy)]
    enum Kind {
        Video { width: u32, height: u32, format: VideoKind, stride: i64 },
        Audio { channels: usize, float: bool },
    }

    /// Lector abierto sobre un dispositivo (cámara o micrófono).
    pub struct DeviceCapture {
        reader: IMFSourceReader,
        kind: Kind,
    }

    // SAFETY: la sesión se crea, se lee y se suelta en un solo hilo de captura.
    unsafe impl Send for DeviceCapture {}

    fn find_activate(video: bool, wanted: Option<&str>) -> Result<IMFActivate, String> {
        let devices = enum_devices(video)?;
        let found = devices
            .iter()
            .find(|(_, name)| wanted.is_none_or(|w| w.is_empty() || w == name))
            .map(|(act, _)| act.clone())
            .or_else(|| devices.first().map(|(act, _)| act.clone()));
        found.ok_or_else(|| if video { "no camera found".to_string() } else { "no microphone found".to_string() })
    }

    fn open_reader(activate: &IMFActivate) -> Result<IMFSourceReader, String> {
        // SAFETY: activación del origen y creación del lector sobre él.
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            startup();
            let source: IMFMediaSource = activate.ActivateObject().map_err(|e| err("activate media source", e))?;
            MFCreateSourceReaderFromMediaSource(&source, None).map_err(|e| err("MFCreateSourceReaderFromMediaSource", e))
        }
    }

    impl DeviceCapture {
        pub fn camera(name: Option<&str>) -> Result<Self, String> {
            let activate = find_activate(true, name)?;
            let reader = open_reader(&activate)?;
            // SAFETY: se elige el primer tipo nativo que sabemos convertir
            // (YUY2 > NV12 > RGB24) y se fija como tipo corriente.
            let (mut chosen, mut kind) = (None, None);
            unsafe {
                for idx in 0..64u32 {
                    let Ok(ty) = reader.GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, idx) else { break };
                    let Ok(subtype) = ty.GetGUID(&MF_MT_SUBTYPE) else { continue };
                    let format = if subtype == MFVideoFormat_YUY2 {
                        Some(VideoKind::Yuy2)
                    } else if subtype == MFVideoFormat_NV12 {
                        Some(VideoKind::Nv12)
                    } else if subtype == MFVideoFormat_RGB24 {
                        Some(VideoKind::Rgb24)
                    } else {
                        None
                    };
                    if let Some(format) = format {
                        let size = ty.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
                        let stride = ty.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|v| v as i32 as i64).unwrap_or(0);
                        kind = Some(Kind::Video {
                            width: (size >> 32) as u32,
                            height: (size & 0xFFFF_FFFF) as u32,
                            format,
                            stride,
                        });
                        chosen = Some(ty);
                        break;
                    }
                }
                let Some(ty) = chosen else { return Err("camera offers no YUY2/NV12/RGB24 type".to_string()) };
                reader
                    .SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, None, &ty)
                    .map_err(|e| err("SetCurrentMediaType camera", e))?;
            }
            Ok(Self { reader, kind: kind.expect("chosen sets kind") })
        }

        #[allow(dead_code)] // el micrófono en vivo va por WASAPI (ver `wasapi`)
        pub fn microphone(name: Option<&str>) -> Result<Self, String> {
            let activate = find_activate(false, name)?;
            let reader = open_reader(&activate)?;
            // SAFETY: se prefiere Float; si no, PCM de 16 bits (se convierte al leer).
            let (mut chosen, mut kind) = (None, None);
            unsafe {
                for prefer_float in [true, false] {
                    if chosen.is_some() {
                        break;
                    }
                    for idx in 0..64u32 {
                        let Ok(ty) = reader.GetNativeMediaType(MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32, idx) else { break };
                        let Ok(subtype) = ty.GetGUID(&MF_MT_SUBTYPE) else { continue };
                        let is_float = subtype == MFAudioFormat_Float;
                        if is_float == prefer_float && (is_float || subtype == MFAudioFormat_PCM) {
                            let channels = ty.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).unwrap_or(1) as usize;
                            kind = Some(Kind::Audio { channels: channels.max(1), float: is_float });
                            chosen = Some(ty);
                            break;
                        }
                    }
                }
                let Some(ty) = chosen else { return Err("microphone offers no Float/PCM16 type".to_string()) };
                reader
                    .SetCurrentMediaType(MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32, None, &ty)
                    .map_err(|e| err("SetCurrentMediaType microphone", e))?;
            }
            Ok(Self { reader, kind: kind.expect("chosen sets kind") })
        }

        fn read_sample(&self, video: bool) -> Result<Option<IMFSample>, String> {
            let stream = if video {
                MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32
            } else {
                MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32
            };
            // SAFETY: ReadSample bloqueante del SDK; los punteros de salida
            // son de la pila y el sample, si sale, es nuestro.
            unsafe {
                let (mut index, mut timestamp, mut sample, mut flags) = (0u32, 0i64, None::<IMFSample>, 0u32);
                match self.reader.ReadSample(stream, 0, Some(&mut index), Some(&mut flags), Some(&mut timestamp), Some(&mut sample)) {
                    Ok(()) => Ok(sample),
                    Err(e) => {
                        // Fin de stream: el llamante decide si reabre.
                        if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
                            Ok(None)
                        } else {
                            Err(err("ReadSample", e))
                        }
                    }
                }
            }
        }

        /// Siguiente frame de la cámara convertido a BGRA en CPU.
        pub fn read_video_frame(&mut self) -> Result<Option<PixelBuffer>, String> {
            let Kind::Video { width, height, format, stride } = self.kind else {
                return Err("not a camera capture".to_string());
            };
            let Some(sample) = self.read_sample(true)? else { return Ok(None) };
            let bytes = sample_bytes(&sample)?;
            let mut pool = BufferPool::new(width, height, crate::cv::FORMAT_BGRA, ColorMatrix::Bt709)
                .ok_or("cannot allocate BGRA frame")?;
            let mut frame = pool.next_mut().ok_or("cannot allocate BGRA frame")?;
            {
                let mut lock = frame.lock().ok_or("BGRA frame without write lock")?;
                let plane = lock.plane_mut(0).ok_or("BGRA frame without plane")?;
                convert_video(&bytes, format, stride, width, height, plane.data, plane.stride);
            }
            let _ = &mut pool;
            Ok(Some(frame.into_shared()))
        }

        /// Siguiente bloque del micrófono como f32 entrelazado `(muestras, canales)`.
        pub fn read_audio(&mut self) -> Result<Option<(Vec<f32>, usize)>, String> {
            let Kind::Audio { channels, float } = self.kind else {
                return Err("not a microphone capture".to_string());
            };
            let Some(sample) = self.read_sample(false)? else { return Ok(None) };
            let bytes = sample_bytes(&sample)?;
            if float {
                let samples: Vec<f32> = bytes
                    .chunks_exact(4)
                    .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                    .collect();
                Ok(Some((samples, channels)))
            } else {
                let samples: Vec<f32> = bytes
                    .chunks_exact(2)
                    .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
                    .collect();
                Ok(Some((samples, channels)))
            }
        }
    }

    fn sample_bytes(sample: &IMFSample) -> Result<Vec<u8>, String> {
        // SAFETY: buffer contiguo del sample; Lock/UnLock emparejados y la
        // copia sale antes de desbloquear.
        unsafe {
            let buffer = sample.ConvertToContiguousBuffer().map_err(|e| err("ConvertToContiguousBuffer", e))?;
            let (mut ptr, mut _max, mut cur) = (std::ptr::null_mut::<u8>(), 0u32, 0u32);
            buffer.Lock(&mut ptr, Some(&mut _max), Some(&mut cur)).map_err(|e| err("Lock sample", e))?;
            let bytes = std::slice::from_raw_parts(ptr, cur as usize).to_vec();
            let _ = buffer.Unlock();
            Ok(bytes)
        }
    }

    fn convert_video(src: &[u8], format: VideoKind, stride: i64, w: u32, h: u32, dst: &mut [u8], dst_stride: usize) {
        let (w, h) = (w as usize, h as usize);
        let row = if stride == 0 {
            match format {
                VideoKind::Yuy2 => w * 2,
                VideoKind::Nv12 => w,
                VideoKind::Rgb24 => w * 3,
            }
        } else {
            stride.unsigned_abs() as usize
        };
        let flip = stride < 0;
        let src_row = |y: usize| -> &[u8] {
            let yy = if flip { h - 1 - y } else { y };
            let start = yy * row;
            let end = (start + row).min(src.len());
            if start >= src.len() { &[] } else { &src[start..end] }
        };
        for y in 0..h {
            let s = src_row(y);
            let d = &mut dst[y * dst_stride..y * dst_stride + w * 4];
            match format {
                VideoKind::Yuy2 => {
                    for x in 0..w {
                        let base = (x / 2) * 4;
                        if base + 3 >= s.len() && base + 1 >= s.len() {
                            break;
                        }
                        let (y0, u, y1, v) = (s[base], s[base + 1], s[base + 2.min(s.len() - 1 - base)], s[base + 3.min(s.len() - 1 - base)]);
                        let mut put = |i: usize, yv: u8| {
                            let (r, g, b) = yuv601_to_rgb(yv, u, v);
                            d[i * 4] = b;
                            d[i * 4 + 1] = g;
                            d[i * 4 + 2] = r;
                            d[i * 4 + 3] = 255;
                        };
                        put(x, if x % 2 == 0 { y0 } else { y1 });
                    }
                }
                VideoKind::Nv12 => {
                    let uv = &src[row * h..];
                    for x in 0..w {
                        if x >= s.len() {
                            break;
                        }
                        let uv_row = (y / 2) * w;
                        let u = uv.get(uv_row + (x & !1)).copied().unwrap_or(128);
                        let v = uv.get(uv_row + (x & !1) + 1).copied().unwrap_or(128);
                        let (r, g, b) = yuv601_to_rgb(s[x], u, v);
                        d[x * 4] = b;
                        d[x * 4 + 1] = g;
                        d[x * 4 + 2] = r;
                        d[x * 4 + 3] = 255;
                    }
                }
                VideoKind::Rgb24 => {
                    for x in 0..w {
                        let base = x * 3;
                        if base + 2 >= s.len() {
                            break;
                        }
                        d[x * 4] = s[base];
                        d[x * 4 + 1] = s[base + 1];
                        d[x * 4 + 2] = s[base + 2];
                        d[x * 4 + 3] = 255;
                    }
                }
            }
        }
    }

    fn yuv601_to_rgb(y: u8, u: u8, v: u8) -> (u8, u8, u8) {
        let c = y as f32 - 16.0;
        let d = u as f32 - 128.0;
        let e = v as f32 - 128.0;
        let clamp = |x: f32| x.round().clamp(0.0, 255.0) as u8;
        (
            clamp(1.164 * c + 1.596 * e),
            clamp(1.164 * c - 0.813 * e - 0.391 * d),
            clamp(1.164 * c + 2.018 * d),
        )
    }

    /// Lector de fichero (MFCreateSourceReaderFromURL): decodifica con los
    /// MFT/DXVA del sistema. Vídeo y audio se leen por streams; para ritmo
    /// constante el engine abre dos lectores (uno por hilo).
    pub struct FileReader {
        reader: IMFSourceReader,
        video: Option<Kind>,
        audio: Option<Kind>,
    }

    // SAFETY: cada lector lo usa un solo hilo de lectura (el engine abre
    // dos instancias del mismo fichero, una para vídeo y otra para audio).
    unsafe impl Send for FileReader {}

    impl FileReader {
        pub fn open(path: &str) -> Result<Self, String> {
            startup();
            let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: lector del sistema sobre la URL; los tipos nativos se
            // enumeran y fijan igual que en la cámara.
            unsafe {
                let reader = MFCreateSourceReaderFromURL(windows::core::PCWSTR(wide.as_ptr()), None)
                    .map_err(|e| err("MFCreateSourceReaderFromURL", e))?;
                // El lector anuncia el tipo comprimido; se pide la salida
                // decodificada (NV12 al tamaño nativo) como tipo corriente
                // para que inserte el decodificador (MF/DXVA) por dentro.
                let mut video = None;
                if let Ok(native) = reader.GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, 0) {
                    let size = native.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
                    let (w, h) = ((size >> 32) as u32, (size & 0xFFFF_FFFF) as u32);
                    if w > 0 && h > 0 {
                        let out_type = MFCreateMediaType().map_err(|e| err("MFCreateMediaType file out", e))?;
                        out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| err("out major", e))?;
                        out_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).map_err(|e| err("out subtype", e))?;
                        out_type.SetUINT64(&MF_MT_FRAME_SIZE, size).map_err(|e| err("out size", e))?;
                        match reader.SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, None, &out_type) {
                            Ok(()) => {
                                video = Some(Kind::Video { width: w, height: h, format: VideoKind::Nv12, stride: w as i64 });
                            }
                            Err(e) => eprintln!("[mf] file video NV12 output rejected: {e}"),
                        }
                    }
                }
                let mut audio = None;
                'audio: for prefer_float in [true, false] {
                    for idx in 0..64u32 {
                        let Ok(ty) = reader.GetNativeMediaType(MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32, idx) else { break };
                        let Ok(subtype) = ty.GetGUID(&MF_MT_SUBTYPE) else { continue };
                        let is_float = subtype == MFAudioFormat_Float;
                        if is_float == prefer_float && (is_float || subtype == MFAudioFormat_PCM) {
                            let channels = ty.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).unwrap_or(1) as usize;
                            reader
                                .SetCurrentMediaType(MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32, None, &ty)
                                .map_err(|e| err("SetCurrentMediaType file audio", e))?;
                            audio = Some(Kind::Audio { channels: channels.max(1), float: is_float });
                            break 'audio;
                        }
                    }
                }
                Ok(Self { reader, video, audio })
            }
        }

        pub fn has_video(&self) -> bool {
            self.video.is_some()
        }

        pub fn has_audio(&self) -> bool {
            self.audio.is_some()
        }

        pub fn read_video(&mut self) -> Result<Option<PixelBuffer>, String> {
            let Some(kind) = self.video else { return Err("file has no video stream".to_string()) };
            let Kind::Video { width, height, format, stride } = kind else { unreachable!() };
            let Some(sample) = read_stream_sample(&self.reader, true)? else { return Ok(None) };
            let bytes = sample_bytes(&sample)?;
            let mut pool = BufferPool::new(width, height, crate::cv::FORMAT_BGRA, ColorMatrix::Bt709)
                .ok_or("cannot allocate BGRA frame")?;
            let mut frame = pool.next_mut().ok_or("cannot allocate BGRA frame")?;
            {
                let mut lock = frame.lock().ok_or("BGRA frame without write lock")?;
                let plane = lock.plane_mut(0).ok_or("BGRA frame without plane")?;
                convert_video(&bytes, format, stride, width, height, plane.data, plane.stride);
            }
            Ok(Some(frame.into_shared()))
        }

        pub fn read_audio(&mut self) -> Result<Option<(Vec<f32>, usize)>, String> {
            let Some(kind) = self.audio else { return Err("file has no audio stream".to_string()) };
            let Kind::Audio { channels, float } = kind else { unreachable!() };
            let Some(sample) = read_stream_sample(&self.reader, false)? else { return Ok(None) };
            let bytes = sample_bytes(&sample)?;
            if float {
                let samples: Vec<f32> = bytes.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
                Ok(Some((samples, channels)))
            } else {
                let samples: Vec<f32> = bytes
                    .chunks_exact(2)
                    .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
                    .collect();
                Ok(Some((samples, channels)))
            }
        }
    }

    /// Tamaño de la primera pista de vídeo de un fichero, si la tiene.
    pub fn video_size(path: &str) -> Option<(u32, u32)> {
        let reader = FileReader::open(path).ok()?;
        match reader.video {
            Some(Kind::Video { width, height, .. }) => Some((width, height)),
            _ => None,
        }
    }

    fn read_stream_sample(reader: &IMFSourceReader, video: bool) -> Result<Option<IMFSample>, String> {
        let stream = if video {
            MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32
        } else {
            MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32
        };
        // SAFETY: ReadSample bloqueante del SDK; los punteros de salida son
        // de la pila y el sample, si sale, es nuestro.
        unsafe {
            let (mut index, mut timestamp, mut sample, mut flags) = (0u32, 0i64, None::<IMFSample>, 0u32);
            match reader.ReadSample(stream, 0, Some(&mut index), Some(&mut flags), Some(&mut timestamp), Some(&mut sample)) {
                Ok(()) => Ok(sample),
                Err(e) => {
                    if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
                        Ok(None)
                    } else {
                        Err(err("ReadSample", e))
                    }
                }
            }
        }
    }

}

/// Captura de audio con WASAPI (solo Windows): micrófono (endpoint de
/// captura por defecto) y audio del sistema (loopback del endpoint de
/// renderizado) comparten esta implementación en modo compartido.
/// El formato es el de mezcla del endpoint (float o PCM16), a su frecuencia.
#[cfg(windows)]
pub use wasapi::WasapiCapture;

#[cfg(windows)]
mod wasapi {
    use windows::Win32::Media::Audio::*;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::core::Interface;

    pub struct WasapiCapture {
        client: IAudioClient,
        capture: IAudioCaptureClient,
        channels: usize,
        rate: u32,
        float: bool,
        bits: u16,
    }

    // SAFETY: solo se usa desde el hilo de captura que lo abre (el engine).
    unsafe impl Send for WasapiCapture {}

    impl WasapiCapture {
        pub fn microphone() -> Result<Self, String> {
            Self::open(false)
        }

        pub fn system_audio() -> Result<Self, String> {
            Self::open(true)
        }

        fn open(loopback: bool) -> Result<Self, String> {
            // SAFETY: enumeración COM del endpoint por defecto del sistema y
            // arranque del cliente en modo compartido; el buffer se lee con
            // GetBuffer/ReleaseBuffer emparejados en `read_block`.
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(
                    None,
                    windows::Win32::System::Com::COINIT_MULTITHREADED,
                );
                let enumerator: IMMDeviceEnumerator =
                    windows::Win32::System::Com::CoCreateInstance(&MMDeviceEnumerator, None, windows::Win32::System::Com::CLSCTX_INPROC_SERVER)
                        .map_err(|e| format!("MMDeviceEnumerator: {e}"))?;
                let role = if loopback { eRender } else { eCapture };
                let device = enumerator
                    .GetDefaultAudioEndpoint(role, eConsole)
                    .map_err(|e| format!("GetDefaultAudioEndpoint: {e}"))?;
                let client: IAudioClient = device
                    .Activate::<IAudioClient>(windows::Win32::System::Com::CLSCTX_ALL, None)
                    .map_err(|e| format!("IAudioClient: {e}"))?;
                let format = client.GetMixFormat().map_err(|e| format!("GetMixFormat: {e}"))?;
                // El formato de mezcla suele venir como WAVE_FORMAT_EXTENSIBLE
                // (0xFFFE): el tag real (1=PCM, 3=float IEEE) está en el
                // SubFormat GUID a partir del byte 24. Sin desenvolverlo, un
                // endpoint float se lee como PCM16 y suena a estática.
                let (channels, rate, float, bits) = {
                    let tag = (*format).wFormatTag;
                    let effective = if tag == 0xFFFE {
                        let sub = (format as *const u8).add(24);
                        u16::from_le_bytes([*sub, *sub.add(1)])
                    } else {
                        tag
                    };
                    (
                        (*format).nChannels as usize,
                        (*format).nSamplesPerSec,
                        effective == 3,
                        (*format).wBitsPerSample,
                    )
                };
                let flags: u32 = if loopback { AUDCLNT_STREAMFLAGS_LOOPBACK } else { 0 };
                // Con el formato de mezcla explícito: NULL devuelve E_POINTER en este SDK.
                let initialized = client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 10_000_000, 0, format, None);
                CoTaskMemFree(Some(format as *const core::ffi::c_void));
                initialized.map_err(|e| format!("IAudioClient::Initialize: {e}"))?;
                let capture: IAudioCaptureClient = client.GetService().map_err(|e| format!("GetService capture: {e}"))?;
                client.Start().map_err(|e| format!("IAudioClient::Start: {e}"))?;
                Ok(Self { client, capture, channels: channels.max(1), rate, float, bits })
            }
        }

        pub fn channels(&self) -> usize {
            self.channels
        }
        pub fn rate(&self) -> u32 {
            self.rate
        }

        /// Bloque siguiente de audio ya convertido a f32 entrelazado.
        /// `None` si aún no hay paquete listo (reintentar en breve).
        pub fn read_block(&mut self) -> Result<Option<(Vec<f32>, usize, u32)>, String> {
            // SAFETY: el par GetBuffer/ReleaseBuffer cubre solo la lectura;
            // la copia a Vec sale antes de liberar el buffer del cliente.
            unsafe {
                let packets = self.capture.GetNextPacketSize().map_err(|e| format!("GetNextPacketSize: {e}"))?;
                if packets == 0 {
                    return Ok(None);
                }
                let (mut data, mut frames, mut flags, mut _pos, mut _qpc) =
                    (std::ptr::null_mut::<u8>(), 0u32, 0u32, 0u64, 0u64);
                self.capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, Some(&mut _pos), Some(&mut _qpc))
                    .map_err(|e| format!("GetBuffer: {e}"))?;
                let silent = flags & 0x2 != 0; // AUDCLNT_BUFFERFLAGS_SILENT
                let count = frames as usize * self.channels;
                let samples: Vec<f32> = if silent {
                    vec![0.0; count]
                } else if self.float && self.bits == 64 {
                    std::slice::from_raw_parts(data as *const f64, count)
                        .iter()
                        .map(|&s| s as f32)
                        .collect()
                } else if self.float {
                    std::slice::from_raw_parts(data as *const f32, count).to_vec()
                } else if self.bits == 24 {
                    std::slice::from_raw_parts(data, count * 3)
                        .chunks_exact(3)
                        .map(|c| {
                            let mut v = c[0] as i32 | (c[1] as i32) << 8 | (c[2] as i32) << 16;
                            if v & 0x80_0000 != 0 {
                                v -= 0x100_0000;
                            }
                            v as f32 / 8_388_608.0
                        })
                        .collect()
                } else {
                    std::slice::from_raw_parts(data as *const i16, count)
                        .iter()
                        .map(|&s| s as f32 / 32768.0)
                        .collect()
                };
                let _ = self.capture.ReleaseBuffer(frames);
                Ok(Some((samples, self.channels, self.rate)))
            }
        }
    }
}

/// Ventana con Graphics Capture (solo Windows): enumeración de ventanas
/// top-level y captura por `Direct3D11CaptureFramePool`, reutilizando la
/// copia a CPU de la duplicación DXGI. Los ids del engine son índices de
/// enumeración estables en el proceso (registro id→HWND), porque un HWND
/// no cabe en el `u32` de `WindowInfo`/`SourceKind::Window`.
#[cfg(windows)]
pub use win::{WindowCapture, WindowDesc, list_windows};

#[cfg(windows)]
mod win {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock, mpsc};
    use windows::Win32::Foundation::{HWND, LPARAM, RECT};
    use windows::core::BOOL;
    use windows::Graphics::Capture::Direct3D11CaptureFramePool;
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::Dxgi::IDXGIResource;
    use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
    use windows::Win32::System::WinRT::RoInitialize;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::{GUID, IInspectable, Interface};

    pub struct WindowDesc {
        pub id: u32,
        pub title: String,
        pub app: String,
        pub width: u32,
        pub height: u32,
    }

    fn registry() -> &'static Mutex<HashMap<u32, usize>> {
        static REGISTRY: OnceLock<Mutex<HashMap<u32, usize>>> = OnceLock::new();
        REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
    }

    struct CollectCtx {
        out: Vec<(usize, String, String, u32, u32)>,
    }

    pub fn list_windows() -> Vec<WindowDesc> {
        // SAFETY: EnumWindows recorre las ventanas top-level del escritorio
        // en este hilo; el contexto viaja por LPARAM y vive hasta que vuelve.
        unsafe {
            let mut ctx = CollectCtx { out: Vec::new() };

            unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> BOOL {
                // SAFETY: el callback lo invoca EnumWindows con el contexto
                // que le pasamos, válido durante la enumeración en este hilo.
                unsafe {
                let ctx = &mut *(lparam.0 as *mut CollectCtx);
                if !IsWindowVisible(hwnd).as_bool() {
                    return BOOL(1);
                }
                let mut rect = RECT::default();
                if GetWindowRect(hwnd, &mut rect).is_err() {
                    return BOOL(1);
                }
                let (w, h) = ((rect.right - rect.left).max(0) as u32, (rect.bottom - rect.top).max(0) as u32);
                if w < 80 || h < 80 {
                    return BOOL(1);
                }
                let len = GetWindowTextLengthW(hwnd);
                if len <= 0 {
                    return BOOL(1);
                }
                let mut title = vec![0u16; len as usize + 1];
                let copied = GetWindowTextW(hwnd, &mut title);
                if copied <= 0 {
                    return BOOL(1);
                }
                title.truncate(copied as usize);
                let title = String::from_utf16_lossy(&title);
                let mut app = String::new();
                let mut pid = 0u32;
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                if pid != 0
                    && let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
                {
                    let mut buf = vec![0u16; 512];
                    let mut size = buf.len() as u32;
                    if QueryFullProcessImageNameW(process, windows::Win32::System::Threading::PROCESS_NAME_FORMAT(0), windows::core::PWSTR(buf.as_mut_ptr()), &mut size).is_ok() {
                        buf.truncate(size as usize);
                        app = String::from_utf16_lossy(&buf)
                            .rsplit(['\\', '/'])
                            .next()
                            .unwrap_or_default()
                            .to_string();
                    }
                    let _ = windows::Win32::Foundation::CloseHandle(process);
                }
                ctx.out.push((hwnd.0 as usize, title, app, w, h));
                BOOL(1)
                }
            }

            let mut ctx = ctx;
            let _ = EnumWindows(Some(collect), LPARAM(&mut ctx as *mut CollectCtx as isize));
            let mut reg = registry().lock().expect("window registry poisoned");
            reg.clear();
            ctx.out
                .into_iter()
                .enumerate()
                .map(|(index, (hwnd, title, app, width, height))| {
                    let id = index as u32;
                    reg.insert(id, hwnd);
                    WindowDesc { id, title, app, width, height }
                })
                .collect()
        }
    }

    fn hwnd_for(id: u32) -> Option<usize> {
        if let Some(hwnd) = registry().lock().ok().and_then(|reg| reg.get(&id).copied()) {
            return Some(hwnd);
        }
        let _ = list_windows();
        registry().lock().ok().and_then(|reg| reg.get(&id).copied())
    }

    /// Copia una textura D3D11 ya creada (duplicación o Graphics Capture) a
    /// un `PixelBuffer` BGRA en CPU vía textura staging reutilizable.
    pub(crate) fn texture_to_bgra(
        context: &ID3D11DeviceContext,
        staging: &mut Option<ID3D11Texture2D>,
        texture: &IDXGIResource,
    ) -> Result<crate::cv::PixelBuffer, String> {
        // SAFETY: copia GPU→staging y lectura mapeada acotada al tamaño de
        // la textura; el mapeo se deshace antes de soltar el guardián.
        unsafe {
            let texture: ID3D11Texture2D = texture.cast().map_err(|e| format!("frame texture: {e}"))?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            if staging.is_none() {
                let device = context.GetDevice().map_err(|e| format!("GetDevice: {e}"))?;
                let staging_desc = D3D11_TEXTURE2D_DESC {
                    Width: desc.Width,
                    Height: desc.Height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: desc.Format,
                    SampleDesc: desc.SampleDesc,
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                };
                let mut tex: Option<ID3D11Texture2D> = None;
                device
                    .CreateTexture2D(&staging_desc, None, Some(&mut tex))
                    .map_err(|e| format!("staging texture: {e}"))?;
                *staging = tex;
            }
            let staging = staging.as_ref().expect("staging just created");
            context.CopyResource(staging, &texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| format!("Map staging: {e}"))?;
            let pool = crate::cv::BufferPool::new(desc.Width, desc.Height, crate::cv::FORMAT_BGRA, crate::cv::ColorMatrix::Bt709)
                .ok_or("cannot allocate BGRA frame")?;
            let mut frame = pool.next_mut().ok_or("cannot allocate BGRA frame")?;
            let copied = (|| {
                let mut lock = frame.lock()?;
                let plane = lock.plane_mut(0)?;
                let row_bytes = (desc.Width as usize * 4).min(plane.stride);
                for y in 0..desc.Height as usize {
                    let src = (mapped.pData as *const u8).add(y * mapped.RowPitch as usize);
                    let dst = &mut plane.data[y * plane.stride..y * plane.stride + row_bytes];
                    std::ptr::copy_nonoverlapping(src, dst.as_mut_ptr(), row_bytes);
                }
                Some(())
            })();
            context.Unmap(staging, 0);
            match copied {
                Some(()) => Ok(frame.into_shared()),
                None => Err("BGRA frame plane unavailable".to_string()),
            }
        }
    }

    pub struct WindowCapture {
        rx: mpsc::Receiver<crate::cv::PixelBuffer>,
        _pool: Direct3D11CaptureFramePool,
        _session: windows::Graphics::Capture::GraphicsCaptureSession,
        token: i64,
    }

    impl WindowCapture {
        pub fn new(window_id: u32) -> Result<Self, String> {
            let hwnd_usize = hwnd_for(window_id).ok_or_else(|| format!("window {window_id} not found"))?;
            // SAFETY: sesión WinRT en este hilo; el handler de FrameArrived
            // recibe clones COM (dispositivo) y comparte solo el canal.
            unsafe {
                let _ = RoInitialize(windows::Win32::System::WinRT::RO_INIT_MULTITHREADED);
                let mut device: Option<ID3D11Device> = None;
                let mut context: Option<ID3D11DeviceContext> = None;
                let mut feature = windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL::default();
                D3D11CreateDevice(
                    None,
                    windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE,
                    windows::Win32::Foundation::HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&[
                        windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_1,
                        windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0,
                        windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_10_1,
                    ]),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    Some(&mut feature),
                    Some(&mut context),
                )
                .map_err(|e| format!("D3D11CreateDevice: {e}"))?;
                let device = device.ok_or("D3D11CreateDevice returned no device")?;
                let context = context.ok_or("D3D11CreateDevice returned no context")?;
                let interop: IGraphicsCaptureItemInterop =
                    windows::core::factory::<windows::Graphics::Capture::GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                        .map_err(|e| format!("capture interop factory: {e}"))?;
                let item: windows::Graphics::Capture::GraphicsCaptureItem = interop
                    .CreateForWindow(HWND(hwnd_usize as *mut core::ffi::c_void))
                    .map_err(|e| format!("CreateForWindow: {e}"))?;
                let dxgi_device: windows::Win32::Graphics::Dxgi::IDXGIDevice =
                    device.cast().map_err(|e| format!("IDXGIDevice: {e}"))?;
                let dxdevice: windows::Graphics::DirectX::Direct3D11::IDirect3DDevice =
                    windows::Win32::System::WinRT::Direct3D11::CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device)
                        .and_then(|inspectable| inspectable.cast::<windows::Graphics::DirectX::Direct3D11::IDirect3DDevice>())
                        .map_err(|e| format!("CreateDirect3D11DeviceFromDXGIDevice: {e}"))?;
                let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                    &dxdevice,
                    windows::Graphics::DirectX::DirectXPixelFormat::B8G8R8A8UIntNormalized,
                    2,
                    item.Size().map_err(|e| format!("capture item size: {e}"))?,
                )
                .map_err(|e| format!("CreateFreeThreaded frame pool: {e}"))?;
                let session = pool.CreateCaptureSession(&item).map_err(|e| format!("CreateCaptureSession: {e}"))?;
                let (tx, rx) = mpsc::channel::<crate::cv::PixelBuffer>();
                let staging: Arc<Mutex<Option<ID3D11Texture2D>>> = Arc::new(Mutex::new(None));
                let handler = windows::Foundation::TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new({
                    let device = device.clone();
                    move |pool, _args| {
                        let Ok(frame) = pool.as_ref().expect("frame pool").TryGetNextFrame() else { return Ok(()) };
                        let Ok(surface) = frame.Surface() else { return Ok(()) };
                        let Ok(access) = surface.cast::<windows::Win32::System::WinRT::Direct3D11::IDirect3DDxgiInterfaceAccess>() else { return Ok(()) };
                        let Ok(tex) = access.GetInterface::<IDXGIResource>() else { return Ok(()) };
                        let Ok(context) = device.GetImmediateContext() else { return Ok(()) };
                        let mut staging = staging.lock().expect("staging poisoned");
                        if let Ok(pixels) = texture_to_bgra(&context, &mut staging, &tex) {
                            let _ = tx.send(pixels);
                        }
                        Ok(())
                    }
                });
                let token = pool.FrameArrived(&handler).map_err(|e| format!("FrameArrived handler: {e}"))?;
                session.StartCapture().map_err(|e| format!("StartCapture: {e}"))?;
                Ok(Self { rx, _pool: pool, _session: session, token })
            }
        }

        pub fn next_frame(&mut self, timeout_ms: u32) -> Result<Option<crate::cv::PixelBuffer>, String> {
            match self.rx.recv_timeout(std::time::Duration::from_millis(timeout_ms as u64)) {
                Ok(frame) => Ok(Some(frame)),
                Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
                Err(mpsc::RecvTimeoutError::Disconnected) => Err("window capture handler disconnected".to_string()),
            }
        }
    }
}
