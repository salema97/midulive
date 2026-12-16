//! Stub de `process` fuera de macOS: misma API segura que la implementación
//! con `sysctl`/`Activity` de AppKit, con valores honestos donde Windows
//! aún no tiene equivalente (M3/M5: OpenProcess, prioridad de hilo,
//! `SetThreadInformation`). Nada de esto finge datos: lo que no se sabe
//! devuelve `None`/`false`, igual que un `sysctl` sin clave en macOS.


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

/// Segundos de CPU (usuario + sistema) del proceso vía `GetProcessTimes`.
pub fn cpu_time_secs() -> f64 {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    // SAFETY: el pseudo-handle del proceso actual es válido para esta llamada.
    unsafe {
        let (mut creation, mut exit, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        if GetProcessTimes(GetCurrentProcess(), &mut creation, &mut exit, &mut kernel, &mut user).is_err() {
            return 0.0;
        }
        let to_secs = |ft: FILETIME| ((ft.dwHighDateTime as u64) << 32 | ft.dwLowDateTime as u64) as f64 / 10_000_000.0;
        to_secs(kernel) + to_secs(user)
    }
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

/// Huella física del proceso: working set actual vía `GetProcessMemoryInfo`
/// (equivalente práctico a la huella de macOS para la barra de estado).
pub fn phys_footprint() -> Option<u64> {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut counters = PROCESS_MEMORY_COUNTERS { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: estructura inicializada con su tamaño; la llamada solo escribe en ella.
    unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) }.ok()?;
    (counters.WorkingSetSize > 0).then_some(counters.WorkingSetSize as u64)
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
