//! Botones extra del ratón capturados en todo el sistema, también con la app
//! en segundo plano (en directo se está en el editor o en el navegador).
//!
//! Un hook global `WH_MOUSE_LL` se queda con las pulsaciones de los botones
//! asignados: si sólo escuchara, la app destino también las recibiría. Los
//! botones principales nunca pasan por aquí: llegan como eventos propios y
//! sólo los demás (rueda = 2, laterales = 3/4) como `WM_*BUTTONDOWN`.
//! Windows no exige permiso de Accesibilidad para este hook.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DefWindowProcW, DispatchMessageW, GetMessageW, SetWindowsHookExW, TranslateMessage,
    WH_MOUSE_LL, WM_MBUTTONDOWN, WM_XBUTTONDOWN, MSG, MSLLHOOKSTRUCT,
};
use windows::core::PCWSTR;

/// Primer botón que se puede asignar (la rueda). Los anteriores son los principales.
pub const FIRST_EXTRA_BUTTON: i64 = 2;

/// En Windows no hay permiso que pedir para el hook de bajo nivel.
pub fn has_permission() -> bool {
    true
}

pub const PERMISSION_SETTINGS_URL: &str = "";

/// Sin permiso que solicitar fuera de macOS.
pub fn request_permission() {}

thread_local! {
    static BUTTONS: RefCell<Arc<AtomicU64>> = RefCell::new(Arc::new(AtomicU64::new(0)));
    static LEARNING: RefCell<Arc<AtomicBool>> = RefCell::new(Arc::new(AtomicBool::new(false)));
    static ON_PRESS: RefCell<Option<Box<dyn Fn(i64) + Send>>> = const { RefCell::new(None) };
}

/// Captura de los botones extra del ratón. El hilo del hook vive lo que la app.
pub struct MouseButtonHook {
    buttons: Arc<AtomicU64>,
    learning: Arc<AtomicBool>,
}

impl MouseButtonHook {
    /// `on_press` recibe el número de botón de cada pulsación capturada.
    /// Debe volver enseguida o Windows desactiva el hook por lentitud.
    pub fn start(on_press: impl Fn(i64) + Send + 'static) -> Self {
        let buttons = Arc::new(AtomicU64::new(0));
        let learning = Arc::new(AtomicBool::new(false));
        let (buttons2, learning2) = (buttons.clone(), learning.clone());
        let thread = std::thread::Builder::new().name("midulive-mouse-hook".into()).spawn(move || {
            BUTTONS.with(|b| *b.borrow_mut() = buttons2.clone());
            LEARNING.with(|l| *l.borrow_mut() = learning2.clone());
            ON_PRESS.with(|cb| *cb.borrow_mut() = Some(Box::new(on_press)));
            // SAFETY: el hook se instala en este hilo y su bomba de mensajes
            // (GetMessage) es la que lo despacha; vive lo que la app.
            unsafe {
                let Ok(module) = GetModuleHandleW(PCWSTR::null()) else { return };
                let Ok(hook) = SetWindowsHookExW(WH_MOUSE_LL, Some(hook_proc), Some(HINSTANCE(module.0)), 0) else { return };
                let _ = hook;
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        });
        if thread.is_err() {
            log::warn!("No se pudo crear el hilo del hook de ratón");
        }
        Self { buttons, learning }
    }

    /// Botones capturados (números de botón asignados en los ajustes).
    pub fn set_buttons(&self, buttons: impl IntoIterator<Item = i64>) {
        let mask = buttons
            .into_iter()
            .filter(|b| (FIRST_EXTRA_BUTTON..64).contains(b))
            .fold(0u64, |mask, b| mask | (1u64 << b));
        self.buttons.store(mask, Ordering::Relaxed);
    }

    /// Aprendizaje del siguiente botón: captura cualquiera que se pulse.
    pub fn set_learning(&self, on: bool) {
        self.learning.store(on, Ordering::Relaxed);
    }
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: por contrato de WH_MOUSE_LL, `lparam` apunta a un
    // MSLLHOOKSTRUCT válido durante la llamada; solo se lee para decidir
    // y el callback se invoca sin retener referencias al puntero.
    unsafe {
        if code < 0 {
            return CallNextHookEx(None, code, wparam, lparam);
        }
        let mouse = &*(lparam.0 as *const MSLLHOOKSTRUCT);
        let button = match wparam.0 as u32 {
            x if x == WM_MBUTTONDOWN => Some(2),
            x if x == WM_XBUTTONDOWN => Some(if (mouse.mouseData >> 16) == 1 { 3 } else { 4 }),
            _ => None,
        };
        let Some(button) = button else {
            return CallNextHookEx(None, code, wparam, lparam);
        };
        let captured = LEARNING.with(|l| l.borrow().load(Ordering::Relaxed))
            || BUTTONS.with(|b| (b.borrow().load(Ordering::Relaxed) >> button) & 1 == 1);
        if captured {
            ON_PRESS.with(|cb| {
                if let Some(on_press) = cb.borrow().as_ref() {
                    on_press(button as i64);
                }
            });
            // Traga la pulsación: la app destino no la recibe.
            return LRESULT(1);
        }
        CallNextHookEx(None, code, wparam, lparam)
    }
}

// DefWindowProcW no se usa directamente (el hilo solo bombea mensajes del
// hook); se referencia para dejar claro el contrato del hook proc.
#[allow(dead_code)]
fn _def_proc(hwnd: windows::Win32::Foundation::HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}
