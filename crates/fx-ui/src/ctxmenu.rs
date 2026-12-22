//! Menu contextuel de l'application (clic droit, touche Menu, Maj+F10).
//!
//! Ce module construit la liste des entrées selon le contexte (logique pure, testée) ; l'affichage
//! est un `PopupWindow` Slint aux couleurs de l'application. Le menu natif de Windows, avec les
//! extensions tierces (« Envoyer vers », « Ouvrir avec »…), reste accessible par « Afficher plus
//! d'options », comme dans l'Explorateur de Windows 11. Les commandes de premier niveau de ces
//! extensions (« Ouvrir avec Code », « Open Git Bash here »…) sont reprises dans le menu ; le
//! sous-menu de 7-Zip, s'il est installé, est un « tiroir » : un clic sur « 7-Zip » remplace le
//! contenu du menu par ses commandes, avec une entrée « Retour ».

use fx_win::icons::IconImage;

/// Action choisie dans le menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Open = 1,
    OpenNewTab,
    Cut,
    Copy,
    Paste,
    Rename,
    Delete,
    CopyPath,
    Pin,
    Unpin,
    Terminal,
    Properties,
    NewFolder,
    NewFile,
    Refresh,
    ToggleView,
    SelectAll,
    /// Annuler la dernière opération sur les fichiers (Ctrl+Z).
    Undo,
    /// Rétablir la dernière opération annulée (Ctrl+R).
    Redo,
    /// Retour du sous-menu d'une extension (7-Zip) au menu principal.
    Back,
    /// Menu natif de Windows (extensions tierces comprises).
    More,
}

impl Action {
    const ALL: [Action; 21] = [
        Action::Open,
        Action::OpenNewTab,
        Action::Cut,
        Action::Copy,
        Action::Paste,
        Action::Rename,
        Action::Delete,
        Action::CopyPath,
        Action::Pin,
        Action::Unpin,
        Action::Terminal,
        Action::Properties,
        Action::NewFolder,
        Action::NewFile,
        Action::Refresh,
        Action::ToggleView,
        Action::SelectAll,
        Action::Undo,
        Action::Redo,
        Action::Back,
        Action::More,
    ];

    pub fn id(self) -> i32 {
        self as i32
    }

    pub fn from_id(id: i32) -> Option<Action> {
        Self::ALL.into_iter().find(|a| a.id() == id)
    }
}

/// Identifiants de l'interface au-delà de cette valeur : entrées d'extensions du Shell
/// (`SHELL_BASE + numéro d'entrée`), les actions de l'application étant en dessous.
pub const SHELL_BASE: i32 = 1000;

/// Entrée d'extension du Shell (« Ouvrir avec Code », « Open Git Bash here »…).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellItem {
    /// Numéro à repasser à `fx_win::shell_entries::invoke`.
    pub index: u32,
    pub label: String,
    pub icon: Option<IconImage>,
    /// Identifiant de la commande (verbe du Shell ou de paquet).
    pub verb: String,
    /// Commandes du sous-menu (7-Zip) : l'entrée ouvre alors ce sous-menu au lieu de s'exécuter.
    pub children: Vec<ShellItem>,
}

/// Ce que le menu doit savoir de la situation.
#[derive(Clone, Debug, Default)]
pub struct Context {
    /// Entrées des extensions du Shell, affichées avant « Propriétés ».
    pub shell: Vec<ShellItem>,
    /// Clic dans le vide (menu du dossier) plutôt que sur des éléments.
    pub background: bool,
    /// Nombre d'éléments sélectionnés.
    pub count: usize,
    /// Un seul élément, et c'est un dossier.
    pub single_dir: bool,
    pub can_paste: bool,
    /// L'élément visé (sélection unique ou dossier affiché) est-il dans les favoris ? `None` si
    /// aucun élément n'est visé (sélection multiple).
    pub pinned: Option<bool>,
    /// Affichage en icônes (sinon en détails).
    pub icons_view: bool,
    /// Numéro de l'entrée d'extension dont le sous-menu est ouvert (7-Zip).
    pub submenu: Option<u32>,
    /// Libellés des opérations qu'on peut annuler et rétablir (« Renommage »…).
    pub undo: Option<String>,
    pub redo: Option<String>,
}

/// Entrée du menu : une action de l'application, une entrée d'extension du Shell, ou (ni l'une ni
/// l'autre) un séparateur.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub action: Option<Action>,
    /// Numéro d'une entrée d'extension du Shell.
    pub shell: Option<u32>,
    pub label: String,
    pub glyph: &'static str,
    /// Image de l'extension (à la place du pictogramme).
    pub icon: Option<IconImage>,
    /// Raccourci clavier affiché à droite.
    pub hint: &'static str,
    pub enabled: bool,
    /// Bouton d'icône de la rangée du haut (sans libellé).
    pub quick: bool,
    /// Ouvre un sous-menu (chevron à droite).
    pub submenu: bool,
    /// Le menu reste affiché après le clic (changement de contenu plutôt qu'une commande).
    pub keep: bool,
}

impl Item {
    fn new(action: Action, label: &str, glyph: &'static str, hint: &'static str) -> Self {
        Self {
            action: Some(action),
            shell: None,
            label: label.to_string(),
            glyph,
            icon: None,
            hint,
            enabled: true,
            quick: false,
            submenu: false,
            keep: false,
        }
    }

    fn quick(action: Action, label: &str, glyph: &'static str, enabled: bool) -> Self {
        Self {
            quick: true,
            enabled,
            ..Self::new(action, label, glyph, "")
        }
    }

    /// Entrée d'une extension du Shell.
    fn from_shell(s: &ShellItem) -> Self {
        Self {
            action: None,
            shell: Some(s.index),
            label: s.label.clone(),
            // Pictogramme « ouvrir » quand l'extension ne fournit pas d'image.
            glyph: "\u{E8E5}",
            icon: s.icon.clone(),
            hint: "",
            enabled: true,
            quick: false,
            submenu: !s.children.is_empty(),
            keep: !s.children.is_empty(),
        }
    }

    fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    fn separator() -> Self {
        Self {
            action: None,
            shell: None,
            label: String::new(),
            glyph: "",
            icon: None,
            hint: "",
            enabled: false,
            quick: false,
            submenu: false,
            keep: false,
        }
    }

    pub fn is_separator(&self) -> bool {
        self.action.is_none() && self.shell.is_none()
    }

    /// Identifiant transmis à l'interface (0 pour un séparateur).
    pub fn id(&self) -> i32 {
        match (self.action, self.shell) {
            (Some(a), _) => a.id(),
            (None, Some(s)) => SHELL_BASE + s as i32,
            (None, None) => 0,
        }
    }
}

// Dimensions (pixels logiques) : miroir de `ctx-popup` dans app.slint.
pub const WIDTH: f32 = 288.0;
const PADDING: f32 = 6.0;
const QUICK_HEIGHT: f32 = 40.0;
const ITEM_HEIGHT: f32 = 32.0;
const SEPARATOR_HEIGHT: f32 = 9.0;

/// Hauteur du menu affiché, pour le placer sans qu'il déborde de la fenêtre.
pub fn height(items: &[Item]) -> f32 {
    let quick = items.iter().any(|i| i.quick);
    let mut h = 2.0 * PADDING;
    if quick {
        // Rangée d'icônes puis filet de séparation.
        h += QUICK_HEIGHT + SEPARATOR_HEIGHT;
    }
    for i in items.iter().filter(|i| !i.quick) {
        h += if i.is_separator() {
            SEPARATOR_HEIGHT
        } else {
            ITEM_HEIGHT
        };
    }
    h
}

/// Position du coin haut-gauche du menu : au curseur, ramené dans la fenêtre (taille en pixels
/// logiques) ; au-dessus du curseur si le menu ne tient pas dessous.
pub fn place(cursor: (f32, f32), menu: (f32, f32), window: (f32, f32)) -> (f32, f32) {
    const MARGIN: f32 = 6.0;
    let clamp = |v: f32, size: f32, limit: f32| {
        let max = (limit - size - MARGIN).max(MARGIN);
        v.clamp(MARGIN, max)
    };
    let x = clamp(cursor.0, menu.0, window.0);
    let y = if cursor.1 + menu.1 + MARGIN > window.1 && cursor.1 - menu.1 >= MARGIN {
        cursor.1 - menu.1
    } else {
        clamp(cursor.1, menu.1, window.1)
    };
    (x, y)
}

/// Position du coin haut-gauche d'un menu qui doit rester à `corner` : ramené dans la fenêtre s'il
/// déborde (sous-menu qui s'ouvre au même endroit que le menu principal).
pub fn place_at(corner: (f32, f32), menu: (f32, f32), window: (f32, f32)) -> (f32, f32) {
    const MARGIN: f32 = 6.0;
    let clamp = |v: f32, size: f32, limit: f32| v.clamp(MARGIN, (limit - size - MARGIN).max(MARGIN));
    (
        clamp(corner.0, menu.0, window.0),
        clamp(corner.1, menu.1, window.1),
    )
}

/// Construit le menu. Les entrées « rapides » viennent en premier ; les séparateurs ne sont jamais
/// en tête, en queue ni doublés.
pub fn build(c: &Context) -> Vec<Item> {
    use Action::*;
    // Sous-menu ouvert : « Retour », puis ses commandes.
    if let Some(group) = c.submenu.and_then(|i| c.shell.iter().find(|s| s.index == i)) {
        let mut back = Item::new(Back, "Retour", "\u{E72B}", "");
        back.keep = true;
        let mut out = vec![back, Item::separator()];
        out.extend(group.children.iter().map(Item::from_shell));
        return out;
    }
    let mut out: Vec<Item> = Vec::new();
    if c.background {
        out.push(Item::new(NewFolder, "Nouveau dossier", "\u{E8F4}", "Ctrl+Maj+N"));
        out.push(Item::new(NewFile, "Nouveau fichier", "\u{E7C3}", ""));
        out.push(Item::separator());
        out.push(Item::new(Paste, "Coller", "\u{E77F}", "Ctrl+V").enabled(c.can_paste));
        if let Some(what) = &c.undo {
            out.push(Item::new(
                Undo,
                &format!("Annuler : {what}"),
                "\u{E7A7}",
                "Ctrl+Z",
            ));
        }
        if let Some(what) = &c.redo {
            out.push(Item::new(
                Redo,
                &format!("Rétablir : {what}"),
                "\u{E7A6}",
                "Ctrl+R",
            ));
        }
        out.push(Item::new(SelectAll, "Tout sélectionner", "\u{E8B3}", "Ctrl+A"));
        out.push(Item::new(Refresh, "Actualiser", "\u{E72C}", "F5"));
        out.push(Item::new(
            ToggleView,
            if c.icons_view {
                "Affichage en détails"
            } else {
                "Affichage en icônes"
            },
            "\u{E8A9}",
            "Ctrl+Maj+V",
        ));
        out.push(Item::separator());
        // Windows Terminal fournit sa propre commande (avec ses profils) : on ne la double pas.
        if !c
            .shell
            .iter()
            .any(|s| s.verb.eq_ignore_ascii_case("OpenTerminalHere"))
        {
            out.push(Item::new(
                Terminal,
                "Ouvrir dans le terminal",
                "\u{E756}",
                "Ctrl+Maj+`",
            ));
        }
        out.push(Item::new(
            CopyPath,
            "Copier le chemin d'accès",
            "\u{E71B}",
            "Ctrl+Maj+C",
        ));
    } else {
        let one = c.count == 1;
        out.push(Item::quick(Cut, "Couper", "\u{E8C6}", true));
        out.push(Item::quick(Copy, "Copier", "\u{E8C8}", true));
        out.push(Item::quick(Rename, "Renommer", "\u{E8AC}", one));
        out.push(Item::quick(Delete, "Supprimer", "\u{E74D}", true));
        out.push(Item::new(Open, "Ouvrir", "\u{E8E5}", "Entrée"));
        if c.single_dir {
            out.push(Item::new(
                OpenNewTab,
                "Ouvrir dans un nouvel onglet",
                "\u{E8A7}",
                "",
            ));
        }
        out.push(Item::separator());
        out.push(Item::new(
            CopyPath,
            "Copier le chemin d'accès",
            "\u{E71B}",
            "Ctrl+Maj+C",
        ));
    }
    match c.pinned {
        Some(false) => out.push(Item::new(Pin, "Ajouter aux favoris", "\u{E734}", "Ctrl+D")),
        Some(true) => out.push(Item::new(Unpin, "Retirer des favoris", "\u{E77A}", "")),
        None => {}
    }
    // Extensions du Shell (« Ouvrir avec Code »…), comme dans le menu de Windows 11.
    if !c.shell.is_empty() {
        out.push(Item::separator());
        out.extend(c.shell.iter().map(Item::from_shell));
    }
    out.push(Item::separator());
    out.push(Item::new(Properties, "Propriétés", "\u{E946}", "Alt+Entrée"));
    out.push(Item::new(More, "Afficher plus d'options", "\u{E712}", "Maj+F10"));
    tidy(out)
}

/// Entrée active après une flèche (`delta` : 1 bas, -1 haut), en sautant les filets et les
/// entrées grisées, avec retour à l'autre bout. `selectable[i]` : l'entrée `i` peut être choisie.
/// `hot` : entrée active actuelle (-1 : aucune). Renvoie -1 si rien n'est sélectionnable.
pub fn next_hot(selectable: &[bool], hot: i32, delta: i32) -> i32 {
    let n = selectable.len() as i32;
    if n == 0 || !selectable.iter().any(|&s| s) {
        return -1;
    }
    let step = if delta < 0 { -1 } else { 1 };
    // Sans entrée active, on part avant la première (bas) ou après la dernière (haut).
    let mut i = if (0..n).contains(&hot) {
        hot
    } else if step > 0 {
        -1
    } else {
        n
    };
    loop {
        i = (i + step).rem_euclid(n);
        if selectable[i as usize] {
            return i;
        }
    }
}

/// Retire les séparateurs en tête, en queue et les doublons.
fn tidy(items: Vec<Item>) -> Vec<Item> {
    let mut out: Vec<Item> = Vec::with_capacity(items.len());
    for i in items {
        let after_separator_or_start = out.iter().rev().find(|p| !p.quick).is_none_or(Item::is_separator);
        if i.is_separator() && after_separator_or_start {
            continue;
        }
        out.push(i);
    }
    while out.last().is_some_and(Item::is_separator) {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn actions(items: &[Item]) -> Vec<Action> {
        items.iter().filter_map(|i| i.action).collect()
    }

    #[test]
    fn ids_round_trip_and_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for a in Action::ALL {
            assert_eq!(Action::from_id(a.id()), Some(a));
            assert!(seen.insert(a.id()), "{a:?}");
        }
        assert_eq!(Action::from_id(0), None);
        assert_eq!(Action::from_id(999), None);
    }

    #[test]
    fn single_folder_menu() {
        let m = build(&Context {
            count: 1,
            single_dir: true,
            pinned: Some(false),
            ..Default::default()
        });
        let a = actions(&m);
        for want in [
            Action::Cut,
            Action::Copy,
            Action::Rename,
            Action::Delete,
            Action::Open,
            Action::OpenNewTab,
            Action::Pin,
            Action::Properties,
            Action::More,
        ] {
            assert!(a.contains(&want), "{want:?} manquant");
        }
        assert!(!a.contains(&Action::Unpin) && !a.contains(&Action::Paste));
        // Les quatre boutons d'icône sont en tête, renommage possible (un seul élément).
        assert!(m[..4].iter().all(|i| i.quick));
        assert!(
            m.iter()
                .find(|i| i.action == Some(Action::Rename))
                .is_some_and(|i| i.enabled)
        );
        // « Plus d'options » est toujours la dernière entrée.
        assert_eq!(m.last().and_then(|i| i.action), Some(Action::More));
    }

    #[test]
    fn multi_selection_cannot_rename_or_pin() {
        let m = build(&Context {
            count: 3,
            pinned: None,
            ..Default::default()
        });
        assert!(
            m.iter()
                .find(|i| i.action == Some(Action::Rename))
                .is_some_and(|i| !i.enabled)
        );
        let a = actions(&m);
        assert!(!a.contains(&Action::Pin) && !a.contains(&Action::Unpin));
        assert!(!a.contains(&Action::OpenNewTab));
    }

    #[test]
    fn background_menu_depends_on_clipboard_and_view() {
        let base = Context {
            background: true,
            pinned: Some(true),
            ..Default::default()
        };
        let m = build(&base);
        assert!(
            m.iter()
                .find(|i| i.action == Some(Action::Paste))
                .is_some_and(|i| !i.enabled)
        );
        assert!(actions(&m).contains(&Action::Unpin));
        assert!(!m.iter().any(|i| i.quick), "pas de rangée d'icônes sur le fond");
        assert!(!actions(&m).contains(&Action::Undo) && !actions(&m).contains(&Action::Redo));
        let m = build(&Context {
            undo: Some("Renommage".into()),
            ..base.clone()
        });
        let undo = m.iter().find(|i| i.action == Some(Action::Undo));
        assert!(undo.is_some_and(|i| i.label == "Annuler : Renommage" && i.hint == "Ctrl+Z"));
        assert!(!actions(&m).contains(&Action::Redo));
        let m = build(&Context {
            can_paste: true,
            icons_view: true,
            ..base
        });
        assert!(
            m.iter()
                .find(|i| i.action == Some(Action::Paste))
                .is_some_and(|i| i.enabled)
        );
        let view = m.iter().find(|i| i.action == Some(Action::ToggleView));
        assert_eq!(view.map(|i| i.label.as_str()), Some("Affichage en détails"));
    }

    fn shell(index: u32, label: &str, verb: &str) -> ShellItem {
        ShellItem {
            index,
            label: label.into(),
            icon: None,
            verb: verb.into(),
            children: Vec::new(),
        }
    }

    fn sevenzip() -> ShellItem {
        ShellItem {
            children: vec![
                shell(5, "Extraire Ici", "x"),
                shell(6, "Ajouter à \"a.zip\"", "z"),
            ],
            ..shell(4, "7-Zip", "7zip")
        }
    }

    #[test]
    fn sevenzip_is_a_drawer_that_stays_open_and_comes_back() {
        let base = Context {
            count: 1,
            shell: vec![shell(0, "Ouvrir avec Code", "OpenWithCode"), sevenzip()],
            ..Default::default()
        };
        // Menu principal : une seule entrée « 7-Zip », avec chevron, qui garde le menu ouvert.
        let m = build(&base);
        let z = m.iter().find(|i| i.label == "7-Zip").expect("entrée 7-Zip");
        assert!(z.submenu && z.keep && z.shell == Some(4));
        assert!(
            m.iter()
                .find(|i| i.label == "Ouvrir avec Code")
                .is_some_and(|i| !i.submenu && !i.keep)
        );
        assert!(
            !m.iter().any(|i| i.label == "Extraire Ici"),
            "les commandes sont dans le tiroir"
        );
        // Tiroir ouvert : « Retour » (qui garde le menu ouvert), un filet, puis les commandes.
        let m = build(&Context {
            submenu: Some(4),
            ..base.clone()
        });
        let labels: Vec<&str> = m.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["Retour", "", "Extraire Ici", "Ajouter à \"a.zip\""]);
        assert_eq!(m[0].action, Some(Action::Back));
        assert!(m[0].keep && !m[0].submenu);
        assert!(m[2..].iter().all(|i| !i.keep && i.shell.is_some()));
        // Un tiroir inconnu (menu rebâti sans lui) retombe sur le menu principal.
        let m = build(&Context {
            submenu: Some(99),
            ..base
        });
        assert!(m.iter().any(|i| i.action == Some(Action::Open)));
    }

    #[test]
    fn shell_entries_sit_between_our_commands_and_properties() {
        let m = build(&Context {
            count: 1,
            single_dir: true,
            pinned: Some(false),
            shell: vec![
                shell(0, "Ouvrir avec Code", "OpenWithCode"),
                shell(3, "Open Git Bash here", "git_shell"),
            ],
            ..Default::default()
        });
        let pos = |label: &str| m.iter().position(|i| i.label == label);
        let (code, git, props, more, pin) = (
            pos("Ouvrir avec Code"),
            pos("Open Git Bash here"),
            pos("Propriétés"),
            pos("Afficher plus d'options"),
            pos("Ajouter aux favoris"),
        );
        assert!(
            pin < code && code < git && git < props && props < more,
            "{pin:?} {code:?} {git:?} {props:?}"
        );
        // Identifiants : au-delà de ceux des actions, et propres à chaque entrée.
        let ids: Vec<i32> = m.iter().filter(|i| i.shell.is_some()).map(Item::id).collect();
        assert_eq!(ids, [SHELL_BASE, SHELL_BASE + 3]);
        assert!(m.iter().filter_map(|i| i.action).all(|a| a.id() < SHELL_BASE));
        assert!(m.iter().filter(|i| i.is_separator()).all(|i| i.id() == 0));
        // Un séparateur seulement avant le groupe d'extensions : jamais deux de suite.
        assert!(
            m.windows(2)
                .all(|w| !(w[0].is_separator() && w[1].is_separator()))
        );
    }

    #[test]
    fn terminal_is_not_duplicated_when_an_extension_provides_it() {
        let base = Context {
            background: true,
            ..Default::default()
        };
        let ours = |m: &[Item]| m.iter().any(|i| i.action == Some(Action::Terminal));
        assert!(ours(&build(&base)));
        let with_ext = Context {
            shell: vec![shell(2, "Ouvrir dans le Terminal", "OpenTerminalHere")],
            ..base
        };
        let m = build(&with_ext);
        assert!(!ours(&m));
        assert!(m.iter().any(|i| i.label == "Ouvrir dans le Terminal"));
    }

    #[test]
    fn separators_are_never_leading_trailing_or_doubled() {
        for c in [
            Context::default(),
            Context {
                background: true,
                ..Default::default()
            },
            Context {
                count: 1,
                single_dir: true,
                pinned: Some(true),
                ..Default::default()
            },
        ] {
            let m = build(&c);
            let flow: Vec<&Item> = m.iter().filter(|i| !i.quick).collect();
            assert!(!flow.first().is_some_and(|i| i.is_separator()));
            assert!(!flow.last().is_some_and(|i| i.is_separator()));
            assert!(
                flow.windows(2)
                    .all(|w| !(w[0].is_separator() && w[1].is_separator()))
            );
        }
    }

    #[test]
    fn height_counts_rows_and_separators() {
        let m = build(&Context {
            background: true,
            ..Default::default()
        });
        let rows = m.iter().filter(|i| !i.is_separator()).count() as f32;
        let seps = m.iter().filter(|i| i.is_separator()).count() as f32;
        assert_eq!(height(&m), 12.0 + rows * 32.0 + seps * 9.0);
        // Avec la rangée d'icônes : sa hauteur et son filet en plus.
        let sel = build(&Context {
            count: 1,
            ..Default::default()
        });
        let rows = sel.iter().filter(|i| !i.is_separator() && !i.quick).count() as f32;
        let seps = sel.iter().filter(|i| i.is_separator()).count() as f32;
        assert_eq!(height(&sel), 12.0 + 40.0 + 9.0 + rows * 32.0 + seps * 9.0);
    }

    #[test]
    fn arrow_keys_skip_separators_and_disabled_entries_and_wrap() {
        // 0 icône, 1 filet, 2 grisée, 3 entrée, 4 entrée.
        let s = [true, false, false, true, true];
        assert_eq!(next_hot(&s, -1, 1), 0, "bas sans active : la première");
        assert_eq!(next_hot(&s, -1, -1), 4, "haut sans active : la dernière");
        assert_eq!(next_hot(&s, 0, 1), 3, "saute le filet et la grisée");
        assert_eq!(next_hot(&s, 3, -1), 0);
        assert_eq!(next_hot(&s, 4, 1), 0, "retour au début");
        assert_eq!(next_hot(&s, 0, -1), 4, "retour à la fin");
        assert_eq!(next_hot(&[false, false], 0, 1), -1);
        assert_eq!(next_hot(&[], -1, 1), -1);
        assert_eq!(next_hot(&[true], 0, 1), 0);
    }

    #[test]
    fn drawer_keeps_the_corner_of_the_main_menu_unless_it_overflows() {
        let win = (1200.0, 800.0);
        assert_eq!(place_at((500.0, 250.0), (288.0, 250.0), win), (500.0, 250.0));
        // Plus haut que l'espace restant sous le coin : remonté.
        assert_eq!(
            place_at((500.0, 700.0), (288.0, 250.0), win),
            (500.0, 800.0 - 250.0 - 6.0)
        );
        assert_eq!(
            place_at((1190.0, 10.0), (288.0, 250.0), win).0,
            1200.0 - 288.0 - 6.0
        );
    }

    #[test]
    fn placement_stays_inside_the_window() {
        let menu = (264.0, 300.0);
        let win = (1200.0, 800.0);
        // Cas courant : au curseur.
        assert_eq!(place((100.0, 100.0), menu, win), (100.0, 100.0));
        // Bord droit : décalé vers la gauche.
        assert_eq!(place((1190.0, 100.0), menu, win).0, 1200.0 - 264.0 - 6.0);
        // Bas de la fenêtre : le menu s'ouvre vers le haut, à partir du curseur.
        assert_eq!(place((100.0, 700.0), menu, win), (100.0, 400.0));
        // Fenêtre trop basse pour le menu : calé en haut, jamais hors écran.
        let (_, y) = place((50.0, 150.0), (264.0, 500.0), (800.0, 400.0));
        assert_eq!(y, 6.0);
    }
}
