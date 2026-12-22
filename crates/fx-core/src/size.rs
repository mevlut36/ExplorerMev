//! Taille d'un dossier, calculée en arrière-plan à la demande : parcours parallèle, annulable,
//! qui ne suit jamais les points d'analyse (jonctions, liens symboliques) pour éviter les boucles
//! et les doubles comptes, comme l'Explorateur.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::folder::{ATTR_DIRECTORY, ATTR_REPARSE_POINT};
use crate::source::DirSource;

/// Compteurs partagés, lus pendant le calcul pour afficher la progression.
#[derive(Debug, Default)]
pub struct SizeProgress {
    pub bytes: AtomicU64,
    pub files: AtomicU64,
    pub dirs: AtomicU64,
    /// Dossiers illisibles (accès refusé…) : la taille est alors un minimum.
    pub errors: AtomicU64,
    pub done: AtomicBool,
    pub cancelled: AtomicBool,
}

impl SizeProgress {
    pub fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }
    pub fn is_done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

/// Nom UTF-16 brut vers `OsString` sans perte (substituts isolés compris).
fn name_of(name: &[u16]) -> std::ffi::OsString {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        std::ffi::OsString::from_wide(name)
    }
    #[cfg(not(windows))]
    {
        std::ffi::OsString::from(String::from_utf16_lossy(name))
    }
}

fn walk<'s>(source: &'s dyn DirSource, dir: PathBuf, p: &'s SizeProgress, scope: &rayon::Scope<'s>) {
    if p.cancelled.load(Ordering::Relaxed) {
        return;
    }
    let mut subdirs = Vec::new();
    let cancelled = || p.cancelled.load(Ordering::Relaxed);
    let r = source.list(&dir, &cancelled, &mut |e| {
        if e.attributes & ATTR_DIRECTORY != 0 {
            // Jonctions et liens : comptés comme entrées, jamais suivis.
            if e.attributes & ATTR_REPARSE_POINT == 0 {
                subdirs.push(dir.join(name_of(e.name)));
            }
            p.dirs.fetch_add(1, Ordering::Relaxed);
        } else {
            p.files.fetch_add(1, Ordering::Relaxed);
            p.bytes.fetch_add(e.size, Ordering::Relaxed);
        }
    });
    if r.is_err() {
        p.errors.fetch_add(1, Ordering::Relaxed);
    }
    for d in subdirs {
        scope.spawn(move |s| walk(source, d, p, s));
    }
}

/// Pool réservé aux tailles : sur celui des vues, un gros dossier ferait attendre le tri et le
/// filtre. Peu de threads, car c'est le disque qui limite.
fn pool() -> Option<&'static rayon::ThreadPool> {
    static POOL: std::sync::OnceLock<Option<rayon::ThreadPool>> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        let threads = std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).clamp(1, 4));
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|i| format!("fx-size-{i}"))
            .build()
            .inspect_err(|e| tracing::warn!("pool des tailles non démarré : {e}"))
            .ok()
    })
    .as_ref()
}

/// Lance le calcul de la taille de `root` sur un thread dédié ; renvoie les compteurs.
pub fn start(source: Arc<dyn DirSource>, root: PathBuf) -> Arc<SizeProgress> {
    let progress = Arc::new(SizeProgress::default());
    let p = progress.clone();
    let spawned = std::thread::Builder::new().name("fx-size".into()).spawn(move || {
        match pool() {
            Some(pool) => pool.scope(|s| walk(&*source, root, &p, s)),
            None => rayon::scope(|s| walk(&*source, root, &p, s)),
        }
        p.done.store(true, Ordering::Release);
    });
    if spawned.is_err() {
        progress.done.store(true, Ordering::Release);
        progress.errors.fetch_add(1, Ordering::Relaxed);
    }
    progress
}

/// Intervalle minimal entre deux mises à jour partielles d'un même dossier (gros dossiers).
const PARTIAL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(400);

/// Calcule **l'un après l'autre** la taille des dossiers `dirs` (nom, chemin), sur un thread
/// dédié, pour que la colonne Taille se remplisse d'elle-même sans saturer le disque : un seul
/// parcours à la fois. `on_update(nom, octets, terminé)` est appelé depuis ce thread : à la fin
/// de chaque dossier, et pendant le calcul d'un gros dossier (au plus toutes les 400 ms, si la
/// taille a changé). `token` : son `cancel()` arrête tout (changement de dossier) ; le parcours en
/// cours est annulé aussi.
pub fn run_queue(
    source: Arc<dyn DirSource>,
    dirs: Vec<(Vec<u16>, PathBuf)>,
    token: Arc<SizeProgress>,
    mut on_update: impl FnMut(&[u16], u64, bool) + Send + 'static,
) {
    let spawned = std::thread::Builder::new()
        .name("fx-size-queue".into())
        .spawn(move || {
            'dirs: for (name, root) in dirs {
                if token.cancelled.load(Ordering::Relaxed) {
                    break;
                }
                let job = start(source.clone(), root);
                let (mut wait, mut last_bytes, mut last_sent) = (
                    std::time::Duration::from_millis(2),
                    0u64,
                    std::time::Instant::now(),
                );
                loop {
                    if token.cancelled.load(Ordering::Relaxed) {
                        job.cancel();
                        break 'dirs;
                    }
                    if job.is_done() {
                        on_update(&name, job.bytes(), true);
                        break;
                    }
                    let bytes = job.bytes();
                    if bytes != last_bytes && last_sent.elapsed() >= PARTIAL_INTERVAL {
                        on_update(&name, bytes, false);
                        (last_bytes, last_sent) = (bytes, std::time::Instant::now());
                    }
                    // Attente croissante : un petit dossier est vu terminé en quelques millisecondes,
                    // un gros ne consomme presque rien à attendre.
                    std::thread::sleep(wait);
                    wait = (wait * 2).min(std::time::Duration::from_millis(50));
                }
            }
            token.done.store(true, Ordering::Release);
        });
    if spawned.is_err() {
        tracing::warn!("calcul automatique des tailles non démarré");
    }
}

/// Version synchrone (tests).
pub fn compute(source: &dyn DirSource, root: &Path) -> SizeProgress {
    let p = SizeProgress::default();
    rayon::scope(|s| walk(source, root.to_path_buf(), &p, s));
    p.done.store(true, Ordering::Release);
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::MemorySource;

    #[test]
    fn sums_files_recursively() {
        let src = MemorySource::default()
            .with("R", &[("a.bin", false, 10), ("sous", true, 0)])
            .with(r"R\sous", &[("b.bin", false, 5), ("plus", true, 0)])
            .with(r"R\sous\plus", &[("c.bin", false, 1)]);
        let p = compute(&src, Path::new("R"));
        assert_eq!(p.bytes(), 16);
        assert_eq!(p.files.load(Ordering::Relaxed), 3);
        assert_eq!(p.dirs.load(Ordering::Relaxed), 2);
        assert_eq!(p.errors.load(Ordering::Relaxed), 0);
    }

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn queue_computes_folders_one_after_the_other_and_reports_each() {
        let src: Arc<dyn DirSource> = Arc::new(
            MemorySource::default()
                .with(r"R\a", &[("x.bin", false, 10), ("sous", true, 0)])
                .with(r"R\a\sous", &[("y.bin", false, 5)])
                .with(r"R\b", &[("z.bin", false, 100)])
                .with(r"R\vide", &[]),
        );
        let dirs = vec![
            (w("a"), PathBuf::from(r"R\a")),
            (w("b"), PathBuf::from(r"R\b")),
            (w("vide"), PathBuf::from(r"R\vide")),
        ];
        let token = Arc::new(SizeProgress::default());
        let (tx, rx) = std::sync::mpsc::channel();
        run_queue(src, dirs, token.clone(), move |name, bytes, done| {
            let _ = tx.send((String::from_utf16_lossy(name), bytes, done));
        });
        let mut finals = Vec::new();
        while let Ok((name, bytes, done)) = rx.recv_timeout(std::time::Duration::from_secs(10)) {
            if done {
                finals.push((name, bytes));
            }
            if finals.len() == 3 {
                break;
            }
        }
        assert_eq!(finals, [("a".into(), 15), ("b".into(), 100), ("vide".into(), 0)]);
        // La file se déclare terminée une fois tous les dossiers traités.
        for _ in 0..200 {
            if token.is_done() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(token.is_done());
    }

    #[test]
    fn cancelled_queue_computes_nothing() {
        let src: Arc<dyn DirSource> = Arc::new(MemorySource::default().with(r"R\a", &[("x.bin", false, 10)]));
        let token = Arc::new(SizeProgress::default());
        token.cancel();
        let (tx, rx) = std::sync::mpsc::channel();
        run_queue(
            src,
            vec![(w("a"), PathBuf::from(r"R\a"))],
            token.clone(),
            move |_, _, _| {
                let _ = tx.send(());
            },
        );
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(300)).is_err(),
            "aucune mise à jour"
        );
        for _ in 0..200 {
            if token.is_done() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(token.is_done(), "la file s'arrête proprement");
    }

    #[test]
    fn unreadable_subfolder_is_counted_as_error() {
        let src = MemorySource::default().with("R", &[("a.bin", false, 10), ("fantome", true, 0)]);
        let p = compute(&src, Path::new("R"));
        assert_eq!(p.bytes(), 10);
        assert_eq!(p.errors.load(Ordering::Relaxed), 1);
    }
}
