//! Commandes de menu contextuel des paquets Windows 11 (« Ouvrir avec Code », PowerRename…).
//!
//! Depuis Windows 11, une application empaquetée déclare ses commandes de menu dans son manifeste
//! (`windows.fileExplorerContextMenus`) : un identifiant de commande et le CLSID d'un objet
//! `IExplorerCommand`. Ces commandes n'apparaissent pas dans le `IContextMenu` classique : le
//! nouveau menu de l'Explorateur les interroge lui-même. Ce module les retrouve (liste des
//! paquets du registre, puis lecture de leur manifeste) ; l'activation des objets est faite par
//! [`crate::shell_entries`].

use std::path::PathBuf;
use std::sync::OnceLock;

use windows::core::GUID;

use crate::win_e::WinEKey;

/// Une commande déclarée par un paquet pour un type d'élément.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerbReg {
    /// `*`, `Directory`, `Directory\Background`, `.txt`…
    pub item_type: String,
    pub id: String,
    pub clsid: GUID,
}

/// Valeur d'un attribut `nom="valeur"` (guillemets simples ou doubles) dans le texte d'une balise.
fn attr(tag: &str, name: &str) -> Option<String> {
    let mut rest = tag;
    while let Some(pos) = rest.find(name) {
        let before_ok = pos == 0 || rest.as_bytes()[pos - 1].is_ascii_whitespace();
        let after = &rest[pos + name.len()..];
        let after_trim = after.trim_start();
        if before_ok && let Some(v) = after_trim.strip_prefix('=') {
            let v = v.trim_start();
            let quote = v.chars().next().filter(|c| *c == '"' || *c == '\'')?;
            let inner = &v[1..];
            return inner.find(quote).map(|end| inner[..end].to_string());
        }
        rest = after;
    }
    None
}

fn parse_clsid(s: &str) -> Option<GUID> {
    GUID::try_from(s.trim().trim_start_matches('{').trim_end_matches('}')).ok()
}

/// Nom de balise sans préfixe d'espace de noms (`desktop5:Verb` → `Verb`).
fn local_name(tag: &str) -> &str {
    let name = tag
        .trim_start_matches('/')
        .split(|c: char| c.is_whitespace() || c == '/')
        .next()
        .unwrap_or_default();
    name.rsplit(':').next().unwrap_or(name)
}

/// Commandes déclarées dans le texte d'un manifeste (`AppxManifest.xml`).
pub fn parse_manifest(xml: &str) -> Vec<VerbReg> {
    let mut out = Vec::new();
    let mut inside = false;
    let mut item_type: Option<String> = None;
    let mut rest = xml;
    while let Some(start) = rest.find('<') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('>') else { break };
        let tag = &after[..end];
        rest = &after[end + 1..];
        if tag.starts_with('!') || tag.starts_with('?') {
            continue;
        }
        let closing = tag.starts_with('/');
        match (local_name(tag), closing) {
            ("FileExplorerContextMenus", false) => inside = true,
            ("FileExplorerContextMenus", true) => {
                inside = false;
                item_type = None;
            }
            ("ItemType", false) if inside => item_type = attr(tag, "Type"),
            ("ItemType", true) => item_type = None,
            ("Verb", false) if inside => {
                if let (Some(t), Some(id), Some(clsid)) = (
                    item_type.clone(),
                    attr(tag, "Id"),
                    attr(tag, "Clsid").as_deref().and_then(parse_clsid),
                ) {
                    out.push(VerbReg {
                        item_type: t,
                        id,
                        clsid,
                    });
                }
            }
            _ => {}
        }
    }
    out
}

const REPOSITORY: &str =
    r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages";

/// Emplacements possibles du manifeste d'un paquet de l'utilisateur : (nom complet du paquet,
/// dossier racine inscrit dans le registre). Ce dossier peut être périmé (VS Code après une
/// mise à jour) : le manifeste est alors cherché dans `WindowsApps`.
fn package_roots() -> Vec<(String, Option<PathBuf>)> {
    let Ok(Some(root)) = WinEKey::open(REPOSITORY) else {
        return Vec::new();
    };
    crate::wsl::subkeys(&root)
        .into_iter()
        .map(|sub| {
            let folder = WinEKey::open(&format!(r"{REPOSITORY}\{sub}"))
                .ok()
                .flatten()
                .and_then(|key| WinEKey::read(&key, "PackageRootFolder").ok().flatten())
                .map(PathBuf::from);
            (sub, folder)
        })
        .collect()
}

/// Manifeste d'un paquet : dans son dossier racine, sinon dans `WindowsApps\<nom complet>`.
fn read_manifest(full_name: &str, root: Option<&PathBuf>) -> Option<Vec<u8>> {
    if let Some(bytes) = root.and_then(|r| std::fs::read(r.join("AppxManifest.xml")).ok()) {
        return Some(bytes);
    }
    let program_files = std::env::var_os("ProgramFiles")?;
    std::fs::read(
        PathBuf::from(program_files)
            .join("WindowsApps")
            .join(full_name)
            .join("AppxManifest.xml"),
    )
    .ok()
}

fn scan() -> Vec<VerbReg> {
    let mut out: Vec<VerbReg> = Vec::new();
    for (name, root) in package_roots() {
        let Some(bytes) = read_manifest(&name, root.as_ref()) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        if !text.contains("FileExplorerContextMenus") {
            continue;
        }
        for v in parse_manifest(&text) {
            if !out.contains(&v) {
                out.push(v);
            }
        }
    }
    out
}

/// Toutes les commandes de paquets installés (calculées une fois par session : quelques
/// centaines de petits fichiers à lire, à faire hors du thread d'interface).
pub fn registered() -> &'static [VerbReg] {
    static CACHE: OnceLock<Vec<VerbReg>> = OnceLock::new();
    CACHE.get_or_init(scan)
}

/// Types d'éléments auxquels s'appliquent les commandes, selon la sélection : le fond d'un
/// dossier, des dossiers, des fichiers (`*` et leur extension). `items` : (dossier ?, nom).
pub fn item_types(background: bool, items: &[(bool, String)]) -> Vec<String> {
    if background {
        return vec![r"Directory\Background".into()];
    }
    let mut types: Vec<String> = Vec::new();
    let mut add = |t: String| {
        if !types.iter().any(|x| x.eq_ignore_ascii_case(&t)) {
            types.push(t);
        }
    };
    for (is_dir, name) in items {
        if *is_dir {
            add("Directory".into());
            add("Folder".into());
        } else {
            add("*".into());
            if let Some((_, ext)) = name.rsplit_once('.')
                && !ext.is_empty()
            {
                add(format!(".{ext}"));
            }
        }
    }
    types
}

/// Les commandes applicables aux `types` donnés, sans doublon.
pub fn matching<'a>(all: &'a [VerbReg], types: &[String]) -> Vec<&'a VerbReg> {
    let mut out: Vec<&VerbReg> = Vec::new();
    for v in all {
        if types.iter().any(|t| t.eq_ignore_ascii_case(&v.item_type))
            && !out.iter().any(|o| o.clsid == v.clsid && o.id == v.id)
        {
            out.push(v);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const VSCODE: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<Package xmlns:desktop4="x" xmlns:desktop5="y">
  <Applications><Application Id="Code"><Extensions>
    <desktop4:Extension Category="windows.fileExplorerContextMenus">
      <desktop4:FileExplorerContextMenus>
        <desktop5:ItemType Type="Directory">
          <desktop5:Verb Id="OpenWithCode" Clsid="1C6DF0C0-192A-4451-BE36-6A59A86A692E" />
        </desktop5:ItemType>
        <desktop5:ItemType Type="Directory\Background">
          <desktop5:Verb Id="OpenWithCode" Clsid="1C6DF0C0-192A-4451-BE36-6A59A86A692E" />
        </desktop5:ItemType>
        <desktop5:ItemType Type='*'>
          <desktop5:Verb Id="OpenWithCode" Clsid="{1C6DF0C0-192A-4451-BE36-6A59A86A692E}"/>
        </desktop5:ItemType>
      </desktop4:FileExplorerContextMenus>
    </desktop4:Extension>
  </Extensions></Application></Applications>
  <Other><desktop5:Verb Id="Ignore" Clsid="1C6DF0C0-192A-4451-BE36-6A59A86A692E" /></Other>
</Package>"#;

    #[test]
    fn manifest_verbs_are_read_with_their_item_types() {
        let v = parse_manifest(VSCODE);
        let types: Vec<&str> = v.iter().map(|x| x.item_type.as_str()).collect();
        assert_eq!(types, ["Directory", r"Directory\Background", "*"]);
        assert!(v.iter().all(|x| x.id == "OpenWithCode"));
        let clsid = parse_clsid("1C6DF0C0-192A-4451-BE36-6A59A86A692E");
        assert!(clsid.is_some());
        assert!(v.iter().all(|x| Some(x.clsid) == clsid));
    }

    #[test]
    fn manifest_without_menus_or_with_garbage_gives_nothing() {
        assert!(parse_manifest("<Package><Verb Id='a' Clsid='b'/></Package>").is_empty());
        assert!(parse_manifest("").is_empty());
        assert!(parse_manifest("<<<>>><desktop4:FileExplorerContextMenus").is_empty());
        // Clsid invalide : la commande est ignorée.
        let xml = r#"<x:FileExplorerContextMenus><x:ItemType Type="*"><x:Verb Id="a" Clsid="pas-un-guid"/></x:ItemType></x:FileExplorerContextMenus>"#;
        assert!(parse_manifest(xml).is_empty());
    }

    #[test]
    fn attributes_need_exact_names() {
        assert_eq!(attr(r#"Verb Id="a" Clsid="b""#, "Id").as_deref(), Some("a"));
        assert_eq!(attr(r#"Verb SubId="x" Id='y'"#, "Id").as_deref(), Some("y"));
        assert_eq!(attr("Verb Id=a", "Id"), None);
    }

    #[test]
    fn item_types_follow_the_selection() {
        assert_eq!(item_types(true, &[]), [r"Directory\Background"]);
        assert_eq!(
            item_types(false, &[(true, "src".into())]),
            ["Directory", "Folder"]
        );
        assert_eq!(
            item_types(
                false,
                &[
                    (false, "a.TXT".into()),
                    (false, "b.txt".into()),
                    (false, "Makefile".into())
                ]
            ),
            ["*", ".TXT"],
            "extension dédoublée sans tenir compte de la casse, fichier sans extension : `*` seul"
        );
    }

    #[test]
    fn matching_ignores_case_and_duplicates() {
        let v = parse_manifest(VSCODE);
        let m = matching(&v, &[r"directory\background".into(), "*".into()]);
        assert_eq!(
            m.len(),
            1,
            "même commande (clsid + id) pour deux types : une seule fois"
        );
        assert!(matching(&v, &[".png".into()]).is_empty());
    }

    #[test]
    fn registry_scan_never_fails() {
        // Selon la machine : aucune commande ou plusieurs ; jamais de panique.
        for v in registered() {
            assert!(!v.id.is_empty() && !v.item_type.is_empty());
        }
    }
}
