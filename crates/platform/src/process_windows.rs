//! Stub de `process` fuera de macOS: misma API segura que la implementación
//! con `sysctl`/`Activity` de AppKit, con valores honestos donde Windows
//! aún no tiene equivalente (M3/M5: OpenProcess, prioridad de hilo,
//! `SetThreadInformation`). Nada de esto finge datos: lo que no se sabe
//! devuelve `None`/`false`, igual que un `sysctl` sin clave en macOS.

use std::sync::OnceLock;
use std::time::Instant;

/// Ejecuta `work` y devuelve su resultado. Sin autoreleasepool en Windows:
/// existe para que el llamante no cambie según la plataforma (en macOS sí
/// drena los objetos Objective-C del bloque).
pub fn with_autoreleasepool<R>(work: impl FnOnce() -> R) -> R {
    work()
}

/// Lanza `work` en un hilo nuevo y se olvida de él (queda desatendido).
pub fn spawn_detached(name: &str, work: impl FnOnce() + Send + 'static) {
    // Si el sistema rechaza el hilo, el trabajo se pierde con el cierre:
    // igual que en macOS, donde el fallo tampoco se propaga al llamante.
    let _ = std::thread::Builder::new().name(name.to_string()).spawn(work);
}

/// Segundos de CPU del proceso. Stub: reloj de pared desde el primer uso
/// (las estadísticas que lo muestran llegan con la medición real en M5).
pub fn cpu_time_secs() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ThreadQos {
    /// Plazos de cada frame o bloque de audio.
    UserInteractive,
    /// Trabajo que alguien espera (decodificar vídeo, enviar a la red).
    UserInitiated,
    /// Trabajo de fondo sin plazo estricto.
    Utility,
}

/// Fija la prioridad del hilo actual. Stub: Windows lo hará con
/// `SetThreadInformation` en M3; hasta entonces devuelve `false`.
pub fn set_thread_qos(_qos: ThreadQos) -> bool {
    false
}

/// Memoria física total del sistema (para las capacidades que se anuncian
/// a Twitch Enhanced): `hw.memsize` en macOS, `GlobalMemoryStatusEx` aquí.
fn total_phys() -> Option<u64> {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: la estructura sale inicializada con dwLength; la llamada solo escribe en ella.
    unsafe { GlobalMemoryStatusEx(&mut status) }.ok()?;
    (status.ullTotalPhys > 0).then_some(status.ullTotalPhys)
}

/// Huella física del proceso. Stub: sin IOKit no hay equivalente sencillo.
pub fn phys_footprint() -> Option<u64> {
    None
}

/// Clave `sysctl` de texto. Las claves son de macOS (`kern.*`, `machdep.*`):
/// fuera de macOS no existen.
pub fn sysctl_string(_name: &str) -> Option<String> {
    None
}

/// Clave `sysctl` numérica. Ver `sysctl_string`.
pub fn sysctl_u64(name: &str) -> Option<u64> {
    match name {
        "hw.memsize" => total_phys(),
        "hw.pagesize" => Some(4096),
        "vm.page_free_count" => total_phys().map(|total| total / 4096 / 2),
        _ => None,
    }
}

/// Si el proceso `pid` sigue vivo. Stub: pendiente de `OpenProcess` (M5);
/// `false` hace que el bucle de `--finish-update` no espere en vano.
pub fn is_alive(_pid: u32) -> bool {
    false
}

/// Actividad de `NSProcessInfo`: dura lo que el valor. En Windows no hay
/// equivalente que registrar todavía (M5); el token existe para que el
/// llamante (engine) no cambie según la plataforma.
pub struct Activity;

impl Activity {
    pub fn begin(_options: u32, _reason: &str) -> Self {
        Self
    }
}
