//! Chargement d'un dossier en arrière-plan : lots incrémentaux, tri, annulation, générations.
//!
//! Chaque chargement porte une **génération** choisie par l'appelant. Lancer un nouveau
//! chargement annule le précédent ; l'appelant ignore de son côté tout événement dont la
//! génération n'est plus la sienne.

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::collate::Collator;
use crate::filter::Filter;
use crate::folder::{Folder, RawEntry};
use crate::sort::{NameKeys, SortSpec, sorted_order_with_keys};
use crate::source::{DirSource, ErrorKind, SourceError};

/// Nombre d'entrées au-delà duquel un premier lot est publié.
pub const FIRST_BATCH: usize = 1000;
/// Délai au-delà duquel un premier lot est publié même s'il est incomplet.
pub const FIRST_BATCH_DELAY: Duration = Duration::from_millis(40);
/// Intervalle entre deux lots intermédiaires pour les dossiers lents (réseau).
pub const PARTIAL_INTERVAL: Duration = Duration::from_millis(300);

/// Statistiques d'un chargement terminé.
#[derive(Clone, Copy, Debug, Default)]
pub struct LoadStats {
    pub entries: usize,
    pub list: Duration,
    pub sort: Duration,
}

/// Événements émis par le chargeur, depuis un thread de travail.
pub enum LoadEvent {
    /// Contenu partiel (trié) pour un affichage immédiat.
    Partial {
        generation: u64,
        folder: Arc<Folder>,
        order: Vec<u32>,
        elapsed: Duration,
    },
    /// Contenu complet trié.
    Complete {
        generation: u64,
        folder: Arc<Folder>,
        keys: Arc<NameKeys>,
        order: Vec<u32>,
        stats: LoadStats,
        /// Surveillance du dossier, démarrée sur le thread de listing (jamais sur celui de
        /// l'interface : l'ouverture d'un dossier réseau peut bloquer). Elle dure tant que
        /// cette valeur existe.
        watcher: Option<Box<dyn Send>>,
    },
    Failed {
        generation: u64,
        error: SourceError,
    },
}

pub type Sink = Arc<dyn Fn(LoadEvent) + Send + Sync>;

/// Résultat de l'application d'événements de surveillance.
pub struct ApplyResult {
    pub generation: u64,
    /// `true` : les événements exigent de relister le dossier (débordement, dossier perdu).
    pub reload: bool,
    pub folder: Arc<Folder>,
    pub keys: Arc<NameKeys>,
    pub order: Vec<u32>,
    pub visible: Vec<u32>,
    /// Nouvel index de chaque ancienne entrée (`None` si elle a disparu ou a été remplacée).
    pub map: Vec<Option<u32>>,
    /// Index des entrées ajoutées ou mises à jour.
    pub upserted: Vec<u32>,
}

/// Résultat d'un recalcul de vue (tri et/ou filtre).
pub struct ViewResult {
    pub generation: u64,
    pub seq: u64,
    pub spec: SortSpec,
    /// Nouvel ordre complet ; `None` s'il n'a pas changé (filtre seul).
    pub order: Option<Vec<u32>>,
    pub visible: Vec<u32>,
}

type TypeCache = Arc<Mutex<HashMap<(Vec<u16>, bool), Arc<str>>>>;

pub struct Loader {
    source: Arc<dyn DirSource>,
    collator: Arc<dyn Collator>,
    types: TypeCache,
    current: Mutex<Option<Current>>,
}

/// Chargement en cours : jeton d'annulation et thread (pour annuler une E/S bloquée).
struct Current {
    token: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Loader {
    pub fn new(source: Arc<dyn DirSource>, collator: Arc<dyn Collator>) -> Self {
        Self {
            source,
            collator,
            types: Arc::default(),
            current: Mutex::new(None),
        }
    }

    pub fn collator(&self) -> Arc<dyn Collator> {
        self.collator.clone()
    }

    fn stop(&self, cur: Current) {
        cur.token.store(true, Ordering::Relaxed);
        if let Some(t) = &cur.thread
            && !t.is_finished()
        {
            // Débloque une E/S synchrone en cours (partage réseau injoignable…).
            self.source.cancel_blocking(t);
        }
    }

    /// Annule le chargement en cours, s'il y en a un, y compris une E/S bloquée.
    pub fn cancel(&self) {
        let cur = self.current.lock().ok().and_then(|mut c| c.take());
        if let Some(cur) = cur {
            self.stop(cur);
        }
    }

    /// Lance le chargement de `path` sur un thread dédié. Annule le chargement précédent.
    /// `watch` : si présent, la surveillance du dossier démarre sur ce même thread et ses
    /// événements sont passés à ce récepteur.
    pub fn load(
        &self,
        path: PathBuf,
        generation: u64,
        sort: SortSpec,
        sink: Sink,
        watch: Option<crate::source::WatchSink>,
    ) {
        self.cancel();
        let token = Arc::new(AtomicBool::new(false));
        let job = Job {
            source: self.source.clone(),
            collator: self.collator.clone(),
            types: self.types.clone(),
            token: token.clone(),
            path,
            generation,
            sort,
            watch,
        };
        let sink2 = sink.clone();
        let spawned = std::thread::Builder::new().name("fx-list".into()).spawn(move || {
            let r = std::panic::catch_unwind(AssertUnwindSafe(|| job.run(&sink2)));
            if r.is_err() {
                tracing::error!("panic dans le thread de listing");
                sink2(LoadEvent::Failed {
                    generation,
                    error: SourceError::new(ErrorKind::Other, "erreur interne pendant le listing"),
                });
            }
        });
        match spawned {
            Ok(thread) => {
                if let Ok(mut cur) = self.current.lock() {
                    *cur = Some(Current {
                        token,
                        thread: Some(thread),
                    });
                }
            }
            Err(e) => sink(LoadEvent::Failed {
                generation,
                error: SourceError::new(ErrorKind::Other, e.to_string()),
            }),
        }
    }

    /// Recalcule l'ordre (tri) et la vue filtrée sur le pool `rayon`, sans bloquer l'appelant.
    #[allow(clippy::too_many_arguments)]
    pub fn compute_view(
        &self,
        folder: Arc<Folder>,
        keys: Arc<NameKeys>,
        spec: SortSpec,
        filter: Filter,
        generation: u64,
        seq: u64,
        done: impl FnOnce(ViewResult) + Send + 'static,
    ) {
        let collator = self.collator.clone();
        spawn_guarded(move || {
            let order = sorted_order_with_keys(&folder, spec, &keys, &*collator);
            let visible = filter.apply(&folder, &order);
            done(ViewResult {
                generation,
                seq,
                spec,
                order: Some(order),
                visible,
            });
        });
    }

    /// Surveille `path` ; les lots d'événements sont passés à `sink` (thread de surveillance).
    pub fn watch(&self, path: &std::path::Path, sink: crate::source::WatchSink) -> Option<Box<dyn Send>> {
        self.source.watch(path, sink)
    }

    /// Applique des événements de surveillance à `folder` sans relister le disque : nouveau
    /// dossier, clés, tri et filtre recalculés sur le pool de calcul.
    pub fn apply_events(
        &self,
        folder: Arc<Folder>,
        events: Vec<crate::source::FsEvent>,
        spec: SortSpec,
        filter: Filter,
        generation: u64,
        done: impl FnOnce(ApplyResult) + Send + 'static,
    ) {
        use crate::source::FsEvent;
        let source = self.source.clone();
        let types = self.types.clone();
        let collator = self.collator.clone();
        spawn_guarded(move || {
            let compute = || {
                if events.iter().any(|e| matches!(e, FsEvent::Reload)) {
                    return None;
                }
                // Le dernier événement d'un nom l'emporte.
                let mut last: Vec<(Vec<u16>, Option<crate::source::OwnedRaw>)> = Vec::new();
                let mut index: HashMap<Vec<u16>, usize> = HashMap::new();
                for ev in events {
                    let (name, value) = match ev {
                        FsEvent::Upsert(r) => (r.name.clone(), Some(r)),
                        FsEvent::Remove(n) => (n, None),
                        FsEvent::Reload => continue,
                    };
                    match index.get(&name) {
                        Some(&i) => last[i].1 = value,
                        None => {
                            index.insert(name.clone(), last.len());
                            last.push((name, value));
                        }
                    }
                }
                let removed: std::collections::HashSet<Vec<u16>> =
                    last.iter().map(|(n, _)| n.clone()).collect();
                let added: Vec<(RawEntry<'_>, Arc<str>)> = last
                    .iter()
                    .filter_map(|(_, v)| v.as_ref())
                    .map(|r| {
                        let is_dir = r.attributes & crate::folder::ATTR_DIRECTORY != 0;
                        (r.as_raw(), type_label(&*source, &types, &r.name, is_dir))
                    })
                    .collect();
                let (new_folder, map) = folder.with_changes(&removed, &added);
                let first_added = new_folder.len() - added.len();
                let upserted = (first_added as u32..new_folder.len() as u32).collect();
                let keys = NameKeys::build(&new_folder, &*collator);
                let order = sorted_order_with_keys(&new_folder, spec, &keys, &*collator);
                let visible = filter.apply(&new_folder, &order);
                Some(ApplyResult {
                    generation,
                    reload: false,
                    folder: Arc::new(new_folder),
                    keys: Arc::new(keys),
                    order,
                    visible,
                    map,
                    upserted,
                })
            };
            // La vue attend toujours une réponse avant d'appliquer le lot suivant : après une
            // panique, on lui demande de relire le dossier.
            let result = std::panic::catch_unwind(AssertUnwindSafe(compute)).unwrap_or_else(|_| {
                tracing::error!("panic en appliquant des changements : dossier relu");
                None
            });
            done(result.unwrap_or_else(|| ApplyResult {
                generation,
                reload: true,
                keys: Arc::new(NameKeys::build(
                    &Folder::new(folder.path().to_path_buf()),
                    &*collator,
                )),
                folder,
                order: Vec::new(),
                visible: Vec::new(),
                map: Vec::new(),
                upserted: Vec::new(),
            }));
        });
    }

    /// Recalcule seulement la vue filtrée (l'ordre est inchangé).
    #[allow(clippy::too_many_arguments)]
    pub fn filter_view(
        &self,
        folder: Arc<Folder>,
        order: Arc<Vec<u32>>,
        spec: SortSpec,
        filter: Filter,
        generation: u64,
        seq: u64,
        done: impl FnOnce(ViewResult) + Send + 'static,
    ) {
        spawn_guarded(move || {
            let visible = filter.apply(&folder, &order);
            done(ViewResult {
                generation,
                seq,
                spec,
                order: None,
                visible,
            });
        });
    }
}

/// Exécute `f` sur le pool de calcul. Une panique y arrêterait tout le programme (`rayon`
/// appelle `abort`) : elle est notée et la vue garde son état précédent.
fn spawn_guarded(f: impl FnOnce() + Send + 'static) {
    rayon::spawn(move || {
        if std::panic::catch_unwind(AssertUnwindSafe(f)).is_err() {
            tracing::error!("panic dans un calcul de vue");
        }
    });
}

struct Job {
    source: Arc<dyn DirSource>,
    collator: Arc<dyn Collator>,
    types: TypeCache,
    token: Arc<AtomicBool>,
    path: PathBuf,
    generation: u64,
    sort: SortSpec,
    watch: Option<crate::source::WatchSink>,
}

impl Job {
    fn run(mut self, sink: &Sink) {
        let _thread_state = self.source.init_worker_thread();
        // Surveillance démarrée avant le listing : les changements survenus pendant le listing
        // sont reçus et appliqués ensuite. Ouverture du dossier sur ce thread, jamais sur celui
        // de l'interface.
        let watcher = match self.watch.take() {
            Some(w) if !self.token.load(Ordering::Relaxed) => self.source.watch(&self.path, w),
            _ => None,
        };
        let start = Instant::now();
        let generation = self.generation;
        let mut folder = Folder::with_capacity(self.path.clone(), 256);
        let mut dir_type: Option<u32> = None;
        let mut file_types: HashMap<Vec<u16>, u32> = HashMap::new();
        let mut ext = Vec::<u16>::with_capacity(16);
        let mut published = false;
        let mut last_publish = start;
        let token = self.token.clone();
        let cancelled = move || token.load(Ordering::Relaxed);

        let result = self
            .source
            .list(&self.path, &cancelled, &mut |raw: &RawEntry<'_>| {
                let is_dir = raw.attributes & crate::folder::ATTR_DIRECTORY != 0;
                let type_id = if is_dir {
                    match dir_type {
                        Some(id) => id,
                        None => {
                            let id = folder.intern_type(self.type_label(raw.name, true));
                            dir_type = Some(id);
                            id
                        }
                    }
                } else {
                    // Pas d'allocation par entrée : `ext` est réutilisé et la table est interrogée
                    // par tranche empruntée.
                    ext.clear();
                    if let Some(dot) = raw.name.iter().rposition(|&c| c == b'.' as u16) {
                        lower_into(&raw.name[dot + 1..], &mut ext);
                    }
                    match file_types.get(ext.as_slice()) {
                        Some(&id) => id,
                        None => {
                            let id = folder.intern_type(self.type_label(raw.name, false));
                            file_types.insert(ext.clone(), id);
                            id
                        }
                    }
                };
                folder.push(raw, type_id);

                let now = Instant::now();
                let due = if published {
                    now - last_publish >= PARTIAL_INTERVAL
                } else {
                    folder.len() >= FIRST_BATCH || now - start >= FIRST_BATCH_DELAY
                };
                if due {
                    published = true;
                    last_publish = now;
                    let snapshot = Arc::new(folder.clone());
                    let keys = NameKeys::build(&snapshot, &*self.collator);
                    let order = sorted_order_with_keys(&snapshot, self.sort, &keys, &*self.collator);
                    sink(LoadEvent::Partial {
                        generation,
                        folder: snapshot,
                        order,
                        elapsed: start.elapsed(),
                    });
                }
            });

        if let Err(error) = result {
            if error.kind != ErrorKind::Cancelled {
                sink(LoadEvent::Failed { generation, error });
            }
            return;
        }
        if self.token.load(Ordering::Relaxed) {
            return;
        }
        let list = start.elapsed();
        let folder = Arc::new(folder);
        let keys = Arc::new(NameKeys::build(&folder, &*self.collator));
        let order = sorted_order_with_keys(&folder, self.sort, &keys, &*self.collator);
        let stats = LoadStats {
            entries: folder.len(),
            list,
            sort: start.elapsed() - list,
        };
        tracing::debug!(path = %self.path.display(), entries = stats.entries, ?stats.list, ?stats.sort, "dossier chargé");
        if !self.token.load(Ordering::Relaxed) {
            sink(LoadEvent::Complete {
                generation,
                folder,
                keys,
                order,
                stats,
                watcher,
            });
        }
    }

    /// Libellé de type, via le cache global puis la source.
    fn type_label(&self, name: &[u16], is_dir: bool) -> Arc<str> {
        type_label(&*self.source, &self.types, name, is_dir)
    }
}

/// Libellé de type, via le cache global puis la source.
fn type_label(source: &dyn DirSource, cache: &TypeCache, name: &[u16], is_dir: bool) -> Arc<str> {
    let key = (lower_owned(name, is_dir), is_dir);
    if let Ok(c) = cache.lock()
        && let Some(l) = c.get(&key)
    {
        return l.clone();
    }
    let label: Arc<str> = Arc::from(source.type_name(name, is_dir).unwrap_or_else(|| {
        if is_dir {
            "Dossier de fichiers".into()
        } else {
            "Fichier".into()
        }
    }));
    if let Ok(mut c) = cache.lock() {
        c.insert(key, label.clone());
    }
    label
}

/// Extension en minuscules (vide pour un dossier ou un nom sans point).
fn lower_owned(name: &[u16], is_dir: bool) -> Vec<u16> {
    let mut out = Vec::new();
    if !is_dir && let Some(dot) = name.iter().rposition(|&c| c == b'.' as u16) {
        lower_into(&name[dot + 1..], &mut out);
    }
    out
}

fn lower_into(src: &[u16], out: &mut Vec<u16>) {
    if src.iter().all(|&c| c < 0x80) {
        out.extend(src.iter().map(|&c| {
            if (b'A' as u16..=b'Z' as u16).contains(&c) {
                c + 32
            } else {
                c
            }
        }));
    } else {
        out.extend(crate::folder::extension_key(&[&[b'.' as u16], src].concat()));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;
    use crate::collate::PortableCollator;
    use crate::sort::SortColumn;
    use crate::source::MemorySource;

    fn loader(src: MemorySource) -> Loader {
        Loader::new(Arc::new(src), Arc::new(PortableCollator))
    }

    fn channel_sink() -> (Sink, mpsc::Receiver<LoadEvent>) {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        (
            Arc::new(move |e| {
                if let Ok(tx) = tx.lock() {
                    let _ = tx.send(e);
                }
            }),
            rx,
        )
    }

    fn wait_complete(rx: &mpsc::Receiver<LoadEvent>) -> Option<(u64, Arc<Folder>, Vec<u32>)> {
        loop {
            match rx.recv_timeout(Duration::from_secs(10)).ok()? {
                LoadEvent::Complete {
                    generation,
                    folder,
                    order,
                    ..
                } => return Some((generation, folder, order)),
                LoadEvent::Failed { error, .. } => panic!("échec : {error}"),
                LoadEvent::Partial { .. } => {}
            }
        }
    }

    #[test]
    fn loads_sorts_and_types() {
        let src = MemorySource::default().with(
            "D",
            &[
                ("b.TXT", false, 1),
                ("A", true, 0),
                ("a.txt", false, 2),
                ("c", false, 3),
            ],
        );
        let l = loader(src);
        let (sink, rx) = channel_sink();
        l.load(PathBuf::from("D"), 7, SortSpec::default(), sink, None);
        let (generation, folder, order) = wait_complete(&rx).expect("événement Complete");
        assert_eq!(generation, 7);
        let names: Vec<String> = order.iter().map(|&i| folder.display_name(i)).collect();
        assert_eq!(names, ["A", "a.txt", "b.TXT", "c"]);
        let label = |name: &str| {
            let i = folder
                .find(&name.encode_utf16().collect::<Vec<_>>())
                .expect("présent");
            folder
                .entry(i)
                .map(|e| folder.type_label(e).to_string())
                .unwrap_or_default()
        };
        assert_eq!(label("a.txt"), "Fichier txt");
        assert_eq!(label("b.TXT"), "Fichier txt");
        assert_eq!(label("A"), "Dossier de fichiers");
        assert_eq!(label("c"), "Fichier");
        assert_eq!(folder.types().len(), 3);
    }

    #[test]
    fn missing_folder_fails_with_kind() {
        let l = loader(MemorySource::default());
        let (sink, rx) = channel_sink();
        l.load(PathBuf::from("nope"), 1, SortSpec::default(), sink, None);
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(LoadEvent::Failed { error, generation }) => {
                assert_eq!(generation, 1);
                assert_eq!(error.kind, ErrorKind::NotFound);
            }
            _ => panic!("attendu : Failed"),
        }
    }

    #[test]
    fn big_folder_publishes_a_partial_first() {
        let entries: Vec<(String, bool, u64)> = (0..5000).map(|i| (format!("f{i}"), false, 0)).collect();
        let refs: Vec<(&str, bool, u64)> = entries.iter().map(|(n, d, s)| (n.as_str(), *d, *s)).collect();
        let l = loader(MemorySource::default().with("big", &refs));
        let (sink, rx) = channel_sink();
        l.load(PathBuf::from("big"), 1, SortSpec::default(), sink, None);
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(LoadEvent::Partial { folder, order, .. }) => {
                assert!(folder.len() >= FIRST_BATCH.min(5000) || !folder.is_empty());
                assert_eq!(order.len(), folder.len());
            }
            _ => panic!("attendu : Partial"),
        }
        let (_, folder, _) = wait_complete(&rx).expect("Complete");
        assert_eq!(folder.len(), 5000);
    }

    #[test]
    fn new_load_cancels_previous() {
        let entries: Vec<(String, bool, u64)> = (0..2000).map(|i| (format!("f{i}"), false, 0)).collect();
        let refs: Vec<(&str, bool, u64)> = entries.iter().map(|(n, d, s)| (n.as_str(), *d, *s)).collect();
        let src = MemorySource {
            delay_per_entry: Some(Duration::from_millis(1)),
            ..Default::default()
        }
        .with("slow", &refs)
        .with("fast", &[("x", false, 0)]);
        let l = loader(src);
        let (sink, rx) = channel_sink();
        l.load(PathBuf::from("slow"), 1, SortSpec::default(), sink.clone(), None);
        std::thread::sleep(Duration::from_millis(20));
        l.load(PathBuf::from("fast"), 2, SortSpec::default(), sink, None);
        let (generation, folder, _) = wait_complete(&rx).expect("Complete");
        assert_eq!(generation, 2);
        assert_eq!(folder.len(), 1);
        // Le chargement lent, annulé, ne doit jamais produire de Complete.
        let late = rx.recv_timeout(Duration::from_millis(300));
        assert!(!matches!(late, Ok(LoadEvent::Complete { generation: 1, .. })));
    }

    #[test]
    fn a_panic_in_a_view_computation_is_contained() {
        spawn_guarded(|| panic!("volontaire"));
        let (tx, rx) = mpsc::channel();
        spawn_guarded(move || {
            let _ = tx.send(1);
        });
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)), Ok(1));
    }

    struct PanickingSource;
    impl DirSource for PanickingSource {
        fn list(
            &self,
            _: &std::path::Path,
            _: &dyn Fn() -> bool,
            _: &mut dyn FnMut(&RawEntry<'_>),
        ) -> Result<(), SourceError> {
            panic!("panne simulée dans la source");
        }
        fn type_name(&self, _: &[u16], _: bool) -> Option<String> {
            None
        }
    }

    /// Source qui bloque comme un partage réseau injoignable, jusqu'à `cancel_blocking`.
    struct BlockingSource {
        released: std::sync::Arc<(Mutex<bool>, std::sync::Condvar)>,
    }
    impl DirSource for BlockingSource {
        fn list(
            &self,
            _: &std::path::Path,
            _: &dyn Fn() -> bool,
            _: &mut dyn FnMut(&RawEntry<'_>),
        ) -> Result<(), SourceError> {
            let (lock, cv) = &*self.released;
            let mut released = lock
                .lock()
                .map_err(|_| SourceError::new(ErrorKind::Other, "verrou"))?;
            while !*released {
                released = cv
                    .wait(released)
                    .map_err(|_| SourceError::new(ErrorKind::Other, "verrou"))?;
            }
            Err(SourceError::new(ErrorKind::Cancelled, "E/S annulée"))
        }
        fn type_name(&self, _: &[u16], _: bool) -> Option<String> {
            None
        }
        fn cancel_blocking(&self, _: &std::thread::JoinHandle<()>) {
            let (lock, cv) = &*self.released;
            if let Ok(mut r) = lock.lock() {
                *r = true;
            }
            cv.notify_all();
        }
    }

    #[test]
    fn cancel_unblocks_a_stuck_listing_without_any_event() {
        let released = std::sync::Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let l = Loader::new(
            Arc::new(BlockingSource {
                released: released.clone(),
            }),
            Arc::new(PortableCollator),
        );
        let (sink, rx) = channel_sink();
        l.load(
            PathBuf::from(r"\injoignable\partage"),
            1,
            SortSpec::default(),
            sink,
            None,
        );
        std::thread::sleep(Duration::from_millis(50));
        l.cancel();
        assert!(
            released.0.lock().map(|r| *r).unwrap_or(false),
            "cancel_blocking doit être appelé"
        );
        // Un listing annulé ne produit ni Complete ni Failed.
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
    }

    #[test]
    fn worker_panic_becomes_a_clean_failure() {
        let l = Loader::new(Arc::new(PanickingSource), Arc::new(PortableCollator));
        let (sink, rx) = channel_sink();
        l.load(PathBuf::from("x"), 9, SortSpec::default(), sink, None);
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(LoadEvent::Failed { generation: 9, error }) => assert_eq!(error.kind, ErrorKind::Other),
            _ => panic!("attendu : Failed"),
        }
        // Le chargeur reste utilisable après le panic.
        let l2 = loader(MemorySource::default().with("ok", &[("a", false, 0)]));
        let (sink, rx) = channel_sink();
        l2.load(PathBuf::from("ok"), 1, SortSpec::default(), sink, None);
        assert!(wait_complete(&rx).is_some());
    }

    /// Source dont les libellés de type paniquent (extension de Windows défaillante).
    struct PanickingTypes;
    impl DirSource for PanickingTypes {
        fn list(
            &self,
            _: &std::path::Path,
            _: &dyn Fn() -> bool,
            _: &mut dyn FnMut(&RawEntry<'_>),
        ) -> Result<(), SourceError> {
            Ok(())
        }
        fn type_name(&self, _: &[u16], _: bool) -> Option<String> {
            panic!("panne simulée dans un libellé");
        }
    }

    #[test]
    fn a_panic_while_applying_events_asks_for_a_reload() {
        use crate::source::{FsEvent, OwnedRaw};
        let l = Loader::new(Arc::new(PanickingTypes), Arc::new(PortableCollator));
        let event = FsEvent::Upsert(OwnedRaw {
            name: "a.txt".encode_utf16().collect(),
            attributes: 0,
            reparse_tag: 0,
            size: 0,
            created: 0,
            modified: 0,
        });
        // Deux fois : la première panique ne doit rien laisser de bloqué.
        for generation in [3, 4] {
            let (tx, rx) = mpsc::channel();
            let folder = Arc::new(Folder::new(PathBuf::from("D")));
            l.apply_events(
                folder,
                vec![event.clone()],
                SortSpec::default(),
                Filter::default(),
                generation,
                move |r| {
                    let _ = tx.send((r.generation, r.reload));
                },
            );
            assert_eq!(rx.recv_timeout(Duration::from_secs(10)), Ok((generation, true)));
        }
    }

    #[test]
    fn apply_events_updates_without_relisting() {
        use crate::source::{FsEvent, OwnedRaw};
        let l =
            loader(MemorySource::default().with("D", &[("b", false, 1), ("a", false, 2), ("c", false, 3)]));
        let (sink, rx) = channel_sink();
        l.load(PathBuf::from("D"), 1, SortSpec::default(), sink, None);
        let (_, folder, _) = wait_complete(&rx).expect("Complete");
        let w = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        let raw = |n: &str, size| OwnedRaw {
            name: w(n),
            attributes: 0,
            reparse_tag: 0,
            size,
            created: 0,
            modified: 0,
        };
        let events = vec![
            FsEvent::Remove(w("a")),
            FsEvent::Upsert(raw("d.txt", 10)),
            FsEvent::Upsert(raw("b", 50)),
            FsEvent::Upsert(raw("tmp", 1)),
            FsEvent::Remove(w("tmp")),
        ];
        let (tx, rx2) = mpsc::channel();
        l.apply_events(
            folder.clone(),
            events,
            SortSpec::default(),
            Filter::default(),
            1,
            move |r| {
                let _ = tx.send(r);
            },
        );
        let r = rx2.recv_timeout(Duration::from_secs(10)).expect("ApplyResult");
        assert!(!r.reload);
        let names: Vec<String> = r.visible.iter().map(|&i| r.folder.display_name(i)).collect();
        assert_eq!(names, ["b", "c", "d.txt"]);
        let b = r.folder.find(&w("b")).expect("b");
        assert_eq!(r.folder.entry(b).map(|e| e.size), Some(50));
        let old_c = folder.find(&w("c")).expect("c") as usize;
        assert!(r.map[old_c].is_some());
        assert_eq!(r.upserted.len(), 2);
        let (tx, rx3) = mpsc::channel();
        l.apply_events(
            folder,
            vec![FsEvent::Reload],
            SortSpec::default(),
            Filter::default(),
            1,
            move |r| {
                let _ = tx.send(r.reload);
            },
        );
        assert_eq!(rx3.recv_timeout(Duration::from_secs(10)).ok(), Some(true));
    }

    #[test]
    fn compute_view_sorts_and_filters() {
        let l =
            loader(MemorySource::default().with("D", &[("b", false, 5), ("a", false, 9), ("ab", false, 1)]));
        let (sink, rx) = channel_sink();
        l.load(PathBuf::from("D"), 1, SortSpec::default(), sink, None);
        let (_, folder, _) = wait_complete(&rx).expect("Complete");
        let keys = Arc::new(NameKeys::build(&folder, &PortableCollator));
        let (tx, rx2) = mpsc::channel();
        let spec = SortSpec {
            column: SortColumn::Size,
            descending: true,
            ..Default::default()
        };
        l.compute_view(folder.clone(), keys, spec, Filter::new("a"), 1, 3, move |r| {
            let _ = tx.send(r);
        });
        let r = rx2.recv_timeout(Duration::from_secs(10)).expect("ViewResult");
        assert_eq!(r.seq, 3);
        let names = |v: &[u32]| v.iter().map(|&i| folder.display_name(i)).collect::<Vec<_>>();
        assert_eq!(names(r.order.as_deref().unwrap_or_default()), ["a", "b", "ab"]);
        assert_eq!(names(&r.visible), ["a", "ab"]);
    }
}
