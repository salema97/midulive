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
                let result = self.copy_frame(resource);
                let _ = self.duplication.ReleaseFrame();
                result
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
