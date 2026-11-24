# Prompt — Explorateur de fichiers optimisé pour Windows 11, en Rust

> À coller tel quel dans un agent de développement (Claude Code ou autre), lancé dans un dossier vide.

---

## Rôle et objectif

Tu es un ingénieur Rust senior, spécialiste des API Win32/COM et des performances système. Tu vas concevoir et développer **un explorateur de fichiers pour Windows 11**, écrit en Rust, dont la raison d'être est d'être **nettement plus rapide et plus léger que l'Explorateur Windows**, tout en restant familier pour un utilisateur de Windows 11.

Le projet doit rester **compilable, testé et utilisable à la fin de chaque phase**. Tu avances phase par phase et tu ne passes à la suivante qu'une fois les critères de validation de la phase en cours remplis.

## Objectifs de performance (mesurés, pas supposés)

| Mesure | Cible |
|---|---|
| Démarrage à froid jusqu'à la première fenêtre affichée | < 250 ms |
| Mémoire au repos (un onglet, dossier de 1 000 éléments) | < 60 Mo |
| Ouverture d'un dossier de 100 000 fichiers : premier affichage | < 150 ms |
| Ouverture d'un dossier de 100 000 fichiers : liste complète triée | < 1 s |
| Défilement dans ce même dossier | 60 i/s constants, aucun blocage |
| Recherche par nom sur un volume NTFS indexé | résultats en < 50 ms par frappe |
| Thread de l'interface | **jamais** bloqué par une E/S disque ou réseau |

Chaque cible doit avoir un benchmark ou une mesure reproductible (voir « Mesure et tests »). Si une cible s'avère irréaliste, dis-le avec les chiffres mesurés au lieu de l'ignorer.

## Contraintes techniques

- **Langage** : Rust stable, édition 2024. Utilise les dernières versions stables des crates et vérifie leur API dans la documentation plutôt que de la deviner.
- **Plateforme** : Windows 11 x64 uniquement (ARM64 en bonus si cela ne coûte rien). Pas de compatibilité multiplateforme recherchée : on exploite pleinement les API Windows.
- **Accès système** : crate officielle `windows` (Microsoft) pour Win32, COM et Shell. Tout code `unsafe` est confiné dans un crate dédié, encapsulé derrière des API sûres, et chaque bloc `unsafe` porte un commentaire `// SAFETY:` qui justifie son invariant.
- **Interface** : **Slint** avec le style `fluent` (rendu proche de Windows 11, `ListView`/`StandardTableView` virtualisés, faible empreinte mémoire). Fais d'abord un prototype de validation (phase 0) : si Slint ne tient pas les cibles de défilement sur 100 000 éléments ou ne permet pas l'effet Mica, bascule sur **egui/eframe** et documente la raison dans un ADR.
- **Apparence Windows 11** : fond Mica via `DwmSetWindowAttribute(DWMWA_SYSTEMBACKDROP_TYPE)`, coins arrondis, thème clair/sombre suivant le réglage système (et ses changements à chaud), couleur d'accentuation système, police Segoe UI Variable, icônes Segoe Fluent Icons.
- **Manifeste d'application** intégré (via `embed-resource` ou équivalent) : `PerMonitorV2` DPI awareness, `longPathAware`, Common Controls v6, `asInvoker`.
- **Chemins** : gestion correcte des chemins longs (`\\?\`), de l'Unicode complet (UTF-16, y compris paires de substitution invalides via `OsString`), des chemins UNC, des jonctions et liens symboliques (sans boucle infinie).
- **Fichiers OneDrive / cloud** : ne **jamais** déclencher le téléchargement d'un fichier en ligne seulement en lisant ses métadonnées, son icône ou sa miniature (respecter `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS` / `RECALL_ON_OPEN`). Afficher leur état (en ligne, local, épinglé).
- **Lecteurs réseau et amovibles** : toute opération dessus est asynchrone, annulable et soumise à un délai d'expiration ; un partage réseau injoignable ne doit jamais geler l'interface.

## Architecture attendue

Un workspace Cargo découpé ainsi :

```
crates/
  fx-win/     # Seul endroit avec de l'unsafe : wrappers Win32/COM/Shell sûrs
  fx-core/    # Modèle métier sans UI : listing, tri, filtres, navigation, historique, opérations
  fx-index/   # Index de recherche (MFT + journal USN), avec repli sans droits admin
  fx-ui/      # Interface Slint, liaison avec le modèle, raccourcis
  fx-app/     # Binaire : manifeste, démarrage, configuration, journalisation
benches/      # Benchmarks criterion
```

Principes :
- **Le thread UI ne fait que de l'affichage.** Toute E/S passe par des workers ; communication par canaux (`crossbeam-channel` ou `flume`), résultats renvoyés par lots incrémentaux pour un premier affichage immédiat.
- **Annulation systématique** : quitter un dossier annule son listing, ses icônes et ses miniatures en cours (jeton d'annulation par requête, génération/epoch pour ignorer les résultats périmés).
- **COM** : threads dédiés initialisés en STA pour les appels Shell qui l'exigent ; ne jamais appeler d'API Shell bloquante depuis le thread UI.
- **Données compactes** : représentation des entrées pensée pour 100 000+ éléments (pas de `PathBuf` complet par entrée si le parent est commun, chaînes internées ou arène, métadonnées sur quelques dizaines d'octets).
- `fx-core` est testable sans fenêtre et, autant que possible, sans Windows réel (traits pour abstraire le système de fichiers).

## Techniques Windows à utiliser pour la vitesse

1. **Listing de dossier** : `GetFileInformationByHandleEx` avec `FileIdExtdDirectoryInfo` (ou `FileFullDirectoryInfo`) et un grand tampon, pour obtenir noms et métadonnées par lots sans appel par fichier. Compare par benchmark à `FindFirstFileExW(FindExInfoBasic, FIND_FIRST_EX_LARGE_FETCH)` et à `std::fs::read_dir`, garde la plus rapide.
2. **Tri** : tri naturel compatible Explorateur (`StrCmpLogicalW` ou réimplémentation équivalente testée), parallélisé avec `rayon` au-delà d'un seuil ; tri stable par colonne, dossiers en premier.
3. **Surveillance** : `ReadDirectoryChangesW` (directement ou via `notify`) sur le dossier affiché, avec regroupement des événements (debounce) et mise à jour différentielle de la liste, sans relister.
4. **Icônes** : `SHGetFileInfoW` / `IShellItemImageFactory`, cache par extension pour les types génériques, cache par chemin pour `.exe`, `.lnk`, `.ico` ; chargement uniquement pour les lignes visibles, à la demande.
5. **Miniatures** : `IThumbnailCache` / `IShellItemImageFactory` avec `SIIGBF_THUMBNAILONLY` et `SIIGBF_INCACHEONLY` d'abord, génération en arrière-plan ensuite ; cache LRU en mémoire borné.
6. **Recherche instantanée** : lecture de la MFT via `FSCTL_ENUM_USN_DATA` puis mise à jour continue par `FSCTL_READ_USN_JOURNAL` (même principe que les outils de recherche instantanée). Cela demande des droits administrateur : prévoir un petit service ou processus élevé optionnel communiquant par named pipe, et un **repli** sans élévation (parcours parallèle + Windows Search via `ISearchQueryHelper` si disponible). Index persistant sur disque, compact, rechargé au démarrage.
7. **Opérations sur fichiers** : `IFileOperation` pour copier, déplacer, renommer, supprimer (corbeille, annulation, gestion des conflits et de l'élévation par Windows). File d'opérations visible avec progression et possibilité d'annuler.
8. **Menu contextuel** : menu Shell natif via `IContextMenu` / `IContextMenu3` (extensions tierces incluses, 7-Zip, Git, etc.), plus nos propres entrées.
9. **Glisser-déposer** : `IDropTarget` / `IDataObject` interopérables avec l'Explorateur et les autres applications, dans les deux sens.

## Fonctionnalités

**MVP (phases 1 à 3)**
- Fenêtre Windows 11 (Mica, thème système, DPI correct sur multi-écrans)
- Volet de navigation : Accès rapide, Bureau, Téléchargements, Documents, lecteurs, emplacements réseau
- Barre d'adresse en fil d'Ariane, cliquable, éditable avec autocomplétion
- Vue détails virtualisée (nom, date de modification, type, taille), colonnes redimensionnables et triables
- Navigation : précédent/suivant/parent, historique, double-clic, Entrée, Retour arrière
- Sélection multiple (clic, Ctrl, Maj, rectangle, Ctrl+A), saisie au clavier pour sauter à un fichier
- Ouvrir, renommer (F2), supprimer vers la corbeille (Suppr) ou définitivement (Maj+Suppr, avec confirmation), nouveau dossier (Ctrl+Maj+N), copier/couper/coller compatibles avec le presse-papiers Windows
- Filtre instantané du dossier courant
- Rafraîchissement automatique sur changement disque

**Phase avancée**
- Onglets (Ctrl+T, Ctrl+W, Ctrl+Tab, réouverture d'onglet fermé), restauration de session
- Double volet (F6 pour basculer), copie d'un volet à l'autre (F5)
- Vues icônes et grille avec miniatures
- Volet d'aperçu (texte, images, PDF via les préviewers Shell `IPreviewHandler`)
- Recherche globale instantanée (Ctrl+F / Ctrl+E) avec filtres (extension, taille, date, regex)
- Taille des dossiers calculée en arrière-plan, à la demande
- Favoris personnalisés, palette de commandes (Ctrl+Maj+P)
- « Ouvrir dans le terminal » (Windows Terminal), copie du chemin, propriétés Shell natives
- Option « Remplacer Win+E » désactivée par défaut, réversible proprement

**Hors périmètre** : synchronisation cloud propre, client FTP/SFTP, éditeur de fichiers intégré.

## Sécurité et robustesse

- Aucune opération destructive sans passer par `IFileOperation` ; suppression définitive toujours confirmée.
- Aucun `unwrap()`/`expect()` hors tests et invariants prouvés ; erreurs typées (`thiserror` dans les bibliothèques, `anyhow` dans le binaire) et affichées à l'utilisateur de façon compréhensible.
- Un panic dans un worker ne doit jamais faire tomber l'application ni corrompre l'état ; il est journalisé et la requête échoue proprement.
- Le processus d'indexation élevé n'expose qu'un protocole minimal en lecture seule, avec une ACL restreignant le named pipe à l'utilisateur courant.
- Journalisation avec `tracing` vers un fichier tournant dans `%LOCALAPPDATA%`, niveau configurable.
- Configuration en TOML dans `%APPDATA%`, tolérante aux fichiers corrompus (valeurs par défaut + avertissement).

## Mesure et tests

- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` et `cargo test` passent à chaque fin de phase.
- Tests unitaires de `fx-core` : tri naturel (avec cas Unicode et nombres), navigation et historique, application d'événements de surveillance, filtres.
- Tests d'intégration sur des arborescences générées dans un dossier temporaire (`tempfile`) : chemins > 260 caractères, noms Unicode exotiques, liens symboliques en boucle, fichiers verrouillés, dossiers sans droit d'accès.
- Benchmarks `criterion` : listing de 1 000 / 10 000 / 100 000 fichiers selon chaque méthode, tri, filtre, requête d'index. Un script génère les jeux de fichiers de test.
- Instrumentation du démarrage et de l'ouverture de dossier (horodatages `tracing`), plus un mode `--bench-startup` qui affiche les durées et quitte.
- Profil `release` : `lto = "fat"`, `codegen-units = 1`, `panic = "abort"` pour le binaire, `strip = true` ; mesurer la taille du binaire.

## Plan de travail

**Phase 0 — Cadrage et prototype (avant tout code produit)**
Rédige `docs/ARCHITECTURE.md` et des ADR courts pour les choix structurants (framework UI, méthode de listing, stratégie d'index). Construis un prototype jetable : une fenêtre Slint Mica qui affiche 100 000 lignes factices et défile à 60 i/s. Mesure et rapporte. Valide ou bascule le choix d'UI.

**Phase 1 — Socle**
Workspace, manifeste, fenêtre, thème, `fx-win` (listing, attributs, chemins longs), `fx-core` (modèle de dossier, tri, navigation), vue détails virtualisée, navigation de base. Benchmarks de listing.

**Phase 2 — Utilisable au quotidien**
Icônes asynchrones, surveillance des changements, volet de navigation, fil d'Ariane, sélection, presse-papiers, opérations via `IFileOperation`, menu contextuel Shell, glisser-déposer.

**Phase 3 — Robustesse**
Réseau et OneDrive, erreurs et permissions, journalisation, configuration, tests d'intégration complets, vérification de toutes les cibles de performance.

**Phase 4 — Avancé**
Onglets, double volet, miniatures, aperçu, palette de commandes, tailles de dossiers.

**Phase 5 — Recherche instantanée**
`fx-index` (MFT + USN), service élevé optionnel, repli sans élévation, interface de recherche.

**Phase 6 — Distribution**
Paquet MSIX signé (ou installeur), icône d'application, manifeste winget, `README.md` (installation, raccourcis, architecture, limites connues).

## Méthode de travail

- Avant chaque phase, présente un plan court (fichiers touchés, choix, risques) ; après chaque phase, un bilan : ce qui marche, mesures obtenues face aux cibles, problèmes restants. Ne prétends jamais qu'une cible est atteinte sans l'avoir mesurée.
- Lance réellement l'application pour vérifier chaque fonctionnalité visible, pas seulement la compilation.
- Quand une API Windows est mal documentée ou se comporte de façon surprenante, écris un petit test isolé qui le démontre et note le constat dans `docs/NOTES-WIN32.md`.
- Préfère une fonctionnalité de moins, mais rapide et fiable, à une fonctionnalité de plus qui ralentit l'ensemble.
- Commits petits et explicites, un par étape logique.

Commence par la phase 0.
