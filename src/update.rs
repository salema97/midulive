//! Actualizaciones de la app: busca la última versión publicada en GitHub, la
//! descarga, comprueba que es nuestra y la pone en el sitio de la que está
//! abierta.
//!
//! La seguridad no depende de GitHub ni de la red: antes de instalar nada se
//! exige que la app descargada esté firmada con el Developer ID del equipo que
//! publica Midulive y notarizada por Apple (lo mismo que comprueba Gatekeeper al
//! abrir una app descargada). El SHA-256 de la release sólo detecta descargas
//! corruptas. Como la versión nueva va firmada con la misma identidad, macOS
//! conserva los permisos de pantalla, cámara, micro y Accesibilidad.

use crate::i18n::tr;
use crate::twitch::http;
use anyhow::{Context, Result, anyhow, bail, ensure};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// Repositorio de GitHub del que salen las versiones.
pub const REPO: &str = "midudev/midulive";
const BUNDLE_ID: &str = "dev.midu.midulive";
/// Equipo del certificado «Developer ID Application» que firma las versiones.
const TEAM_ID: &str = "P4DNBM9D8V";
const APP_NAME: &str = "Midulive.app";
/// La app comprimida ocupa unos 10 MB: el límite sólo evita llenar la memoria.
const MAX_DOWNLOAD: usize = 256 * 1024 * 1024;

/// Versión `X.Y.Z`, con un sufijo opcional (`-beta.1`) que va antes de la final.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    numbers: [u64; 3],
    pre: Option<String>,
}

impl Version {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().trim_start_matches('v');
        let (core, pre) = match text.split_once('-') {
            Some((core, pre)) => (core, Some(pre.to_string())),
            None => (text, None),
        };
        let mut parts = core.split('.').map(|n| n.parse::<u64>().ok());
        let numbers = [parts.next()??, parts.next()??, parts.next()??];
        parts.next().is_none().then_some(Self { numbers, pre })
    }

    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).expect("versión de Cargo.toml")
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Con los mismos números, la versión final va después de sus betas.
        self.numbers.cmp(&other.numbers).then_with(|| match (&self.pre, &other.pre) {
            (None, None) => std::cmp::Ordering::Equal,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (Some(_), None) => std::cmp::Ordering::Less,
            (Some(a), Some(b)) => a.cmp(b),
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [major, minor, patch] = self.numbers;
        write!(f, "{major}.{minor}.{patch}")?;
        if let Some(pre) = &self.pre {
            write!(f, "-{pre}")?;
        }
        Ok(())
    }
}

/// Una versión publicada.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    /// Notas de la release, en Markdown.
    pub notes: String,
    /// Página de la release en GitHub.
    pub page: String,
}

impl Release {
    /// Una versión de ejemplo para las pruebas de la interfaz.
    #[cfg(test)]
    pub fn sample(version: &str, notes: &str) -> Self {
        Self {
            version: Version::parse(version).expect("versión"),
            notes: notes.into(),
            page: format!("https://github.com/{REPO}/releases/tag/v{version}"),
        }
    }
}

#[derive(serde::Deserialize)]
struct GitHubRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(serde::Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
}

/// La última versión publicada, si es más nueva que `current`.
pub fn check(current: &Version) -> Result<Option<Release>> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let resp = http::request("GET", &url, &[("X-GitHub-Api-Version", "2022-11-28")], http::Body::None)
        .context(tr("No se pudo consultar la última versión", "Could not look up the latest version"))?;
    if !resp.ok() {
        bail!("{}", trf!("GitHub respondió {}: {}", "GitHub answered {}: {}", resp.status, resp.error_message()));
    }
    newer_release(resp.json()?, current)
}

fn newer_release(release: GitHubRelease, current: &Version) -> Result<Option<Release>> {
    let version = Version::parse(&release.tag_name)
        .ok_or_else(|| anyhow!(trf!("Versión no válida: {}", "Invalid version: {}", release.tag_name)))?;
    if release.draft || release.prerelease || version <= *current {
        return Ok(None);
    }
    // En Windows la release trae el instalador; sin él no se ofrece (el
    // botón abre la página de la release, donde está el instalador).
    let setup_name = format!("Midulive-{version}-windows-setup.exe");
    if !release.assets.iter().any(|a| a.name == setup_name) {
        anyhow::bail!(trf!("La versión {version} no trae {setup_name}", "Version {version} has no {setup_name}"));
    }
    Ok(Some(Release {
        notes: release.body.unwrap_or_default().trim().to_string(),
        page: release.html_url,
        version,
    }))
}

/// Lo que trae una versión, según las notas de su release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Changes {
    pub version: Version,
    /// Página de la release en GitHub.
    pub page: String,
    /// Día de publicación (`AAAA-MM-DD`).
    pub date: Option<String>,
    /// Apartados de las notas (`New`, `Fixes`…) con sus puntos.
    pub sections: Vec<(String, Vec<String>)>,
}

/// Las versiones publicadas después de `from` y hasta `to` (incluida), de la
/// más nueva a la más antigua.
pub fn changes_between(from: &Version, to: &Version) -> Result<Vec<Changes>> {
    let url = format!("https://api.github.com/repos/{REPO}/releases?per_page=100");
    let resp = http::request("GET", &url, &[("X-GitHub-Api-Version", "2022-11-28")], http::Body::None)
        .context(tr("No se pudieron leer las novedades", "Could not read what's new"))?;
    if !resp.ok() {
        bail!("{}", trf!("GitHub respondió {}: {}", "GitHub answered {}: {}", resp.status, resp.error_message()));
    }
    Ok(select_changes(resp.json()?, from, to))
}

fn select_changes(releases: Vec<GitHubRelease>, from: &Version, to: &Version) -> Vec<Changes> {
    let mut changes: Vec<Changes> = releases
        .into_iter()
        .filter(|release| !release.draft && !release.prerelease)
        .filter_map(|release| {
            let version = Version::parse(&release.tag_name)?;
            (version > *from && version <= *to).then(|| Changes {
                sections: note_sections(release.body.as_deref().unwrap_or_default()),
                date: release.published_at.and_then(|date| date.get(..10).map(str::to_string)),
                page: release.html_url,
                version,
            })
        })
        .collect();
    changes.sort_by(|a, b| b.version.cmp(&a.version));
    changes
}

/// Los puntos de las notas de una release, por apartado (`## New`, `## Fixes`…).
/// El de instalación no cuenta: no es una novedad.
pub fn note_sections(notes: &str) -> Vec<(String, Vec<String>)> {
    let mut sections: Vec<(String, Vec<String>)> = Vec::new();
    let mut title = String::new();
    for line in notes.lines().map(str::trim) {
        if let Some(heading) = line.strip_prefix("## ") {
            title = heading.trim().to_string();
            continue;
        }
        let Some(item) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) else { continue };
        if title.eq_ignore_ascii_case("install") || item.trim().is_empty() {
            continue;
        }
        match sections.last_mut() {
            Some((last, items)) if *last == title => items.push(item.trim().to_string()),
            _ => sections.push((title.clone(), vec![item.trim().to_string()])),
        }
    }
    sections
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn compares_versions() {
        assert!(v("0.3.0") > v("0.2.9"));
        assert!(v("v0.10.0") > v("0.9.1"));
        assert!(v("1.0.0") > v("1.0.0-beta.2"));
        assert!(v("1.0.0-beta.2") > v("1.0.0-beta.1"));
        assert_eq!(v("v1.2.3"), v("1.2.3"));
        assert_eq!(v("1.2.3-rc.1").to_string(), "1.2.3-rc.1");
        for bad in ["", "1.2", "1.2.3.4", "a.b.c", "first-live-stream"] {
            assert!(Version::parse(bad).is_none(), "{bad}");
        }
        assert_eq!(Version::current().to_string(), env!("CARGO_PKG_VERSION"));
    }

    fn github(tag: &str, assets: &[&str]) -> GitHubRelease {
        GitHubRelease {
            tag_name: tag.into(),
            html_url: format!("https://github.com/{REPO}/releases/tag/{tag}"),
            body: Some("## New\n\n- something\n".into()),
            draft: false,
            prerelease: false,
            published_at: Some(format!("2026-12-1{}T20:00:00Z", tag.len() % 10)),
            assets: assets
                .iter()
                .map(|name| GitHubAsset { name: name.to_string(), browser_download_url: format!("https://example.com/{name}") })
                .collect(),
        }
    }

    #[test]
    fn picks_newer_releases_with_their_setup() {
        let zip = ["Midulive-0.4.0-windows-setup.exe"];
        let release = newer_release(github("v0.4.0", &zip), &v("0.3.0")).unwrap().unwrap();
        assert_eq!(release.version, v("0.4.0"));
        assert_eq!(release.notes, "## New\n\n- something");
        assert!(newer_release(github("v0.4.0", &zip), &v("0.4.0")).unwrap().is_none(), "la misma");
        assert!(newer_release(github("v0.4.0", &zip), &v("0.5.0")).unwrap().is_none(), "una anterior");
        assert!(newer_release(github("v0.4.0", &zip[..0]), &v("0.3.0")).is_err(), "sin su instalador");
        let mut pre = github("v0.4.0", &zip);
        pre.prerelease = true;
        assert!(newer_release(pre, &v("0.3.0")).unwrap().is_none(), "las betas no se ofrecen");
    }

    #[test]
    fn parses_the_github_answer() {
        let json = r#"{"tag_name":"v0.3.0","html_url":"https://github.com/midudev/midulive/releases/tag/v0.3.0",
            "draft":false,"prerelease":false,"body":null,"assets":[
            {"name":"Midulive-0.3.0-windows-setup.exe","browser_download_url":"https://x/z"}]}"#;
        let release: GitHubRelease = serde_json::from_str(json).unwrap();
        assert_eq!(newer_release(release, &v("0.2.0")).unwrap().unwrap().notes, "");
    }

    #[test]
    fn reads_release_notes_by_section() {
        let notes = "## New\n\n- stream to Facebook\n- redesign Settings\n\n## Fixes\n\n* fix the chat\n\n\
                     ## Install\n\n- not a change\n```sh\nbrew install\n```";
        assert_eq!(
            note_sections(notes),
            [
                ("New".to_string(), vec!["stream to Facebook".to_string(), "redesign Settings".to_string()]),
                ("Fixes".to_string(), vec!["fix the chat".to_string()]),
            ]
        );
        assert!(note_sections("Sin lista").is_empty());
    }

    #[test]
    fn collects_the_versions_in_between() {
        let releases = ["v0.1.0", "v0.4.0", "v0.2.0", "v0.3.0", "v0.5.0", "first-live-stream"].map(|tag| github(tag, &[]));
        let versions = |from: &str, to: &str| {
            select_changes(releases.iter().map(|r| github(&r.tag_name, &[])).collect(), &v(from), &v(to))
                .into_iter()
                .map(|c| c.version.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(versions("0.1.0", "0.4.0"), ["0.4.0", "0.3.0", "0.2.0"], "de la más nueva a la más antigua");
        assert_eq!(versions("0.3.0", "0.4.0"), ["0.4.0"]);
        assert!(versions("0.4.0", "0.4.0").is_empty());
        let changes = select_changes(vec![github("v0.4.0", &[])], &v("0.3.0"), &v("0.4.0"));
        assert_eq!(changes[0].date.as_deref(), Some("2026-12-16"));
        assert_eq!(changes[0].sections, [("New".to_string(), vec!["something".to_string()])]);
    }
}
