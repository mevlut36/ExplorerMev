# ExplorerMev

Explorateur de fichiers pour Windows 11, écrit en Rust, conçu pour être nettement plus rapide et
plus léger que l'Explorateur Windows.

> **État : phase 6 terminée (distribution), puis évolutions d'interface.** Navigation, icônes, sélection multiple,
> renommage, corbeille, presse-papiers, menu contextuel (aux couleurs de l'application, menu natif en option), glisser-déposer,
> rafraîchissement automatique, partages réseau annulables, état OneDrive ; onglets avec
> restauration de session, double volet, vue icônes avec vignettes, volet d'aperçu (texte,
> images, PDF/Office par les prévisualiseurs de Windows), palette de commandes, taille des
> dossiers, favoris, terminal, copie du chemin, propriétés, option « explorateur par défaut » (Win+E et dossiers) ;
> recherche par nom sur tous les volumes NTFS (Ctrl+Maj+F), sans droits ou, sur demande, par
> la MFT. Paquet MSIX signé (certificat auto-signé), archive portable, manifestes winget.

## Aperçu

![Page d'accueil : accès rapide, éléments épinglés et fichiers récents](docs/images/Main.png)

*Page d'accueil : accès rapide, éléments épinglés et fichiers récents.*

![Menu Apparence : mode clair, sombre ou système, couleurs d'accent et fond teinté](docs/images/Images.png)

*Menu Apparence : mode, huit couleurs d'accent et fond teinté.*

![Vue icônes avec vignettes et volet d'aperçu](docs/images/Preview.png)

*Vue icônes avec vignettes et volet d'aperçu (Alt+P).*

## Installation

L'archive portable est publiée dans les [Releases](https://github.com/mevlut36/ExplorerMev/releases). Le paquet
MSIX se produit avec `packaging\package.ps1` (voir [Distribution](#distribution)).

**Archive portable** (recommandée, aucun certificat requis) : décompresser
`ExplorerMev_<version>_x64_portable.zip` où l'on veut ; `explorermev.exe` est le seul fichier. Aucune
installation : ExplorerMev n'écrit que dans `%APPDATA%\ExplorerMev` et `%LOCALAPPDATA%\ExplorerMev` (et, si vous
activez « explorateur par défaut », des clés de votre compte dans le registre).

**Paquet MSIX** : signé par un certificat **auto-signé** (`ExplorerMev.cer`), que Windows ne connaît
pas. Pour l'installer sur un poste, approuver d'abord ce certificat (invite administrateur),
puis installer :

```powershell
Import-Certificate -FilePath .\ExplorerMev.cer -CertStoreLocation Cert:\LocalMachine\TrustedPeople
Add-AppxPackage .\ExplorerMev_0.2.0_x64.msix
```

Pour **mettre à jour** un paquet installé, produire le nouveau avec `packaging\package.ps1` (son
numéro de version croît à chaque production) puis relancer `Add-AppxPackage` ; le certificat est
réutilisé, il n'y a rien à ré-approuver. Pour désinstaller : d'abord `explorermev --default-explorer off`
si l'option « explorateur par défaut » a été activée (sinon les dossiers ouverts depuis d'autres
programmes ne s'ouvriraient plus), puis `Get-AppxPackage ExplorerMev | Remove-AppxPackage`,
puis retirer le certificat (`Get-ChildItem Cert:\LocalMachine\TrustedPeople | Where-Object Subject -like
"CN=ExplorerMev*" | Remove-Item`). Ce certificat est approuvé pour **toute la machine** : ne le faire que
sur vos propres postes. Une distribution publique exige un certificat de signature de code
approuvé.

**winget** : les manifestes de l'archive portable se génèrent avec
`packaging\winget\New-WingetManifest.ps1` ; aucun n'est publié.

## Compilation et lancement

Prérequis :

- Windows 11 x64
- Rust stable (1.85 ou plus, édition 2024) : `winget install Rustlang.Rustup`
- Visual Studio 2022 Build Tools : MSVC v143 et SDK Windows (testé avec MSVC 14.44 et
  SDK 10.0.26100)

```powershell
cargo build --release
target\release\explorermev.exe                       # profil utilisateur
target\release\explorermev.exe "D:\Projets"          # dossier de départ
target\release\explorermev.exe --help
```

## Raccourcis

| Touche | Action |
|---|---|
| Entrée / double-clic | Ouvrir |
| Retour arrière, Alt+Haut | Dossier parent (resélectionne le dossier d'origine) |
| Alt+Gauche / Alt+Droite | Précédent / suivant |
| F5 | Actualiser |
| F2, ou clic sur le nom d'un élément déjà sélectionné | Renommer (le clic lent attend le délai de double-clic de Windows ; un double-clic, un glissement ou un autre clic l'annule) |
| Suppr / Maj+Suppr | Corbeille / suppression définitive (confirmée par Windows) |
| Ctrl+C, Ctrl+X, Ctrl+V | Copier, couper, coller (compatible avec l'Explorateur) |
| Ctrl+Maj+N | Nouveau dossier |
| Ctrl+A, Ctrl+clic, Maj+clic, rectangle | Sélection |
| Lettres | Sauter à l'élément qui commence par le texte tapé |
| Maj+F10, touche Menu, clic droit | Menu contextuel aux couleurs de l'application (flèches, Entrée, Échap) ; « Afficher plus d'options » ouvre le menu de Windows et ses extensions |
| Ctrl+L, Alt+D, F4 | Barre d'adresse (Tab complète, flèches parcourent les suggestions) |
| Ctrl+F, Ctrl+E | Filtre du dossier courant (Échap pour l'effacer) |
| Ctrl+H | Afficher ou masquer les éléments cachés |
| Échap (pendant un chargement) | Abandonner le chargement (partage réseau qui ne répond pas) |
| Clic sur un en-tête | Tri (un second clic inverse le sens ; la date et la taille commencent par le plus récent et le plus lourd) |
| Ctrl+T, Ctrl+W, Ctrl+Maj+T | Nouvel onglet, fermer l'onglet, rouvrir le dernier fermé |
| Ctrl+Tab, Ctrl+Maj+Tab | Onglet suivant, précédent |
| F6 | Double volet (Tab passe d'un volet à l'autre) |
| F5 / Maj+F5 (double volet) | Copier / déplacer la sélection vers l'autre volet (Ctrl+Maj+R actualise) |
| Ctrl+Z | Annuler la dernière opération sur les fichiers : suppression (restauration depuis la corbeille), renommage, déplacement, copie, collage, glisser-déposer, nouveau dossier ou fichier |
| Ctrl+R, Ctrl+Y, Ctrl+Maj+Z | Rétablir la dernière opération annulée |
| Ctrl+Maj+V | Vue détails ou vue icônes (flèches : déplacement en grille) |
| Alt+P | Volet d'aperçu |
| Ctrl+Maj+P | Palette de commandes (toutes les commandes, avec recherche) |
| Ctrl+Maj+F | Rechercher sur l'ordinateur ; Entrée affiche l'élément dans son dossier, Ctrl+Entrée l'ouvre |
| Alt+Origine | Page d'accueil |
| Boutons latéraux de la souris (4 et 5) | Dossier précédent / suivant |
| Barre d'outils | Nouveau dossier ou fichier, couper, copier, coller, renommer, supprimer, propriétés |
| Bouton Apparence | Mode clair, sombre ou système ; huit couleurs d'accent ; fond teinté |
| Ctrl+Maj+S | Recalculer la taille des dossiers sélectionnés (en arrière-plan, aussi dans la palette) ; les tailles s'affichent d'elles-mêmes, voir ci-dessous |
| Ctrl+D | Ajouter aux favoris (volet de navigation) |
| Ctrl+Maj+C | Copier le chemin d'accès |
| Ctrl+Maj+` | Ouvrir le dossier dans le terminal |
| Alt+Entrée | Propriétés (boîte de dialogue de Windows) |

## Configuration

`%APPDATA%\ExplorerMev\config.toml`, créé avec ses commentaires au premier lancement : moteur de
rendu, Mica, dossier de départ, éléments masqués, délai réseau (10 s par défaut), niveau du
journal, affichage des nouveaux volets (`view = "details"` ou `"icons"`), indexation par la
MFT (`index_mft`, désactivée par défaut), tailles des dossiers (`folder_sizes = "auto"` par défaut,
ou `"manual"`). Une valeur invalide est ignorée avec un avertissement ; un fichier illisible n'est
jamais écrasé. Les options de la ligne de commande sont prioritaires (`explorermev --help`).

**Taille des dossiers** : la colonne Taille se remplit d'elle-même. Après chaque chargement, les
dossiers affichés sont mesurés en arrière-plan, **un seul à la fois**, dans l'ordre d'affichage (les
gros dossiers montrent une valeur provisoire « … 1,2 Go » qui grossit) ; le calcul est annulé dès
qu'on change de dossier. Seuls les **disques locaux** sont concernés : jamais un partage réseau, WSL,
un lecteur optique ni un dossier OneDrive (fichiers en ligne seulement), et les jonctions et liens ne
sont pas suivis. `folder_sizes = "manual"` dans `config.toml` le désactive : les tailles ne sont alors
calculées qu'à la demande (Ctrl+Maj+S ou la palette de commandes). Triée par taille, la liste classe
aussi les dossiers selon leur taille calculée (ils restent avant les fichiers) et se réordonne au fur
et à mesure que les tailles arrivent.

**Menu contextuel** : en plus des commandes de l'application, il reprend les commandes de premier
niveau des extensions installées : celles des paquets de Windows 11 (« Ouvrir avec Code », « Ouvrir
dans le Terminal », PowerRename…, lues dans le manifeste de chaque paquet) et celles du menu classique
(Git Bash, Visual Studio, TreeSize…), avec leurs icônes, au plus huit. Elles sont interrogées sur un
thread à part : une extension lente ou bloquée ne gèle jamais le menu, qui s'affiche sans elles
après 350 ms au plus. Les autres commandes restent dans « Afficher plus d'options ». Exceptions :
- **7-Zip**, s'il est installé : une entrée « 7-Zip » (avec l'icône du programme) ouvre ses commandes
  (Ajouter à l'archive, Extraire ici, Ajouter à « nom.zip »…) à la place du menu, avec une entrée
  « Retour » ; les commandes s'exécutent comme depuis le menu de Windows.
- « Modifier dans le Bloc-notes » n'est pas proposé pour les fichiers PDF.

**Raccourcis (.lnk)** : un raccourci vers un dossier s'ouvre dans la fenêtre courante, comme dans
l'Explorateur (sans ouvrir une nouvelle fenêtre) ; les autres raccourcis s'ouvrent normalement.

**Téléchargements** : ce dossier a son propre tri, mémorisé à part : par date de modification, le plus
récent d'abord, dossiers et fichiers mêlés et regroupés comme dans l'Explorateur de Windows
(« Aujourd'hui », « Hier », « Plus tôt cette semaine », « La semaine dernière », « Plus tôt ce
mois-ci », « Le mois dernier », « Plus tôt cette année », « Il y a longtemps » ; la semaine commence le
lundi). Un clic sur un autre en-tête (Nom, Taille, Type) supprime les groupes ; un clic droit sur un
titre de groupe ouvre le menu du dossier. Les autres dossiers ne sont pas groupés. Le regroupement
n'existe qu'en vue détails.

**Page d'accueil** : sans dossier en argument, ExplorerMev s'ouvre sur l'accueil (aussi : volet de
gauche, Alt+Origine, palette) : cartes d'**accès rapide** (dossiers connus, lecteurs, distributions
Linux), éléments **épinglés** et **fichiers récents** de Windows (leur contenu n'est jamais lu : rien
n'est téléchargé depuis OneDrive). L'étoile d'un élément l'épingle : il rejoint les favoris et
apparaît aussi dans le volet de gauche (dossiers ou fichiers ; `Ctrl+D` épingle l'élément sélectionné).
**Ce PC** : le titre « Ce PC » du volet de gauche (ou la saisie `Ce PC` dans la barre d'adresse, ou
« Dossier parent » depuis la racine d'un lecteur) affiche tous les lecteurs avec leur icône, une barre
d'occupation (rouge au-delà de 90 %) et l'espace libre sur l'espace total. Un lecteur réseau
injoignable s'affiche sans chiffres au bout de 2,5 s ; F5 recalcule.

Pour reprendre les onglets de la dernière session à la place, régler `startup = "session"` dans
`config.toml` (`%APPDATA%\ExplorerMev\session.txt`). Les favoris sont dans
`%APPDATA%\ExplorerMev\favoris.txt`.

**Apparence** : bouton « Apparence » (ou palette) : mode système, clair ou sombre, huit couleurs d'accent
(bleu, rose, vert, violet, orange, rouge, turquoise, gris) et « fond teinté » qui colore toute la
fenêtre. Les choix sont mémorisés dans `%APPDATA%\ExplorerMev\apparence.txt`. Les filets de focus des
champs de saisie gardent la couleur d'accent de Windows (Slint ne permet pas de la remplacer).

**Linux (WSL)** : le volet de gauche liste les distributions installées (lues dans le registre, sans
démarrer WSL) ; `\\wsl.localhost` est un dossier virtuel « Linux ». Le premier accès à une distribution
arrêtée démarre sa machine virtuelle (2 à 3 s).

**Explorateur par défaut** (désactivé par défaut) : commande « Utiliser ExplorerMev comme explorateur
par défaut… » de la palette (Ctrl+Maj+P), qui demande confirmation, ou `explorermev --default-explorer on`.
Pour votre compte seulement, ExplorerMev s'ouvre alors :

- avec la touche **Windows+E** : sur les versions récentes de Windows 11, ce raccourci est traité par
  `explorer.exe` lui-même (la commande du Registre n'est pas consultée). Un **petit agent résident**
  (`explorermev --hotkey-agent`, lancé à l'ouverture de session par la clé `Run` de
  votre compte) intercepte Win+E, et seulement elle, et ouvre ExplorerMev ; si le lancement échoue le
  raccourci reste à Windows. La fenêtre s'ouvre **au premier plan** (l'agent cède à Windows le droit
  de passer devant, et la fenêtre le demande avec `--foreground`). `--default-explorer off` l'arrête et retire son démarrage automatique ;
- quand un **dossier ou un lecteur** est ouvert depuis un autre programme, avec Win+R ou depuis le
  menu Démarrer (verbe `open` des classes `Directory` et `Drive`).

Ne change pas : `explorer.exe` reste le shell de Windows (barre des tâches, bureau, menu
Démarrer) ; remplacer le shell n'est pas pris en charge. Les fenêtres de l'Explorateur déjà
ouvertes, leur navigation interne et les programmes qui lancent `explorer.exe` directement
(par exemple « Afficher dans le dossier » de certains logiciels) ne sont pas interceptés.

Retour en arrière : « Rendre l'explorateur par défaut à Windows » (palette) ou
`explorermev --default-explorer off` ; `explorermev --default-explorer status` affiche l'état. Seules les
clés de votre compte posées par ExplorerMev sont retirées (elles portent un marqueur) ; si un autre
programme a déjà pris un de ces emplacements, ExplorerMev n'y touche pas. **Ne déplacez pas et ne
supprimez pas `explorermev.exe` tant que l'option est active** : les dossiers ouverts depuis les autres
programmes ne s'ouvriraient plus. Si cela arrive, supprimer à la main
`HKCU\Software\Classes\Directory\shell\open`, `HKCU\Software\Classes\Drive\shell\open` et
`HKCU\Software\Classes\CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}`. `explorermev --win-e on|off`
ne règle que la touche Win+E, jusqu'à la fermeture de la session (l'agent est lancé, mais pas ajouté
au démarrage) ; `off` est refusé tant qu'ExplorerMev est l'explorateur par défaut.

**Aperçu et fichiers venant d'Internet** : les prévisualiseurs de Windows (PDF, Office…) tournent dans
un processus séparé, jamais dans ExplorerMev. Un fichier marqué « provient d'Internet » n'est pas ouvert
de lui-même : le volet propose « Afficher quand même ». Texte brut et images ne sont pas concernés.

**Fermer pendant une copie** : la fenêtre disparaît, mais le programme termine les opérations en cours
avant de s'arrêter.

**Recherche** (Ctrl+Maj+F) : index des noms de tous les volumes NTFS fixes, construit à la
première recherche en parcourant les dossiers (sans droits, en priorité arrière-plan), puis tenu
à jour par une surveillance des volumes. Il est gardé en cache dans
`%LOCALAPPDATA%\ExplorerMev\index` (relu en 0,2 s) et libéré de la mémoire après 5 minutes sans
recherche. La commande « Indexation rapide par la MFT (administrateur)… » lance, après
confirmation (avec un avertissement si le programme se trouve dans un dossier modifiable sans droits
d'administration) et invite de Windows, un petit assistant élevé qui lit la table des fichiers et son
journal de modifications ; il ne transmet que les noms des dossiers que votre compte peut
ouvrir, et s'arrête avec ExplorerMev (détails : [ADR 0003](docs/adr/0003-strategie-index.md)).

La colonne « État » montre l'état OneDrive : nuage (en ligne seulement), coche (disponible
localement), coche pleine (toujours conservé).

## Mesures (machine de développement)

| Cible | Résultat |
|---|---|
| Démarrage < 250 ms | 74–83 ms (à froid approché : 78–79 ms) |
| Mémoire au repos < 60 Mo | 16,7 Mo privés (dossier de 1 000 éléments ; 22,8 Mo en vue icônes) |
| 100 000 fichiers, premier affichage < 150 ms | 9–16 ms |
| 100 000 fichiers, liste triée < 1 s | 61–72 ms |
| Défilement à 60 i/s, 100 000 éléments | vue détails : 0 image > 16,7 ms (fenêtre et plein écran) ; vue icônes : idem, sauf sauts aléatoires en plein écran (81 i/s) |
| Recherche < 50 ms par frappe | frappe → résultats : médiane 8–9 ms, max 17 ms (2,4 millions d'éléments) |
| Thread d'interface jamais bloqué | latence max 12 ms, 0 mesure > 50 ms |

Détails et limites : [phase 3](docs/mesures/phase3.md), [phase 4](docs/mesures/phase4.md),
[phase 5](docs/mesures/phase5.md).

## Limites connues

- **Indexation par la MFT** (assistant élevé) : le code, le protocole et le filtre d'accès sont
  testés, mais l'assistant n'a **jamais tourné élevé** : durée d'énumération et mémoire non
  mesurées. Le comportement de l'élévation depuis le paquet MSIX n'est pas vérifié non plus.
- **Paquet MSIX** : installé et lancé par l'utilisateur (alias `explorermev` fonctionnel,
  identité de paquet détectée), certificat auto-signé approuvé à la main. Le manifeste désactive
  la virtualisation d'écriture du registre pour que « explorateur par défaut » fonctionne dans
  le paquet (chemin enregistré : l'alias `%LOCALAPPDATA%\Microsoft\WindowsApps\explorermev.exe`) ;
  cet effet **n'a pas encore été observé**. Un paquet installé avant cette version refuse
  l'option avec un message (mettre le paquet à jour). Les réglages sont lus et écrits dans un
  emplacement privé du paquet (`%LOCALAPPDATA%\Packages\…\LocalCache`), pas dans
  `%APPDATA%\ExplorerMev`.
- **OneDrive** : jamais de lecture, de vignette ni d'aperçu d'un fichier « en ligne seulement »,
  par construction ; non vérifié sur des fichiers réels de ce type (aucun sur la machine de
  développement).
- **Win+E (agent de raccourci)** : l'agent démarre, est à instance unique et s'arrête sur demande dans le
  code et ses tests (décision pure testée) ; l'interception d'une vraie frappe Win+E **n'a pas été
  observée** (l'exécution de l'agent m'a été refusée par le système de permissions, et je ne simule
  aucune frappe). Idem pour les boutons latéraux de la souris.
- **Aperçu** : texte, images et PDF vérifiés ; les documents Office dépendent des
  prévisualiseurs installés (non testés).
- **Recherche** : volumes NTFS fixes seulement ; un fichier à liens physiques n'est indexé que
  sous un nom ; des droits resserrés après coup ne retirent pas les noms déjà indexés avant la
  reconstruction suivante ; en mode parcours, les changements faits pendant qu'ExplorerMev est
  fermé n'apparaissent qu'à la reconstruction (cache de plus de 10 minutes).
- **Vue icônes, plein écran, sauts aléatoires dans 100 000 éléments** : 81 i/s au lieu des
  60 i/s visés *constants* (quelques images lentes).
- **Mesures** : une seule machine (Ryzen 5 5600X, échelle 100 %), démarrage « à froid »
  approché (l'exécutable seul est relu depuis le disque), ouverture de dossier à froid non
  mesurée.
- **Licence** : aucune n'est définie dans le dépôt ; le manifeste winget généré porte
  `Proprietary` en attendant votre choix.

## Organisation

| Crate | Rôle |
|---|---|
| `crates/fx-win` | Seul crate avec `unsafe` : listing, chemins `\\?\`, DWM, Shell, aperçus, tube nommé, MFT/USN, contrôle d'accès, locale |
| `crates/fx-core` | Modèle sans interface : dossier compact, tri naturel, filtre, historique, chargeur, index de recherche et moteur |
| `crates/fx-ui` | Interface Slint (style fluent, moteur de rendu logiciel) |
| `crates/fx-app` | Binaire `explorermev.exe` : manifeste, icône, journalisation, options, assistant d'indexation élevé |
| `packaging` | Icône, manifeste MSIX, `package.ps1`, manifestes winget |
| `benches` | Benchmarks criterion et générateur de jeux de fichiers |
| `prototypes/slint-scroll` | Prototype jetable de la phase 0 |

## Documentation

- [Architecture](docs/ARCHITECTURE.md)
- Décisions : [0001 Interface](docs/adr/0001-framework-ui.md) ·
  [0002 Listing](docs/adr/0002-methode-listing.md) ·
  [0003 Index](docs/adr/0003-strategie-index.md) ·
  [0004 Panics](docs/adr/0004-strategie-panic.md)
- Mesures : [phase 0](docs/mesures/phase0-prototype.md) · [phase 1](docs/mesures/phase1.md) · [phase 2](docs/mesures/phase2.md) · [phase 3](docs/mesures/phase3.md) · [phase 4](docs/mesures/phase4.md) · [phase 5](docs/mesures/phase5.md) · [phase 6](docs/mesures/phase6.md) · [évolutions](docs/mesures/evolutions.md)
- [Notes Win32](docs/NOTES-WIN32.md)

## Développement

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo run --release -p fx-bench --bin gen-fixtures   # une fois
cargo bench -p fx-bench
target\release\explorermev.exe --self-test "$env:TEMP\explorermev-selftest"   # scénario fonctionnel, dossier vide
```

## Distribution

```powershell
.\packaging\package.ps1                      # compile puis produit dist\ (MSIX, zip, .cer, SHA256SUMS.txt)
.\packaging\package.ps1 -SkipBuild           # réutilise target\release\explorermev.exe
.\packaging\package.ps1 -Thumbprint <empreinte> [-TimestampUrl <url>]   # vrai certificat de signature
.\packaging\package.ps1 -InstallerUrl <url du zip publié>               # + manifestes winget dans dist\winget
```

Prérequis : SDK Windows (`makeappx.exe`, `signtool.exe`). Sans `-Thumbprint`, le script crée un
certificat auto-signé dans le magasin **personnel** de l'utilisateur (`CurrentUser\My`) ; il ne
l'approuve nulle part. L'icône se redessine avec `packaging\make-icons.ps1`. Avant de soumettre
les manifestes à winget-pkgs : renseigner l'éditeur, la licence et les URL.

Journal : `%LOCALAPPDATA%\ExplorerMev\logs`, niveau réglé par la variable `EXPLORERMEV_LOG`
(`error`, `warn`, `info`, `debug`, `trace`, `off`).
