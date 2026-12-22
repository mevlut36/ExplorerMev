//! Prévisualiseurs du Shell (`IPreviewHandler`) : PDF, documents Office, courriels…
//!
//! Le prévisualiseur s'affiche dans une fenêtre enfant de la fenêtre principale, créée et
//! pilotée par un thread STA dédié (pompe de messages) : un prévisualiseur lent ne bloque pas
//! le thread d'interface. [`NativePreview`] n'est pas `Send` et doit vivre sur ce thread.
//!
//! **Isolation** : un prévisualiseur est du code tiers qui lit un fichier peut-être piégé. Il n'est
//! jamais chargé dans notre processus : il tourne dans `prevhost.exe` (ou dans son propre
//! programme, comme Word), en **intégrité basse** sauf s'il déclare ne pas le supporter, comme
//! dans l'Explorateur. L'appelant doit aussi vérifier la provenance du fichier (voir
//! [`crate::zone`]).

use std::ffi::c_void;
use std::path::Path;

use windows::Win32::Foundation::{E_NOINTERFACE, HANDLE, HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleBitmap, CreateCompatibleDC, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SelectObject,
};
use windows::Win32::Security::{
    CreateWellKnownSid, DuplicateTokenEx, PSID, RevertToSelf, SECURITY_MAX_SID_SIZE, SID_AND_ATTRIBUTES,
    SecurityImpersonation, SetTokenInformation, TOKEN_ADJUST_DEFAULT, TOKEN_DUPLICATE, TOKEN_IMPERSONATE,
    TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenImpersonation, TokenIntegrityLevel, WinLowLabelSid,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::System::Com::{
    CLSCTX, CLSCTX_ENABLE_CLOAKING, CLSCTX_LOCAL_SERVER, CLSIDFromString, CoCreateInstance, STGM_READ,
    STGM_SHARE_DENY_NONE,
};
use windows::Win32::System::Registry::{HKEY_CLASSES_ROOT, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::SystemServices::SE_GROUP_INTEGRITY;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken, SetThreadToken};
use windows::Win32::UI::Shell::PropertiesSystem::{IInitializeWithFile, IInitializeWithStream};
use windows::Win32::UI::Shell::{
    ASSOCF_INIT_DEFAULTTOSTAR, ASSOCSTR_SHELLEXTENSION, AssocQueryStringW, IInitializeWithItem,
    IPreviewHandler, IShellItem, SHCreateItemFromParsingName, SHCreateStreamOnFileEx,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, MoveWindow, WINDOW_EX_STYLE, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS,
    WS_VISIBLE,
};
use windows::core::{GUID, HSTRING, Interface, PCWSTR, PWSTR, w};

use crate::handle::OwnedHandle;
use crate::path::shell_path;

/// Interface « IPreviewHandler » telle qu'enregistrée sous `shellex` dans le registre.
const PREVIEW_HANDLER_IID: &str = "{8895b1c6-b41f-4c1c-a562-0d564250836f}";

/// CLSID du prévisualiseur enregistré pour l'extension `ext` (sans point), s'il y en a un.
pub fn handler_for(ext: &str) -> Option<GUID> {
    let ext: Vec<u16> = format!(".{ext}")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let iid: Vec<u16> = PREVIEW_HANDLER_IID
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut buf = [0u16; 64];
    let mut len = buf.len() as u32;
    // SAFETY: chaînes terminées par un nul ; tampon de sortie local de capacité annoncée.
    unsafe {
        AssocQueryStringW(
            ASSOCF_INIT_DEFAULTTOSTAR,
            ASSOCSTR_SHELLEXTENSION,
            PCWSTR(ext.as_ptr()),
            PCWSTR(iid.as_ptr()),
            Some(PWSTR(buf.as_mut_ptr())),
            &mut len,
        )
        .ok()
        .ok()?;
        CLSIDFromString(PCWSTR(buf.as_ptr())).ok()
    }
}

/// Prévisualiseur de polices de Windows : il ne déclare rien, mais `DoPreview` échoue
/// (`E_FAIL`) en intégrité basse, constaté sur Windows 11 26300.
const FONT_PREVIEWER: GUID = GUID::from_u128(0x8a7cae0e_5951_49cb_bf20_ab3fa1e44b01);

/// Prévisualiseur PDF d'Edge : en intégrité basse, `DoPreview` réussit mais la page reste
/// blanche. Son moteur (WebView2) se ferme aussitôt quand la fenêtre parente, la nôtre, est
/// d'intégrité supérieure à la sienne ; constaté avec Edge 159. Le moteur garde son propre bac à
/// sable (processus de rendu séparés).
const EDGE_PDF_PREVIEWER: GUID = GUID::from_u128(0x3a84f9c2_6164_485c_a7d9_4b27f8ac009e);

/// Le prévisualiseur a-t-il besoin de l'intégrité moyenne ? Soit il le déclare (Word, Excel… :
/// valeur de registre que l'Explorateur consulte lui aussi), soit il figure en exception ici. Un
/// échec en intégrité basse n'est jamais rattrapé en intégrité moyenne : un fichier piégé
/// pourrait le provoquer.
fn needs_medium_integrity(clsid: &GUID) -> bool {
    if [FONT_PREVIEWER, EDGE_PDF_PREVIEWER].contains(clsid) {
        return true;
    }
    let key = HSTRING::from(format!("CLSID\\{{{clsid:?}}}"));
    let (mut value, mut size) = (0u32, 4u32);
    // SAFETY: chaînes vivantes pendant l'appel ; entier local de 4 octets, taille transmise.
    let r = unsafe {
        RegGetValueW(
            HKEY_CLASSES_ROOT,
            &key,
            w!("DisableLowILProcessIsolation"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size),
        )
    };
    r.is_ok() && value != 0
}

/// Tant que cette valeur existe, le thread courant agit avec un jeton d'intégrité basse.
struct LowIntegrity;

impl LowIntegrity {
    fn enter() -> windows::core::Result<Self> {
        // SAFETY: handles reçus possédés par OwnedHandle ; SID écrit dans un tampon local aligné,
        // de la taille maximale documentée, vivant pendant SetTokenInformation ; tailles exactes
        // transmises.
        unsafe {
            let mut process = HANDLE::default();
            OpenProcessToken(GetCurrentProcess(), TOKEN_DUPLICATE | TOKEN_QUERY, &mut process)?;
            let process = OwnedHandle(process);
            let mut token = HANDLE::default();
            DuplicateTokenEx(
                process.0,
                TOKEN_QUERY | TOKEN_IMPERSONATE | TOKEN_ADJUST_DEFAULT | TOKEN_DUPLICATE,
                None,
                SecurityImpersonation,
                TokenImpersonation,
                &mut token,
            )?;
            let token = OwnedHandle(token);
            let mut sid = [0u32; SECURITY_MAX_SID_SIZE as usize / 4];
            let mut len = size_of_val(&sid) as u32;
            let sid = PSID(sid.as_mut_ptr().cast());
            CreateWellKnownSid(WinLowLabelSid, None, Some(sid), &mut len)?;
            let label = TOKEN_MANDATORY_LABEL {
                Label: SID_AND_ATTRIBUTES {
                    Sid: sid,
                    Attributes: SE_GROUP_INTEGRITY as u32,
                },
            };
            SetTokenInformation(
                token.0,
                TokenIntegrityLevel,
                (&label as *const TOKEN_MANDATORY_LABEL).cast(),
                size_of::<TOKEN_MANDATORY_LABEL>() as u32 + len,
            )?;
            // Le thread garde sa propre référence au jeton.
            SetThreadToken(None, Some(token.0))?;
        }
        Ok(Self)
    }
}

impl Drop for LowIntegrity {
    fn drop(&mut self) {
        // SAFETY: met fin à l'emprunt de jeton posé par `enter` sur ce même thread (la valeur ne
        // quitte pas `create`).
        let reverted = unsafe { RevertToSelf() };
        if let Err(e) = reverted {
            // Le thread d'aperçu garderait des droits réduits : gênant, jamais dangereux.
            tracing::error!("retour à l'identité normale impossible : {e}");
        }
    }
}

/// Crée le prévisualiseur, toujours hors de notre processus.
fn create(clsid: &GUID) -> windows::core::Result<IPreviewHandler> {
    let make = |context: CLSCTX| {
        // SAFETY: création d'un objet COM hors processus, sur un thread initialisé.
        unsafe { CoCreateInstance(clsid, None, context) }
    };
    if needs_medium_integrity(clsid) {
        return make(CLSCTX_LOCAL_SERVER);
    }
    // `ENABLE_CLOAKING` : le serveur est lancé avec le jeton du thread, d'intégrité basse.
    let _low = LowIntegrity::enter()?;
    make(CLSCTX_LOCAL_SERVER | CLSCTX_ENABLE_CLOAKING)
}

/// Rectangle en pixels physiques, relatif à la zone client du parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Prévisualiseur affiché. Libéré (`Unload`, fenêtre détruite) à la destruction.
pub struct NativePreview {
    handler: IPreviewHandler,
    child: HWND,
}

impl NativePreview {
    /// Crée la fenêtre enfant dans `parent` et y affiche l'aperçu de `path` par le
    /// prévisualiseur `clsid`. À appeler sur un thread STA qui pompe des messages.
    pub fn open(parent: isize, rect: Rect, path: &Path, clsid: GUID) -> windows::core::Result<Self> {
        let file = shell_path(path)?;
        // SAFETY: fenêtre enfant d'un HWND valide (fenêtre principale) ; objets COM possédés ;
        // la chaîne du chemin vit jusqu'à la fin des appels d'initialisation.
        unsafe {
            let child = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("Static"),
                w!(""),
                WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
                rect.x,
                rect.y,
                rect.width.max(1),
                rect.height.max(1),
                Some(HWND(parent as *mut c_void)),
                None,
                None,
                None,
            )?;
            let result = (|| {
                let handler = create(&clsid)?;
                if let Ok(init) = handler.cast::<IInitializeWithFile>() {
                    init.Initialize(PCWSTR(file.as_ptr()), STGM_READ.0)?;
                } else if let Ok(init) = handler.cast::<IInitializeWithItem>() {
                    let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(file.as_ptr()), None)?;
                    init.Initialize(&item, STGM_READ.0)?;
                } else if let Ok(init) = handler.cast::<IInitializeWithStream>() {
                    let stream = SHCreateStreamOnFileEx(
                        PCWSTR(file.as_ptr()),
                        STGM_READ.0 | STGM_SHARE_DENY_NONE.0,
                        0,
                        false,
                        None,
                    )?;
                    init.Initialize(&stream, STGM_READ.0)?;
                } else {
                    return Err(windows::core::Error::from_hresult(E_NOINTERFACE));
                }
                let rc = RECT {
                    left: 0,
                    top: 0,
                    right: rect.width,
                    bottom: rect.height,
                };
                handler.SetWindow(child, &rc)?;
                handler.DoPreview()?;
                Ok(handler)
            })();
            match result {
                Ok(handler) => Ok(Self { handler, child }),
                Err(e) => {
                    let _ = DestroyWindow(child);
                    Err(e)
                }
            }
        }
    }

    /// Suit la mise en page de la fenêtre principale.
    pub fn resize(&self, rect: Rect) {
        // SAFETY: fenêtre enfant et prévisualiseur possédés par `self`, sur leur thread.
        unsafe {
            let _ = MoveWindow(
                self.child,
                rect.x,
                rect.y,
                rect.width.max(1),
                rect.height.max(1),
                true,
            );
            let rc = RECT {
                left: 0,
                top: 0,
                right: rect.width,
                bottom: rect.height,
            };
            let _ = self.handler.SetRect(&rc);
        }
    }
}

impl Drop for NativePreview {
    fn drop(&mut self) {
        // SAFETY: libère le prévisualiseur puis détruit la fenêtre enfant créée par `open`,
        // sur le même thread.
        unsafe {
            let _ = self.handler.Unload();
            let _ = DestroyWindow(self.child);
        }
    }
}

/// Nombre de couleurs différentes affichées dans `rect` (zone client de `window`), y compris par
/// les fenêtres d'autres processus. Pour l'auto-test : un prévisualiseur peut répondre « réussi »
/// et ne rien dessiner. `None` si la capture échoue.
pub fn displayed_colors(window: isize, rect: Rect) -> Option<usize> {
    const PW_CLIENTONLY: u32 = 1;
    const PW_RENDERFULLCONTENT: u32 = 2;
    let (w, h) = (rect.x + rect.width, rect.y + rect.height);
    if rect.x < 0 || rect.y < 0 || rect.width <= 0 || rect.height <= 0 {
        return None;
    }
    let mut pixels = vec![0u32; w as usize * h as usize];
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // première ligne en haut
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: contextes et bitmap créés et libérés ici ; bitmap désélectionné avant sa lecture ;
    // tampon de w × h pixels de 32 bits, conforme à `info`.
    let read = unsafe {
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(dc, bitmap.into());
        let flags = PRINT_WINDOW_FLAGS(PW_CLIENTONLY | PW_RENDERFULLCONTENT);
        let printed = PrintWindow(HWND(window as *mut c_void), dc, flags).as_bool();
        SelectObject(dc, old);
        let lines = GetDIBits(
            dc,
            bitmap,
            0,
            h as u32,
            Some(pixels.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        printed && lines == h
    };
    read.then(|| {
        let colors: std::collections::HashSet<u32> = pixels
            .chunks_exact(w as usize)
            .skip(rect.y as usize)
            .flat_map(|line| &line[rect.x as usize..])
            .map(|p| p & 0x00FF_FFFF)
            .collect();
        colors.len()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::WS_POPUP;

    /// Le prévisualiseur affiche un fichier réel sans que sa DLL soit chargée chez nous. Les
    /// polices sont toujours présentes et leur prévisualiseur fait partie de Windows.
    #[test]
    fn previews_run_outside_our_process() -> Result<(), Box<dyn std::error::Error>> {
        let _com = crate::com::ComApartment::sta()?;
        let fonts =
            std::path::PathBuf::from(std::env::var_os("SystemRoot").ok_or("SystemRoot")?).join("Fonts");
        let font = fonts.join("arial.ttf");
        let Some(clsid) = handler_for("ttf").filter(|_| font.exists()) else {
            return Ok(()); // édition de Windows sans ce prévisualiseur
        };
        // SAFETY: fenêtre invisible de classe système, détruite en fin de test ; noms constants.
        unsafe {
            let parent = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("Static"),
                w!(""),
                WS_POPUP,
                0,
                0,
                200,
                200,
                None,
                None,
                None,
                None,
            )?;
            let rect = Rect {
                x: 0,
                y: 0,
                width: 200,
                height: 200,
            };
            let shown = NativePreview::open(parent.0 as isize, rect, &font, clsid);
            let loaded_here = GetModuleHandleW(w!("fontext.dll")).is_ok();
            let result = shown.map(drop);
            let _ = DestroyWindow(parent);
            result?;
            assert!(!loaded_here, "le prévisualiseur tourne dans notre processus");
        }
        Ok(())
    }

    #[test]
    fn identity_is_restored_after_low_integrity() -> Result<(), Box<dyn std::error::Error>> {
        use windows::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};
        let impersonating = || {
            let mut t = HANDLE::default();
            // SAFETY: pseudo-handle du thread courant ; handle reçu possédé puis fermé.
            unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut t) }
                .map(|()| drop(OwnedHandle(t)))
                .is_ok()
        };
        let low = LowIntegrity::enter()?;
        assert!(impersonating());
        drop(low);
        assert!(!impersonating());
        Ok(())
    }
}
