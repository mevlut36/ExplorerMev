//! Moteur de recherche de l'application : un thread `fx-search` possède les index (un par
//! volume NTFS fixe), répond aux requêtes et applique les changements.
//!
//! - Au démarrage, chaque index est relu depuis son cache (`<cache>\X.idx`) si le volume a le
//!   même numéro de série : la recherche est disponible en quelques dizaines de ms.
//! - Sans cache, ou s'il a plus d'une heure, l'index est reconstruit en arrière-plan (thread
//!   `fx-search-build`) puis remplace l'ancien ; les changements reçus pendant la construction
//!   sont rejoués ensuite.
//! - Une surveillance récursive de chaque volume (`ReadDirectoryChangesW`) garde l'index à
//!   jour ; un débordement de sa file déclenche une reconstruction.
//! - Seule la requête la plus récente est exécutée : les frappes intermédiaires sont abandonnées.

use std::collections::HashSet;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::{Duration, Instant, SystemTime};

use fx_win::listing::{file_ref, stat_entry};
use fx_win::watcher::{DirChange, Watcher, watch_tree};

use crate::mft_proto::{FILE_DELETE, Frame, Rec, read_frame};
use crate::search::{IndexMeta, Query, ROOT_REC, VolumeIndex, record_of, search};
use crate::search_walk::{WalkProgress, add_subtree, build, record_of_path};

/// Un cache plus ancien est rafraîchi par une reconstruction en arrière-plan (les
/// changements faits pendant que l'application était fermée n'y sont pas).
const CACHE_MAX_AGE: Duration = Duration::from_secs(600);
/// Sans recherche pendant ce délai, les index sont libérés (relus depuis le cache à la
/// recherche suivante) : la mémoire revient à son niveau de repos.
pub const UNLOAD_AFTER: Duration = Duration::from_secs(300);
/// Au-delà, les changements notés pendant que l'index est libéré sont abandonnés et l'index
/// sera reconstruit.
const MAX_PENDING: usize = 200_000;
/// Reconstructions de suite quand des changements ont été perdus pendant la précédente. Au-delà,
/// l'index est gardé tel quel : un disque très actif ferait tout relire sans fin.
const MAX_REBUILDS: u8 = 3;
/// Résultats renvoyés à l'interface.
pub const RESULT_LIMIT: usize = 1000;

/// Ligne de résultat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchRow {
    pub name: String,
    /// Chemin complet de l'élément.
    pub path: String,
    pub is_dir: bool,
    pub hidden: bool,
}

#[derive(Clone, Debug)]
pub enum EngineEvent {
    /// État de l'index (affiché sous le champ de recherche).
    Status(String),
    Results {
        generation: u64,
        total: usize,
        rows: Vec<SearchRow>,
        millis: f64,
    },
}

enum Cmd {
    Query {
        text: String,
        generation: u64,
    },
    /// Libérer les index tout de suite (mesures).
    Release,
    /// La recherche vient d'être ouverte : relire les index libérés avant la première frappe.
    Warm,
    /// Trame de l'assistant d'indexation élevé (MFT, journal USN).
    Mft(Frame),
    /// L'assistant s'est arrêté (ou n'a pas pu démarrer).
    MftEnded(String),
    Changes {
        vol: usize,
        changes: Vec<DirChange>,
    },
    Built {
        vol: usize,
        result: Result<VolumeIndex, String>,
        secs: f64,
    },
}

/// Poignée du moteur : l'arrêter = la détruire (surveillances arrêtées, thread terminé).
pub struct Engine {
    tx: Sender<Cmd>,
    latest: Arc<AtomicU64>,
    letters: Vec<char>,
    /// Un assistant élevé est lancé (ou en cours de lancement).
    mft_running: Arc<AtomicBool>,
    _watchers: Vec<Watcher>,
}

impl Engine {
    /// Démarre le moteur pour `volumes`. `on_event` est appelé depuis le thread du moteur.
    pub fn start(
        cache_dir: PathBuf,
        volumes: Vec<char>,
        on_event: impl Fn(EngineEvent) + Send + 'static,
    ) -> Self {
        let (tx, rx) = channel::<Cmd>();
        let latest = Arc::new(AtomicU64::new(0));
        let mut watchers = Vec::new();
        for (vol, letter) in volumes.iter().enumerate() {
            let tx = tx.clone();
            let root = PathBuf::from(format!("{letter}:\\"));
            match watch_tree(&root, move |changes| {
                let _ = tx.send(Cmd::Changes { vol, changes });
            }) {
                Ok(w) => watchers.push(w),
                Err(e) => tracing::warn!("surveillance de {letter}: impossible : {e}"),
            }
        }
        let builder_tx = tx.clone();
        let l = latest.clone();
        let letters = volumes.clone();
        let spawned = std::thread::Builder::new()
            .name("fx-search".into())
            .spawn(move || {
                run(cache_dir, volumes, rx, builder_tx, &l, &on_event);
            });
        if let Err(e) = spawned {
            tracing::error!("moteur de recherche non démarré : {e}");
        }
        Self {
            tx,
            latest,
            letters,
            mft_running: Arc::default(),
            _watchers: watchers,
        }
    }

    /// Lance l'assistant d'indexation **élevé** (`exe --index-helper`, invite UAC) : la MFT
    /// remplace le parcours des dossiers et le journal USN, la surveillance. À n'appeler
    /// qu'à la demande de l'utilisateur. Sans effet si un assistant tourne déjà.
    pub fn start_mft(&self, exe: PathBuf) {
        if self.mft_running.swap(true, Ordering::SeqCst) {
            return;
        }
        let running = self.mft_running.clone();
        let tx = self.tx.clone();
        let letters: String = self.letters.iter().collect();
        let spawned = std::thread::Builder::new().name("fx-mft".into()).spawn(move || {
            let reason = match mft_session(&exe, &letters, &tx) {
                Ok(()) => "assistant d'indexation arrêté".to_string(),
                Err(e) => e,
            };
            running.store(false, Ordering::SeqCst);
            let _ = tx.send(Cmd::MftEnded(reason));
        });
        if let Err(e) = spawned {
            self.mft_running.store(false, Ordering::SeqCst);
            tracing::error!("assistant d'indexation non démarré : {e}");
        }
    }

    /// Prépare les index (ouverture de la recherche) : relit ceux qui ont été libérés.
    pub fn warm(&self) {
        let _ = self.tx.send(Cmd::Warm);
    }

    /// Libère les index immédiatement (comme après `UNLOAD_AFTER` sans recherche).
    pub fn release(&self) {
        let _ = self.tx.send(Cmd::Release);
    }

    /// Lance une recherche ; renvoie sa génération (les résultats la portent).
    pub fn query(&self, text: &str) -> u64 {
        let generation = self.latest.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = self.tx.send(Cmd::Query {
            text: text.to_string(),
            generation,
        });
        generation
    }
}

struct Vol {
    letter: char,
    root: PathBuf,
    serial: u32,
    index: Option<VolumeIndex>,
    building: bool,
    /// Changements reçus pendant une construction ou pendant que l'index est libéré, rejoués
    /// ensuite.
    pending: Vec<DirChange>,
    /// Trop de changements notés : reconstruire au lieu de rejouer.
    stale: bool,
    /// Modifié depuis la dernière écriture du cache.
    dirty: bool,
    /// Reconstructions de suite dues à des changements perdus.
    rebuilds: u8,
    /// Libéré de la mémoire (relu depuis le cache à la prochaine recherche).
    unloaded: bool,
    /// Tenu à jour par le journal USN (assistant élevé) plutôt que par la surveillance.
    mft: bool,
    /// Index en cours de construction depuis la MFT.
    mft_build: Option<VolumeIndex>,
    /// Enregistrements du journal reçus pendant que l'index est libéré.
    mft_pending: Vec<Rec>,
}

impl Vol {
    /// L'index n'est plus celui du cache. Un témoin l'indique sur le disque : si le programme
    /// s'arrête avant la prochaine écriture, le cache ne passera pas pour frais.
    fn set_dirty(&mut self, cache_dir: &Path) {
        if !std::mem::replace(&mut self.dirty, true)
            && let Err(e) = std::fs::write(dirty_path(cache_dir, self.letter), b"")
        {
            tracing::debug!("témoin du cache {}: non écrit : {e}", self.letter);
        }
    }
}

/// Reconstruit l'index du volume `i` en arrière-plan. S'il est libéré, ce sera à la relecture.
fn rebuild(vols: &mut [Vol], i: usize, tx: &Sender<Cmd>) {
    let Some(v) = vols.get_mut(i) else { return };
    if v.unloaded || v.building {
        // La construction en cours a commencé avant les changements perdus : elle sera refaite.
        v.stale = true;
    } else {
        v.building = true;
        spawn_builds(vec![(i, v.letter)], tx.clone());
    }
}

/// Crée le tube, lance l'assistant élevé, vérifie que c'est bien lui qui se connecte, puis
/// relaie ses trames au moteur.
fn mft_session(exe: &Path, letters: &str, tx: &Sender<Cmd>) -> Result<(), String> {
    use fx_win::pipe::{PipeServer, launch_elevated, random_pipe_name};
    let name = random_pipe_name();
    let server = PipeServer::create(&name).map_err(|e| format!("tube : {e}"))?;
    let args = format!("--index-helper {name} {} {letters}", std::process::id());
    let child = launch_elevated(exe, &args).map_err(|e| format!("élévation refusée ou impossible : {e}"))?;
    server
        .accept(child.pid, child.handle(), Duration::from_secs(120))
        .map_err(|e| format!("assistant : {e}"))?;
    tracing::info!(pid = child.pid, "assistant d'indexation connecté");
    loop {
        match read_frame(&mut &server) {
            Ok(Some(f)) => {
                if tx.send(Cmd::Mft(f)).is_err() {
                    return Ok(());
                }
            }
            Ok(None) => return Ok(()),
            Err(e) => return Err(format!("assistant : {e}")),
        }
    }
}

/// Applique un enregistrement de la MFT ou du journal USN.
fn apply_mft(ix: &mut VolumeIndex, r: &Rec) {
    const RENAME_OLD_NAME: u32 = 0x0000_1000;
    const RENAME_NEW_NAME: u32 = 0x0000_2000;
    let Some(rec) = record_of(r.frn) else { return };
    // Enregistrements réservés de NTFS ($MFT, $LogFile…) et racine : jamais indexés.
    if rec < 24 {
        return;
    }
    // Une suppression arrive sans nom ni parent (voir l'assistant).
    if r.reason & FILE_DELETE != 0 {
        ix.remove(rec);
        return;
    }
    let Some(parent) = record_of(r.parent) else { return };
    if r.reason & RENAME_OLD_NAME != 0 && r.reason & RENAME_NEW_NAME == 0 {
        // Ancien nom : le nouveau suit dans un autre enregistrement.
    } else {
        ix.upsert(
            rec,
            if parent == ROOT_REC { ROOT_REC } else { parent },
            &r.name,
            r.attributes,
        );
    }
}

fn cache_path(dir: &Path, letter: char) -> PathBuf {
    dir.join(format!("{letter}.idx"))
}

/// Témoin : l'index a changé depuis l'écriture du cache.
fn dirty_path(dir: &Path, letter: char) -> PathBuf {
    dir.join(format!("{letter}.dirty"))
}

fn load_cache(dir: &Path, letter: char, serial: u32) -> Option<(VolumeIndex, SystemTime)> {
    let path = cache_path(dir, letter);
    let modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok()?;
    let file = std::fs::File::open(&path).ok()?;
    match VolumeIndex::read_from(&mut std::io::BufReader::new(file)) {
        Ok(ix) if ix.letter() == letter && ix.meta.serial == serial => Some((ix, modified)),
        Ok(_) => None,
        Err(e) => {
            tracing::warn!("cache de l'index {letter}: ignoré : {e}");
            None
        }
    }
}

fn save_cache(dir: &Path, ix: &mut VolumeIndex) {
    let path = cache_path(dir, ix.letter());
    let tmp = path.with_extension("tmp");
    let r = std::fs::create_dir_all(dir).and_then(|()| {
        let mut f = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
        ix.write_to(&mut f)?;
        std::io::Write::flush(&mut f)?;
        drop(f);
        std::fs::rename(&tmp, &path)
    });
    if r.is_ok() {
        let _ = std::fs::remove_file(dirty_path(dir, ix.letter()));
    }
    if let Err(e) = r {
        tracing::warn!("cache de l'index {}: non écrit : {e}", ix.letter());
        let _ = std::fs::remove_file(&tmp);
    }
}

fn status(vols: &[Vol]) -> String {
    let parts: Vec<String> = vols
        .iter()
        .map(|v| match (&v.index, v.building || v.mft_build.is_some()) {
            (Some(ix), false) if v.mft => format!(
                "{}: {} éléments (MFT)",
                v.letter,
                crate::format::group_thousands(ix.len() as u64)
            ),
            (Some(ix), true) => format!(
                "{}: {} éléments (mise à jour…)",
                v.letter,
                crate::format::group_thousands(ix.len() as u64)
            ),
            (Some(ix), false) => format!(
                "{}: {} éléments",
                v.letter,
                crate::format::group_thousands(ix.len() as u64)
            ),
            (None, true) => format!("{}: indexation…", v.letter),
            (None, false) if v.unloaded => format!("{}: en cache", v.letter),
            (None, false) => format!("{}: indisponible", v.letter),
        })
        .collect();
    format!("Index : {}", parts.join(" · "))
}

fn run(
    cache_dir: PathBuf,
    letters: Vec<char>,
    rx: Receiver<Cmd>,
    tx: Sender<Cmd>,
    latest: &AtomicU64,
    on_event: &dyn Fn(EngineEvent),
) {
    let mut vols: Vec<Vol> = Vec::new();
    for &letter in &letters {
        let root = PathBuf::from(format!("{letter}:\\"));
        let Some((_, serial)) = file_ref(&root) else {
            continue;
        };
        let t = Instant::now();
        let cached = load_cache(&cache_dir, letter, serial);
        let fresh = cached
            .as_ref()
            .is_some_and(|(_, m)| m.elapsed().map(|a| a < CACHE_MAX_AGE).unwrap_or(false))
            && !dirty_path(&cache_dir, letter).exists();
        if let Some((ix, _)) = &cached {
            tracing::info!(volume = %letter, elements = ix.len(), ms = t.elapsed().as_secs_f64() * 1000.0, "index relu depuis le cache");
        }
        vols.push(Vol {
            letter,
            root,
            serial,
            index: cached.map(|(ix, _)| ix),
            building: !fresh,
            pending: Vec::new(),
            stale: false,
            dirty: false,
            rebuilds: 0,
            unloaded: false,
            mft: false,
            mft_build: None,
            mft_pending: Vec::new(),
        });
    }
    on_event(EngineEvent::Status(status(&vols)));
    // Reconstructions, une à la fois (le disque est la ressource limitante).
    let to_build: Vec<(usize, char)> = vols
        .iter()
        .enumerate()
        .filter(|(_, v)| v.building)
        .map(|(i, v)| (i, v.letter))
        .collect();
    spawn_builds(to_build, tx.clone());

    let mut next: Option<Cmd> = None;
    let mut last_query = Instant::now();
    loop {
        // À chaque tour, et pas seulement sans message : le disque change presque en permanence.
        if last_query.elapsed() >= UNLOAD_AFTER {
            unload(&mut vols, &cache_dir);
        }
        let cmd = match next.take() {
            Some(c) => c,
            None => match rx.recv_timeout(Duration::from_secs(15)) {
                Ok(c) => c,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
            },
        };
        match cmd {
            Cmd::Query { text, generation } => {
                // Changements et constructions en attente d'abord ; seule la dernière requête
                // compte.
                let (mut text, mut generation) = (text, generation);
                loop {
                    match rx.try_recv() {
                        Ok(Cmd::Query {
                            text: t,
                            generation: g,
                        }) => (text, generation) = (t, g),
                        Ok(other) => handle(other, &mut vols, &cache_dir, &tx, on_event),
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => return,
                    }
                }
                if generation != latest.load(Ordering::SeqCst) {
                    continue;
                }
                last_query = Instant::now();
                if vols.iter().any(|v| v.unloaded) {
                    reload(&mut vols, &cache_dir, &tx);
                    on_event(EngineEvent::Status(status(&vols)));
                }
                run_query(&vols, &text, generation, latest, on_event);
            }
            Cmd::Release => {
                unload(&mut vols, &cache_dir);
                on_event(EngineEvent::Status(status(&vols)));
            }
            Cmd::Warm => {
                last_query = Instant::now();
                if vols.iter().any(|v| v.unloaded) {
                    reload(&mut vols, &cache_dir, &tx);
                    on_event(EngineEvent::Status(status(&vols)));
                }
            }
            other => {
                handle(other, &mut vols, &cache_dir, &tx, on_event);
                // Les changements arrivent par rafales : on les traite d'un bloc.
                if let Ok(c) = rx.try_recv() {
                    next = Some(c);
                }
            }
        }
    }
}

/// Libère les index inactifs (cache écrit d'abord s'ils ont changé).
fn unload(vols: &mut [Vol], cache_dir: &Path) {
    for v in vols.iter_mut() {
        if v.building || v.unloaded {
            continue;
        }
        let mem = || {
            fx_win::process::memory()
                .map(|m| m.private / 1_048_576)
                .unwrap_or(0)
        };
        let m0 = mem();
        let Some(mut ix) = v.index.take() else { continue };
        if v.dirty {
            save_cache(cache_dir, &mut ix);
            v.dirty = false;
        }
        let m1 = mem();
        drop(ix);
        v.unloaded = true;
        tracing::info!(volume = %v.letter, avant = m0, apres_cache = m1, apres = mem(), "index libéré (inactif)");
    }
}

/// Relit les index libérés et rejoue les changements notés entre-temps.
fn reload(vols: &mut [Vol], cache_dir: &Path, tx: &Sender<Cmd>) {
    for (i, v) in vols.iter_mut().enumerate() {
        if !v.unloaded {
            continue;
        }
        v.unloaded = false;
        match load_cache(cache_dir, v.letter, v.serial) {
            Some((mut ix, _)) if !v.stale => {
                let records = std::mem::take(&mut v.mft_pending);
                if !records.is_empty() {
                    v.set_dirty(cache_dir);
                }
                for r in records {
                    apply_mft(&mut ix, &r);
                }
                let pending = std::mem::take(&mut v.pending);
                if !pending.is_empty() {
                    v.set_dirty(cache_dir);
                }
                let overflow = apply(&mut ix, &v.root, v.serial, pending);
                v.index = Some(ix);
                if overflow {
                    v.building = true;
                    spawn_builds(vec![(i, v.letter)], tx.clone());
                }
            }
            _ => {
                // La surveillance reprend : l'index reconstruit ne vient plus de la MFT.
                v.mft = false;
                v.mft_pending.clear();
                v.pending.clear();
                v.stale = false;
                v.building = true;
                spawn_builds(vec![(i, v.letter)], tx.clone());
            }
        }
    }
}

fn run_query(vols: &[Vol], text: &str, generation: u64, latest: &AtomicU64, on_event: &dyn Fn(EngineEvent)) {
    let t = Instant::now();
    let Some(q) = Query::parse(text) else {
        on_event(EngineEvent::Results {
            generation,
            total: 0,
            rows: Vec::new(),
            millis: 0.0,
        });
        return;
    };
    let indexes: Vec<&VolumeIndex> = vols.iter().filter_map(|v| v.index.as_ref()).collect();
    let cancelled = || latest.load(Ordering::Relaxed) != generation;
    let Some(r) = search(&indexes, &q, RESULT_LIMIT, &cancelled) else {
        return;
    };
    let rows: Vec<SearchRow> = r
        .hits
        .iter()
        .filter_map(|h| {
            let ix = indexes.get(h.vol as usize)?;
            let i = h.item as usize;
            Some(SearchRow {
                name: ix.name(i).to_string(),
                path: ix.path(i)?,
                is_dir: ix.is_dir(i),
                hidden: ix.flags(i) & (crate::search::flag::HIDDEN | crate::search::flag::SYSTEM) != 0,
            })
        })
        .collect();
    on_event(EngineEvent::Results {
        generation,
        total: r.total,
        rows,
        millis: t.elapsed().as_secs_f64() * 1000.0,
    });
}

fn spawn_builds(list: Vec<(usize, char)>, tx: Sender<Cmd>) {
    if list.is_empty() {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("fx-search-build".into())
        .spawn(move || {
            for (vol, letter) in list {
                let t = Instant::now();
                let p = WalkProgress::default();
                let result = build(letter, &p);
                if tx
                    .send(Cmd::Built {
                        vol,
                        result,
                        secs: t.elapsed().as_secs_f64(),
                    })
                    .is_err()
                {
                    return;
                }
            }
        });
    if let Err(e) = spawned {
        tracing::error!("construction de l'index non démarrée : {e}");
    }
}

fn handle(cmd: Cmd, vols: &mut [Vol], cache_dir: &Path, tx: &Sender<Cmd>, on_event: &dyn Fn(EngineEvent)) {
    match cmd {
        Cmd::Query { .. } => {}
        Cmd::Release => unload(vols, cache_dir),
        Cmd::Warm => {}
        Cmd::Changes { vol, changes } => {
            let Some(v) = vols.get_mut(vol) else { return };
            // Volume suivi par le journal USN : la surveillance est redondante.
            if v.mft {
                return;
            }
            if v.building || v.index.is_none() {
                if v.pending.len() + changes.len() > MAX_PENDING {
                    v.pending.clear();
                    v.stale = true;
                } else if !v.stale {
                    v.pending.extend(changes);
                }
                return;
            }
            let overflow = match v.index.as_mut() {
                Some(ix) => apply(ix, &v.root, v.serial, changes),
                None => false,
            };
            v.set_dirty(cache_dir);
            if overflow {
                tracing::info!(volume = %v.letter, "trop de changements : reconstruction de l'index");
                v.building = true;
                spawn_builds(vec![(vol, v.letter)], tx.clone());
                on_event(EngineEvent::Status(status(vols)));
            }
        }
        Cmd::Built { vol, result, secs } => {
            let Some(v) = vols.get_mut(vol) else { return };
            v.building = false;
            if v.mft {
                return; // l'index de la MFT est plus complet et déjà à jour
            }
            let mut again = false;
            match result {
                Ok(mut ix) => {
                    tracing::info!(volume = %v.letter, elements = ix.len(), secs, "index construit");
                    let pending = std::mem::take(&mut v.pending);
                    // Des changements survenus pendant la construction ont été perdus : l'index
                    // sert en attendant, mais il faut recommencer.
                    let lost = std::mem::take(&mut v.stale);
                    let overflow = apply(&mut ix, &v.root, v.serial, pending);
                    again = (lost || overflow) && v.rebuilds < MAX_REBUILDS;
                    v.rebuilds = if again { v.rebuilds + 1 } else { 0 };
                    save_cache(cache_dir, &mut ix);
                    v.index = Some(ix);
                    v.dirty = false;
                }
                Err(e) => tracing::warn!("index {}: {e}", v.letter),
            }
            if again {
                tracing::info!("changements perdus pendant la construction : nouvelle construction");
                rebuild(vols, vol, tx);
            }
            on_event(EngineEvent::Status(status(vols)));
        }
        Cmd::Mft(frame) => handle_mft(frame, vols, cache_dir, tx, on_event),
        Cmd::MftEnded(reason) => {
            tracing::info!("{reason}");
            for i in 0..vols.len() {
                let v = &mut vols[i];
                v.mft_build = None;
                if std::mem::take(&mut v.mft) {
                    // Les changements faits entre la dernière lecture du journal et la reprise de
                    // la surveillance sont perdus.
                    rebuild(vols, i, tx);
                }
            }
            on_event(EngineEvent::Status(format!("{} · {reason}", status(vols))));
        }
    }
}

fn handle_mft(
    frame: Frame,
    vols: &mut [Vol],
    cache_dir: &Path,
    tx: &Sender<Cmd>,
    on_event: &dyn Fn(EngineEvent),
) {
    let letter = match &frame {
        Frame::Begin { letter, .. }
        | Frame::Records { letter, .. }
        | Frame::EndEnum { letter }
        | Frame::Changes { letter, .. }
        | Frame::Error { letter, .. } => *letter,
    };
    let Some(at) = vols.iter().position(|v| v.letter == letter) else {
        return;
    };
    let v = &mut vols[at];
    match frame {
        Frame::Begin {
            serial,
            journal_id,
            next_usn,
            ..
        } => {
            if serial != 0 && serial != v.serial {
                tracing::warn!(volume = %letter, "MFT d'un autre volume : ignorée");
                return;
            }
            let mut ix = VolumeIndex::new(letter);
            ix.meta = IndexMeta {
                serial: v.serial,
                source: 1,
                journal_id,
                next_usn,
            };
            v.mft_build = Some(ix);
            on_event(EngineEvent::Status(status(vols)));
        }
        Frame::Records { records, .. } => {
            if let Some(ix) = v.mft_build.as_mut() {
                for r in &records {
                    apply_mft(ix, r);
                }
            }
        }
        Frame::EndEnum { .. } => {
            let Some(mut ix) = v.mft_build.take() else { return };
            ix.shrink();
            tracing::info!(volume = %letter, elements = ix.len(), "index construit depuis la MFT");
            save_cache(cache_dir, &mut ix);
            v.index = Some(ix);
            v.unloaded = false;
            v.mft = true;
            v.dirty = false;
            v.pending.clear();
            v.mft_pending.clear();
            v.stale = false;
            on_event(EngineEvent::Status(status(vols)));
        }
        Frame::Changes {
            next_usn, records, ..
        } => {
            if !v.mft {
                return;
            }
            match v.index.as_mut() {
                Some(ix) => {
                    for r in &records {
                        apply_mft(ix, r);
                    }
                    ix.meta.next_usn = next_usn;
                    ix.maybe_compact();
                    v.set_dirty(cache_dir);
                }
                None if v.mft_pending.len() + records.len() <= MAX_PENDING => v.mft_pending.extend(records),
                None => {
                    // Trop de changements pendant que l'index était libéré : la surveillance
                    // reprend et l'index sera reconstruit à la relecture.
                    v.mft_pending.clear();
                    v.mft = false;
                    v.stale = true;
                }
            }
        }
        Frame::Error { message, .. } => {
            tracing::warn!(volume = %letter, "MFT illisible : {message}");
            v.mft_build = None;
            if std::mem::take(&mut v.mft) {
                // Journal devenu illisible : l'assistant ne suit plus ce volume.
                v.mft_pending.clear();
                rebuild(vols, at, tx);
            }
            on_event(EngineEvent::Status(format!(
                "{} · {letter}: MFT illisible ({message})",
                status(vols)
            )));
        }
    }
}

/// Suit les renommages de dossiers survenus **plus tard** dans le lot : « `a\\x` créé, puis `a`
/// renommé en `b` » doit être lu `b\\x`, seul chemin qui existe encore.
fn follow_renames(changes: &mut [DirChange]) {
    /// Événements antérieurs réécrits pour un renommage (borne le travail sur un énorme lot).
    const WINDOW: usize = 5000;
    let mut old: Option<Vec<u16>> = None;
    for i in 0..changes.len() {
        let (from, to) = match &changes[i] {
            DirChange::RenamedFrom(rel) => {
                old = Some(rel.clone());
                continue;
            }
            DirChange::RenamedTo(rel) => match old.take() {
                Some(from) => (from, rel.clone()),
                None => continue,
            },
            _ => continue,
        };
        let first = i.saturating_sub(WINDOW);
        for ch in &mut changes[first..i] {
            let (DirChange::Added(rel)
            | DirChange::Removed(rel)
            | DirChange::Modified(rel)
            | DirChange::RenamedFrom(rel)
            | DirChange::RenamedTo(rel)) = ch
            else {
                continue;
            };
            if rel.len() > from.len() && rel.starts_with(&from) && rel[from.len()] == u16::from(b'\\') {
                rel.splice(..from.len(), to.iter().copied());
            }
        }
    }
}

/// Applique des changements signalés par la surveillance. Renvoie `true` s'il faut tout
/// reconstruire (file débordée).
fn apply(ix: &mut VolumeIndex, root: &Path, serial: u32, mut changes: Vec<DirChange>) -> bool {
    /// Élément créé, renommé ou modifié, tel qu'il est maintenant sur le disque.
    struct Present {
        rec: u32,
        full: PathBuf,
        entry: fx_win::listing::OwnedEntry,
        /// Vient d'apparaître sous ce chemin (et pas seulement modifié).
        appeared: bool,
    }
    follow_renames(&mut changes);
    // Suppressions : l'élément et, pour un dossier, ses descendants.
    let mut removed: HashSet<(u32, String)> = HashSet::new();
    // Ancien nom d'un renommage : l'élément seul. Le nouveau nom le réinsère avec le même
    // enregistrement ; ses descendants, qui le désignent par ce numéro, le suivent.
    let mut renamed: HashSet<(u32, String)> = HashSet::new();
    let mut touched: Vec<(Vec<u16>, bool)> = Vec::new();
    for ch in changes {
        let (rel, set) = match ch {
            DirChange::Overflow => return true,
            DirChange::Gone => continue,
            DirChange::Removed(rel) => (rel, &mut removed),
            DirChange::RenamedFrom(rel) => (rel, &mut renamed),
            DirChange::Added(rel) => {
                touched.push((rel, true));
                continue;
            }
            DirChange::RenamedTo(rel) | DirChange::Modified(rel) => {
                touched.push((rel, false));
                continue;
            }
        };
        let full = root.join(OsString::from_wide(&rel));
        let (Some(parent), Some(name)) = (full.parent(), full.file_name()) else {
            continue;
        };
        // Dossier parent supprimé lui aussi : son propre retrait suffit.
        if let Some(p) = record_of_path(parent, serial) {
            set.insert((p, name.to_string_lossy().to_lowercase()));
        }
    }
    let present: Vec<Present> = touched
        .into_iter()
        .filter_map(|(rel, appeared)| {
            let full = root.join(OsString::from_wide(&rel));
            let name: Vec<u16> = std::os::windows::ffi::OsStrExt::encode_wide(full.file_name()?).collect();
            let entry = stat_entry(full.parent()?, &name)?;
            let (r, s) = file_ref(&full)?;
            let rec = record_of(r).filter(|_| s == serial && r != 0)?;
            Some(Present {
                rec,
                full,
                entry,
                appeared,
            })
        })
        .collect();
    let mut seen = std::collections::HashMap::new();
    let gone: HashSet<u32> = ix.remove_named(&removed).into_iter().collect();
    // Un dossier déplacé est signalé comme retiré puis ajouté : ses descendants, qui le désignent
    // par son enregistrement, le suivent. Seuls ceux des dossiers vraiment partis sont retirés.
    let moved: HashSet<u32> = present
        .iter()
        .map(|p| p.rec)
        .filter(|r| gone.contains(r))
        .collect();
    ix.remove_under(&gone.difference(&moved).copied().collect());
    ix.remove_named(&renamed);
    let mut walked: HashSet<u32> = HashSet::new();
    for p in present {
        let Some(parent) = p.full.parent() else { continue };
        let Some(parent_rec) = ensure_dir(ix, parent, serial, &mut seen) else {
            continue;
        };
        let known = ix.contains(p.rec) || moved.contains(&p.rec);
        ix.upsert(p.rec, parent_rec, &p.entry.name, p.entry.attributes);
        // Dossier apparu avec son contenu (restauré de la corbeille, déplacé depuis un endroit non
        // suivi) : Windows ne signale que lui.
        if p.appeared && !known && !add_subtree(ix, &p.full, p.rec, p.entry.attributes, &mut walked) {
            return true;
        }
    }
    ix.maybe_compact();
    false
}

/// Enregistrement du dossier `dir`, en l'indexant avec ses ancêtres manquants (dossiers créés
/// pendant que l'application était fermée, ou avant le démarrage de la surveillance).
fn ensure_dir(
    ix: &mut VolumeIndex,
    dir: &Path,
    serial: u32,
    seen: &mut std::collections::HashMap<PathBuf, u32>,
) -> Option<u32> {
    let Some(up) = dir.parent() else {
        return Some(ROOT_REC);
    };
    if let Some(&rec) = seen.get(dir) {
        return Some(rec);
    }
    let rec = record_of_path(dir, serial)?;
    let parent = ensure_dir(ix, up, serial, seen)?;
    let name = dir.file_name()?;
    // NTFS réutilise les numéros d'enregistrement : un numéro déjà indexé peut désigner un
    // élément supprimé depuis (index relu d'un cache). On vérifie qu'il s'agit bien de ce
    // dossier, sinon on le remplace.
    let wanted = name.to_string_lossy().to_lowercase();
    let matches = ix
        .item(rec)
        .is_some_and(|(p, n, is_dir)| is_dir && p == parent && n.to_lowercase() == wanted);
    if !matches {
        let wide: Vec<u16> = std::os::windows::ffi::OsStrExt::encode_wide(name).collect();
        let entry = stat_entry(up, &wide)?;
        ix.upsert(rec, parent, &entry.name, entry.attributes);
    }
    seen.insert(dir.to_path_buf(), rec);
    Some(rec)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::ffi::OsStrExt;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    /// Index ne contenant que la chaîne des dossiers de `dir` (depuis la racine du volume).
    fn chain_index(dir: &Path) -> Result<(VolumeIndex, PathBuf, u32), String> {
        let letter = dir
            .to_str()
            .and_then(|s| s.chars().next())
            .ok_or("lettre")?
            .to_ascii_uppercase();
        let root = PathBuf::from(format!("{letter}:\\"));
        let (_, serial) = file_ref(&root).ok_or_else(|| format!("racine de {}", dir.display()))?;
        let mut ix = VolumeIndex::new(letter);
        let mut parent = ROOT_REC;
        let mut cur = root.clone();
        let tail = dir
            .strip_prefix(&root)
            .map_err(|e| format!("{e} : {}", dir.display()))?;
        for comp in tail.components() {
            cur.push(comp);
            let rec =
                record_of_path(&cur, serial).ok_or_else(|| format!("référence de {}", cur.display()))?;
            let name: Vec<u16> = comp.as_os_str().encode_wide().collect();
            ix.upsert(rec, parent, &name, 0x10);
            parent = rec;
        }
        Ok((ix, root, serial))
    }

    fn found(ix: &VolumeIndex, text: &str) -> Vec<String> {
        let q = Query::parse(text).expect("requête");
        let r = search(&[ix], &q, 50, &|| false).expect("non annulée");
        r.hits.iter().filter_map(|h| ix.path(h.item as usize)).collect()
    }

    fn rel(root: &Path, p: &Path) -> Vec<u16> {
        p.strip_prefix(root)
            .expect("sous la racine")
            .as_os_str()
            .encode_wide()
            .collect()
    }

    #[test]
    fn mft_and_journal_records_build_and_update_the_index() {
        let rec = |frn: u64, parent: u64, reason: u32, name: &str, attrs: u32| Rec {
            frn: frn | (3 << 48), // numéro de séquence ignoré
            parent: parent | (1 << 48),
            attributes: attrs,
            reason,
            name: name.encode_utf16().collect(),
        };
        let mut ix = VolumeIndex::new('C');
        for r in [
            rec(5, 5, 0, ".", 0x10),    // racine : ignorée
            rec(9, 5, 0, "$Secure", 0), // réservé : ignoré
            rec(100, 5, 0, "Projets", 0x10),
            rec(101, 100, 0, "plan.txt", 0x20),
        ] {
            apply_mft(&mut ix, &r);
        }
        assert_eq!(ix.len(), 2);
        assert_eq!(found(&ix, "plan"), [r"C:\Projets\plan.txt"]);
        // Journal : renommage (ancien nom ignoré, nouveau appliqué), création, suppression.
        apply_mft(&mut ix, &rec(100, 5, 0x1000, "Projets", 0x10));
        apply_mft(&mut ix, &rec(100, 5, 0x2000, "Archives", 0x10));
        assert_eq!(found(&ix, "plan"), [r"C:\Archives\plan.txt"]);
        apply_mft(&mut ix, &rec(102, 100, 0x100, "neuf.md", 0x20));
        assert_eq!(found(&ix, "neuf"), [r"C:\Archives\neuf.md"]);
        apply_mft(&mut ix, &rec(101, 0, 0x200, "", 0)); // suppression : numéro seul
        assert!(found(&ix, "plan").is_empty());
    }

    #[test]
    fn earlier_events_follow_a_later_rename_of_their_folder() {
        use DirChange::*;
        let mut ch = vec![
            Added(wide(r"a\x")),
            Removed(wide(r"a\y")),
            Added(wide(r"ab\z")),
            RenamedFrom(wide("a")),
            RenamedTo(wide("b")),
            Added(wide(r"a\apres")),
        ];
        follow_renames(&mut ch);
        assert_eq!(
            ch,
            [
                Added(wide(r"b\x")),
                Removed(wide(r"b\y")),
                Added(wide(r"ab\z")),
                RenamedFrom(wide("a")),
                RenamedTo(wide("b")),
                Added(wide(r"a\apres")),
            ]
        );
    }

    #[test]
    fn a_moved_folder_keeps_its_content() -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::tempdir()?;
        let dir = std::fs::canonicalize(tmp.path())?;
        let dir = PathBuf::from(dir.to_string_lossy().trim_start_matches(r"\\?\"));
        let (mut ix, root, serial) = chain_index(&dir)?;
        let (from, to) = (dir.join("depart"), dir.join("arrivee"));
        std::fs::create_dir_all(from.join(r"lot\fond"))?;
        std::fs::create_dir(&to)?;
        std::fs::write(from.join(r"lot\fond\pièce-unique.txt"), b"x")?;
        // Dossier jamais vu, signalé seul : son contenu est lu avec lui.
        let added = |p: &Path| DirChange::Added(rel(&root, p));
        assert!(!apply(&mut ix, &root, serial, vec![added(&from), added(&to)]));
        assert_eq!(found(&ix, "pièce-unique").len(), 1);
        // Déplacement : Windows signale un retrait et un ajout du seul dossier.
        std::fs::rename(from.join("lot"), to.join("lot"))?;
        let moved = vec![
            DirChange::Removed(rel(&root, &from.join("lot"))),
            added(&to.join("lot")),
        ];
        assert!(!apply(&mut ix, &root, serial, moved));
        let expected = to.join(r"lot\fond\pièce-unique.txt").display().to_string();
        assert_eq!(found(&ix, "pièce-unique"), [expected.as_str()]);
        // Même chose si le retrait et l'ajout arrivent dans deux lots.
        apply(&mut ix, &root, serial, vec![DirChange::Removed(rel(&root, &to))]);
        assert!(found(&ix, "pièce-unique").is_empty());
        apply(&mut ix, &root, serial, vec![added(&to)]);
        assert_eq!(found(&ix, "pièce-unique"), [expected]);
        Ok(())
    }

    #[test]
    fn a_changed_index_leaves_a_mark_until_saved() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let mut ix = VolumeIndex::new('Q');
        save_cache(dir.path(), &mut ix);
        let mark = dirty_path(dir.path(), 'Q');
        assert!(!mark.exists());
        let mut v = Vol {
            letter: 'Q',
            root: PathBuf::from("Q:\\"),
            serial: 0,
            index: None,
            building: false,
            pending: Vec::new(),
            stale: false,
            dirty: false,
            rebuilds: 0,
            unloaded: false,
            mft: false,
            mft_build: None,
            mft_pending: Vec::new(),
        };
        v.set_dirty(dir.path());
        assert!(v.dirty && mark.exists());
        save_cache(dir.path(), &mut ix);
        assert!(!mark.exists());
        Ok(())
    }

    #[test]
    fn live_changes_update_the_index() -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::tempdir()?;
        let dir = std::fs::canonicalize(tmp.path())?;
        let dir = PathBuf::from(dir.to_string_lossy().trim_start_matches(r"\\?\"));
        // Le dossier temporaire lui-même n'est pas indexé (comme un dossier créé pendant que
        // l'application était fermée) : il est ajouté avec son premier contenu.
        let (_, root, serial) = chain_index(&dir)?;
        let (mut ix, _, _) = chain_index(dir.parent().ok_or("parent")?)?;
        let sub = dir.join("Projet Zéphyr");
        std::fs::create_dir(&sub)?;
        let file = sub.join("notes-zephyrine.txt");
        std::fs::write(&file, b"x")?;
        // Numéro d'enregistrement réutilisé : l'index (relu d'un cache périmé) le croit encore
        // attribué à un fichier supprimé depuis.
        let sub_rec = record_of_path(&sub, serial).ok_or("enregistrement")?;
        ix.upsert(sub_rec, ROOT_REC, &wide("ancien-fichier.json"), 0x20);
        apply(
            &mut ix,
            &root,
            serial,
            // Seule la création du fichier est signalée (dossier créé avant la surveillance) :
            // le dossier est ajouté, et l'élément périmé remplacé, en remontant les parents.
            vec![DirChange::Added(rel(&root, &file))],
        );
        assert_eq!(found(&ix, "zephyrine"), [file.display().to_string()]);

        // Renommage du dossier : le chemin du fichier suit sans autre événement.
        let renamed = dir.join("Archive Zéphyr");
        std::fs::rename(&sub, &renamed)?;
        apply(
            &mut ix,
            &root,
            serial,
            vec![
                DirChange::RenamedFrom(rel(&root, &sub)),
                DirChange::RenamedTo(rel(&root, &renamed)),
            ],
        );
        assert_eq!(
            found(&ix, "zephyrine"),
            [renamed.join("notes-zephyrine.txt").display().to_string()]
        );
        assert_eq!(found(&ix, "projet zéphyr"), Vec::<String>::new());

        // Suppression du dossier : ses descendants disparaissent aussi.
        std::fs::remove_dir_all(&renamed)?;
        apply(
            &mut ix,
            &root,
            serial,
            vec![DirChange::Removed(rel(&root, &renamed))],
        );
        assert!(found(&ix, "zéphyr").is_empty());
        assert!(found(&ix, "zephyrine").is_empty());
        assert!(found(&ix, "ancien-fichier").is_empty(), "élément périmé remplacé");
        Ok(())
    }
}
