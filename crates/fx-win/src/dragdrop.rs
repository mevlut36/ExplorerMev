//! Glisser-déposer OLE, interopérable avec l'Explorateur et les autres applications.
//!
//! - Cible : [`register`] enregistre un `IDropTarget` sur la fenêtre (thread d'interface, qui
//!   doit être initialisé par [`crate::com::OleApartment`]). Les images de glissement du Shell
//!   sont affichées via `IDropTargetHelper`.
//! - Source : [`drag_files`] lance `SHDoDragDrop` avec l'objet de données du Shell. La boucle
//!   modale d'OLE exige le thread qui possède la souris, c'est-à-dire le thread d'interface.

use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{E_FAIL, HWND, POINT, POINTL, S_OK, WAIT_OBJECT_0};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL,
};
use windows::Win32::System::Ole::{
    CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE, IDropTarget,
    IDropTarget_Impl, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop,
};
use windows::Win32::System::SystemServices::{MK_CONTROL, MK_SHIFT, MODIFIERKEYS_FLAGS};

/// `MK_ALT` (oleidl.h) : touche Alt pendant un glisser-déposer, absente du crate `windows`.
const MK_ALT: MODIFIERKEYS_FLAGS = MODIFIERKEYS_FLAGS(0x20);
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent};
use windows::Win32::UI::Shell::{
    CLSID_DragDropHelper, DragQueryFileW, HDROP, IDataObjectAsyncCapability, IDropTargetHelper, SHDoDragDrop,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW,
    PostQuitMessage, QS_ALLINPUT, TranslateMessage, WM_QUIT,
};
use windows::core::{AgileReference, Interface, PCWSTR, Ref, implement, w};

use crate::handle::OwnedHandle;
use crate::pidl::ui_object_of;

/// Effets possibles, en bits `DROPEFFECT_*`.
pub const EFFECT_NONE: u32 = DROPEFFECT_NONE.0;
pub const EFFECT_COPY: u32 = DROPEFFECT_COPY.0;
pub const EFFECT_MOVE: u32 = DROPEFFECT_MOVE.0;
pub const EFFECT_LINK: u32 = DROPEFFECT_LINK.0;

/// Ce que la fenêtre décide pendant un glisser-déposer entrant. Coordonnées en pixels
/// physiques, relatives à la zone client.
pub trait DropHandler {
    /// Survol : renvoie la destination proposée (dossier survolé ou courant), ou `None`.
    fn hover(&self, x: i32, y: i32) -> Option<PathBuf>;
    fn leave(&self);
    /// Dépôt de `paths` dans `dest` avec l'effet choisi. `completion` doit être rendu
    /// ([`DropCompletion::finish`]) quand la copie ou le déplacement est terminé : la source
    /// garde ses fichiers jusque-là.
    fn drop_files(&self, dest: PathBuf, paths: Vec<PathBuf>, effect: u32, completion: DropCompletion);
}

/// Fin d'un dépôt, à signaler à la source du glisser-déposer.
///
/// Un archiveur, par exemple, extrait dans un dossier temporaire qu'il supprime dès que le dépôt
/// est terminé. Si la source accepte les dépôts asynchrones, elle est prévenue à la fin de
/// l'opération ; sinon la cible ne répond qu'à ce moment-là (en continuant de traiter les
/// messages de la fenêtre). Abandonné sans `finish`, un `DropCompletion` signale un échec.
pub struct DropCompletion {
    done: Option<std::sync::Arc<Event>>,
    source: Option<AgileReference<IDataObjectAsyncCapability>>,
    effect: u32,
}

/// Événement noyau partagé entre le thread qui attend et celui de l'opération.
struct Event {
    handle: OwnedHandle,
    /// L'opération a réussi (à lire une fois l'événement signalé).
    ok: AtomicBool,
}

// SAFETY: un événement noyau peut être signalé et attendu depuis plusieurs threads à la fois.
unsafe impl Sync for Event {}

impl DropCompletion {
    /// L'opération est terminée. À appeler sur un thread COM.
    pub fn finish(mut self, ok: bool) {
        self.signal(ok);
    }

    fn signal(&mut self, ok: bool) {
        if let Some(source) = self.source.take().and_then(|s| s.resolve().ok()) {
            // SAFETY: interface COM valide, résolue pour l'appartement de ce thread.
            let _ = unsafe {
                source.EndOperation(
                    if ok { S_OK } else { E_FAIL },
                    None,
                    if ok {
                        reported(self.effect).0
                    } else {
                        DROPEFFECT_NONE.0
                    },
                )
            };
        }
        if let Some(done) = self.done.take() {
            done.ok.store(ok, Ordering::Release);
            // SAFETY: événement vivant, dont `done` partage la propriété.
            let _ = unsafe { SetEvent(done.handle.0) };
        }
    }
}

impl Drop for DropCompletion {
    fn drop(&mut self) {
        self.signal(false);
    }
}

/// Effet annoncé à la source. C'est nous qui déplaçons les fichiers : annoncer `MOVE` demanderait
/// à la source de supprimer ses originaux, y compris un fichier que l'on n'a pas pu déplacer.
fn reported(effect: u32) -> DROPEFFECT {
    if effect == EFFECT_MOVE {
        DROPEFFECT_NONE
    } else {
        DROPEFFECT(effect)
    }
}

thread_local! {
    /// Un glissement lancé par cette fenêtre est en cours : la source, c'est nous.
    static DRAGGING: Cell<bool> = const { Cell::new(false) };
}

/// Attend `done` en laissant vivre la fenêtre (messages traités).
fn wait_pumping(done: &Event) {
    loop {
        // SAFETY: handle d'événement vivant pendant l'attente.
        let r = unsafe {
            MsgWaitForMultipleObjectsEx(Some(&[done.handle.0]), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        if r.0 != WAIT_OBJECT_0.0 + 1 {
            return; // opération terminée, ou attente impossible
        }
        let mut msg = MSG::default();
        // SAFETY: structure locale ; messages de ce thread seulement.
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_QUIT {
                // Fermeture demandée : rendue à la boucle principale, qui doit la voir.
                // SAFETY: appel sans pointeur.
                unsafe { PostQuitMessage(msg.wParam.0 as i32) };
                return;
            }
            // SAFETY: message valide reçu ci-dessus.
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

/// La source accepte-t-elle que l'opération continue après le dépôt ? Si oui, elle est prévenue
/// du début et sera prévenue de la fin.
fn begin_async(data: &IDataObject) -> Option<AgileReference<IDataObjectAsyncCapability>> {
    let source: IDataObjectAsyncCapability = data.cast().ok()?;
    // SAFETY: interface COM valide de la source.
    unsafe {
        if !source.GetAsyncMode().ok()?.as_bool() {
            return None;
        }
        let agile = AgileReference::new(&source).ok()?;
        source.StartOperation(None).ok()?;
        Some(agile)
    }
}

/// Effet par défaut, comme l'Explorateur : Ctrl copie, Maj déplace, Ctrl+Maj ou Alt crée un
/// lien ; sinon déplacement sur le même volume, copie entre volumes.
pub fn default_effect(keys: u32, allowed: u32, same_volume: bool) -> u32 {
    let ctrl = keys & MK_CONTROL.0 != 0;
    let shift = keys & MK_SHIFT.0 != 0;
    let alt = keys & MK_ALT.0 != 0;
    let wanted = if (ctrl && shift) || alt {
        EFFECT_LINK
    } else if ctrl {
        EFFECT_COPY
    } else if shift || same_volume {
        EFFECT_MOVE
    } else {
        EFFECT_COPY
    };
    if allowed & wanted != 0 {
        wanted
    } else if allowed & EFFECT_COPY != 0 {
        EFFECT_COPY
    } else if allowed & EFFECT_MOVE != 0 {
        EFFECT_MOVE
    } else {
        EFFECT_NONE
    }
}

fn volume_of(p: &Path) -> Option<std::ffi::OsString> {
    p.components().next().map(|c| c.as_os_str().to_ascii_uppercase())
}

fn hdrop_format() -> FORMATETC {
    FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

/// Chemins `CF_HDROP` d'un objet de données (vide s'il n'en contient pas).
pub fn files_of(data: &IDataObject) -> Vec<PathBuf> {
    let fmt = hdrop_format();
    // SAFETY: support obtenu de GetData et libéré par ReleaseStgMedium ; DragQueryFileW lit le
    // HGLOBAL de type DROPFILES (type vérifié) avec des tampons locaux de longueur transmise.
    unsafe {
        let Ok(mut medium) = data.GetData(&fmt) else {
            return Vec::new();
        };
        if medium.tymed != TYMED_HGLOBAL.0 as u32 {
            ReleaseStgMedium(&mut medium);
            return Vec::new();
        }
        let hdrop = HDROP(medium.u.hGlobal.0);
        let n = DragQueryFileW(hdrop, u32::MAX, None);
        let mut out = Vec::with_capacity(n as usize);
        for i in 0..n {
            let len = DragQueryFileW(hdrop, i, None) as usize;
            let mut buf = vec![0u16; len + 1];
            let got = DragQueryFileW(hdrop, i, Some(&mut buf)) as usize;
            out.push(PathBuf::from(OsString::from_wide(&buf[..got.min(len)])));
        }
        ReleaseStgMedium(&mut medium);
        out
    }
}

#[implement(IDropTarget)]
struct DropTarget {
    hwnd: HWND,
    handler: Box<dyn DropHandler>,
    helper: Option<IDropTargetHelper>,
    paths: RefCell<Vec<PathBuf>>,
    dest: RefCell<Option<PathBuf>>,
    effect: Cell<u32>,
}

impl DropTarget {
    fn client(&self, pt: &POINTL) -> (i32, i32) {
        let mut p = POINT { x: pt.x, y: pt.y };
        // SAFETY: HWND de notre fenêtre, point local.
        let _ = unsafe { ScreenToClient(self.hwnd, &mut p) };
        (p.x, p.y)
    }

    fn update(&self, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, allowed: u32) -> u32 {
        let paths = self.paths.borrow();
        if paths.is_empty() {
            return EFFECT_NONE;
        }
        // Création de raccourcis (lien) non prise en charge pour l'instant : copie ou déplacement.
        let allowed = allowed & (EFFECT_COPY | EFFECT_MOVE);
        let (x, y) = self.client(pt);
        let dest = self.handler.hover(x, y);
        let effect = match &dest {
            // Interdit de déposer un dossier dans lui-même.
            Some(d) if paths.iter().any(|p| d.starts_with(p)) => EFFECT_NONE,
            Some(d) => {
                let same = volume_of(d).is_some() && paths.first().and_then(|p| volume_of(p)) == volume_of(d);
                default_effect(keys.0, allowed, same)
            }
            None => EFFECT_NONE,
        };
        *self.dest.borrow_mut() = dest;
        self.effect.set(effect);
        effect
    }
}

#[allow(non_snake_case)]
impl IDropTarget_Impl for DropTarget_Impl {
    fn DragEnter(
        &self,
        data: Ref<'_, IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        *self.paths.borrow_mut() = data.as_ref().map(files_of).unwrap_or_default();
        // SAFETY: `effect` est un pointeur d'entrée/sortie fourni par OLE, valide pendant l'appel.
        unsafe {
            let allowed = (*effect).0;
            let e = self.update(keys, pt, allowed);
            *effect = DROPEFFECT(e);
            if let (Some(h), Some(d)) = (&self.helper, data.as_ref()) {
                let _ = h.DragEnter(self.hwnd, d, &POINT { x: pt.x, y: pt.y }, DROPEFFECT(e));
            }
        }
        Ok(())
    }

    fn DragOver(
        &self,
        keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        // SAFETY: voir DragEnter.
        unsafe {
            let e = self.update(keys, pt, (*effect).0);
            *effect = DROPEFFECT(e);
            if let Some(h) = &self.helper {
                let _ = h.DragOver(&POINT { x: pt.x, y: pt.y }, DROPEFFECT(e));
            }
        }
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        if let Some(h) = &self.helper {
            // SAFETY: interface COM valide.
            let _ = unsafe { h.DragLeave() };
        }
        self.paths.borrow_mut().clear();
        self.handler.leave();
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<'_, IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        // SAFETY: voir DragEnter.
        unsafe {
            let e = self.update(keys, pt, (*effect).0);
            *effect = DROPEFFECT(e);
            if let (Some(h), Some(d)) = (&self.helper, data.as_ref()) {
                let _ = h.Drop(d, &POINT { x: pt.x, y: pt.y }, DROPEFFECT(e));
            }
        }
        let paths = std::mem::take(&mut *self.paths.borrow_mut());
        let dest = self.dest.borrow_mut().take();
        let chosen = self.effect.get();
        let (Some(dest), true) = (dest, chosen != EFFECT_NONE) else {
            self.handler.leave();
            return Ok(());
        };
        // Glissement parti de cette fenêtre : les fichiers ne vont pas disparaître, rien à attendre.
        let own = DRAGGING.get();
        let source = if own {
            None
        } else {
            data.as_ref().and_then(begin_async)
        };
        let done = if own || source.is_some() {
            None
        } else {
            // SAFETY: événement sans nom, possédé.
            unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
                .ok()
                .map(|h| {
                    std::sync::Arc::new(Event {
                        handle: OwnedHandle(h),
                        ok: AtomicBool::new(false),
                    })
                })
        };
        let completion = DropCompletion {
            done: done.clone(),
            source,
            effect: chosen,
        };
        self.handler.drop_files(dest, paths, chosen, completion);
        // Après le dépôt : `leave` oublie le volet survolé, dont `drop_files` a besoin.
        self.handler.leave();
        if let Some(done) = done {
            wait_pumping(&done);
            if !done.ok.load(Ordering::Acquire) {
                // Rien n'a été fait, ou seulement une partie : ne pas annoncer un succès.
                // SAFETY: voir DragEnter.
                unsafe { *effect = DROPEFFECT_NONE };
                return Ok(());
            }
        }
        if chosen == EFFECT_MOVE
            && let Some(d) = data.as_ref()
        {
            // Déplacement « optimisé » : la source sait qu'il est fait et n'a rien à supprimer.
            let _ = crate::clipboard::set_effect(d, w!("Logical Performed DropEffect"), DROPEFFECT_MOVE);
            let _ = crate::clipboard::set_effect(d, w!("Performed DropEffect"), DROPEFFECT_NONE);
        }
        // SAFETY: voir DragEnter.
        unsafe { *effect = reported(chosen) };
        Ok(())
    }
}

/// Enregistrement d'une cible de dépôt, révoqué à la destruction.
pub struct DropRegistration {
    hwnd: HWND,
}

impl Drop for DropRegistration {
    fn drop(&mut self) {
        // SAFETY: révoque l'enregistrement fait par `register` sur la même fenêtre.
        let _ = unsafe { RevokeDragDrop(self.hwnd) };
    }
}

/// Crée l'objet `IDropTarget` (sans l'enregistrer) : utilisé par [`register`] et par les tests,
/// qui l'appellent comme le ferait OLE.
pub fn new_target(hwnd: isize, handler: Box<dyn DropHandler>) -> IDropTarget {
    let hwnd = HWND(hwnd as *mut _);
    // SAFETY: création d'un objet COM in-process ; un échec n'empêche pas le dépôt (pas
    // d'image de glissement).
    let helper: Option<IDropTargetHelper> =
        unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER) }.ok();
    DropTarget {
        hwnd,
        handler,
        helper,
        paths: RefCell::default(),
        dest: RefCell::default(),
        effect: Cell::new(EFFECT_NONE),
    }
    .into()
}

/// Joue le dépôt de `paths` au point (`x`, `y`) de la fenêtre, Ctrl enfoncé (copie), avec les
/// appels qu'OLE ferait. Pour l'auto-test : rien ne bouge à l'écran. Renvoie l'effet annoncé.
pub fn simulate_copy_drop(
    hwnd: isize,
    handler: Box<dyn DropHandler>,
    paths: &[PathBuf],
    x: i32,
    y: i32,
) -> windows::core::Result<u32> {
    let data = data_object(paths)?;
    let target = new_target(hwnd, handler);
    let (x, y) = crate::shell::client_to_screen(hwnd, x, y);
    let pt = POINTL { x, y };
    let mut effect = DROPEFFECT(EFFECT_COPY | EFFECT_MOVE);
    // SAFETY: appels COM sur le thread de la fenêtre, avec des pointeurs locaux valides.
    unsafe {
        target.DragEnter(&data, MK_CONTROL, pt, &mut effect)?;
        effect = DROPEFFECT(EFFECT_COPY | EFFECT_MOVE);
        target.Drop(&data, MK_CONTROL, pt, &mut effect)?;
    }
    Ok(effect.0)
}

/// Fait de la fenêtre `hwnd` une cible de dépôt de fichiers. À appeler sur son thread, initialisé
/// par OLE.
pub fn register(hwnd: isize, handler: Box<dyn DropHandler>) -> windows::core::Result<DropRegistration> {
    let target = new_target(hwnd, handler);
    let hwnd = HWND(hwnd as *mut _);
    // SAFETY: HWND de notre fenêtre, thread OLE (exigence documentée) ; OLE garde une référence
    // à la cible jusqu'à RevokeDragDrop.
    unsafe { RegisterDragDrop(hwnd, &target)? };
    Ok(DropRegistration { hwnd })
}

/// Objet de données du Shell pour des fichiers d'un même dossier (celui que l'Explorateur
/// fournit au glisser-déposer et au presse-papiers).
pub fn data_object(paths: &[PathBuf]) -> windows::core::Result<IDataObject> {
    let refs: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
    ui_object_of(HWND::default(), &refs)
}

/// Lance le glissement de fichiers d'un même dossier. Bloque (boucle modale d'OLE) jusqu'au
/// dépôt ; renvoie l'effet réalisé.
pub fn drag_files(hwnd: isize, paths: &[PathBuf]) -> windows::core::Result<u32> {
    let refs: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
    let hwnd = HWND(hwnd as *mut _);
    let data: IDataObject = ui_object_of(hwnd, &refs)?;
    /// Efface l'indicateur même si le glissement échoue.
    struct Dragging;
    impl Drop for Dragging {
        fn drop(&mut self) {
            DRAGGING.set(false);
        }
    }
    DRAGGING.set(true);
    let _dragging = Dragging;
    // SAFETY: thread OLE propriétaire de la souris ; le Shell fournit la source et l'image.
    let effect = unsafe {
        SHDoDragDrop(
            Some(hwnd),
            &data,
            None,
            DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK,
        )?
    };
    Ok(effect.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effects_follow_explorer_rules() {
        let all = EFFECT_COPY | EFFECT_MOVE | EFFECT_LINK;
        assert_eq!(default_effect(0, all, true), EFFECT_MOVE);
        assert_eq!(default_effect(0, all, false), EFFECT_COPY);
        assert_eq!(default_effect(MK_CONTROL.0, all, true), EFFECT_COPY);
        assert_eq!(default_effect(MK_SHIFT.0, all, false), EFFECT_MOVE);
        assert_eq!(default_effect(MK_CONTROL.0 | MK_SHIFT.0, all, true), EFFECT_LINK);
        assert_eq!(default_effect(0, EFFECT_COPY, true), EFFECT_COPY);
        assert_eq!(
            default_effect(MK_ALT.0, EFFECT_COPY | EFFECT_MOVE, true),
            EFFECT_COPY
        );
    }
}
