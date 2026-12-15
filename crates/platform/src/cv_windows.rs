//! Stub de `cv` fuera de macOS (Windows): misma API segura que la
//! implementación CoreVideo, con buffers en CPU (`Vec<u8>` por plano).
//!
//! Es el paso M1 del plan (`docs/WINDOWS-PORT.md`): permite que captura,
//! engine y tests compilen en Windows sin IOSurfaces. La versión GPU
//! (D3D11/wgpu, M5) sustituirá el interior sin cambiar esta superficie.
//! Los valores de formato son los FourCC habituales (`BGRA`, `420v`, `420f`).

/// Formato de 32 bits BGRA.
pub const FORMAT_BGRA: u32 = 0x4247_5241;
/// NV12 rango de vídeo (BT.709 en el compositor).
pub const FORMAT_NV12_VIDEO: u32 = 0x3432_3076;
/// NV12 rango completo (BT.601).
pub const FORMAT_NV12_FULL: u32 = 0x3432_3066;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ColorMatrix {
    Bt601,
    Bt709,
}

/// Geometría de un plano recién asignado: (stride, ancho, alto).
fn plane_layout(format: u32, width: u32, height: u32) -> Vec<(usize, usize, usize)> {
    let (w, h) = (width as usize, height as usize);
    match format {
        FORMAT_BGRA => vec![(w * 4, w, h)],
        FORMAT_NV12_VIDEO | FORMAT_NV12_FULL => vec![(w, w, h), (w, w, h / 2)],
        // 1 byte por píxel (OneComponent8 y formatos desconocidos): un plano.
        _ => vec![(w, w, h)],
    }
}

#[derive(Debug)]
struct Inner {
    width: u32,
    height: u32,
    format: u32,
    matrix: ColorMatrix,
    planes: Vec<Vec<u8>>,
    layout: Vec<(usize, usize, usize)>,
}

impl Inner {
    fn blank(width: u32, height: u32, format: u32, matrix: ColorMatrix) -> Self {
        let layout = plane_layout(format, width, height);
        let planes = layout.iter().map(|(stride, _, ph)| vec![0u8; stride * ph]).collect();
        Self { width, height, format, matrix, planes, layout }
    }

    fn is_planar(&self) -> bool {
        self.format == FORMAT_NV12_VIDEO || self.format == FORMAT_NV12_FULL
    }
}

/// Buffer compartible entre hilos (clon = misma memoria), igual que el
/// `CVPixelBuffer` de macOS: se lee con `lock_read`, no se escribe.
#[derive(Clone, Debug)]
pub struct PixelBuffer {
    inner: std::sync::Arc<Inner>,
}

impl PartialEq for PixelBuffer {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.inner, &other.inner)
    }
}
impl Eq for PixelBuffer {}

impl PixelBuffer {
    pub fn width(&self) -> usize {
        self.inner.width as usize
    }
    pub fn height(&self) -> usize {
        self.inner.height as usize
    }
    pub fn pixel_format(&self) -> u32 {
        self.inner.format
    }
    /// ¿Declara matriz BT.601? (Por defecto se asume BT.709).
    pub fn is_bt601(&self) -> bool {
        self.inner.matrix == ColorMatrix::Bt601
    }
    /// ¿Declara primarios Display P3? En el stub no hay adjuntos de color.
    pub fn is_p3(&self) -> bool {
        false
    }
    pub fn is_planar(&self) -> bool {
        self.inner.is_planar()
    }
    /// "Bloqueo" de lectura: en CPU no hay nada que bloquear; el guardián
    /// presta cada plano mientras vive.
    pub fn lock_read(&self) -> Option<ReadLock<'_>> {
        Some(ReadLock { buf: self })
    }
}

/// Plano de un buffer bloqueado: `data` cubre `stride * height` bytes.
pub struct Plane<'a> {
    pub data: &'a [u8],
    pub stride: usize,
    pub width: usize,
    pub height: usize,
}

impl Plane<'_> {
    /// Los primeros `len` bytes de la fila `y` (menos si no caben).
    pub fn row(&self, y: usize, len: usize) -> &[u8] {
        let start = y.saturating_mul(self.stride).min(self.data.len());
        let end = start.saturating_add(len.min(self.stride)).min(self.data.len());
        &self.data[start..end]
    }
}

/// Plano de un buffer bloqueado para escribir: `data` cubre `stride * height` bytes.
pub struct PlaneMut<'a> {
    pub data: &'a mut [u8],
    pub stride: usize,
    pub width: usize,
    pub height: usize,
}

/// Memoria de un `PixelBuffer` en lectura.
pub struct ReadLock<'a> {
    buf: &'a PixelBuffer,
}

impl ReadLock<'_> {
    /// El plano `index` (0 en buffers no planares).
    pub fn plane(&self, index: usize) -> Option<Plane<'_>> {
        let (stride, width, height) = *self.buf.inner.layout.get(index)?;
        Some(Plane { data: &self.buf.inner.planes[index], stride, width, height })
    }
}

/// Buffer recién creado del que no existe ninguna otra referencia: el único
/// que se puede escribir desde la CPU.
#[derive(Debug)]
pub struct PixelBufferMut {
    inner: Inner,
}

impl PixelBufferMut {
    pub fn width(&self) -> usize {
        self.inner.width as usize
    }
    pub fn height(&self) -> usize {
        self.inner.height as usize
    }
    /// Bloqueo de escritura: la exclusión la da `&mut self`.
    pub fn lock(&mut self) -> Option<WriteLock<'_>> {
        Some(WriteLock { buf: self })
    }
    /// El buffer, ya escrito, para publicarlo.
    pub fn into_shared(self) -> PixelBuffer {
        PixelBuffer { inner: std::sync::Arc::new(self.inner) }
    }
}

/// Memoria de un `PixelBufferMut` bloqueada para escritura.
pub struct WriteLock<'a> {
    buf: &'a mut PixelBufferMut,
}

impl WriteLock<'_> {
    /// El plano `index` (0 en buffers no planares).
    pub fn plane_mut(&mut self, index: usize) -> Option<PlaneMut<'_>> {
        let (stride, width, height) = *self.buf.inner.layout.get(index)?;
        let data = &mut self.buf.inner.planes[index];
        Some(PlaneMut { data, stride, width, height })
    }
}

/// Pool de buffers en CPU (sin la afinidad GPU de IOSurface/Metal).
pub struct BufferPool {
    pub width: u32,
    pub height: u32,
    format: u32,
    matrix: ColorMatrix,
}

impl BufferPool {
    pub fn new(width: u32, height: u32, pixel_format: u32, matrix: ColorMatrix) -> Option<Self> {
        if !(1..=16384).contains(&width) || !(1..=16384).contains(&height) {
            return None;
        }
        Some(Self { width, height, format: pixel_format, matrix })
    }

    pub fn release_unused(&self) {}

    /// Un buffer para leerlo; ver `next_mut` para escribirlo desde la CPU.
    pub fn next(&self) -> Option<PixelBuffer> {
        Some(PixelBuffer { inner: std::sync::Arc::new(Inner::blank(self.width, self.height, self.format, self.matrix)) })
    }

    /// Un buffer nuevo, único, para escribirlo desde la CPU antes de publicarlo.
    pub fn next_mut(&self) -> Option<PixelBufferMut> {
        Some(PixelBufferMut { inner: Inner::blank(self.width, self.height, self.format, self.matrix) })
    }
}
