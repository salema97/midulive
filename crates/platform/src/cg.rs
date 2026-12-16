//! Stub de `cg` fuera de macOS: `rgb_components` es matemática pura (igual
//! que en macOS); la enumeración de pantallas llega con DXGI en M3, y hasta
//! entonces hay una sola pantalla sin UUID (id 0, como en el stub de
//! `devices`).

/// Componentes normalizados `0xRRGGBB` → `[r, g, b]` en `0.0..=1.0`.
pub fn rgb_components(rgb: u32) -> [f64; 3] {
    [16, 8, 0].map(|shift| ((rgb >> shift) & 0xFF) as f64 / 255.0)
}

/// Pantallas conectadas (ids). DXGI en M3.
pub fn active_displays() -> Vec<u32> {
    vec![0]
}

/// UUID de una pantalla: Windows no da UUIDs de monitor en esta fase.
pub fn display_uuid(_id: u32) -> String {
    String::new()
}
