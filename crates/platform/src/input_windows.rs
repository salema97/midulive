//! Stub de `input` fuera de macOS: en Windows no hay permiso de
//! Accesibilidad que pedir (el hook global con `WH_MOUSE_LL` llega en M3),
//! así que `has_permission` es `true` y el hook no entrega pulsaciones.

/// Primer botón que se puede asignar (la rueda). Los anteriores son los principales.
pub const FIRST_EXTRA_BUTTON: i64 = 2;

/// Si se pueden capturar los botones extra del ratón en todo el sistema.
pub fn has_permission() -> bool {
    true
}

pub const PERMISSION_SETTINGS_URL: &str = "";

/// Sin permiso que solicitar fuera de macOS.
pub fn request_permission() {}

/// Captura de los botones extra del ratón. Stub: no captura nada todavía.
pub struct MouseButtonHook;

impl MouseButtonHook {
    pub fn start(on_press: impl Fn(i64) + Send + 'static) -> Self {
        let _ = on_press;
        Self
    }

    /// Botones capturados (ítems `buttonNumber`): sin hook global en Windows todavía (M3).
    pub fn set_buttons(&self, _buttons: impl IntoIterator<Item = i64>) {}

    /// Aprendizaje del siguiente botón: sin hook en Windows todavía (M3).
    pub fn set_learning(&self, _on: bool) {}
}
