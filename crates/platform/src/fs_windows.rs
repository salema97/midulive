//! Stub de `fs` fuera de macOS/Unix: misma API segura que la implementación
//! con `renamex_np`/`access`, con semántica equivalente donde `std` alcanza.
//! El intercambio no es atómico en Windows (no hay `RENAME_SWAP`): es solo
//! para el flujo de actualización, que en Windows llega en M5.

use std::io;
use std::path::Path;

/// Intercambia el contenido de `a` y `b` (archivos o carpetas del mismo
/// volumen). En Windows no es atómico: pasa por un temporal hermano.
pub fn swap(a: &Path, b: &Path) -> io::Result<()> {
    let tmp = a.with_extension(format!("midulive-swap-{}", std::process::id()));
    std::fs::rename(a, &tmp)?;
    if let Err(error) = std::fs::rename(b, a) {
        let _ = std::fs::rename(&tmp, a);
        return Err(error);
    }
    std::fs::rename(&tmp, b)
}

/// Si el usuario puede escribir en `path` (crear, renombrar o borrar dentro si
/// es una carpeta).
pub fn is_writable(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return path.parent().is_some_and(is_writable);
    };
    if metadata.is_dir() {
        let probe = path.join(format!(".midulive-write-test-{}", std::process::id()));
        return std::fs::write(&probe, b"").map(|()| {
            let _ = std::fs::remove_file(&probe);
        }).is_ok();
    }
    !metadata.permissions().readonly()
}
