//! Adaptateur `slint::Model` : ne fabrique une ligne affichable que lorsque Slint la demande
//! (lignes visibles), et détient la vue courante, la sélection et le cache d'icônes.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;

use fx_core::Folder;
use fx_core::dategroup::{Civil, DateGroup, classify};
use fx_core::format::{human_size, size_kb};
use fx_core::selection::Selection;
use slint::{
    Image, Model, ModelNotify, ModelRc, ModelTracker, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel,
};

use crate::icons::{Delivered, IconKey, IconLoader, Request, grid_icon_key, icon_key};
use crate::{GridLine, Row};

/// Au-delà de ce nombre de lignes modifiées, on réinitialise le modèle plutôt que de notifier
/// ligne par ligne.
const RESET_THRESHOLD: usize = 4000;
/// Nombre maximal d'icônes d'éléments gardées en mémoire.
const MAX_ITEM_ICONS: usize = 2000;
/// Nombre maximal de vignettes gardées en mémoire (les plus anciennes sont libérées) :
/// ~80 Kio chacune à 144 px, soit au plus ~16 Mo.
const MAX_THUMBS: usize = 200;
/// Lignes de grille gardées (et tenues à jour). La moitié doit dépasser le nombre de lignes
/// visibles (≤ 16 lignes de 140 px sur un écran 4K).
const GRID_CACHE_LINES: usize = 64;
/// Taille des icônes de la vue icônes, en multiple de celle de la vue détails (16 → 96 px).
const GRID_ICON_FACTOR: u32 = 6;

#[derive(Default)]
struct View {
    folder: Option<Arc<Folder>>,
    /// Indices d'entrées dans l'ordre affiché (trié et filtré).
    visible: Vec<u32>,
    /// Ligne de chaque entrée (`u32::MAX` si masquée par le filtre).
    row_of: Vec<u32>,
    selection: Selection,
    /// En-têtes de groupe (vue détails regroupée par date) : pour chacun, la ligne de `visible`
    /// qu'il précède et son titre, par ordre croissant de ligne.
    heads: Vec<(u32, &'static str)>,
}

/// En-têtes de groupe de `visible` (dans l'ordre affiché) : un en-tête à chaque changement de
/// groupe de date de modification. Vide si `today` est inconnu.
fn date_heads(folder: &Folder, visible: &[u32], today: Option<Civil>) -> Vec<(u32, &'static str)> {
    let Some(today) = today else { return Vec::new() };
    let mut heads: Vec<(u32, &'static str)> = Vec::new();
    let mut last: Option<DateGroup> = None;
    for (row, &e) in visible.iter().enumerate() {
        let Some(entry) = folder.entry(e) else { continue };
        let group = match fx_win::locale::local_date(entry.modified) {
            Some((year, month, day)) => classify(Civil { year, month, day }, today),
            None => DateGroup::Older,
        };
        if last != Some(group) {
            heads.push((row as u32, group.label()));
            last = Some(group);
        }
    }
    heads
}

/// Ligne affichée de la ligne `row` de la vue : chaque en-tête situé à `row` ou avant s'intercale.
fn to_display(heads: &[(u32, &'static str)], row: usize) -> usize {
    row + heads.partition_point(|&(r, _)| r as usize <= row)
}

/// Ligne de la vue (`len` lignes) affichée à la ligne `display` ; `None` pour un en-tête ou au-delà.
fn to_visible(heads: &[(u32, &'static str)], len: usize, display: usize) -> Option<usize> {
    // Nombre d'en-têtes situés à la ligne affichée `display` ou avant (l'en-tête n° i est
    // affiché à la ligne `r + i` : les `r` éléments qui le précèdent et les `i` en-têtes).
    let k = heads
        .iter()
        .enumerate()
        .take_while(|&(i, &(r, _))| r as usize + i <= display)
        .count();
    if k > 0 && heads[k - 1].0 as usize + (k - 1) == display {
        return None;
    }
    let row = display - k;
    (row < len).then_some(row)
}

fn today() -> Option<Civil> {
    fx_win::locale::local_today().map(|(year, month, day)| Civil { year, month, day })
}

#[derive(Default)]
struct IconCache {
    images: HashMap<IconKey, Option<Image>>,
    pending: HashSet<IconKey>,
    /// Lignes affichées sans icône, par icône attendue : une livraison ne rafraîchit que les
    /// lignes qui attendaient cette icône.
    waiting: HashMap<IconKey, Vec<usize>>,
    item_count: usize,
    /// Vignettes en cache, de la plus ancienne à la plus récente.
    thumbs: VecDeque<IconKey>,
}

pub struct FolderModel {
    view: RefCell<View>,
    notify: ModelNotify,
    icons: RefCell<IconCache>,
    loader: std::sync::Arc<IconLoader>,
    /// Tailles de dossiers calculées à la demande, par nom : (octets, terminé).
    dir_sizes: RefCell<HashMap<Vec<u16>, (u64, bool)>>,
    icon_px: Cell<u32>,
    /// Vue icônes (grille) plutôt que détails.
    grid: Cell<bool>,
    /// Regroupement par date de modification (détails seulement) : des lignes d'en-tête
    /// s'intercalent entre les éléments.
    grouping: Cell<bool>,
    /// Colonnes de la grille (largeur du volet / largeur d'une tuile).
    cols: Cell<usize>,
    /// Notifications du modèle de lignes de grille ([`GridModel`]).
    grid_notify: ModelNotify,
    /// Lignes de grille fabriquées (modèle des tuiles de chaque ligne). Un changement
    /// d'élément (icône, sélection) met à jour la tuile en place : la ligne n'est pas
    /// refabriquée, ses tuiles ne sont pas réinstanciées.
    grid_cache: RefCell<HashMap<usize, Rc<VecModel<Row>>>>,
    /// Lignes de grille visibles `[début, fin)`, relevées à chaque image.
    visible_lines: Cell<(usize, usize)>,
    /// Noms des éléments créés à l'instant (mis en évidence par `Row::fresh`).
    fresh: RefCell<HashSet<Vec<u16>>>,
    /// Éléments de lignes en cache mais hors de l'écran, mis à jour sans demander leur icône :
    /// elle sera demandée quand ils deviendront visibles.
    deferred: RefCell<HashSet<usize>>,
}

impl FolderModel {
    pub fn new(loader: std::sync::Arc<IconLoader>) -> Self {
        Self {
            view: RefCell::default(),
            notify: ModelNotify::default(),
            icons: RefCell::default(),
            loader,
            icon_px: Cell::new(16),
            dir_sizes: RefCell::default(),
            grid: Cell::new(false),
            grouping: Cell::new(false),
            cols: Cell::new(1),
            grid_notify: ModelNotify::default(),
            grid_cache: RefCell::default(),
            visible_lines: Cell::new((0, 0)),
            deferred: RefCell::default(),
            fresh: RefCell::default(),
        }
    }

    fn row_changed(&self, row: usize) {
        self.notify.row_changed(self.display_row(row));
        if self.grid.get() {
            let cols = self.cols.get().max(1);
            let line = row / cols;
            let items = self.grid_cache.borrow().get(&line).cloned();
            // Ligne non fabriquée : rien d'affiché à mettre à jour.
            let Some(items) = items else { return };
            let (first, end) = self.visible_lines.get();
            let visible = (first..end).contains(&line);
            if let Some(data) = self.make_row(row, visible) {
                items.set_row_data(row % cols, data);
            }
        }
    }

    /// Lignes de grille affichées (appelé à chaque image) : les éléments différés qui
    /// deviennent visibles reçoivent leur icône.
    pub fn set_visible_lines(&self, first: usize, end: usize) {
        if self.visible_lines.replace((first, end)) == (first, end) || !self.grid.get() {
            return;
        }
        let cols = self.columns();
        let now: Vec<usize> = {
            let mut d = self.deferred.borrow_mut();
            let rows: Vec<usize> = d
                .iter()
                .copied()
                .filter(|r| (first..end).contains(&(r / cols)))
                .collect();
            for r in &rows {
                d.remove(r);
            }
            rows
        };
        for r in now {
            self.row_changed(r);
        }
    }

    fn reset(&self) {
        self.deferred.borrow_mut().clear();
        self.grid_cache.borrow_mut().clear();
        self.notify.reset();
        self.grid_notify.reset();
    }

    /// Met en évidence les éléments `names` (ou retire la mise en évidence si `on` est faux).
    pub fn set_fresh(&self, names: &[Vec<u16>], on: bool) {
        {
            let mut set = self.fresh.borrow_mut();
            for n in names {
                if on {
                    set.insert(n.clone());
                } else {
                    set.remove(n);
                }
            }
        }
        let rows: Vec<usize> = {
            let v = self.view.borrow();
            let Some(folder) = v.folder.as_ref() else { return };
            names
                .iter()
                .filter_map(|n| folder.find(n))
                .filter_map(|e| v.row_of.get(e as usize).copied())
                .filter(|&r| r != u32::MAX)
                .map(|r| r as usize)
                .collect()
        };
        for r in rows {
            self.row_changed(r);
        }
    }

    pub fn is_grid(&self) -> bool {
        self.grid.get()
    }

    /// Passe en vue icônes ou détails (les icônes changent de taille).
    pub fn set_grid(&self, grid: bool) {
        if grid != self.grid.get() {
            self.grid.set(grid);
            *self.icons.borrow_mut() = IconCache::default();
            self.rebuild_heads();
            self.reset();
        }
    }

    /// Active ou non le regroupement par date (en-têtes entre les éléments, vue détails). Prend
    /// effet à la prochaine vue affichée.
    pub fn set_grouping(&self, on: bool) {
        self.grouping.set(on);
    }

    fn rebuild_heads(&self) {
        let mut v = self.view.borrow_mut();
        v.heads = match (&v.folder, self.grouping.get() && !self.grid.get()) {
            (Some(f), true) => date_heads(f, &v.visible, today()),
            _ => Vec::new(),
        };
    }

    /// Ligne affichée (liste de l'interface, en-têtes compris) de la ligne `row` de `visible`.
    pub fn display_row(&self, row: usize) -> usize {
        to_display(&self.view.borrow().heads, row)
    }

    /// Ligne de `visible` affichée à la ligne `display` de l'interface ; `None` pour un en-tête
    /// de groupe ou une ligne hors liste.
    pub fn visible_row(&self, display: usize) -> Option<usize> {
        let v = self.view.borrow();
        to_visible(&v.heads, v.visible.len(), display)
    }

    /// Plage de lignes affichées `[a, b]` -> lignes de `visible` qu'elle recouvre (`None` si elle
    /// ne recouvre que des en-têtes).
    pub fn visible_range(&self, a: usize, b: usize) -> Option<(usize, usize)> {
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        let first = (lo..=hi).find_map(|d| self.visible_row(d))?;
        let last = (lo..=hi).rev().find_map(|d| self.visible_row(d))?;
        Some((first, last))
    }

    pub fn columns(&self) -> usize {
        self.cols.get().max(1)
    }

    /// Nombre de colonnes de la grille (suivant la largeur du volet).
    pub fn set_columns(&self, cols: usize) {
        let cols = cols.max(1);
        if cols != self.cols.get() {
            self.cols.set(cols);
            self.icons.borrow_mut().waiting.clear();
            self.deferred.borrow_mut().clear();
            self.grid_cache.borrow_mut().clear();
            self.grid_notify.reset();
        }
    }

    /// Changement de dossier : les demandes d'icônes déjà en file ne servent plus. Une ligne
    /// encore affichée ailleurs refera la sienne.
    pub fn forget_requests(&self) {
        self.loader.next_generation();
    }

    /// Taille des icônes demandées, en pixels physiques.
    fn px(&self) -> u32 {
        if self.grid.get() {
            self.icon_px.get() * GRID_ICON_FACTOR
        } else {
            self.icon_px.get()
        }
    }

    /// Taille des icônes en pixels physiques (16 px logiques × échelle).
    pub fn set_icon_px(&self, px: u32) {
        if px != self.icon_px.get() {
            self.icon_px.set(px);
            *self.icons.borrow_mut() = IconCache::default();
        }
    }

    /// Nouvelle vue complète (nouveau dossier, nouveau tri ou filtre, mise à jour).
    pub fn set_view(&self, folder: Option<Arc<Folder>>, visible: Vec<u32>, selection: Selection) {
        {
            let mut v = self.view.borrow_mut();
            let len = folder.as_ref().map_or(0, |f| f.len());
            let mut row_of = vec![u32::MAX; len];
            for (r, &e) in visible.iter().enumerate() {
                if let Some(slot) = row_of.get_mut(e as usize) {
                    *slot = r as u32;
                }
            }
            *v = View {
                folder,
                visible,
                row_of,
                selection,
                heads: Vec::new(),
            };
        }
        self.rebuild_heads();
        self.icons.borrow_mut().waiting.clear();
        self.reset();
    }

    /// Change seulement l'ordre affiché (tri, filtre), en gardant dossier et sélection.
    pub fn set_visible(&self, visible: Vec<u32>) {
        let (folder, selection) = {
            let v = self.view.borrow();
            (v.folder.clone(), v.selection.clone())
        };
        self.set_view(folder, visible, selection);
    }

    pub fn clear(&self) {
        self.set_view(None, Vec::new(), Selection::default());
    }

    pub fn folder(&self) -> Option<Arc<Folder>> {
        self.view.borrow().folder.clone()
    }

    pub fn visible(&self) -> Vec<u32> {
        self.view.borrow().visible.clone()
    }

    pub fn entry_at(&self, row: usize) -> Option<u32> {
        self.view.borrow().visible.get(row).copied()
    }

    pub fn row_of(&self, entry: u32) -> Option<usize> {
        let r = *self.view.borrow().row_of.get(entry as usize)?;
        (r != u32::MAX).then_some(r as usize)
    }

    pub fn len(&self) -> usize {
        self.view.borrow().visible.len()
    }

    pub fn selection(&self) -> Selection {
        self.view.borrow().selection.clone()
    }

    /// Entrées sélectionnées, dans l'ordre d'affichage.
    pub fn selected(&self) -> Vec<u32> {
        let v = self.view.borrow();
        v.selection.selected_in(&v.visible)
    }

    /// Modifie la sélection et notifie seulement les lignes qui changent d'apparence.
    pub fn update_selection<R>(&self, f: impl FnOnce(&mut Selection, &[u32]) -> R) -> R {
        let (result, changed_rows) = {
            let mut v = self.view.borrow_mut();
            let before = v.selection.clone();
            let View {
                selection,
                visible,
                row_of,
                ..
            } = &mut *v;
            let result = f(selection, visible);
            let mut changed: Vec<u32> = before.entries();
            changed.extend(selection.entries());
            changed.extend(before.focus());
            changed.extend(selection.focus());
            changed.sort_unstable();
            changed.dedup();
            let rows: Vec<usize> = changed
                .into_iter()
                .filter(|&e| {
                    before.is_selected(e) != selection.is_selected(e)
                        || Some(e) == before.focus()
                        || Some(e) == selection.focus()
                })
                .filter_map(|e| row_of.get(e as usize).copied())
                .filter(|&r| r != u32::MAX)
                .map(|r| r as usize)
                .collect();
            (result, rows)
        };
        if changed_rows.len() > RESET_THRESHOLD {
            self.reset();
        } else {
            for r in changed_rows {
                self.row_changed(r);
            }
        }
        result
    }

    /// Taille calculée d'un dossier (affichée dans la colonne Taille).
    pub fn set_dir_size(&self, name: &[u16], bytes: u64, done: bool) {
        self.dir_sizes.borrow_mut().insert(name.to_vec(), (bytes, done));
        let row = {
            let v = self.view.borrow();
            v.folder
                .as_ref()
                .and_then(|f| f.find(name))
                .and_then(|e| v.row_of.get(e as usize).copied())
        };
        if let Some(r) = row.filter(|&r| r != u32::MAX) {
            self.row_changed(r as usize);
        }
    }

    /// Taille calculée du dossier `name` (0 tant qu'elle n'est pas connue).
    pub fn dir_size(&self, name: &[u16]) -> u64 {
        self.dir_sizes.borrow().get(name).map_or(0, |&(bytes, _)| bytes)
    }

    pub fn clear_dir_sizes(&self) {
        self.dir_sizes.borrow_mut().clear();
    }

    /// Icônes chargées : mise en cache et rafraîchissement des lignes qui les attendaient.
    pub fn on_icons(&self, delivered: &Delivered) {
        let rows = {
            let mut c = self.icons.borrow_mut();
            let mut rows: Vec<usize> = Vec::new();
            for (key, result) in delivered {
                if !c.pending.remove(key) {
                    continue; // demandée par un autre volet
                }
                rows.extend(c.waiting.remove(key).unwrap_or_default());
                // Requête abandonnée : rien en cache, elle sera refaite si la ligne revient.
                let Some(img) = result else { continue };
                match key {
                    IconKey::Item(..) => c.item_count += 1,
                    IconKey::Thumb(..) if img.is_some() => c.thumbs.push_back(key.clone()),
                    _ => {}
                }
                let image = img.as_ref().map(|i| {
                    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&i.rgba, i.width, i.height);
                    Image::from_rgba8(buf)
                });
                c.images.insert(key.clone(), image);
            }
            if c.item_count > MAX_ITEM_ICONS {
                c.images.retain(|k, _| !matches!(k, IconKey::Item(..)));
                c.item_count = 0;
            }
            while c.thumbs.len() > MAX_THUMBS {
                if let Some(old) = c.thumbs.pop_front() {
                    c.images.remove(&old);
                }
            }
            rows
        };
        let len = self.len();
        for r in rows.into_iter().collect::<HashSet<_>>() {
            if r < len {
                self.row_changed(r);
            }
        }
    }

    /// Icône de l'élément `row` ; si elle n'est pas en cache, `request` : la demander, sinon
    /// noter l'élément comme différé.
    fn icon_for(&self, folder: &Folder, entry: u32, row: usize, request: bool) -> Option<Image> {
        let px = self.px();
        let (mut key, mut sample) = if self.grid.get() {
            grid_icon_key(folder, entry, px)?
        } else {
            icon_key(folder, entry, px)?
        };
        let mut c = self.icons.borrow_mut();
        if let Some(img) = c.images.get(&key) {
            if img.is_some() || !matches!(key, IconKey::Thumb(..)) {
                return img.clone();
            }
            // Pas de vignette pour ce fichier : icône du type.
            (key, sample) = icon_key(folder, entry, px)?;
            if let Some(img) = c.images.get(&key) {
                return img.clone();
            }
        }
        if !request {
            drop(c);
            self.deferred.borrow_mut().insert(row);
            return None;
        }
        if !c.pending.contains(&key) {
            c.pending.insert(key.clone());
            self.loader.request(Request {
                key: key.clone(),
                sample_name: sample,
                size: px,
                generation: self.loader.generation(),
            });
        }
        c.waiting.entry(key).or_default().push(row);
        None
    }
}

impl Model for FolderModel {
    type Data = Row;

    fn row_count(&self) -> usize {
        let v = self.view.borrow();
        v.visible.len() + v.heads.len()
    }

    fn row_data(&self, display: usize) -> Option<Row> {
        if let Some(title) = self.header_at(display) {
            return Some(Row {
                name: title.into(),
                header: true,
                ..Default::default()
            });
        }
        self.make_row(self.visible_row(display)?, true)
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

impl FolderModel {
    /// Titre de l'en-tête de groupe affiché à la ligne `display`, s'il y en a un.
    fn header_at(&self, display: usize) -> Option<&'static str> {
        let v = self.view.borrow();
        v.heads
            .iter()
            .enumerate()
            .find(|&(i, &(r, _))| r as usize + i == display)
            .map(|(_, &(_, title))| title)
    }

    /// Données affichables de la ligne `row` ; `request` : demander l'icône si elle manque.
    fn make_row(&self, row: usize, request: bool) -> Option<Row> {
        let (folder, index, selected, focused) = {
            let v = self.view.borrow();
            let folder = v.folder.clone()?;
            let index = *v.visible.get(row)?;
            (
                folder,
                index,
                v.selection.is_selected(index),
                v.selection.focus() == Some(index),
            )
        };
        let e = *folder.entry(index)?;
        let icon = self.icon_for(&folder, index, row, request);
        Some(Row {
            name: folder.display_name(index).into(),
            modified: fx_win::locale::format_filetime(e.modified)
                .map(SharedString::from)
                .unwrap_or_default(),
            kind: folder.type_label(&e).into(),
            size: if e.is_dir() {
                match self.dir_sizes.borrow().get(folder.name(index)) {
                    Some(&(bytes, true)) => human_size(bytes).into(),
                    Some(&(bytes, false)) => format!("… {}", human_size(bytes)).into(),
                    None => SharedString::new(),
                }
            } else {
                size_kb(e.size).into()
            },
            is_dir: e.is_dir(),
            dimmed: e.is_hidden(),
            cloud: match e.cloud_state() {
                fx_core::folder::CloudState::None => 0,
                fx_core::folder::CloudState::OnlineOnly => 1,
                fx_core::folder::CloudState::Local => 2,
                fx_core::folder::CloudState::Pinned => 3,
            },
            selected,
            focused,
            has_icon: icon.is_some(),
            icon: icon.unwrap_or_default(),
            fresh: self.fresh.borrow().contains(folder.name(index)),
            header: false,
        })
    }
}

/// Lignes de la vue icônes : chaque ligne porte `columns()` éléments du [`FolderModel`].
/// Seules les lignes affichées sont fabriquées (virtualisation de `ListView`).
pub struct GridModel(pub Rc<FolderModel>);

impl Model for GridModel {
    type Data = GridLine;

    fn row_count(&self) -> usize {
        if !self.0.is_grid() {
            return 0;
        }
        self.0.len().div_ceil(self.0.columns())
    }

    fn row_data(&self, line: usize) -> Option<GridLine> {
        let m = &self.0;
        if !m.is_grid() {
            return None;
        }
        let cols = m.columns();
        let first = line * cols;
        if let Some(items) = m.grid_cache.borrow().get(&line) {
            return Some(GridLine {
                first: first as i32,
                items: ModelRc::from(items.clone()),
            });
        }
        let len = m.len();
        if first >= len {
            return None;
        }
        let items: Vec<Row> = (first..(first + cols).min(len))
            .filter_map(|r| m.make_row(r, true))
            .collect();
        let items = Rc::new(VecModel::from(items));
        // Cache plein : on retire la ligne la plus éloignée de celle demandée. Parmi
        // GRID_CACHE_LINES lignes distinctes, elle est à au moins GRID_CACHE_LINES / 2 lignes,
        // donc hors de l'écran : aucune ligne affichée ne cesse d'être tenue à jour. (Pas de
        // notification ici : Slint est en train de lire le modèle.)
        let mut cache = m.grid_cache.borrow_mut();
        if cache.len() >= GRID_CACHE_LINES
            && let Some(far) = cache.keys().copied().max_by_key(|l| l.abs_diff(line))
        {
            cache.remove(&far);
            let cols = m.columns();
            m.deferred.borrow_mut().retain(|r| r / cols != far);
        }
        cache.insert(line, items.clone());
        Some(GridLine {
            first: first as i32,
            items: ModelRc::from(items),
        })
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.0.grid_notify
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 6 éléments, deux groupes : l'un avant la ligne 0, l'autre avant la ligne 4.
    // Affichage : [G1, 0, 1, 2, 3, G2, 4, 5].
    const HEADS: [(u32, &str); 2] = [(0, "A"), (4, "B")];

    #[test]
    fn rows_are_shifted_by_the_headers_before_them() {
        let shown: Vec<usize> = (0..6).map(|r| to_display(&HEADS, r)).collect();
        assert_eq!(shown, [1, 2, 3, 4, 6, 7]);
        assert_eq!(to_display(&[], 3), 3, "sans groupe : identité");
    }

    #[test]
    fn displayed_rows_map_back_to_items_or_headers() {
        let back: Vec<Option<usize>> = (0..9).map(|d| to_visible(&HEADS, 6, d)).collect();
        assert_eq!(
            back,
            [
                None,
                Some(0),
                Some(1),
                Some(2),
                Some(3),
                None,
                Some(4),
                Some(5),
                None
            ],
            "les en-têtes (0 et 5) et la ligne hors liste (8) ne désignent aucun élément"
        );
        for r in 0..6 {
            assert_eq!(
                to_visible(&HEADS, 6, to_display(&HEADS, r)),
                Some(r),
                "aller-retour"
            );
        }
        assert_eq!(to_visible(&[], 3, 2), Some(2));
        assert_eq!(to_visible(&[], 3, 3), None);
    }

    #[test]
    fn a_header_can_follow_another_directly_in_row_numbers() {
        // Deux groupes d'un élément : [G1, 0, G2, 1].
        let heads = [(0, "A"), (1, "B")];
        let back: Vec<Option<usize>> = (0..4).map(|d| to_visible(&heads, 2, d)).collect();
        assert_eq!(back, [None, Some(0), None, Some(1)]);
    }
}
