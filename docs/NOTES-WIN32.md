# Notes Win32 / Slint / winit

Constats sur des comportements mal documentés ou surprenants. Chaque note indique comment le
reproduire.

## Mica : `DwmExtendFrameIntoClientArea` n'est pas nécessaire avec winit

- **Constat** : `DwmSetWindowAttribute(DWMWA_SYSTEMBACKDROP_TYPE, DWMSBT_MAINWINDOW)` suffit à
  afficher Mica sous les zones transparentes d'une fenêtre Slint, avec les moteurs logiciel,
  femtovg et skia. Appeler en plus `DwmExtendFrameIntoClientArea` avec des marges à -1 ne
  change rien de visible.
- **Explication probable** : winit crée la fenêtre avec `with_transparent(true)` (c'est le
  réglage par défaut de Slint sous Windows ; voir `winitwindowadapter.rs` dans
  i-slint-backend-winit 1.19) et rend ainsi la surface composée avec alpha. Le fond de fenêtre
  Slint doit valoir `transparent`.
- **Reproduction** : `PROTO_NO_EXTEND_FRAME=1 slint-scroll --renderer software`, puis comparer
  la capture avec celle obtenue sans la variable.
- **Conséquence** : `fx-win` n'appelle que `DwmSetWindowAttribute`. La barre de titre suit le
  thème via `DWMWA_USE_IMMERSIVE_DARK_MODE`.

## Moteur logiciel Slint : pas de rendering notifier

- **Constat** : `Window::set_rendering_notifier` renvoie `SetRenderingNotifierError::Unsupported`
  avec le moteur `software`.
- **Contournement** : horodater `WindowEvent::RedrawRequested` via
  `WinitWindowAccessor::on_winit_window_event`. On obtient le début de chaque image ; pour la fin
  du rendu, un `Timer::single_shot(Duration::ZERO)` armé à ce moment donne une borne haute.

## Moteur skia (Direct3D) : notifier accepté mais jamais appelé

- **Constat** : `set_rendering_notifier` réussit, mais aucun `BeforeRendering` ni
  `AfterRendering` n'est reçu pendant 12 s de défilement. Point non approfondi, le moteur étant
  écarté pour sa mémoire (226 Mo privés).

## `slint::Window::set_maximized` ignoré au démarrage

- **Constat** : `set_maximized(true)`, appelé avant ou juste après `show()`, reste sans effet
  (la fenêtre garde 1100×720). Avec winit, la fenêtre native n'est créée qu'au démarrage de la
  boucle d'événements.
- **Contournement** : appeler `winit::window::Window::set_maximized(true)` au premier événement
  de fenêtre (`on_winit_window_event`). Pour `fx-app` (restauration de session) : appliquer
  l'état de fenêtre à cet endroit.

## Pilotes GPU : coût mémoire dans le processus

- **Constat** : le pilote OpenGL AMD (Radeon RX 6600 XT, 32.0.21045.29003) ajoute environ
  160 Mo de mémoire privée et environ 230 ms au démarrage d'un processus femtovg. Skia (Direct3D)
  est encore plus lourd (226 Mo).
- **Conséquence** : ADR 0001, moteur logiciel par défaut.

## Fenêtre auxiliaire WGL

- **Constat** : avec femtovg, `Process.MainWindowHandle` (PowerShell/.NET) renvoie au début une
  fenêtre de 16×16 px créée pour charger les extensions WGL, et non la fenêtre principale.
- **Conséquence** : les outils de test qui cherchent la fenêtre doivent filtrer par titre.

## PowerShell 5.1 et sortie d'erreur des programmes natifs

- **Constat** : avec `$ErrorActionPreference = "Stop"`, la simple progression de cargo sur
  stderr (« Compiling… ») interrompt le script.
- **Conséquence** : les scripts du dépôt testent `$LASTEXITCODE` au lieu de passer par
  `ErrorActionPreference`.

---

## Phase 1

### `LCMapStringEx` + `SORT_DIGITSASNUMBERS` reproduit `StrCmpLogicalW`

- **Constat** : une clé de tri obtenue par `LCMapStringEx(LOCALE_NAME_USER_DEFAULT,
  LCMAP_SORTKEY | NORM_IGNORECASE | SORT_DIGITSASNUMBERS, …)`, comparée octet par octet, donne
  le même ordre que `StrCmpLogicalW` (la comparaison de l'Explorateur) : **0 désaccord sur
  20 000 paires** aléatoires (accents, casse, chiffres, ponctuation, émoji), ni sur une liste de
  cas choisis.
- **Intérêt** : les clés se calculent une fois par nom, en parallèle, et le tri se réduit à
  des `memcmp` (2 ms pour 100 000 noms au lieu d'environ 1,7 million d'appels à
  `StrCmpLogicalW`).
- **Reproduction** : `cargo test -p fx-win --test natural_sort -- --nocapture`.

### `LCMapStringEx(LCMAP_SORTKEY)` : taille de destination en octets

- **Constat** : avec `LCMAP_SORTKEY`, `cchDest` compte des **octets**, alors que le wrapper du
  crate `windows` (0.62) le calcule à partir d'une tranche `&mut [u16]`. On passe donc une
  tranche de N `u16` annoncée comme N octets (sûr : la capacité réelle est 2N), puis on relit
  les octets écrits. Voir `fx_win::locale::natural_sort_key`.

### `FILE_FULL_DIR_INFO.EaSize` contient le tag de point d'analyse

- **Constat** : pour une entrée `FILE_ATTRIBUTE_REPARSE_POINT`, `EaSize` de
  `FileFullDirectoryInfo` vaut le tag (`IO_REPARSE_TAG_MOUNT_POINT` pour une jonction), comme
  `dwReserved0` pour `FindFirstFileExW`.
- **Reproduction** : `cargo test -p fx-win --test listing junction`.
- **Non vérifié** : les liens symboliques. Le test correspondant est ignoré sur la machine de
  développement : la création de lien exige le mode développeur ou des droits d'administration.

### `FILE_FLAG_BACKUP_SEMANTICS` ouvre aussi les fichiers

- **Constat** : `CreateFileW(…, FILE_FLAG_BACKUP_SEMANTICS)` réussit sur un fichier ; c'est
  `GetFileInformationByHandleEx(FileIdExtdDirectoryInfo)` qui échoue ensuite, avec
  `ERROR_INVALID_PARAMETER`, la même erreur que « classe non prise en charge ». Sans précaution,
  on déclencherait le repli au lieu de signaler « ce n'est pas un dossier ».
- **Parade** : vérifier `FILE_ATTRIBUTE_DIRECTORY` via `FileBasicInfo` juste après l'ouverture.

### Racine de volume vide

- `FindFirstFileExW("X:\*")` sur une racine sans entrée renvoie `ERROR_FILE_NOT_FOUND` (il n'y
  a pas de « . » à la racine) ; on le traite comme un dossier vide.

### Libellé de type « txtfile »

- **Constat** : pour `.gitignore`, `SHGetFileInfoW(SHGFI_TYPENAME)` renvoie « txtfile ». La clé
  `HKCR\.gitignore` pointe vers un ProgID `txtfile` qui n'existe pas sur cette machine.
  L'Explorateur affiche **le même libellé** (vérifié via `Shell.Application`, `GetDetailsOf`
  colonne 2). Ce n'est donc pas un bogue de notre côté.

### Automatisation des tests d'interface : verrou de premier plan

- **Constat** : `SetForegroundWindow` depuis un script échoue souvent (verrou de premier plan
  de Windows). Des clics synthétiques envoyés « à l'aveugle » peuvent alors atterrir dans une
  autre application, et `CopyFromScreen` capture ce qui est réellement à l'écran.
- **Parade** : vérifier `GetForegroundWindow()` avant chaque entrée synthétique et capturer par
  `PrintWindow(PW_RENDERFULLCONTENT)`, qui ne photographie que notre fenêtre (Mica compris).
  À terme, préférer des tests d'interface headless (backend de test Slint).

### Manifeste

- Vérification de l'intégration : `mt.exe -inputresource:explorermev.exe;#1 -out:x.manifest`
  (SDK 10.0.26100). Le manifeste contient PerMonitorV2, `longPathAware`, `asInvoker` et
  Common Controls v6.

### Slint

- Un identifiant d'élément nommé `list` masque la valeur d'énumération `list` :
  `accessible-role: list` échoue alors avec « Cannot take reference of an element ».
- `ensure-visible` est le nom d'une fonction intégrée : la redéfinir provoque un avertissement
  de masquage.
- Le code généré par `slint::include_modules!()` utilise `unwrap()`. On l'inclut dans un
  module annoté `#[allow(clippy::unwrap_used, …)]` pour garder les lints stricts sur notre code.

---

## Phase 2

### Le Shell refuse les barres obliques

- **Constat** : `SHParseDisplayName` et `SHCreateItemFromParsingName` échouent avec
  `E_INVALIDARG` (« Paramètre incorrect ») sur `C:/Users/…`, alors que les API du système de
  fichiers (`CreateFileW`…) acceptent ce chemin. Défaut trouvé par l'auto-test
  (`explorermev --self-test`) : la création de dossier et le menu contextuel échouaient sur un
  dossier passé avec des `/`.
- **Parade** : tous les appels Shell passent par `fx_win::path::shell_path` (chemin absolu
  normalisé, sans `\?\`), et le chemin de départ est normalisé dans `fx-app`.

### Menu contextuel affiché par un autre thread que celui de la fenêtre

- `TrackPopupMenuEx` fonctionne depuis l'hôte Shell (thread STA à part) avec sa fenêtre cachée
  pour propriétaire, à condition d'attacher les files d'entrée (`AttachThreadInput`) avec le
  thread de la fenêtre principale pendant l'affichage. Le menu se ferme alors normalement au
  clic extérieur.
- Les sous-menus dynamiques (« Envoyer vers », « Ouvrir avec ») ne se remplissent que si la
  fenêtre propriétaire relaie `WM_INITMENUPOPUP`, `WM_DRAWITEM`, `WM_MEASUREITEM` et
  `WM_MENUCHAR` à `IContextMenu3::HandleMenuMsg2` (vérifié par test : 7 entrées).
- Fermeture automatique sans entrée synthétique (diagnostic) : minuterie sur la fenêtre hôte,
  puis `EndMenu()`.

### Constantes absentes du crate `windows` 0.62

- `CMIC_MASK_UNICODE` (0x4000) et `MK_ALT` (0x20) ne sont pas exportées ; elles sont définies
  localement avec leur valeur du SDK.

### Glisser-déposer et boucle winit

- winit enregistre par défaut sa propre cible OLE : on la désactive
  (`with_drag_and_drop(false)` via le hook d'attributs de Slint) pour enregistrer notre
  `IDropTarget`, après `OleInitialize` sur le thread d'interface.
- `SHDoDragDrop` lance une boucle modale **à l'intérieur** d'un callback Slint. winit met alors
  en attente les événements de la fenêtre : notre fenêtre n'est pas redessinée pendant un
  glissement qu'elle a elle-même lancé (le dépôt fonctionne, mais la surbrillance du dossier
  survolé n'apparaît qu'à la fin). OLE capture aussi la souris : on envoie à Slint un
  relâchement synthétique (`dispatch_event`) après le dépôt.
- `IDropTarget` est testé en l'appelant comme le fait OLE, avec un vrai objet de données du
  Shell (`cargo test -p fx-win --test shell drop_target`).

### `IShellItemImageFactory` renvoie de l'alpha prémultiplié

- Les icônes de la liste d'images système (`IImageList::GetIcon`) sont en alpha droit ; les
  bitmaps de `IShellItemImageFactory::GetImage` sont prémultipliés. `fx_win::icons` convertit
  les deux vers de l'alpha droit pour Slint.

---

## Phase 3

### Partage réseau injoignable : 42 s de blocage, annulable

- **Constat** : `CreateFileW` sur `\10.255.255.1\partage` (adresse sans réponse) bloque environ
  **42 s** avant `ERROR_BAD_NETPATH`. `CancelSynchronousIo` sur le thread bloqué le libère
  aussitôt avec `ERROR_OPERATION_ABORTED` (300 ms dans le test, le temps d'appeler l'annulation).
- **Cache négatif du redirecteur SMB** : après un échec, un nouvel accès au même serveur échoue
  instantanément pendant un certain temps. Pour mesurer le blocage, il faut une adresse jamais
  essayée.
- **Adresse de documentation** : `192.0.2.1` échoue instantanément (aucune route) ; elle ne
  convient pas pour tester un blocage.
- **Reproduction** : `cargo test -p fx-win --test listing unreachable -- --nocapture --include-ignored`.
- **Conséquence** : le chargeur garde le `JoinHandle` du thread de listing et appelle
  `CancelSynchronousIo` à l'annulation (Échap, changement de dossier, délai dépassé).

### La surveillance ouvrait le dossier sur le thread d'interface

- Défaut de la phase 2 : `watch()` (donc `CreateFileW` sur le dossier) était appelé depuis
  `navigate()`, sur le thread d'interface. Sur un partage injoignable, l'interface aurait gelé
  42 s. La surveillance démarre maintenant sur le thread de listing et arrive avec l'événement
  `Complete`.

### `\\wsl.localhost` : pas de notifications, d'où un rechargement sans fin

- **Symptôme** : ouvrir `\\wsl.localhost\<distribution>` laissait l'interface sur « Chargement… »,
  inutilisable : le dossier se rechargeait toutes les ~130 ms.
- **Cause** : `ReadDirectoryChangesW` échoue d'emblée sur le partage WSL (`ERROR_INVALID_FUNCTION`,
  0x1 : le système de fichiers ne gère pas les notifications). Le watcher le rapportait comme
  `Gone`, converti en `Reload` ; le rechargement relançait une surveillance qui échouait de même.
- **Correction** : `ERROR_INVALID_FUNCTION` et `ERROR_NOT_SUPPORTED` à l'émission de la lecture
  font renoncer à la surveillance **en silence** (le dossier n'est pas « disparu »). Conséquence :
  un dossier WSL ne se met pas à jour tout seul, F5 le rafraîchit.
- **Reproduction** : `cargo run -p fx-win --example wsl_watch_probe -- "\\wsl.localhost\Ubuntu"`
  (0 lot attendu) ; test `cargo test -p fx-win --test wsl_watch`.

### Commandes de menu des paquets Windows 11 (« Ouvrir avec Code »)

- **Constat** : les commandes déclarées par un paquet (`desktop4:FileExplorerContextMenus` dans
  `AppxManifest.xml`, objet `IExplorerCommand`) n'apparaissent **pas** dans `IContextMenu` : le
  nouveau menu de l'Explorateur les interroge lui-même. « Ouvrir avec Code » sur un dossier n'existe
  que sous cette forme (le verbe classique de VS Code ne couvre que les fichiers).
- **Où les trouver** : les paquets de l'utilisateur sont dans
  `HKCU\Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages`
  (une sous-clé par nom complet, valeur `PackageRootFolder`). Ce dossier peut être **périmé** (VS Code
  après une mise à jour : le dossier d'une ancienne version) : le manifeste se lit alors dans
  `%ProgramFiles%\WindowsApps\<nom complet>\AppxManifest.xml` (lecture directe permise, listing du
  dossier refusé). 333 paquets, 153 commandes, ~70 ms.
- **Types d'éléments** : `*` (fichiers), `.ext`, `Directory`, `Directory\Background` (fond du dossier).
- **Activation** : `CoCreateInstance(clsid, CLSCTX_ALL)` depuis un processus non empaqueté fonctionne
  (catalogue `PackagedCom`). Ensuite `GetState` (masquer `ECS_HIDDEN`/`ECS_DISABLED`), `GetFlags`
  (écarter `ECF_HASSUBCOMMANDS`), `GetTitle`, `GetIcon` (« chemin,indice » → `ExtractIconExW`), puis
  `Invoke(IShellItemArray)` sur le même thread STA. La première activation est lente (processus de
  substitution COM) : les objets sont gardés pour les menus suivants.
- **Menu classique** : seules les entrées de premier niveau sont reprises (texte simple, active, sans
  sous-menu, non dessinée par le propriétaire) ; l'icône est le `hbmpItem` du menu (32 bits à alpha
  prémultiplié ; valeurs spéciales ≤ 11 et -1 écartées). Verbes écartés : ceux que l'application fournit
  déjà (ouvrir, couper, copier…) et les commandes encombrantes (épingler, versions précédentes,
  partager, imprimer). Doublons moderne/classique : mots caractéristiques communs (« Unlock with File
  Locksmith » et « Déverrouiller avec File Locksmith »).
- **Isolation** : tout ceci tourne sur un hôte Shell **dédié** (`fx-ctxmenu`) : une extension tierce
  lente ou bloquée ne gèle ni le menu (affiché après 350 ms au plus, entrées ajoutées ensuite) ni
  l'hôte principal, et l'arrêt de l'application ne l'attend pas (`ShellHost::detach`).
- **Reproduction** : `cargo run -p fx-win --example shell_entries_probe -- <chemin> [fond] [exec <libellé>]`.

### Pièges d'outillage (environnement de développement)

- L'outil shell utilisé pour piloter le développement (bash MSYS) réduit `\` en `\` dans les
  arguments et dans certains heredocs : un chemin UNC y devient `\serveur\…`, interprété comme
  `C:\serveur\…`. Les chemins UNC de test sont donc écrits avec l'éditeur, et les essais passent
  par PowerShell.
- PowerShell : `… | Select-Object -First 1` interrompt le processus et laisse `$LASTEXITCODE` à
  255 ; ce n'est pas le code de sortie de l'application.

## Phase 4

- **Prévisualiseurs (`IPreviewHandler`)** : le CLSID se trouve par
  `AssocQueryStringW(ASSOCSTR_SHELLEXTENSION, ".ext", "{8895b1c6-b41f-4c1c-a562-0d564250836f}")`
  (avec `ASSOCF_INIT_DEFAULTTOSTAR`). L'initialisation essaie, dans l'ordre,
  `IInitializeWithFile`, `IInitializeWithItem`, `IInitializeWithStream` : chaque prévisualiseur
  n'en implémente qu'une partie. `CLSCTX_LOCAL_SERVER` est accepté en premier : le
  prévisualiseur PDF d'Edge (`{3A84F9C2-…}`) tourne alors hors processus, et un plantage ne
  touche pas ExplorerMev.
- La fenêtre enfant qui héberge l'aperçu est créée **par le thread STA de l'hôte d'aperçu**,
  pas par le thread d'interface : un prévisualiseur lent ne bloque pas l'interface (latence
  maximale mesurée pendant l'auto-test : 6,4 ms). Une fenêtre enfant d'un autre thread relie
  les files d'entrée des deux threads ; aucun appel synchrone n'est fait du thread d'interface
  vers la fenêtre enfant.
- Les éléments Slint dessinés par-dessus la zone d'aperçu (palette, suggestions) sont masqués
  par la fenêtre enfant, qui est une vraie fenêtre Win32 au-dessus de la surface de rendu.
- `PrintWindow(PW_RENDERFULLCONTENT)` ne capture pas le contenu d'un prévisualiseur hors
  processus (zone grise) ; une capture de l'écran le montre bien. Il faut ~1 s au
  prévisualiseur PDF d'Edge pour son premier rendu.
- Vignettes : `IShellItemImageFactory::GetImage` avec `SIIGBF_THUMBNAILONLY` évite de recevoir
  une icône à la place d'une vignette ; `SIIGBF_INCACHEONLY` ne lit que le cache du Shell. Un
  fichier « en ligne seulement » n'est jamais présenté au Shell pour un aperçu (il serait
  téléchargé).
- Saisie au clavier : deux touches à moins d'une seconde d'intervalle forment une seule
  recherche (« a » puis « i » cherche « ai »), comme dans l'Explorateur ; l'auto-test réinitialise
  la saisie entre deux sélections.
- **Icônes 256 px** : `SHGetImageList(SHIL_JUMBO)` dessine une icône sans version 256 px en
  petit dans le coin supérieur gauche d'un carré de 256 px. On mesure l'étendue des pixels non
  transparents ; si elle tient dans 64 px, on reprend la liste `SHIL_EXTRALARGE` (48 px).
- **Vue icônes et Slint** (`ListView` de lignes de tuiles, chaque ligne portant un modèle de
  tuiles) :
  - remplacer une ligne (`row_changed`) recrée son modèle interne, donc réinstancie toutes ses
    tuiles. Une icône livrée ou un changement de sélection met donc à jour la tuile en place
    (`VecModel::set_row_data` sur le modèle de la ligne, gardé en cache) ;
  - notifier le modèle pendant que Slint lit `row_data` provoque une panique
    (`RefCell already borrowed` dans `repeater.rs`) : aucune notification depuis `row_data` ;
  - une livraison d'icônes ne doit rafraîchir que les éléments qui attendaient ces icônes
    (attente indexée par clé) ; tout rafraîchir à chaque lot coûtait ~2 400 mises à jour par
    image en plein écran ;
  - ne demander d'icône que pour les lignes visibles : sinon les requêtes au-delà de la file
    du thread d'icônes sont annulées, redemandées, annulées… (CPU à 100 %, plus de rendu).
- Les icônes sont réduites à leur taille d'affichage dans le thread d'icônes : le moteur
  logiciel de Slint redimensionnerait sinon l'image à chaque image (sans effet mesurable ici,
  mais moins de mémoire : 96 px au lieu de 256 px).

## Phase 5

- **Volume sans droits** : `CreateFileW("\\.\C:")` échoue avec « Accès refusé » pour un compte
  non élevé, même membre des Administrateurs (jeton filtré par l'UAC) : `FSCTL_ENUM_USN_DATA`
  et `FSCTL_READ_USN_JOURNAL` exigent l'élévation.
- **Même référence par les deux chemins** : `FILE_ID_EXTD_DIR_INFO.FileId` (128 bits) contient,
  sur NTFS, la référence de fichier de la MFT dans ses 8 premiers octets : numéro
  d'enregistrement sur 48 bits, numéro de séquence sur 16 bits. Le dossier racine est
  l'enregistrement 5 (référence `0x0005000000000005`).
- **Réutilisation des numéros d'enregistrement** : NTFS recycle le numéro d'un élément supprimé
  (seul le numéro de séquence change). Un index relu d'un cache périmé peut donc associer un
  numéro à un élément disparu : vérifier nom, parent et nature avant de faire confiance à un
  numéro déjà indexé.
- **Liens physiques** : un enregistrement, plusieurs noms ; l'énumération de la MFT et le
  parcours n'en gardent qu'un dans un index par enregistrement.
- **Surveillance d'un volume entier** : `ReadDirectoryChangesW(bWatchSubtree = TRUE)` sur la
  racine fonctionne sans droits ; les chemins reçus sont relatifs à la racine. Tampon de 512 Kio
  et filtre limité aux noms et attributs pour éviter les débordements.
- **Renommage dans la surveillance** : « ancien nom » puis « nouveau nom ». Traiter l'ancien nom
  comme une suppression ferait disparaître tout le contenu d'un dossier renommé.
- **Tube réservé à l'utilisateur** : DACL `D:P(A;;GA;;;<SID>)` (SID tiré de `TokenUser`),
  `FILE_FLAG_FIRST_PIPE_INSTANCE` (une seconde création du même nom échoue),
  `PIPE_REJECT_REMOTE_CLIENTS`, puis `GetNamedPipeClientProcessId` pour vérifier le client.
  `WaitForMultipleObjects` sur le pseudo-handle `GetCurrentProcess()` échoue (`WAIT_FAILED`) :
  utiliser un vrai handle de processus.
- **Élévation** : `ShellExecuteExW` avec le verbe `runas` et `SEE_MASK_NOCLOSEPROCESS` donne le
  handle du processus élevé (et son pid par `GetProcessId`) ; un refus de l'utilisateur est une
  erreur de l'appel.
- **Jeton non élevé depuis un processus élevé** : `GetTokenInformation(TokenElevationType)`
  vaut `TokenElevationTypeFull`, et `TokenLinkedToken` donne le jeton restreint ; le dupliquer
  en jeton d'emprunt (`SecurityImpersonation`) pour `AccessCheck`. Le descripteur d'un dossier
  connu par sa référence s'obtient par `OpenFileById` (droit `READ_CONTROL`) puis
  `GetSecurityInfo` (propriétaire, groupe et DACL sont tous exigés par `AccessCheck`).
- **Mémoire de l'allocateur** : un `Vec` plein qui reçoit un élément double sa capacité. Pour
  un index de plus de 100 Mo relu depuis le disque (capacité exacte), la première insertion
  coûtait 110 Mo : croissance par pas d'1/16 avec `reserve_exact`.
- **Priorité arrière-plan** : `SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN)`
  abaisse aussi les priorités d'E/S et de mémoire du thread (pool `rayon` dédié avec
  `start_handler`).

## Phase 6

- **Icône de fenêtre avec winit** : la fenêtre créée par winit n'a ni icône de classe ni
  `WM_SETICON` : la barre de titre garde l'icône générique même si l'exécutable en embarque une.
  Il faut envoyer `WM_SETICON` (`ICON_SMALL` et `ICON_BIG`) avec des icônes chargées par
  `LoadImageW` à la taille des métriques système (`SM_CXSMICON`, `SM_CXICON`). L'identifiant de
  ressource passé comme pointeur (`MAKEINTRESOURCE`) se construit avec
  `std::ptr::without_provenance(1)` : le lint `manual_dangling_ptr` propose `dangling::<u16>()`,
  qui vaut 2.
- **Icône d'exécutable** : l'icône de plus petit numéro de ressource est celle de
  l'exécutable ; entrées PNG acceptées dans l'ICO (256 px). À 32 px, l'icône sans la loupe
  reste plus lisible : le dessin simplifie sous 48 px.
- **Manifeste MSIX** : `makeappx pack` valide le schéma au paquetage. L'alias d'exécution se
  déclare avec `uap5:Extension Category="windows.appExecutionAlias"` puis
  `uap5:AppExecutionAlias` → `uap5:ExecutionAlias` (et non `desktop:ExecutionAlias`, rejeté).
  `Publisher` du manifeste doit être **identique** au sujet du certificat de signature.
- **Identité de paquet** : `GetCurrentPackageFullName` renvoie `APPMODEL_ERROR_NO_PACKAGE`
  (15700) hors paquet, `ERROR_INSUFFICIENT_BUFFER` avec un tampon nul dans un paquet. Vérifié
  hors paquet seulement.
- **Registre isolé dans un paquet** : les écritures sous `HKCU` et dans `%APPDATA%` d'une
  application empaquetée sont, par défaut, redirigées vers un emplacement privé du paquet ;
  l'Explorateur ne verrait donc jamais les clés de l'option « explorateur par défaut ». Le
  manifeste la désactive : `<desktop6:RegistryWriteVirtualization>disabled</…>` dans
  `Properties` (espace de noms `…/desktop/windows10/6`) et la capacité restreinte
  `rescap:Capability Name="unvirtualizedResources"` (acceptée pour un paquet installé hors Store ;
  `makeappx` valide le schéma). **Effet réel non encore observé.** L'application lit le manifeste
  installé (`GetCurrentPackagePath` puis `AppxManifest.xml`) et refuse l'option si la
  virtualisation est active (paquet plus ancien) plutôt que de réussir sans effet.
- **Chemin à enregistrer dans un paquet** : le dossier du paquet porte sa version
  (`…\WindowsApps\ExplorerMev_0.1.0.7770_x64__<id>`) et n'est pas lançable depuis un autre
  processus. La commande enregistrée désigne l'alias d'exécution
  `%LOCALAPPDATA%\Microsoft\WindowsApps\explorermev.exe`, qui survit aux mises à jour.
- **Version d'un paquet** : un MSIX installé ne se met à jour que vers une version plus
  élevée (4ᵉ nombre, 0 à 65535) ; `package.ps1` prend par défaut les heures écoulées depuis le
  2026-01-01 (`-Revision 0` pour une version publiée).
- **Signature** : `signtool verify /pa` d'un paquet signé par un certificat auto-signé échoue
  avec « A certificate chain processed, but terminated in a root certificate which is not
  trusted » ; `Get-AuthenticodeSignature` renvoie `UnknownError`. C'est le comportement attendu
  tant que le certificat n'est pas approuvé.
- **PowerShell 5.1** : un script `.ps1` sans BOM est lu en ANSI (les accents deviennent
  « Ã© ») : enregistrer en UTF-8 avec BOM. Les noms de variables ne distinguent pas la casse :
  `$version` écrasait le paramètre `$Version` (le manifeste winget contenait le texte du
  manifeste de version à la place du numéro). Un exécutable de sous-système graphique lancé par
  `&` n'est attendu, et sa sortie n'est capturée, que s'il est dans un pipeline (`| Out-String`).
- **Horodatage de signature** : demandé seulement avec `-TimestampUrl` ; il envoie l'empreinte du
  paquet à un serveur externe, sans intérêt pour un certificat auto-signé.

## Explorateur par défaut (ouverture des dossiers)

- **Ouverture d'un dossier** (lecture seule du registre de la machine de développement) : le
  verbe `open` de `Folder\shell` est l'Explorateur, par `DelegateExecute`
  `{11dbb47c-a525-400b-9e80-a54615a090c0}`. `Directory\shell` et `Drive\shell` ont pour valeur
  par défaut `none` (côté machine) et portent les verbes des outils installés (Git, WSL, Visual
  Studio, PowerShell…). Un verbe `open` posé sous `HKCU\Software\Classes\Directory\shell` et
  `Drive\shell`, avec la valeur par défaut `open` sur `shell`, redirige l'ouverture. Les clés
  utilisateur sont fusionnées avec celles de la machine : un `DelegateExecute` vide est écrit sur
  la commande pour qu'aucun `DelegateExecute` hérité ne l'emporte.
- **Argument `%1`** : le Shell passe `"%1"` ; pour un lecteur c'est `"D:\"`, et un guillemet
  précédé d'une barre oblique inverse est lu comme un guillemet échappé (`D:"`). La commande
  est donc `"<exe>" "%1\."` : `D:\\.` et `C:\dossier\.` sont normalisés par Windows
  (`GetFullPathNameW`). Vérifié en lançant l'exécutable avec ces trois formes.
- **Pas d'effet sur le shell** : `explorer.exe` reste le shell. Le détourner (Image File
  Execution Options, clé `Shell` de Winlogon) remplacerait la barre des tâches et le bureau, que
  ExplorerMev ne fournit pas : non pris en charge. Les programmes qui exécutent `explorer.exe
  /select,…` directement ne passent pas par ces verbes.
- **Dépendance au chemin** : la commande désigne le chemin absolu de `explorermev.exe` ; si le
  fichier disparaît, l'ouverture d'un dossier depuis les autres programmes échoue (Windows ne
  retombe pas sur l'Explorateur). D'où la confirmation qui affiche le chemin et la procédure
  de suppression manuelle dans le README.
- **Effet réel vérifié** : option activée puis désactivée, `Start-Process`, `start` et
  `ShellExecute` sans verbe sur un dossier ou un lecteur lancent bien `explorermev.exe` avec
  l'argument `"<dossier>\."`, sans ouvrir de fenêtre de l'Explorateur. La touche Win+E n'a pas
  été essayée (frappe simulée exclue).

## Évolutions d'interface après la phase 6

- **Win+E sur Windows 11 26H2 (build 26300)** : la commande `opennewwindow` de
  `HKCU\Software\Classes\CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}` est bien posée mais n'est pas
  consultée par le raccourci : Win+E est traité dans `explorer.exe`. Le verbe `open` de `Directory` et
  `Drive`, lui, fonctionne (vérifié). Solution : capture du clavier. Détails de l'agent
  (`WH_KEYBOARD_LL`) : ne réagir qu'à Win+E sans autre modificateur et ignorer les touches injectées
  (`LLKHF_INJECTED`) ; lancer le programme **avant** d'avaler la touche et, en cas d'échec, laisser
  passer ; envoyer une touche neutre (`VK 0xE8`) pour que le relâchement de la touche Windows
  n'ouvre pas le menu Démarrer ; ignorer la répétition automatique de E ; une instance (mutex) ;
  arrêt par `WM_CLOSE` sur une fenêtre « message-only ». Windows retire le crochet si le processus
  s'arrête, et supprime un crochet dont l'appel dure trop longtemps. **Effet réel non observé.**
- **Palette de Slint** : `Palette.color-scheme` est modifiable (clair/sombre forcés pour les widgets
  standard) ; `Palette.accent-background` est en lecture seule. L'application utilise donc sa propre
  couleur d'accent (`Theme.accent`).
- **Boucles de liaison Slint** : lire `root.width` de la fenêtre pour afficher ou non les libellés de la
  barre d'outils crée une boucle (la largeur découle de la mise en page) ; la largeur est fournie par
  Rust (`WindowEvent::Resized`). De même, une colonne qui s'étire d'après la largeur du volet exige de
  fixer `x` sur le `HorizontalLayout` de l'en-tête. Un élément caché (`visible: false`) garde sa
  largeur minimale dans un `HorizontalLayout` : le second volet laissait ~160 px vides à droite.
- **Boutons latéraux de la souris** : `WindowEvent::MouseInput` de winit avec `MouseButton::Back` et
  `Forward`, reçu par le crochet d'événements avant Slint.
- **`\\wsl.localhost`** : la racine n'est pas ouvrable comme un dossier (`CreateFileW` sur
  `\\?\UNC\wsl.localhost\` : ERROR_BAD_PATHNAME, `0x800700A1`). Les distributions se lisent dans
  `HKCU\Software\Microsoft\Windows\CurrentVersion\Lxss` (valeur `DistributionName` de chaque sous-clé),
  sans démarrer WSL. À l'intérieur d'une distribution, `IdExtdDirectoryInfo` n'est pas pris en
  charge (`0x80070032`) ; le repli sur `FullDirectoryInfo` fonctionne (178 entrées dans `/etc`).
  Le premier accès à une distribution arrêtée dépasse parfois 2 s (machine virtuelle).
- **Éléments récents** : `%APPDATA%\Microsoft\Windows\Recent\*.lnk` ; la cible se lit par
  `IShellLinkW::GetPath` (sans résolution, `SLGP_RAWPATH`) après `IPersistFile::Load` : la cible n'est
  pas ouverte. 40 éléments en ~0,8 s (thread COM).
- **Icônes de la page d'accueil** : une icône de dossier demandée avec un nom vide
  (`SHGetFileInfoW`, `SHGFI_USEFILEATTRIBUTES`) donne une icône générique (disque avec avertissement) :
  il faut un nom type. Les dossiers connus et lecteurs prennent leur propre icône
  (`IShellItemImageFactory`), sauf `\\wsl…` (démarrerait la machine virtuelle).

