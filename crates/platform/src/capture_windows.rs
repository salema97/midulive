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
