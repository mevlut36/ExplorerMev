//! Services du Shell : nom de type, ouverture de fichier, dossiers connus.
//!
//! Ces fonctions exigent un thread initialisé en COM STA (voir [`crate::com::ComApartment`]) et
//! peuvent bloquer : elles ne doivent jamais être appelées depuis le thread d'interface.

use std::ffi::{OsStr, OsString, c_void};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::HWND;
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures,
    FOLDERID_Profile, FOLDERID_Videos, KF_FLAG_DEFAULT, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, SHFILEINFOW,
    SHGFI_TYPENAME, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW, SHGetKnownFolderPath, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::PCWSTR;

use crate::path::wide_nul;

/// Libellé de type tel qu'affiché par l'Explorateur (« Document texte », « Dossier de fichiers »).
///
/// N'accède pas au fichier (`SHGFI_USEFILEATTRIBUTES`) : seul le nom (son extension) compte.
pub fn type_name(file_name: &[u16], is_dir: bool) -> Option<String> {
    let name: Vec<u16> = file_name.iter().copied().chain(std::iter::once(0)).collect();
    let attrs = if is_dir {
        FILE_ATTRIBUTE_DIRECTORY
    } else {
        FILE_ATTRIBUTE_NORMAL
    };
    let mut info = SHFILEINFOW::default();
    // SAFETY: `name` est terminé par un nul ; `info` est une SHFILEINFOW locale dont la taille
    // exacte est transmise.
    let ok = unsafe {
        SHGetFileInfoW(
            PCWSTR(name.as_ptr()),
            attrs,
            Some(&mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_TYPENAME | SHGFI_USEFILEATTRIBUTES,
        )
    };
    if ok == 0 {
        return None;
    }
    let len = info
        .szTypeName
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(info.szTypeName.len());
    (len > 0).then(|| String::from_utf16_lossy(&info.szTypeName[..len]))
}

/// Ouvre `path` avec l'action par défaut (comme un double-clic dans l'Explorateur).
///
/// `owner` : HWND de la fenêtre parente des éventuelles boîtes de dialogue du Shell.
///
/// Le programme démarre dans le dossier de l'élément, comme depuis l'Explorateur (un raccourci
/// garde le dossier qu'il définit lui-même).
pub fn open(path: &Path, owner: Option<isize>) -> windows::core::Result<()> {
    let file = crate::path::shell_path(path)?;
    let dir = path.parent().and_then(|p| crate::path::shell_path(p).ok());
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        hwnd: HWND(owner.unwrap_or(0) as *mut c_void),
        lpFile: PCWSTR(file.as_ptr()),
        lpDirectory: dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: `info` est initialisée avec sa taille ; `file` et `dir` (pointés par lpFile et
    // lpDirectory) vivent jusqu'au retour de l'appel, synchrone grâce à SEE_MASK_NOASYNC.
    unsafe { ShellExecuteExW(&mut info) }
}

/// Dossiers connus utilisés par le volet de navigation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KnownFolder {
    Profile,
    Desktop,
    Downloads,
    Documents,
    Pictures,
    Music,
    Videos,
}

/// Chemin d'un dossier connu (tient compte des redirections, OneDrive compris).
pub fn known_folder(folder: KnownFolder) -> Option<PathBuf> {
    let id = match folder {
        KnownFolder::Profile => &FOLDERID_Profile,
        KnownFolder::Desktop => &FOLDERID_Desktop,
        KnownFolder::Downloads => &FOLDERID_Downloads,
        KnownFolder::Documents => &FOLDERID_Documents,
        KnownFolder::Pictures => &FOLDERID_Pictures,
        KnownFolder::Music => &FOLDERID_Music,
        KnownFolder::Videos => &FOLDERID_Videos,
    };
    // SAFETY: `id` pointe sur un GUID statique ; le PWSTR renvoyé est libéré ci-dessous par
    // CoTaskMemFree, comme l'exige la documentation, après copie.
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let path = PathBuf::from(OsString::from_wide(p.as_wide()));
        CoTaskMemFree(Some(p.0 as *const c_void));
        Some(path)
    }
}

/// Raccourci : `OsStr` vers UTF-16 sans nul.
pub fn to_wide(s: &OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().collect()
}

/// Nature d'un lecteur.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveKind {
    Fixed,
    Removable,
    Network,
    Optical,
    Other,
}

/// Lecteurs présents (`C:\`, `D:\`…), sans accès disque.
pub fn logical_drives() -> Vec<(PathBuf, DriveKind)> {
    use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    // SAFETY: appel sans pointeur.
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| {
            let root = format!("{}:\\", (b'A' + i) as char);
            let wide: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: chaîne terminée par un nul ; GetDriveTypeW ne touche pas au support.
            let t = unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) };
            let kind = match t {
                3 => DriveKind::Fixed,
                2 => DriveKind::Removable,
                4 => DriveKind::Network,
                5 => DriveKind::Optical,
                _ => DriveKind::Other,
            };
            (PathBuf::from(root), kind)
        })
        .collect()
}

/// Le chemin est-il sur un disque **local** à lettre (fixe ou amovible) ? Faux pour un partage
/// réseau, un lecteur réseau mappé, WSL (`\\wsl.localhost`), un lecteur optique ou un chemin
/// relatif. Sans accès au support : seule la lettre est interrogée.
pub fn is_local_path(path: &Path) -> bool {
    let s = path.to_string_lossy();
    let b = s.as_bytes();
    if b.len() < 2 || !b[0].is_ascii_alphabetic() || b[1] != b':' {
        return false;
    }
    let letter = b[0].to_ascii_uppercase();
    logical_drives().into_iter().any(|(root, kind)| {
        root.to_string_lossy()
            .as_bytes()
            .first()
            .is_some_and(|c| c.to_ascii_uppercase() == letter)
            && matches!(kind, DriveKind::Fixed | DriveKind::Removable)
    })
}

/// Espace d'un lecteur : `(libre, total)` en octets, `None` si le support est absent (lecteur
/// optique vide, carte retirée) ou injoignable. L'espace libre est celui dont dispose
/// l'utilisateur (quotas compris), comme dans l'Explorateur. Peut bloquer sur un lecteur réseau :
/// à appeler hors du thread d'interface, avec délai.
pub fn disk_space(root: &Path) -> Option<(u64, u64)> {
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide = wide_nul(root.as_os_str());
    let (mut free, mut total) = (0u64, 0u64);
    // SAFETY: chaîne terminée par un nul ; les deux pointeurs visent des `u64` locaux valides
    // pendant l'appel (le troisième paramètre, facultatif, est omis).
    unsafe { GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut free), Some(&mut total), None) }.ok()?;
    Some((free, total))
}

/// Nom affiché par l'Explorateur (« Disque local (C:) », « Documents »…). Peut accéder au
/// réseau pour un lecteur réseau : à appeler hors du thread d'interface, avec délai.
pub fn display_name(path: &Path) -> Option<String> {
    use windows::Win32::UI::Shell::SHGFI_DISPLAYNAME;
    let wide = wide_nul(path.as_os_str());
    let mut info = SHFILEINFOW::default();
    // SAFETY: chaîne terminée par un nul ; structure locale de taille transmise.
    let ok = unsafe {
        SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            Default::default(),
            Some(&mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_DISPLAYNAME,
        )
    };
    if ok == 0 {
        return None;
    }
    let len = info.szDisplayName.iter().position(|&c| c == 0).unwrap_or(0);
    (len > 0).then(|| String::from_utf16_lossy(&info.szDisplayName[..len]))
}

/// Délai de double-clic configuré dans Windows, en millisecondes.
pub fn double_click_ms() -> u32 {
    // SAFETY: appel sans argument ni pointeur.
    unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() }
}

/// Position du curseur, en pixels écran.
pub fn cursor_pos() -> (i32, i32) {
    let mut p = windows::Win32::Foundation::POINT::default();
    // SAFETY: point local.
    let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) };
    (p.x, p.y)
}

/// Convertit un point client (pixels physiques) de la fenêtre `hwnd` en coordonnées écran.
pub fn client_to_screen(hwnd: isize, x: i32, y: i32) -> (i32, i32) {
    let mut p = windows::Win32::Foundation::POINT { x, y };
    // SAFETY: point local ; un HWND invalide fait simplement échouer l'appel.
    let _ = unsafe { windows::Win32::Graphics::Gdi::ClientToScreen(HWND(hwnd as *mut c_void), &mut p) };
    (p.x, p.y)
}

/// Convertit un point écran en coordonnées client (pixels physiques) de la fenêtre `hwnd`.
pub fn screen_to_client(hwnd: isize, x: i32, y: i32) -> (i32, i32) {
    let mut p = windows::Win32::Foundation::POINT { x, y };
    // SAFETY: point local ; un HWND invalide fait simplement échouer l'appel.
    let _ = unsafe { windows::Win32::Graphics::Gdi::ScreenToClient(HWND(hwnd as *mut c_void), &mut p) };
    (p.x, p.y)
}

/// Boîte de message d'erreur modale (dernier recours, ex. panic du thread d'interface).
pub fn error_box(title: &str, text: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    let t: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let m: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: deux chaînes terminées par un nul, vivantes pendant l'appel.
    unsafe {
        MessageBoxW(None, PCWSTR(m.as_ptr()), PCWSTR(t.as_ptr()), MB_OK | MB_ICONERROR);
    }
}

/// Question Oui/Non (Non par défaut). À appeler hors du thread d'interface (boîte modale).
pub fn confirm(owner: isize, title: &str, text: &str) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        IDYES, MB_DEFBUTTON2, MB_ICONQUESTION, MB_YESNO, MessageBoxW,
    };
    let t: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let m: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let owner = (owner != 0).then_some(HWND(owner as *mut c_void));
    // SAFETY: deux chaînes terminées par un nul, vivantes pendant l'appel ; fenêtre propriétaire
    // valide ou aucune.
    unsafe {
        MessageBoxW(
            owner,
            PCWSTR(m.as_ptr()),
            PCWSTR(t.as_ptr()),
            MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
        ) == IDYES
    }
}

/// Boîte de dialogue « Propriétés » de Windows pour un ou plusieurs éléments d'un même dossier.
/// À appeler sur un thread STA qui pompe des messages (l'hôte Shell).
pub fn show_properties(paths: &[PathBuf], owner: isize) -> windows::core::Result<()> {
    use windows::Win32::UI::Shell::{SHMultiFileProperties, SHOP_FILEPATH, SHObjectProperties};
    match paths {
        [] => Ok(()),
        [single] => {
            let wide = crate::path::shell_path(single)?;
            // SAFETY: chaîne terminée par un nul vivante pendant l'appel.
            let ok = unsafe {
                SHObjectProperties(
                    Some(HWND(owner as *mut c_void)),
                    SHOP_FILEPATH,
                    PCWSTR(wide.as_ptr()),
                    PCWSTR::null(),
                )
            };
            if ok.as_bool() {
                Ok(())
            } else {
                Err(windows::core::Error::from_thread())
            }
        }
        many => {
            let data = crate::dragdrop::data_object(many)?;
            // SAFETY: objet de données du Shell valide.
            unsafe { SHMultiFileProperties(&data, 0) }
        }
    }
}

/// Lettres des volumes fixes formatés en NTFS (ceux que l'index de recherche couvre).
pub fn fixed_ntfs_volumes() -> Vec<char> {
    use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};
    // SAFETY: aucun argument.
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for i in 0..26u8 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = (b'A' + i) as char;
        let root: Vec<u16> = format!("{letter}:\\")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: chaîne terminée par un nul.
        if unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } != 3 {
            continue; // DRIVE_FIXED
        }
        let mut fs = [0u16; 32];
        // SAFETY: chaîne terminée par un nul ; tampon local de taille transmise.
        let ok =
            unsafe { GetVolumeInformationW(PCWSTR(root.as_ptr()), None, None, None, None, Some(&mut fs)) };
        if ok.is_ok() && String::from_utf16_lossy(&fs).trim_end_matches('\0') == "NTFS" {
            out.push(letter);
        }
    }
    out
}

/// Dossier visé par le raccourci `.lnk` `lnk`, si sa cible est un dossier du système de fichiers.
///
/// Sert à ouvrir un raccourci de dossier dans la fenêtre courante, comme l'Explorateur, au lieu de
/// laisser le Shell lancer une nouvelle fenêtre. Un raccourci vers un fichier, un programme ou un
/// emplacement virtuel (« Ce PC »…) donne `None` : le Shell l'ouvre alors normalement. La cible
/// est résolue sans recherche (`SLR_NOSEARCH`) ni boîte de dialogue ; l'appel peut toucher le
/// disque ou le réseau : thread COM STA hors interface.
pub fn link_folder_target(lnk: &Path) -> Option<PathBuf> {
    use windows::Win32::Foundation::MAX_PATH;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ};
    use windows::Win32::UI::Shell::{
        IShellLinkW, SLR_NO_UI, SLR_NOSEARCH, SLR_NOTRACK, SLR_NOUPDATE, ShellLink,
    };
    use windows::core::Interface;

    let wide = crate::path::shell_path(lnk).ok()?;
    // SAFETY: objets COM possédés ; chaîne terminée par un nul vivante pendant l'appel ; tampon
    // local de MAX_PATH unités UTF-16 dont la taille est transmise.
    let target = unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        file.Load(PCWSTR(wide.as_ptr()), STGM_READ).ok()?;
        let flags = (SLR_NO_UI.0 | SLR_NOSEARCH.0 | SLR_NOTRACK.0 | SLR_NOUPDATE.0) as u32;
        // Une cible déplacée ou absente : la résolution échoue, `GetPath` garde le chemin enregistré.
        let _ = link.Resolve(HWND::default(), flags);
        let mut buf = [0u16; MAX_PATH as usize];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        if end == 0 {
            return None;
        }
        PathBuf::from(OsString::from_wide(&buf[..end]))
    };
    target.is_dir().then_some(target)
}
