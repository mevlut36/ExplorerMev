//! Tri des entrées d'un dossier : dossiers en premier, tri stable par colonne, tri naturel des
//! noms, parallélisé au-delà d'un seuil.

use std::cmp::Ordering;

use rayon::prelude::*;

use crate::collate::Collator;
use crate::folder::Folder;

/// En dessous de ce nombre d'entrées, le tri séquentiel est plus rapide que `rayon`.
pub const PARALLEL_THRESHOLD: usize = 20_000;
const KEY_CHUNK: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum SortColumn {
    #[default]
    Name,
    Modified,
    Type,
    Size,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct SortSpec {
    pub column: SortColumn,
    pub descending: bool,
    /// Dossiers et fichiers mêlés (sinon les dossiers viennent toujours en premier) : tri par date
    /// regroupé, où chaque groupe (« Aujourd'hui », « Hier »…) contient les deux.
    pub mixed: bool,
}

impl SortSpec {
    /// Nouveau tri après un clic sur l'en-tête `column`, comme dans l'Explorateur : même
    /// colonne → inversion ; autre colonne → ordre par défaut de cette colonne (décroissant pour
    /// la date et la taille : le plus récent et le plus lourd d'abord ; croissant sinon).
    pub fn clicked(self, column: SortColumn) -> Self {
        if self.column == column {
            Self {
                descending: !self.descending,
                ..self
            }
        } else {
            Self {
                column,
                descending: matches!(column, SortColumn::Modified | SortColumn::Size),
                ..self
            }
        }
    }
}

/// Clés de tri des noms, rangées par blocs dans des arènes (pas d'allocation par entrée).
pub struct NameKeys {
    chunks: Vec<(Vec<u8>, Vec<u32>)>,
}

impl NameKeys {
    pub fn build(folder: &Folder, collator: &dyn Collator) -> Self {
        let build_chunk = |chunk: &[crate::folder::Entry]| {
            let mut bytes = Vec::with_capacity(chunk.len() * 48);
            let mut ends = Vec::with_capacity(chunk.len());
            for e in chunk {
                collator.key(folder.name_of(e), &mut bytes);
                ends.push(bytes.len() as u32);
            }
            (bytes, ends)
        };
        let entries = folder.entries();
        let chunks = if entries.len() >= PARALLEL_THRESHOLD {
            entries.par_chunks(KEY_CHUNK).map(build_chunk).collect()
        } else {
            entries.chunks(KEY_CHUNK).map(build_chunk).collect()
        };
        Self { chunks }
    }

    pub fn get(&self, i: u32) -> &[u8] {
        let i = i as usize;
        let Some((bytes, ends)) = self.chunks.get(i / KEY_CHUNK) else {
            return &[];
        };
        let j = i % KEY_CHUNK;
        let start = if j == 0 { 0 } else { ends[j - 1] as usize };
        let end = ends.get(j).copied().unwrap_or(0) as usize;
        bytes.get(start..end).unwrap_or(&[])
    }
}

/// Renvoie l'ordre d'affichage (indices dans `folder`) pour `spec`.
pub fn sorted_order(folder: &Folder, spec: SortSpec, collator: &dyn Collator) -> Vec<u32> {
    let keys = NameKeys::build(folder, collator);
    sorted_order_with_keys(folder, spec, &keys, collator)
}

/// Variante réutilisant des clés de noms déjà calculées.
pub fn sorted_order_with_keys(
    folder: &Folder,
    spec: SortSpec,
    keys: &NameKeys,
    collator: &dyn Collator,
) -> Vec<u32> {
    let entries = folder.entries();
    // Clés des libellés de type (peu nombreux) pour le tri par type.
    let type_keys: Vec<Vec<u8>> = folder
        .types()
        .iter()
        .map(|t| {
            let mut k = Vec::new();
            collator.key(&t.encode_utf16().collect::<Vec<u16>>(), &mut k);
            k
        })
        .collect();
    let empty: &[u8] = &[];

    let cmp = |&a: &u32, &b: &u32| -> Ordering {
        let (ea, eb) = (&entries[a as usize], &entries[b as usize]);
        // Dossiers toujours en premier, quel que soit le sens (sauf tri mêlé).
        if !spec.mixed {
            let dirs = eb.is_dir().cmp(&ea.is_dir());
            if dirs != Ordering::Equal {
                return dirs;
            }
        }
        let by_name = || keys.get(a).cmp(keys.get(b));
        let primary = match spec.column {
            SortColumn::Name => by_name(),
            SortColumn::Modified => ea.modified.cmp(&eb.modified),
            SortColumn::Size => ea.size.cmp(&eb.size),
            SortColumn::Type => {
                let ta = type_keys.get(ea.type_id as usize).map_or(empty, |k| k);
                let tb = type_keys.get(eb.type_id as usize).map_or(empty, |k| k);
                ta.cmp(tb)
            }
        };
        let primary = if spec.descending {
            primary.reverse()
        } else {
            primary
        };
        // Départage par nom croissant (sauf pour le tri par nom, déjà traité).
        primary.then_with(|| {
            if spec.column == SortColumn::Name {
                Ordering::Equal
            } else {
                by_name()
            }
        })
    };

    let mut order: Vec<u32> = (0..entries.len() as u32).collect();
    if order.len() >= PARALLEL_THRESHOLD {
        order.par_sort_by(cmp); // tri stable
    } else {
        order.sort_by(cmp);
    }
    order
}

/// Trie par taille calculée les dossiers de tête de `order` (ordre d'affichage « dossiers
/// d'abord »). La taille d'un dossier n'est pas dans `Folder` : elle est calculée à part, par
/// `size_of` (0 tant qu'elle n'est pas connue). Tri stable : à taille égale, l'ordre existant
/// (par nom) est conservé. Sans effet pour un tri mêlé ou une autre colonne que la taille.
pub fn reorder_dirs_by_size(
    folder: &Folder,
    order: &mut [u32],
    spec: SortSpec,
    size_of: impl Fn(u32) -> u64,
) {
    if spec.column != SortColumn::Size || spec.mixed {
        return;
    }
    let n = order
        .iter()
        .take_while(|&&e| folder.entry(e).is_some_and(|x| x.is_dir()))
        .count();
    let dirs = &mut order[..n];
    if spec.descending {
        dirs.sort_by_key(|&e| std::cmp::Reverse(size_of(e)));
    } else {
        dirs.sort_by_key(|&e| size_of(e));
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use super::*;
    use crate::collate::PortableCollator;
    use crate::folder::{ATTR_DIRECTORY, RawEntry};

    fn folder(items: &[(&str, bool, u64, i64, &str)]) -> Folder {
        let mut f = Folder::new(PathBuf::from("x"));
        for (name, dir, size, modified, kind) in items {
            let n: Vec<u16> = name.encode_utf16().collect();
            let t = f.intern_type(Arc::from(*kind));
            f.push(
                &RawEntry {
                    name: &n,
                    attributes: if *dir { ATTR_DIRECTORY } else { 0 },
                    reparse_tag: 0,
                    size: *size,
                    created: 0,
                    modified: *modified,
                },
                t,
            );
        }
        f
    }

    fn names(f: &Folder, spec: SortSpec) -> Vec<String> {
        sorted_order(f, spec, &PortableCollator)
            .into_iter()
            .map(|i| f.display_name(i))
            .collect()
    }

    fn sample() -> Folder {
        folder(&[
            ("b10.txt", false, 300, 5, "Texte"),
            ("Dossier B", true, 0, 1, "Dossier"),
            ("a2.txt", false, 100, 9, "Texte"),
            ("b2.png", false, 200, 9, "Image"),
            ("dossier a", true, 0, 7, "Dossier"),
        ])
    }

    #[test]
    fn name_ascending_dirs_first_natural() {
        let s = SortSpec {
            column: SortColumn::Name,
            descending: false,
            ..Default::default()
        };
        assert_eq!(
            names(&sample(), s),
            ["dossier a", "Dossier B", "a2.txt", "b2.png", "b10.txt"]
        );
    }

    #[test]
    fn name_descending_keeps_dirs_first() {
        let s = SortSpec {
            column: SortColumn::Name,
            descending: true,
            ..Default::default()
        };
        assert_eq!(
            names(&sample(), s),
            ["Dossier B", "dossier a", "b10.txt", "b2.png", "a2.txt"]
        );
    }

    #[test]
    fn size_with_name_tiebreak() {
        let s = SortSpec {
            column: SortColumn::Size,
            descending: false,
            ..Default::default()
        };
        assert_eq!(
            names(&sample(), s),
            ["dossier a", "Dossier B", "a2.txt", "b2.png", "b10.txt"]
        );
    }

    #[test]
    fn size_descending_puts_heaviest_files_first_after_dirs() {
        let s = SortSpec {
            column: SortColumn::Size,
            descending: true,
            ..Default::default()
        };
        assert_eq!(
            names(&sample(), s),
            ["dossier a", "Dossier B", "b10.txt", "b2.png", "a2.txt"]
        );
    }

    #[test]
    fn mixed_sort_interleaves_dirs_and_files() {
        // Dates : b10.txt 5, Dossier B 1, a2.txt 9, b2.png 9, dossier a 7.
        let s = SortSpec {
            column: SortColumn::Modified,
            descending: true,
            mixed: true,
        };
        assert_eq!(
            names(&sample(), s),
            ["a2.txt", "b2.png", "dossier a", "b10.txt", "Dossier B"]
        );
    }

    #[test]
    fn computed_folder_sizes_reorder_the_leading_directories_only() {
        let f = sample();
        let spec = |descending| SortSpec {
            column: SortColumn::Size,
            descending,
            ..Default::default()
        };
        let sizes = |e: u32| match f.display_name(e).as_str() {
            "Dossier B" => 900,
            "dossier a" => 40,
            _ => 0,
        };
        let shown = |order: &[u32]| order.iter().map(|&i| f.display_name(i)).collect::<Vec<_>>();
        let mut order = sorted_order(&f, spec(true), &PortableCollator);
        reorder_dirs_by_size(&f, &mut order, spec(true), sizes);
        assert_eq!(
            shown(&order),
            ["Dossier B", "dossier a", "b10.txt", "b2.png", "a2.txt"]
        );
        let mut order = sorted_order(&f, spec(false), &PortableCollator);
        reorder_dirs_by_size(&f, &mut order, spec(false), sizes);
        assert_eq!(
            shown(&order),
            ["dossier a", "Dossier B", "a2.txt", "b2.png", "b10.txt"]
        );
        // Une autre colonne : l'ordre reste celui du tri.
        let by_name = SortSpec::default();
        let mut order = sorted_order(&f, by_name, &PortableCollator);
        let before = order.clone();
        reorder_dirs_by_size(&f, &mut order, by_name, sizes);
        assert_eq!(order, before);
    }

    #[test]
    fn modified_descending_ties_by_name_ascending() {
        let s = SortSpec {
            column: SortColumn::Modified,
            descending: true,
            ..Default::default()
        };
        assert_eq!(
            names(&sample(), s),
            ["dossier a", "Dossier B", "a2.txt", "b2.png", "b10.txt"]
        );
    }

    #[test]
    fn by_type_label() {
        let s = SortSpec {
            column: SortColumn::Type,
            descending: false,
            ..Default::default()
        };
        assert_eq!(
            names(&sample(), s),
            ["dossier a", "Dossier B", "b2.png", "a2.txt", "b10.txt"]
        );
    }

    #[test]
    fn header_click_semantics() {
        let s = SortSpec::default();
        assert_eq!(
            s.clicked(SortColumn::Name),
            SortSpec {
                column: SortColumn::Name,
                descending: true,
                ..Default::default()
            }
        );
        assert_eq!(
            s.clicked(SortColumn::Modified),
            SortSpec {
                column: SortColumn::Modified,
                descending: true,
                ..Default::default()
            }
        );
        // La taille commence par le plus lourd, comme la date par le plus récent.
        assert_eq!(
            s.clicked(SortColumn::Size),
            SortSpec {
                column: SortColumn::Size,
                descending: true,
                ..Default::default()
            }
        );
        // Un second clic inverse ; le mode mêlé est conservé.
        let mixed = SortSpec {
            mixed: true,
            ..SortSpec::default()
        };
        assert!(mixed.clicked(SortColumn::Size).clicked(SortColumn::Size).mixed);
        assert!(
            !mixed
                .clicked(SortColumn::Size)
                .clicked(SortColumn::Size)
                .descending
        );
    }

    #[test]
    fn parallel_path_matches_sequential() {
        let items: Vec<(String, bool, u64, i64, &str)> = (0..PARALLEL_THRESHOLD + 5000)
            .map(|i| {
                (
                    format!("f{}", (i * 7919) % 100_003),
                    i % 97 == 0,
                    (i % 13) as u64,
                    (i % 5) as i64,
                    "T",
                )
            })
            .collect();
        let refs: Vec<(&str, bool, u64, i64, &str)> = items
            .iter()
            .map(|(n, d, s, m, k)| (n.as_str(), *d, *s, *m, *k))
            .collect();
        let f = folder(&refs);
        let keys = NameKeys::build(&f, &PortableCollator);
        for column in [SortColumn::Name, SortColumn::Size, SortColumn::Modified] {
            let spec = SortSpec {
                column,
                descending: false,
                ..Default::default()
            };
            let par = sorted_order_with_keys(&f, spec, &keys, &PortableCollator);
            // Référence séquentielle : tri stable de la bibliothèque standard.
            let mut seq: Vec<u32> = (0..f.len() as u32).collect();
            seq.sort_by(|&a, &b| {
                let (ea, eb) = (f.entry(a).copied(), f.entry(b).copied());
                let (Some(ea), Some(eb)) = (ea, eb) else {
                    return Ordering::Equal;
                };
                eb.is_dir()
                    .cmp(&ea.is_dir())
                    .then_with(|| match column {
                        SortColumn::Name => keys.get(a).cmp(keys.get(b)),
                        SortColumn::Size => ea.size.cmp(&eb.size),
                        _ => ea.modified.cmp(&eb.modified),
                    })
                    .then_with(|| {
                        if column == SortColumn::Name {
                            Ordering::Equal
                        } else {
                            keys.get(a).cmp(keys.get(b))
                        }
                    })
            });
            assert_eq!(par, seq, "colonne {column:?}");
        }
    }
}
