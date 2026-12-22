//! Opérations sur les fichiers via `IFileOperation` : corbeille, annulation dans l'Explorateur,
//! conflits, élévation et progression gérés par Windows.
//!
//! Aucune opération destructive de l'application ne contourne ce module.
//!
//! Chaque opération renvoie, si possible, son opération inverse ([`OpOutcome::undo`]) : c'est
//! ce qui alimente l'annulation (Ctrl+Z) et le rétablissement (Ctrl+R / Ctrl+Y) de l'application.

use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use windows::Win32::Foundation::{E_FAIL, ERROR_CANCELLED, HWND};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, MOVE_FILE_FLAGS, MoveFileExW,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, IDataObject};
use windows::Win32::UI::Shell::{
    COPYENGINE_E_USER_CANCELLED, FILEOPERATION_FLAGS, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOCONFIRMMKDIR,
    FOF_NOERRORUI, FOF_RENAMEONCOLLISION, FOF_SILENT, FOFX_RECYCLEONDELETE, FileOperation, IFileOperation,
    IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem, IShellItemArray,
    SHCNE_RENAMEFOLDER, SHCNE_RENAMEITEM, SHCNF_PATHW, SHChangeNotify, SHCreateItemFromParsingName,
    SHCreateShellItemArrayFromIDLists, SIGDN_FILESYSPATH,
};
use windows::core::{HRESULT, PCWSTR, Ref, implement};

use crate::path::{exists, shell_path, verbatim_wide, wide_nul};
use crate::pidl::Pidl;

/// Opération demandée.
#[derive(Clone, Debug)]
pub enum FileOp {
    /// Vers la corbeille, ou définitive (Windows demande alors confirmation).
    Delete {
        items: Vec<PathBuf>,
        permanent: bool,
    },
    Rename {
        item: PathBuf,
        new_name: OsString,
    },
    /// Crée un dossier ; un suffixe « (2) » est ajouté en cas de collision.
    NewFolder {
        parent: PathBuf,
        name: OsString,
    },
    /// Crée un fichier vide ; un suffixe « (2) » est ajouté en cas de collision.
    NewFile {
        parent: PathBuf,
        name: OsString,
    },
    Copy {
        items: Vec<PathBuf>,
        dest: PathBuf,
    },
    Move {
        items: Vec<PathBuf>,
        dest: PathBuf,
    },
    /// Déplace chaque élément `(source, cible)` vers son chemin complet `cible` (dossier et nom).
    /// Sert à annuler un déplacement ou à le rétablir.
    MoveTo {
        pairs: Vec<(PathBuf, PathBuf)>,
    },
    /// Restaure des éléments de la corbeille : `(élément dans la corbeille, chemin d'origine)`.
    /// Sert à annuler une mise à la corbeille.
    Restore {
        pairs: Vec<(PathBuf, PathBuf)>,
    },
}

impl FileOp {
    /// Éléments que l'opération déplace, renomme ou supprime.
    pub fn moved_items(&self) -> Vec<&Path> {
        match self {
            FileOp::Rename { item, .. } => vec![item],
            FileOp::Delete { items, .. } | FileOp::Move { items, .. } => {
                items.iter().map(PathBuf::as_path).collect()
            }
            FileOp::MoveTo { pairs } => pairs.iter().map(|(from, _)| from.as_path()).collect(),
            _ => Vec::new(),
        }
    }

    /// Ce qui reste à faire de cette opération après un échec ou un arrêt en cours de route : les
    /// éléments encore à leur place de départ. `None` : plus rien à retenter. Lit le disque.
    pub fn remaining(&self) -> Option<FileOp> {
        let pairs = |p: &[(PathBuf, PathBuf)]| -> Vec<(PathBuf, PathBuf)> {
            p.iter().filter(|(from, _)| exists(from)).cloned().collect()
        };
        match self {
            FileOp::Delete { items, permanent } => {
                let items: Vec<PathBuf> = items.iter().filter(|i| exists(i)).cloned().collect();
                (!items.is_empty()).then_some(FileOp::Delete {
                    items,
                    permanent: *permanent,
                })
            }
            FileOp::MoveTo { pairs: p } => {
                let pairs = pairs(p);
                (!pairs.is_empty()).then_some(FileOp::MoveTo { pairs })
            }
            FileOp::Restore { pairs: p } => {
                let pairs = pairs(p);
                (!pairs.is_empty()).then_some(FileOp::Restore { pairs })
            }
            FileOp::Rename { item, .. } => exists(item).then(|| self.clone()),
            _ => None,
        }
    }
}

/// Options d'exécution.
#[derive(Clone, Copy, Debug, Default)]
pub struct OpOptions {
    /// HWND parent des dialogues (progression, conflits, confirmation).
    pub owner: isize,
    /// Pour les tests : aucune interface (ni progression, ni confirmation, ni erreur).
    pub silent: bool,
}

/// Résultat d'une opération.
#[derive(Clone, Debug, Default)]
pub struct OpOutcome {
    /// L'utilisateur a annulé tout ou partie de l'opération.
    pub aborted: bool,
    /// Éléments créés (nouveau dossier, copies, éléments renommés, déplacés ou restaurés).
    pub created: Vec<PathBuf>,
    /// Opération qui défait ce qui a réellement été fait (`None` : rien à défaire, ou opération
    /// irréversible comme une suppression définitive).
    pub undo: Option<FileOp>,
    /// Remarque à afficher (échec partiel).
    pub note: Option<String>,
}

fn shell_item(path: &Path) -> windows::core::Result<IShellItem> {
    let wide = shell_path(path)?;
    // SAFETY: chaîne terminée par un nul vivante pendant l'appel.
    unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None) }
}

fn item_array(paths: &[PathBuf]) -> windows::core::Result<IShellItemArray> {
    let pidls = paths
        .iter()
        .map(|p| Pidl::parse(p))
        .collect::<windows::core::Result<Vec<_>>>()?;
    let raw: Vec<_> = pidls.iter().map(|p| p.as_ptr()).collect();
    // SAFETY: PIDL absolus valides, possédés par `pidls` jusqu'au retour (l'API les copie).
    unsafe { SHCreateShellItemArrayFromIDLists(&raw) }
}

/// Chemin d'un élément du Shell (`None` pour un élément absent ou virtuel).
fn path_of(item: Ref<'_, IShellItem>) -> Option<PathBuf> {
    let item = item.as_ref()?;
    // SAFETY: interface COM valide fournie par l'appelant ; la chaîne renvoyée est allouée par
    // le Shell et libérée par CoTaskMemFree après copie.
    unsafe {
        let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

/// Journal d'une opération, rempli par le récepteur de progression.
#[derive(Default)]
struct Log {
    /// Éléments créés (pour la sélection après l'opération).
    created: Vec<PathBuf>,
    /// `(source, résultat)` : élément renommé, déplacé, copié ou mis à la corbeille.
    pairs: Vec<(PathBuf, PathBuf)>,
    /// Cibles qui existaient avant d'être remplacées ou fusionnées : jamais défaites, pour ne
    /// pas toucher à ce qui était là avant l'opération.
    preexisting: HashSet<PathBuf>,
}

/// Récepteur de progression : collecte les éléments créés et les correspondances
/// source → résultat.
#[implement(IFileOperationProgressSink)]
struct Sink {
    log: Rc<RefCell<Log>>,
}

impl Sink {
    fn record(&self, source: Ref<'_, IShellItem>, created: Ref<'_, IShellItem>, hr: HRESULT) {
        if !hr.is_ok() {
            return;
        }
        let Some(created) = path_of(created) else { return };
        let mut log = self.log.borrow_mut();
        log.created.push(created.clone());
        if let Some(source) = path_of(source)
            && !log.preexisting.contains(&created)
        {
            log.pairs.push((source, created));
        }
    }

    /// Avant une copie ou un déplacement : la cible existe-t-elle déjà (remplacement, fusion) ?
    fn check_target(&self, item: Ref<'_, IShellItem>, folder: Ref<'_, IShellItem>, name: &PCWSTR) {
        let Some(folder) = path_of(folder) else { return };
        // Nom de la cible : celui imposé par l'opération, sinon (pointeur nul ou chaîne vide)
        // celui de l'élément.
        let given = if name.is_null() {
            None
        } else {
            // SAFETY: chaîne terminée par un nul fournie par le Shell pour la durée de l'appel.
            unsafe { name.to_string() }.ok().filter(|n| !n.is_empty())
        };
        let name = given
            .map(OsString::from)
            .or_else(|| path_of(item).and_then(|p| p.file_name().map(OsString::from)));
        let Some(name) = name else { return };
        let target = folder.join(name);
        if std::fs::symlink_metadata(&target).is_ok() {
            self.log.borrow_mut().preexisting.insert(target);
        }
    }
}

#[allow(non_snake_case)]
impl IFileOperationProgressSink_Impl for Sink_Impl {
    fn StartOperations(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _: u32,
        item: Ref<IShellItem>,
        _: &PCWSTR,
        hr: HRESULT,
        created: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        self.record(item, created, hr);
        Ok(())
    }
    fn PreMoveItem(
        &self,
        _: u32,
        item: Ref<IShellItem>,
        folder: Ref<IShellItem>,
        name: &PCWSTR,
    ) -> windows::core::Result<()> {
        self.check_target(item, folder, name);
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _: u32,
        item: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        hr: HRESULT,
        created: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        self.record(item, created, hr);
        Ok(())
    }
    fn PreCopyItem(
        &self,
        _: u32,
        item: Ref<IShellItem>,
        folder: Ref<IShellItem>,
        name: &PCWSTR,
    ) -> windows::core::Result<()> {
        self.check_target(item, folder, name);
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _: u32,
        item: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        hr: HRESULT,
        created: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        self.record(item, created, hr);
        Ok(())
    }
    fn PreDeleteItem(&self, _: u32, _: Ref<IShellItem>) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostDeleteItem(
        &self,
        _: u32,
        item: Ref<IShellItem>,
        hr: HRESULT,
        recycled: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        // `recycled` : l'élément dans la corbeille (nul si la suppression est définitive).
        if hr.is_ok()
            && let (Some(source), Some(recycled)) = (path_of(item), path_of(recycled))
        {
            self.log.borrow_mut().pairs.push((source, recycled));
        }
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        hr: HRESULT,
        created: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        if hr.is_ok()
            && let Some(created) = path_of(created)
        {
            self.log.borrow_mut().created.push(created);
        }
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
}

/// Source d'une copie ou d'un déplacement : chemins, ou objet de données (presse-papiers,
/// glisser-déposer), qui permet aussi de copier des éléments virtuels.
pub enum Source<'a> {
    Paths(&'a [PathBuf]),
    Data(&'a IDataObject),
}

fn new_operation(opts: OpOptions, extra: FILEOPERATION_FLAGS) -> windows::core::Result<IFileOperation> {
    // SAFETY: création d'un objet COM in-process sur un thread initialisé (exigence documentée
    // de `perform`).
    let fo: IFileOperation = unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL)? };
    let mut flags = FOF_NOCONFIRMMKDIR | extra;
    if opts.silent {
        flags |= FOF_SILENT | FOF_NOCONFIRMATION | FOF_NOERRORUI;
    }
    // SAFETY: appels de configuration sur un objet COM valide.
    unsafe {
        if opts.owner != 0 {
            fo.SetOwnerWindow(HWND(opts.owner as *mut _))?;
        }
        fo.SetOperationFlags(flags)?;
    }
    Ok(fo)
}

/// Ce que l'opération a fait : éléments créés et correspondances source → résultat (éléments
/// de premier niveau seulement : le contenu d'un dossier suit son dossier).
struct Done {
    aborted: bool,
    created: Vec<PathBuf>,
    pairs: Vec<(PathBuf, PathBuf)>,
    /// Erreur survenue après avoir déjà fait une partie du travail.
    error: Option<String>,
}

impl Done {
    fn outcome(self, undo: Option<FileOp>) -> OpOutcome {
        OpOutcome {
            aborted: self.aborted,
            created: self.created,
            undo,
            note: self.error.map(|e| format!("opération incomplète : {e}")),
        }
    }
}

/// Remarque sur les éléments ignorés parce qu'ils n'existent plus.
fn missing_note(missing: usize) -> Option<String> {
    match missing {
        0 => None,
        1 => Some("1 élément n'existe plus".into()),
        n => Some(format!("{n} éléments n'existent plus")),
    }
}

/// Réunit deux remarques.
fn join_notes(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(a), Some(b)) => Some(format!("{a} ; {b}")),
        (a, b) => a.or(b),
    }
}

/// Crée `dir` et ses parents manquants ; renvoie ceux qui ont été créés, du plus haut au plus bas.
fn create_missing(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut missing: Vec<PathBuf> = dir
        .ancestors()
        .take_while(|a| !exists(a))
        .map(Path::to_path_buf)
        .collect();
    missing.reverse();
    std::fs::create_dir_all(dir)?;
    Ok(missing)
}

/// Retire les paires dont la source est dans le dossier d'une autre paire.
fn top_level(pairs: Vec<(PathBuf, PathBuf)>) -> Vec<(PathBuf, PathBuf)> {
    let sources: HashSet<PathBuf> = pairs.iter().map(|(s, _)| s.clone()).collect();
    pairs
        .into_iter()
        .filter(|(s, _)| !s.ancestors().skip(1).any(|a| sources.contains(a)))
        .collect()
}

fn run(fo: &IFileOperation) -> windows::core::Result<Done> {
    let log = Rc::new(RefCell::new(Log::default()));
    let sink: IFileOperationProgressSink = Sink { log: log.clone() }.into();
    // SAFETY: objets COM valides ; le cookie d'abonnement est libéré par Unadvise.
    let (performed, aborted) = unsafe {
        let cookie = fo.Advise(&sink)?;
        let performed = fo.PerformOperations();
        let _ = fo.Unadvise(cookie);
        let aborted = fo.GetAnyOperationsAborted().map(|b| b.as_bool()).unwrap_or(false);
        (performed, aborted)
    };
    let log = log.take();
    let cancelled = |e: &windows::core::Error| {
        e.code() == COPYENGINE_E_USER_CANCELLED || e.code() == ERROR_CANCELLED.to_hresult()
    };
    match performed {
        Ok(()) => Ok(Done {
            aborted,
            created: log.created,
            pairs: top_level(log.pairs),
            error: None,
        }),
        // Annulée en cours de route : ce qui a déjà été fait reste annulable.
        Err(e) if cancelled(&e) => Ok(Done {
            aborted: true,
            created: Vec::new(),
            pairs: top_level(log.pairs),
            error: None,
        }),
        // Échec en cours de route : même chose, avec une remarque.
        Err(e) if !log.pairs.is_empty() => Ok(Done {
            aborted,
            created: log.created,
            pairs: top_level(log.pairs),
            error: Some(e.message()),
        }),
        Err(e) => Err(e),
    }
}

/// Inverse d'une mise à la corbeille : restaurer les éléments.
fn undo_recycle(pairs: Vec<(PathBuf, PathBuf)>) -> Option<FileOp> {
    let pairs: Vec<_> = pairs.into_iter().map(|(orig, bin)| (bin, orig)).collect();
    (!pairs.is_empty()).then_some(FileOp::Restore { pairs })
}

/// Inverse d'une création (copie, nouvel élément, restauration) : mettre à la corbeille.
fn undo_create(items: Vec<PathBuf>) -> Option<FileOp> {
    (!items.is_empty()).then_some(FileOp::Delete {
        items,
        permanent: false,
    })
}

/// Inverse d'un déplacement : remettre chaque élément à sa place, sous son ancien nom.
fn undo_move(pairs: Vec<(PathBuf, PathBuf)>) -> Option<FileOp> {
    let pairs: Vec<_> = pairs.into_iter().map(|(from, to)| (to, from)).collect();
    (!pairs.is_empty()).then_some(FileOp::MoveTo { pairs })
}

/// Exécute `op`. À appeler sur un thread STA initialisé (COM ou OLE), hors du thread
/// d'interface : l'opération peut durer et afficher des dialogues.
pub fn perform(op: &FileOp, opts: OpOptions) -> windows::core::Result<OpOutcome> {
    match op {
        FileOp::Delete { items, permanent } => {
            let extra = if *permanent {
                FILEOPERATION_FLAGS(0)
            } else {
                FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE
            };
            // Un élément déjà disparu ne doit pas empêcher de supprimer les autres.
            let (present, missing): (Vec<PathBuf>, Vec<PathBuf>) =
                items.iter().cloned().partition(|i| exists(i));
            if present.is_empty() {
                return Err(windows::core::Error::new(E_FAIL, "l'élément n'existe plus"));
            }
            let fo = new_operation(opts, extra)?;
            let array = item_array(&present)?;
            // SAFETY: objets COM valides.
            unsafe { fo.DeleteItems(&array)? };
            let done = run(&fo)?;
            let undo = if *permanent {
                None
            } else {
                undo_recycle(done.pairs.clone())
            };
            let mut out = done.outcome(undo);
            out.note = join_notes(missing_note(missing.len()), out.note);
            Ok(out)
        }
        FileOp::Rename { item, new_name } => {
            let fo = new_operation(opts, FOF_ALLOWUNDO)?;
            let it = shell_item(item)?;
            let name = wide_nul(new_name);
            // SAFETY: objets COM valides, chaîne terminée par un nul vivante jusqu'au retour de
            // PerformOperations (dans `run`).
            unsafe { fo.RenameItem(&it, PCWSTR(name.as_ptr()), None)? };
            let done = run(&fo)?;
            let undo = done.pairs.first().and_then(|(old, new)| {
                Some(FileOp::Rename {
                    item: new.clone(),
                    new_name: old.file_name()?.to_os_string(),
                })
            });
            Ok(done.outcome(undo))
        }
        FileOp::NewFolder { parent, name } => {
            let fo = new_operation(opts, FOF_ALLOWUNDO | FOF_RENAMEONCOLLISION)?;
            let dest = shell_item(parent)?;
            let name = wide_nul(name);
            // SAFETY: voir Rename.
            unsafe {
                fo.NewItem(
                    &dest,
                    FILE_ATTRIBUTE_DIRECTORY.0,
                    PCWSTR(name.as_ptr()),
                    PCWSTR::null(),
                    None,
                )?
            };
            let done = run(&fo)?;
            let undo = undo_create(done.created.clone());
            Ok(done.outcome(undo))
        }
        FileOp::NewFile { parent, name } => {
            let fo = new_operation(opts, FOF_ALLOWUNDO | FOF_RENAMEONCOLLISION)?;
            let dest = shell_item(parent)?;
            let name = wide_nul(name);
            // SAFETY: voir Rename.
            unsafe {
                fo.NewItem(
                    &dest,
                    FILE_ATTRIBUTE_NORMAL.0,
                    PCWSTR(name.as_ptr()),
                    PCWSTR::null(),
                    None,
                )?
            };
            let done = run(&fo)?;
            let undo = undo_create(done.created.clone());
            Ok(done.outcome(undo))
        }
        FileOp::Copy { items, dest } => copy_or_move(Source::Paths(items), dest, false, opts),
        FileOp::Move { items, dest } => copy_or_move(Source::Paths(items), dest, true, opts),
        FileOp::MoveTo { pairs } => move_to(pairs, opts),
        FileOp::Restore { pairs } => restore(pairs),
    }
}

/// Déplace chaque `(source, cible)` vers le chemin complet `cible`.
///
/// Les sources disparues sont ignorées avec une remarque. Un dossier de destination qui n'existe
/// plus est recréé : c'est le cas quand on annule un déplacement qui avait fusionné deux dossiers.
fn move_to(pairs: &[(PathBuf, PathBuf)], opts: OpOptions) -> windows::core::Result<OpOutcome> {
    let (present, missing): (Vec<_>, Vec<_>) = pairs.iter().partition(|(from, _)| exists(from));
    if present.is_empty() {
        return Err(windows::core::Error::new(
            E_FAIL,
            "les éléments à déplacer n'existent plus",
        ));
    }
    let fo = new_operation(opts, FOF_ALLOWUNDO)?;
    // Les noms doivent vivre jusqu'à la fin de PerformOperations (dans `run`).
    let names: Vec<Vec<u16>> = present
        .iter()
        .map(|(_, to)| wide_nul(to.file_name().unwrap_or_default()))
        .collect();
    let mut created_dirs: Vec<PathBuf> = Vec::new();
    let result = (|| {
        for ((from, to), name) in present.iter().zip(&names) {
            let Some(folder) = to.parent() else { continue };
            if name.len() <= 1 {
                continue;
            }
            let made =
                create_missing(folder).map_err(|e| windows::core::Error::new(E_FAIL, e.to_string()))?;
            created_dirs.extend(made);
            let item = shell_item(from)?;
            let folder = shell_item(folder)?;
            // SAFETY: objets COM valides, nom terminé par un nul vivant jusqu'à la fin de `run`.
            unsafe { fo.MoveItem(&item, &folder, PCWSTR(name.as_ptr()), None)? };
        }
        run(&fo)
    })();
    drop(names);
    // Rien n'est arrivé dans un dossier recréé (annulation, échec) : on le retire. `remove_dir`
    // refuse un dossier qui n'est pas vide.
    for d in created_dirs.iter().rev() {
        let _ = std::fs::remove_dir(d);
    }
    let done = result?;
    let undo = undo_move(done.pairs.clone());
    let mut out = done.outcome(undo);
    out.note = join_notes(missing_note(missing.len()), out.note);
    Ok(out)
}

/// Restaure des éléments de la corbeille vers leur chemin d'origine.
///
/// Un élément mis à la corbeille est le fichier (ou dossier) `$R…` d'un dossier `$Recycle.Bin`
/// du même volume, accompagné d'un fichier `$I…` qui décrit son origine : la restauration le
/// renomme vers son chemin d'origine, sans jamais écraser un élément existant, puis supprime
/// le `$I…`.
fn restore(pairs: &[(PathBuf, PathBuf)]) -> windows::core::Result<OpOutcome> {
    let mut restored = Vec::new();
    let mut errors = Vec::new();
    for (bin, orig) in pairs {
        match restore_one(bin, orig) {
            Ok(()) => restored.push(orig.clone()),
            Err(e) => {
                let name = orig.file_name().unwrap_or(orig.as_os_str()).to_string_lossy();
                tracing::warn!("restauration de {} : {e}", orig.display());
                errors.push(format!("« {name} » : {e}"));
            }
        }
    }
    if restored.is_empty() && !errors.is_empty() {
        return Err(windows::core::Error::new(E_FAIL, errors.join(" ; ")));
    }
    Ok(OpOutcome {
        aborted: false,
        created: restored.clone(),
        undo: undo_create(restored),
        note: (!errors.is_empty()).then(|| format!("non restauré : {}", errors.join(" ; "))),
    })
}

fn restore_one(bin: &Path, orig: &Path) -> Result<(), String> {
    if std::fs::symlink_metadata(orig).is_ok() {
        return Err("un élément du même nom existe déjà".into());
    }
    if std::fs::symlink_metadata(bin).is_err() {
        return Err("l'élément n'est plus dans la corbeille".into());
    }
    if let Some(parent) = orig.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let from = verbatim_wide(bin).map_err(|e| e.to_string())?;
    let to = verbatim_wide(orig).map_err(|e| e.to_string())?;
    // SAFETY: chemins terminés par un nul vivants pendant l'appel. Sans
    // MOVEFILE_REPLACE_EXISTING : n'écrase jamais un élément apparu entre-temps.
    unsafe { MoveFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), MOVE_FILE_FLAGS(0)) }
        .map_err(|e| e.message())?;
    // Fiche `$I…` associée au `$R…` : sans elle, la corbeille n'affiche pas d'entrée fantôme.
    if let Some(name) = bin.file_name().and_then(|n| n.to_str())
        && let Some(rest) = name.strip_prefix("$R")
    {
        let _ = std::fs::remove_file(bin.with_file_name(format!("$I{rest}")));
    }
    let event = if std::fs::metadata(orig).is_ok_and(|m| m.is_dir()) {
        SHCNE_RENAMEFOLDER
    } else {
        SHCNE_RENAMEITEM
    };
    let (old, new) = (wide_nul(bin.as_os_str()), wide_nul(orig.as_os_str()));
    // SAFETY: chemins terminés par un nul vivants pendant l'appel (notification synchrone).
    unsafe {
        SHChangeNotify(
            event,
            SHCNF_PATHW,
            Some(old.as_ptr().cast()),
            Some(new.as_ptr().cast()),
        )
    };
    Ok(())
}

/// Tous ces éléments (au moins un) sont-ils directement dans `dest` ? Le Shell et l'application
/// n'écrivent pas toujours un chemin de la même façon : la casse est ignorée.
fn all_from(items: &[PathBuf], dest: &Path) -> bool {
    let key = |p: &Path| {
        shell_path(p)
            .ok()
            .map(|w| String::from_utf16_lossy(&w).to_lowercase())
    };
    let Some(dest) = key(dest) else { return false };
    !items.is_empty()
        && items
            .iter()
            .all(|i| i.parent().and_then(key).is_some_and(|p| p == dest))
}

/// Copie ou déplace `source` dans `dest`. Si tous les éléments viennent déjà de `dest`, les
/// copies sont renommées (« - Copie ») au lieu de provoquer un conflit, comme dans l'Explorateur.
pub fn copy_or_move(
    source: Source<'_>,
    dest: &Path,
    is_move: bool,
    opts: OpOptions,
) -> windows::core::Result<OpOutcome> {
    let same_folder = match &source {
        Source::Paths(p) => all_from(p, dest),
        Source::Data(d) => all_from(&crate::dragdrop::files_of(d), dest),
    };
    if is_move && same_folder {
        return Ok(OpOutcome::default()); // déplacer un élément sur place : rien à faire
    }
    let extra = if same_folder {
        FOF_ALLOWUNDO | FOF_RENAMEONCOLLISION
    } else {
        FOF_ALLOWUNDO
    };
    let fo = new_operation(opts, extra)?;
    let dest = shell_item(dest)?;
    // SAFETY: objets COM valides.
    unsafe {
        match source {
            Source::Paths(p) => {
                let array = item_array(p)?;
                if is_move {
                    fo.MoveItems(&array, &dest)?
                } else {
                    fo.CopyItems(&array, &dest)?
                }
            }
            Source::Data(d) => {
                if is_move {
                    fo.MoveItems(d, &dest)?
                } else {
                    fo.CopyItems(d, &dest)?
                }
            }
        }
    }
    let done = run(&fo)?;
    let undo = if is_move {
        undo_move(done.pairs.clone())
    } else {
        undo_create(done.pairs.iter().map(|(_, copy)| copy.clone()).collect())
    };
    Ok(done.outcome(undo))
}
