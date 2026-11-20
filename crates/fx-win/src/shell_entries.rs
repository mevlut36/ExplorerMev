//! Entrées des extensions de menu contextuel du Shell, présentées dans le menu de l'application.
//!
//! Deux sources, comme dans l'Explorateur de Windows 11 :
//! - les commandes des paquets (`IExplorerCommand` : « Ouvrir avec Code », PowerRename…), voir
//!   [`crate::modern_verbs`] ;
//! - les commandes du `IContextMenu` classique (Git Bash, TreeSize, Visual Studio…), de premier
//!   niveau seulement (les sous-menus restent dans le menu natif).
//!
//! [`prepare`] construit les entrées et garde la session (objets COM) sur le thread appelant,
//! qui doit être un thread STA avec pompe de messages ([`crate::shell_host::ShellHost`]) ;
//! [`invoke`] exécute l'une d'elles sur ce même thread. Un thread dédié évite qu'une extension
//! lente ou bloquée ne gèle l'hôte Shell principal.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HBITMAP;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::Shell::{
    ECF_HASSUBCOMMANDS, ECS_DISABLED, ECS_HIDDEN, ExtractIconExW, IContextMenu, IExplorerCommand,
    IShellItemArray, SHCreateShellItemArrayFromIDLists,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyIcon, DestroyMenu, GetMenuItemCount, GetMenuItemInfoW, HICON, HMENU, MENUITEMINFOW,
    MFS_DISABLED, MFS_GRAYED, MFT_OWNERDRAW, MFT_SEPARATOR, MIIM_BITMAP, MIIM_FTYPE, MIIM_ID, MIIM_STATE,
    MIIM_STRING, MIIM_SUBMENU,
};
use windows::core::{PCWSTR, PWSTR};

use crate::context_menu::{ID_FIRST, ID_LAST, MenuOptions, context_menu_for, invoke as invoke_classic, query, verb_of};
use crate::icons::{IconImage, hicon_to_image, menu_bitmap_image};
use crate::pidl::Pidl;
use crate::shell_host::HostCtx;


/// Entrée proposée à l'interface.
#[derive(Clone, Debug)]
pub struct ShellEntry {
    /// Numéro à repasser à [`invoke`].
    pub index: u32,
    pub label: String,
    pub icon: Option<IconImage>,
    /// Identifiant de la commande : verbe du Shell (`pintohome`…) ou identifiant de paquet
    /// (`OpenWithCode`) ; vide si inconnu. Sert à écarter les commandes déjà proposées ailleurs.
    pub verb: String,
    /// Commande d'un paquet (nouveau menu de Windows 11) plutôt que du menu classique.
    pub modern: bool,
}

enum Slot {
    Modern(usize),
    Classic(u32),
}

struct Session {
    slots: Vec<Slot>,
    modern: Vec<IExplorerCommand>,
    items: Option<IShellItemArray>,
    classic: Option<(IContextMenu, HMENU)>,
    folder: PathBuf,
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some((_, hmenu)) = self.classic.take() {
            // SAFETY: menu créé par `prepare`, détruit une seule fois ici.
            unsafe {
                let _ = DestroyMenu(hmenu);
            }
        }
    }
}

thread_local! {
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
    /// Commandes de paquets déjà activées (par CLSID), réutilisées d'un menu à l'autre.
    static COMMANDS: RefCell<HashMap<u128, IExplorerCommand>> = RefCell::new(HashMap::new());
}

/// Libère la session et les commandes en cache (fin du thread, ou avant d'en démarrer une autre
/// pour la session seule : voir [`prepare`]).
pub fn clear() {
    SESSION.with_borrow_mut(|s| *s = None);
}

/// Libère tout, y compris les objets COM en cache : à appeler avant la fin du thread hôte.
pub fn shutdown() {
    clear();
    COMMANDS.with_borrow_mut(HashMap::clear);
}

/// Nombre maximal d'entrées d'extensions affichées (les autres restent dans le menu natif).
pub const MAX_ENTRIES: usize = 8;

/// Commandes du Shell écartées : déjà proposées par l'application elle-même (ouvrir, couper,
/// copier, coller, supprimer, renommer, propriétés…) ou trop encombrantes pour un menu court
/// (épingler, versions précédentes, partager, imprimer). Elles restent dans le menu natif.
const HIDDEN_VERBS: [&str; 24] = [
    "open",
    "explore",
    "opennewwindow",
    "opennewtab",
    "opennewprocess",
    "cut",
    "copy",
    "paste",
    "pastelink",
    "delete",
    "rename",
    "properties",
    "link",
    "refresh",
    "undo",
    "find",
    "copyaspath",
    "pintohome",
    "pintohomefile",
    "pintostartscreen",
    "previousversions",
    "windows.modernshare",
    "print",
    "sendto",
];

/// Mots trop courants pour caractériser une commande (français et anglais).
const GENERIC_WORDS: [&str; 22] = [
    "ouvrir",
    "avec",
    "with",
    "dans",
    "vers",
    "open",
    "here",
    "analyser",
    "analyze",
    "renommer",
    "rename",
    "modifier",
    "edit",
    "déplacer",
    "move",
    "unlock",
    "déverrouiller",
    "ajouter",
    "pour",
    "from",
    "into",
    "tous",
];

/// Libellé de menu lisible : sans l'accélérateur `&` (« && » devient « & ») ni le texte de
/// raccourci après une tabulation.
pub fn clean_label(raw: &str) -> String {
    let shown = raw.split('\t').next().unwrap_or_default();
    let mut out = String::with_capacity(shown.len());
    let mut chars = shown.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '&' {
            if chars.peek() == Some(&'&') {
                out.push('&');
                chars.next();
            }
        } else {
            out.push(c);
        }
    }
    out.trim().to_string()
}

/// Mots qui caractérisent un libellé : au moins 5 lettres, hors mots courants.
fn significant_words(s: &str) -> Vec<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 5 && !GENERIC_WORDS.contains(w))
        .map(String::from)
        .collect()
}

/// Deux libellés désignent-ils la même commande ? Une version moderne et une version classique
/// d'une même extension portent souvent des titres voisins, parfois dans deux langues
/// (« Unlock with File Locksmith » et « Déverrouiller avec File Locksmith »).
fn same_command(a: &str, b: &str) -> bool {
    let (a, b) = (a.to_lowercase(), b.to_lowercase());
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a.contains(&b) || b.contains(&a) {
        return true;
    }
    let wb = significant_words(&b);
    significant_words(&a).iter().any(|w| wb.contains(w))
}

/// Chaîne renvoyée par COM (allouée par `CoTaskMemAlloc`) : copiée puis libérée.
fn take_pwstr(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: chaîne UTF-16 terminée par un nul renvoyée par COM ; libérée une seule fois.
    unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

/// Sépare « chemin,indice » (référence d'icône des commandes) ; indice 0 par défaut.
fn split_icon_ref(s: &str) -> (&str, i32) {
    let s = s.trim().trim_matches('"');
    match s.rsplit_once(',') {
        Some((path, idx)) if !path.is_empty() => match idx.trim().parse::<i32>() {
            Ok(i) => (path.trim_matches('"'), i),
            Err(_) => (s, 0),
        },
        _ => (s, 0),
    }
}

/// Icône désignée par une référence « fichier,indice » (exécutable, DLL ou `.ico`).
fn icon_from_ref(reference: &str) -> Option<IconImage> {
    if reference.starts_with('@') {
        return None;
    }
    let (path, index) = split_icon_ref(reference);
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let mut large = HICON::default();
    let mut small = HICON::default();
    // SAFETY: chaîne terminée par un nul ; deux HICON locaux reçoivent au plus une icône chacun,
    // que nous détruisons (`hicon_to_image` détruit la grande, `DestroyIcon` la petite).
    unsafe {
        let n = ExtractIconExW(PCWSTR(wide.as_ptr()), index, Some(&mut large), Some(&mut small), 1);
        if n == 0 || n == u32::MAX {
            return None;
        }
        if !small.is_invalid() {
            let _ = DestroyIcon(small);
        }
        if large.is_invalid() {
            return None;
        }
    }
    hicon_to_image(large)
}

/// Éléments visés, comme le fait l'Explorateur : le dossier lui-même pour son fond.
fn item_array(folder: &Path, items: &[PathBuf]) -> windows::core::Result<IShellItemArray> {
    let paths: Vec<&Path> = if items.is_empty() {
        vec![folder]
    } else {
        items.iter().map(PathBuf::as_path).collect()
    };
    let pidls = paths
        .iter()
        .map(|p| Pidl::parse(p))
        .collect::<windows::core::Result<Vec<_>>>()?;
    let raw: Vec<*const _> = pidls.iter().map(Pidl::as_ptr).collect();
    // SAFETY: PIDL absolus valides, possédés par `pidls` jusqu'à la fin de l'appel.
    unsafe { SHCreateShellItemArrayFromIDLists(&raw) }
}

/// Commandes de paquets applicables : (commande, titre, icône).
fn modern_entries(
    background: bool,
    folder: &Path,
    items: &[PathBuf],
    array: &IShellItemArray,
) -> Vec<(IExplorerCommand, String, Option<IconImage>, String)> {
    let kinds: Vec<(bool, String)> = items
        .iter()
        .map(|p| {
            (
                p.is_dir(),
                p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            )
        })
        .collect();
    let types = crate::modern_verbs::item_types(background, &kinds);
    let _ = folder;
    let mut out = Vec::new();
    for reg in crate::modern_verbs::matching(crate::modern_verbs::registered(), &types) {
        if HIDDEN_VERBS.contains(&reg.id.to_lowercase().as_str()) {
            continue;
        }
        // L'activation d'un objet de paquet (processus de substitution COM) est lente la première
        // fois : l'objet est gardé pour les menus suivants, sur ce thread qui l'a créé.
        let key = reg.clsid.to_u128();
        let cached = COMMANDS.with_borrow(|c| c.get(&key).cloned());
        let cmd: IExplorerCommand = match cached {
            Some(c) => c,
            None => {
                // SAFETY: activation COM d'une classe déclarée par un paquet installé ; l'objet
                // est possédé et n'est utilisé que sur ce thread (appartement STA).
                match unsafe { CoCreateInstance::<_, IExplorerCommand>(&reg.clsid, None, CLSCTX_ALL) } {
                    Ok(c) => {
                        COMMANDS.with_borrow_mut(|m| m.insert(key, c.clone()));
                        c
                    }
                    Err(e) => {
                        tracing::debug!(verb = %reg.id, "commande de paquet non activable : {e}");
                        continue;
                    }
                }
            }
        };
        // SAFETY: appels sur un objet COM vivant, avec un tableau d'éléments valide ; les
        // chaînes renvoyées sont libérées par `take_pwstr`.
        let (state, flags, title, icon) = unsafe {
            (
                cmd.GetState(Some(array), false),
                cmd.GetFlags(),
                cmd.GetTitle(Some(array)).map(take_pwstr),
                cmd.GetIcon(Some(array)).map(take_pwstr),
            )
        };
        if state.is_ok_and(|s| s & (ECS_HIDDEN.0 | ECS_DISABLED.0) as u32 != 0) {
            continue;
        }
        if flags.is_ok_and(|f| f & ECF_HASSUBCOMMANDS.0 as u32 != 0) {
            continue; // sous-commandes : réservées au menu natif
        }
        let title = clean_label(&title.unwrap_or_default());
        if title.is_empty() {
            continue;
        }
        let icon = icon.ok().filter(|s| !s.is_empty()).and_then(|s| icon_from_ref(&s));
        out.push((cmd, title, icon, reg.id.clone()));
    }
    out
}

/// Texte et attributs d'une entrée de `HMENU` : (identifiant, libellé, icône) si elle est
/// utilisable (texte simple, active, sans sous-menu).
fn menu_entry(hmenu: HMENU, pos: u32) -> Option<(u32, String, Option<IconImage>)> {
    let mut buf = [0u16; 256];
    let mut info = MENUITEMINFOW {
        cbSize: size_of::<MENUITEMINFOW>() as u32,
        fMask: MIIM_ID | MIIM_FTYPE | MIIM_STRING | MIIM_STATE | MIIM_SUBMENU | MIIM_BITMAP,
        dwTypeData: PWSTR(buf.as_mut_ptr()),
        cch: buf.len() as u32 - 1,
        ..Default::default()
    };
    // SAFETY: HMENU valide ; `info` et son tampon de texte sont locaux, de taille transmise.
    unsafe { GetMenuItemInfoW(hmenu, pos, true, &mut info) }.ok()?;
    let kind = info.fType.0;
    if kind & MFT_SEPARATOR.0 != 0 || kind & MFT_OWNERDRAW.0 != 0 || !info.hSubMenu.is_invalid() {
        return None;
    }
    if info.fState.0 & (MFS_DISABLED.0 | MFS_GRAYED.0) != 0 {
        return None;
    }
    if !(ID_FIRST..=ID_LAST).contains(&info.wID) {
        return None;
    }
    let len = (info.cch as usize).min(buf.len());
    let label = clean_label(&String::from_utf16_lossy(&buf[..len]));
    // Valeurs spéciales de `hbmpItem` (HBMMENU_CALLBACK = -1, HBMMENU_SYSTEM… ≤ 11) : pas d'image.
    let h = info.hbmpItem.0 as isize;
    let icon = (!(-1..=11).contains(&h))
        .then(|| menu_bitmap_image(HBITMAP(info.hbmpItem.0)))
        .flatten();
    Some((info.wID, label, icon))
}

/// Construit les entrées des extensions pour `items` (ou le fond de `folder` si vide) et garde la
/// session pour [`invoke`]. Sur un thread STA avec pompe de messages.
pub fn prepare(ctx: &HostCtx, folder: &Path, items: &[PathBuf]) -> Vec<ShellEntry> {
    clear();
    let background = items.is_empty();
    let mut session = Session {
        slots: Vec::new(),
        modern: Vec::new(),
        items: None,
        classic: None,
        folder: folder.to_path_buf(),
    };
    let mut entries: Vec<ShellEntry> = Vec::new();

    // Commandes de paquets.
    match item_array(folder, items) {
        Ok(array) => {
            for (cmd, title, icon, id) in modern_entries(background, folder, items, &array) {
                if entries.len() >= MAX_ENTRIES || entries.iter().any(|e| e.label.eq_ignore_ascii_case(&title)) {
                    continue;
                }
                entries.push(ShellEntry {
                    index: entries.len() as u32,
                    label: title,
                    icon,
                    verb: id,
                    modern: true,
                });
                session.slots.push(Slot::Modern(session.modern.len()));
                session.modern.push(cmd);
            }
            session.items = Some(array);
        }
        Err(e) => tracing::debug!("éléments non résolus pour les commandes de paquets : {e}"),
    }

    // Commandes classiques de premier niveau.
    let modern_titles: Vec<String> = entries.iter().map(|e| e.label.clone()).collect();
    let owner: HWND = ctx.hwnd;
    if let Ok(menu) = context_menu_for(owner, folder, items) {
        // SAFETY: création d'un menu possédé par la session (détruit dans `Drop`).
        if let Ok(hmenu) = unsafe { CreatePopupMenu() } {
            if query(&menu, hmenu, !background).is_ok() {
                // SAFETY: HMENU valide.
                let n = unsafe { GetMenuItemCount(Some(hmenu)) }.max(0) as u32;
                for pos in 0..n {
                    let Some((id, label, icon)) = menu_entry(hmenu, pos) else {
                        continue;
                    };
                    let offset = id - ID_FIRST;
                    let verb = verb_of(&menu, offset).unwrap_or_default().to_lowercase();
                    if entries.len() >= MAX_ENTRIES
                        || label.is_empty()
                        || HIDDEN_VERBS.contains(&verb.as_str())
                        || modern_titles.iter().any(|t| same_command(&label, t))
                        || entries.iter().any(|e| e.label.eq_ignore_ascii_case(&label))
                    {
                        continue;
                    }
                    entries.push(ShellEntry {
                        index: entries.len() as u32,
                        label,
                        icon,
                        verb,
                        modern: false,
                    });
                    session.slots.push(Slot::Classic(offset));
                }
            }
            session.classic = Some((menu, hmenu));
        }
    }
    SESSION.with_borrow_mut(|s| *s = Some(session));
    entries
}

/// Exécute l'entrée `index` de la dernière session préparée sur ce thread. `owner` : fenêtre
/// principale (propriétaire des dialogues) ; (`x`, `y`) : position écran du clic.
pub fn invoke(index: u32, owner: isize, x: i32, y: i32) -> Result<(), String> {
    SESSION.with_borrow(|s| {
        let session = s.as_ref().ok_or("le menu n'est plus disponible")?;
        match session.slots.get(index as usize).ok_or("entrée inconnue")? {
            Slot::Modern(i) => {
                let cmd = session.modern.get(*i).ok_or("commande inconnue")?;
                // SAFETY: objet COM de la session, sur son thread d'origine ; tableau valide.
                unsafe { cmd.Invoke(session.items.as_ref(), None) }.map_err(|e| e.message())
            }
            Slot::Classic(offset) => {
                let (menu, _) = session.classic.as_ref().ok_or("menu indisponible")?;
                let opts = MenuOptions {
                    x,
                    y,
                    owner,
                    auto_dismiss_ms: None,
                };
                invoke_classic(menu, *offset, HWND(owner as *mut _), &session.folder, opts).map_err(|e| e.message())
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_lose_accelerators_and_shortcut_text() {
        assert_eq!(clean_label("Open Git &GUI here"), "Open Git GUI here");
        assert_eq!(clean_label("Rock && Roll"), "Rock & Roll");
        assert_eq!(clean_label("Ouvrir avec &Code\tCtrl+K"), "Ouvrir avec Code");
        assert_eq!(clean_label("  "), "");
        assert_eq!(clean_label("&"), "");
    }

    #[test]
    fn duplicates_between_classic_and_modern_are_detected() {
        assert!(same_command("Renommer avec PowerRename", "PowerRename"));
        assert!(same_command("powerrename", "Renommer avec PowerRename"));
        assert!(!same_command("Open Git Bash here", "Ouvrir avec Code"));
        assert!(!same_command("", "x") && !same_command("x", ""));
    }

    #[test]
    fn icon_references_are_split_into_path_and_index() {
        assert_eq!(split_icon_ref(r"C:\a\Code.exe,0"), (r"C:\a\Code.exe", 0));
        assert_eq!(split_icon_ref(r#""C:\a b\x.dll",-12"#), (r"C:\a b\x.dll", -12));
        assert_eq!(split_icon_ref(r"C:\a\icône.ico"), (r"C:\a\icône.ico", 0));
        assert_eq!(split_icon_ref(r"C:\a,b\x.ico"), (r"C:\a,b\x.ico", 0), "virgule dans le chemin, pas un indice");
        assert!(icon_from_ref("@{pkg?ms-resource://x}").is_none());
    }

    #[test]
    fn same_extension_in_two_languages_is_one_command() {
        assert!(same_command("Unlock with File Locksmith", "Déverrouiller avec File Locksmith"));
        assert!(same_command("Déplacer vers OneDrive", "Déplacer vers OneDrive"));
        // Des mots courants ne suffisent pas à confondre deux commandes.
        assert!(!same_command("Ouvrir avec Visual Studio", "Ouvrir avec Code"));
        assert!(!same_command("Open Git Bash here", "Open Git GUI here"));
        assert!(!same_command("Analyser avec TreeSize Free", "Analyser avec Microsoft Defender"));
    }

    #[test]
    fn standard_verbs_are_lowercase() {
        assert!(HIDDEN_VERBS.iter().all(|v| *v == v.to_lowercase()));
    }
}

