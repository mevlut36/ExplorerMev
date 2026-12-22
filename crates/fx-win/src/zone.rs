//! Provenance d'un fichier : vient-il d'Internet ?
//!
//! Windows marque les fichiers téléchargés ou reçus par courriel par un flux secondaire
//! `Zone.Identifier` (« Mark of the Web »). Depuis octobre 2025, l'Explorateur n'affiche plus
//! l'aperçu de ces fichiers : un prévisualiseur peut contacter un serveur et lui livrer
//! l'empreinte du mot de passe Windows (NTLM). Les prévisualiseurs ne font pas ce contrôle
//! eux-mêmes, c'est à l'application qui les héberge de le faire.

use std::ffi::OsString;
use std::io::Read;
use std::os::windows::ffi::OsStringExt;
use std::path::Path;

use windows::Win32::System::Com::Urlmon::CoInternetCreateSecurityManager;
use windows::core::PCWSTR;

use crate::path::{shell_path, verbatim_wide};

/// Zones de sécurité de Windows : 3 = Internet, 4 = sites sensibles.
const INTERNET: u32 = 3;

/// `path` vient-il d'Internet, d'après sa marque ou l'emplacement réseau où il se trouve ? Dans
/// le doute (marque illisible), la réponse est oui. Lit le fichier et peut attendre le réseau : à
/// appeler sur un thread COM, hors de l'interface.
pub fn is_from_internet(path: &Path) -> bool {
    marked_zone(path).is_some_and(|z| z >= INTERNET) || location_zone(path).is_some_and(|z| z >= INTERNET)
}

/// Zone inscrite dans le flux `Zone.Identifier`, s'il existe.
fn marked_zone(path: &Path) -> Option<u32> {
    use windows::Win32::Foundation::{ERROR_INVALID_NAME, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED};
    let mut wide = verbatim_wide(path).ok()?;
    wide.pop();
    wide.extend(":Zone.Identifier".encode_utf16());
    match std::fs::File::open(OsString::from_wide(&wide)) {
        Ok(f) => {
            let mut text = Vec::new();
            // Une marque fait quelques centaines d'octets.
            match f.take(16 * 1024).read_to_end(&mut text) {
                Ok(_) => Some(parse(&String::from_utf8_lossy(&text)).unwrap_or(INTERNET)),
                Err(_) => Some(INTERNET),
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        // Système de fichiers sans flux secondaires (FAT32, exFAT, certains partages).
        Err(e)
            if e.raw_os_error().is_some_and(|c| {
                [ERROR_INVALID_NAME, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED]
                    .iter()
                    .any(|w| w.0 as i32 == c)
            }) =>
        {
            None
        }
        Err(_) => Some(INTERNET),
    }
}

/// Valeur `ZoneId` de la section `[ZoneTransfer]`.
fn parse(text: &str) -> Option<u32> {
    let mut inside = false;
    for line in text
        .lines()
        .map(|l| l.trim_matches(['\u{feff}', '\0', ' ', '\t', '\r']))
    {
        if line.starts_with('[') {
            inside = line.eq_ignore_ascii_case("[ZoneTransfer]");
        } else if inside
            && let Some((key, value)) = line.split_once('=')
            && key.trim().eq_ignore_ascii_case("ZoneId")
        {
            return value.trim().parse().ok();
        }
    }
    None
}

/// Zone de l'emplacement (un partage `\\203.0.113.5\x` est sur Internet, `C:\` ne l'est pas).
fn location_zone(path: &Path) -> Option<u32> {
    let wide = shell_path(path).ok()?;
    let mut zone = 0u32;
    // SAFETY: objet COM possédé ; chaîne terminée par un nul et entier local vivants pendant
    // l'appel.
    unsafe {
        let mut manager = None;
        CoInternetCreateSecurityManager(None, &mut manager, 0).ok()?;
        manager?.MapUrlToZone(PCWSTR(wide.as_ptr()), &mut zone, 0).ok()?;
    }
    Some(zone)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mark_is_parsed() {
        assert_eq!(parse("[ZoneTransfer]\r\nZoneId=3\r\n"), Some(3));
        assert_eq!(parse("\u{feff}[zonetransfer]\nHostUrl=x\n zoneid = 4 "), Some(4));
        assert_eq!(parse("[Autre]\nZoneId=3"), None);
        assert_eq!(parse("[ZoneTransfer]\nZoneId=abc"), None);
        assert_eq!(parse(""), None);
    }

    #[test]
    fn marked_files_come_from_the_internet() -> Result<(), Box<dyn std::error::Error>> {
        let _com = crate::com::ComApartment::sta()?;
        let dir = tempfile::tempdir()?;
        let f = dir.path().join("a.pdf");
        std::fs::write(&f, b"x")?;
        assert!(!is_from_internet(&f), "fichier local sans marque");
        let mark = dir.path().join("a.pdf:Zone.Identifier");
        std::fs::write(&mark, "[ZoneTransfer]\r\nZoneId=3\r\n")?;
        assert!(is_from_internet(&f));
        std::fs::write(&mark, "[ZoneTransfer]\r\nZoneId=1\r\n")?;
        assert!(!is_from_internet(&f), "intranet");
        std::fs::write(&mark, "n'importe quoi")?;
        assert!(is_from_internet(&f), "marque illisible : prudence");
        Ok(())
    }

    #[test]
    fn location_counts_too() -> Result<(), Box<dyn std::error::Error>> {
        let _com = crate::com::ComApartment::sta()?;
        assert!(location_zone(Path::new(r"C:\Windows\a.pdf")).is_none_or(|z| z < INTERNET));
        // Adresse de documentation (RFC 5737) : aucun accès réseau, seul le texte est analysé.
        assert_eq!(
            location_zone(Path::new(r"\\203.0.113.5\partage\a.pdf")),
            Some(INTERNET)
        );
        Ok(())
    }
}
