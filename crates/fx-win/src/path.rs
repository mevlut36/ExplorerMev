//! Conversion des chemins vers la forme `\\?\` (sans limite MAX_PATH).

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

const VERBATIM: &str = r"\\?\";
const VERBATIM_UNC: &str = r"\\?\UNC\";
const DEVICE: &str = r"\\.\";

fn starts_with(w: &[u16], prefix: &str) -> bool {
    let mut it = w.iter();
    prefix.encode_utf16().all(|c| it.next() == Some(&c))
}

/// Chemin absolu en UTF-16 **terminé par un nul**, sous forme `\\?\C:\…` ou `\\?\UNC\serveur\…`.
///
/// Le chemin est d'abord normalisé (`std::path::absolute`, qui résout `.`, `..` et `/`), car la
/// forme `\\?\` désactive toute normalisation côté Windows. Les chemins déjà en `\\?\` ou en
/// `\\.\` sont conservés tels quels.
pub fn verbatim_wide(path: &Path) -> std::io::Result<Vec<u16>> {
    let raw: Vec<u16> = path.as_os_str().encode_wide().collect();
    if starts_with(&raw, VERBATIM) || starts_with(&raw, DEVICE) {
        let mut out = raw;
        out.push(0);
        return Ok(out);
    }
    let abs = std::path::absolute(path)?;
    // Un nom que Windows raccourcirait (« a. », « a ») est gardé tel quel : sous la forme `\\?\`,
    // il désigne bien cet élément-là, pas son voisin « a ».
    let abs = if changes_a_name(path, &abs) {
        path.components().collect()
    } else {
        abs
    };
    let w: Vec<u16> = abs.as_os_str().encode_wide().collect();
    let mut out = Vec::with_capacity(w.len() + 9);
    if starts_with(&w, r"\\") {
        out.extend(VERBATIM_UNC.encode_utf16());
        out.extend_from_slice(&w[2..]);
    } else {
        out.extend(VERBATIM.encode_utf16());
        out.extend_from_slice(&w);
    }
    out.push(0);
    Ok(out)
}

/// La normalisation de Windows (`abs`) a-t-elle changé un nom de `path` ? Elle retire les points et
/// les espaces à la fin des noms, et détourne quelques noms réservés : `C:\d\a.txt.` devient
/// `C:\d\a.txt`, qui est **un autre fichier**. `false` pour un chemin relatif ou contenant `..`,
/// que la normalisation doit résoudre.
fn changes_a_name(path: &Path, abs: &Path) -> bool {
    use std::path::Component;
    path.is_absolute()
        && !path.components().any(|c| matches!(c, Component::ParentDir))
        && path.components().ne(abs.components())
}

/// Retire le préfixe `\\?\` (ou `\\?\UNC\`) pour l'affichage.
pub fn display_form(path: &Path) -> PathBuf {
    let w: Vec<u16> = path.as_os_str().encode_wide().collect();
    if starts_with(&w, VERBATIM_UNC) {
        let mut out: Vec<u16> = r"\\".encode_utf16().collect();
        out.extend_from_slice(&w[VERBATIM_UNC.len()..]);
        PathBuf::from(OsString::from_wide(&out))
    } else if starts_with(&w, VERBATIM) {
        PathBuf::from(OsString::from_wide(&w[VERBATIM.len()..]))
    } else {
        path.to_path_buf()
    }
}

/// Chemin pour les API du Shell (`SHParseDisplayName`, `SHCreateItemFromParsingName`,
/// `ShellExecuteExW`…), UTF-16 terminé par un nul : absolu et normalisé (`/` devient `\`, `.` et
/// `..` résolus), sans préfixe `\\?\` que le Shell n'accepte pas partout. Le Shell refuse les
/// barres obliques avec `E_INVALIDARG` (voir NOTES-WIN32.md).
///
/// Échoue si le Shell comprendrait un autre nom (nom terminé par un point ou une espace, venu
/// d'une archive, de WSL ou d'un partage Linux) : mieux vaut refuser que d'ouvrir ou de supprimer
/// le fichier voisin.
pub fn shell_path(path: &Path) -> windows::core::Result<Vec<u16>> {
    let shown = display_form(path);
    let abs = std::path::absolute(&shown).unwrap_or_else(|_| shown.clone());
    if changes_a_name(&shown, &abs) {
        return Err(windows::core::Error::new(
            windows::Win32::Foundation::ERROR_INVALID_NAME.to_hresult(),
            format!(
                "« {} » a un nom que Windows confondrait avec un autre (point ou espace final) ; \
                 action refusée",
                shown.file_name().unwrap_or(shown.as_os_str()).to_string_lossy()
            ),
        ));
    }
    Ok(wide_nul(abs.as_os_str()))
}

/// L'élément existe-t-il, sous ce nom exact ? Un accès refusé ou un réseau muet comptent comme
/// présents : seul un « introuvable » certain renvoie `false`.
pub fn exists(path: &Path) -> bool {
    let Ok(mut wide) = verbatim_wide(path) else {
        return false;
    };
    wide.pop();
    match std::fs::symlink_metadata(OsString::from_wide(&wide)) {
        Ok(_) => true,
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

/// Reste du chemin `path` à l'intérieur de `dir` (vide si c'est `dir` lui-même) ; `None` s'il
/// n'est pas dedans. Majuscules et minuscules confondues, comme NTFS.
pub fn relative_to(path: &Path, dir: &Path) -> Option<PathBuf> {
    let (path, dir) = (display_form(path), display_form(dir));
    let mut rest = path.components();
    for d in dir.components() {
        let p = rest.next()?;
        if p != d
            && p.as_os_str().to_string_lossy().to_lowercase()
                != d.as_os_str().to_string_lossy().to_lowercase()
        {
            return None;
        }
    }
    Some(rest.as_path().to_path_buf())
}

/// `path` est-il `dir` ou un élément situé dedans ?
pub fn is_inside(path: &Path, dir: &Path) -> bool {
    relative_to(path, dir).is_some()
}

/// UTF-16 terminé par un nul, sans transformation.
pub fn wide_nul(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(w: &[u16]) -> String {
        String::from_utf16_lossy(&w[..w.len() - 1])
    }

    #[test]
    fn drive_path_gets_prefix_and_is_normalized() -> std::io::Result<()> {
        assert_eq!(
            s(&verbatim_wide(Path::new(r"C:\Windows\..\Users/x"))?),
            r"\\?\C:\Users\x"
        );
        Ok(())
    }

    #[test]
    fn unc_path_uses_unc_prefix() -> std::io::Result<()> {
        assert_eq!(
            s(&verbatim_wide(Path::new(r"\\srv\share\a"))?),
            r"\\?\UNC\srv\share\a"
        );
        Ok(())
    }

    #[test]
    fn verbatim_is_kept() -> std::io::Result<()> {
        assert_eq!(s(&verbatim_wide(Path::new(r"\\?\C:\a\..\b"))?), r"\\?\C:\a\..\b");
        Ok(())
    }

    #[test]
    fn shell_path_normalizes_slashes() -> windows::core::Result<()> {
        assert_eq!(s(&shell_path(Path::new("C:/Users/./x/../y"))?), r"C:\Users\y");
        assert_eq!(s(&shell_path(Path::new(r"\\?\C:\a"))?), r"C:\a");
        assert_eq!(s(&shell_path(Path::new(r"D:\"))?), r"D:\");
        assert_eq!(s(&shell_path(Path::new(r"\\srv\s\a b.txt"))?), r"\\srv\s\a b.txt");
        Ok(())
    }

    #[test]
    fn names_windows_would_shorten_are_refused_or_kept() -> std::io::Result<()> {
        for p in [
            r"C:\d\facture.pdf.",
            r"C:\d\note.txt ",
            r"C:\d.\a.txt",
            r"\\?\C:\d\a.",
        ] {
            assert!(shell_path(Path::new(p)).is_err(), "{p}");
        }
        assert_eq!(
            s(&verbatim_wide(Path::new(r"C:\d\facture.pdf."))?),
            r"\\?\C:\d\facture.pdf."
        );
        // Les deux fichiers existent côte à côte : chacun est vu sous son nom.
        let dir = tempfile::tempdir()?;
        let dotted = dir.path().join("a.txt.");
        let mut wide = verbatim_wide(&dotted)?;
        wide.pop();
        std::fs::write(OsString::from_wide(&wide), b"point")?;
        assert!(exists(&dotted));
        assert!(!exists(&dir.path().join("a.txt")), "le voisin n'existe pas");
        std::fs::remove_file(OsString::from_wide(&wide))?;
        Ok(())
    }

    #[test]
    fn inside_compares_whole_names_without_case() {
        let rel = |p: &str, d: &str| relative_to(Path::new(p), Path::new(d));
        assert_eq!(rel(r"C:\Été\b\c", r"c:\été"), Some(PathBuf::from(r"b\c")));
        assert_eq!(rel(r"C:\a", r"C:\a"), Some(PathBuf::new()));
        assert_eq!(rel(r"\\?\C:\a\b", r"C:\a"), Some(PathBuf::from("b")));
        assert_eq!(rel(r"C:\abc", r"C:\a"), None, "« abc » n'est pas dans « a »");
        assert_eq!(rel(r"C:\a", r"C:\a\b"), None);
    }

    #[test]
    fn display_strips_prefix() {
        assert_eq!(display_form(Path::new(r"\\?\C:\a")), PathBuf::from(r"C:\a"));
        assert_eq!(
            display_form(Path::new(r"\\?\UNC\srv\s")),
            PathBuf::from(r"\\srv\s")
        );
        assert_eq!(display_form(Path::new(r"D:\x")), PathBuf::from(r"D:\x"));
    }
}
