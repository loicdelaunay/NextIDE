# NextIDE

IDE autonome pour **C#, ASP.NET Core, Blazor et .NET MAUI** (.NET 8 à .NET 11), qui gère
aussi **C/C++, Rust, Go et JavaScript/TypeScript**, plus YAML, JSON et TOML. Écrit en
**Rust**. Un seul exécutable, une base **SQLite** à côté, et un dossier `workspace/` où l'IDE
télécharge à la demande ce dont il a besoin. Interface **Material Design 3**.

```
NextIDE.exe
nextide.db                 réglages, historique, onglets, index du code (SQLite, WAL)
workspace/
  sdks/dotnet/             SDK et runtimes .NET privés (8 → 11), workloads
  sdks/rust|go|node|cmake|llvm-mingw/   chaînes d'outils téléchargées à la demande
  packages/nuget/          paquets NuGet (NUGET_PACKAGES)
  packages/http-cache/ et plugins-cache/, cache/nuget-scratch/   caches NuGet
  tools/                   serveurs de langage (Roslyn, clangd, rust-analyzer, gopls,
                           typescript-language-server), débogueur
  templates/  cache/  logs/  projects/
```

Rien n'est installé ailleurs sur la machine : les processus `dotnet` lancés par l'IDE
reçoivent `DOTNET_ROOT`, `NUGET_PACKAGES`, `DOTNET_CLI_HOME`… pointant dans `workspace/`.
Les outils déjà présents sur la machine (gcc, clang, cargo, go, node…) sont utilisés tels
quels ; ceux du `workspace/` passent en tête du `PATH`.

## Fonctionnalités

| Domaine | Détail |
| --- | --- |
| Solutions | `.sln`, `.slnx`, `.csproj` ou simple dossier ; détection Console / ASP.NET / Blazor / MAUI / Tests ; dans un dossier, crates Cargo, modules Go, paquets npm et projets CMake |
| Éditeur | Rendu virtualisé (seules les lignes visibles), rope, annuler/rétablir, coloration incrémentale tree-sitter (C#, Rust, Go, JavaScript, TypeScript/TSX, C, C++, JSON, YAML, TOML, XML/csproj/XAML) ; gouttière comme Rider (curseur main et breakpoint fantôme sur la ligne survolée) ; icônes de fichiers colorées par type, comme les thèmes d'icônes de VS Code (explorateur, onglets, recherche) ; minimap sur le bord droit du code, par-dessus le texte avec une opacité réglable (Réglages > Editor, désactivable) ; zoom `Ctrl` + molette comme Rider (texte du code et consoles de build / run / outils) |
| Intelligence C# | Complétion, diagnostics en direct, survol, aide aux paramètres, aller à la définition, usages, renommage, formatage — via le serveur Roslyn officiel (`roslyn-language-server`) |
| Autres langages | Mêmes fonctions via clangd (C/C++), rust-analyzer, gopls, typescript-language-server et Pyright (Python), démarrés selon les fichiers ouverts |
| Python | Coloration, structure, Code Vision, aide des mots-clés ; projets `pyproject.toml` / `requirements.txt` / `setup.py` / `Pipfile` (Django, FastAPI, Flask détectés) ; environnement virtuel `.venv` pris en compte (créé par Restore) ; Build (vérification de syntaxe), Run (`main.py`, `app.py`, `manage.py runserver`…) ; tests pytest (rapport JUnit, cas paramétrés) ou unittest dans la fenêtre Tests ; paquets PyPI vérifiés dans l'onglet CVE ; Python (CPython autonome) et Pyright téléchargeables dans Réglages > SDK > Python |
| SQLite | Fenêtre d'outil « Database » comme Rider : un fichier `.db` / `.sqlite` ouvert depuis l'explorateur (ou trouvé dans la solution) montre ses tables et vues avec leur nombre de lignes, les données par pages (tri par colonne, valeur de la cellule, copie en TSV / JSON), le schéma (colonnes, clés, clés étrangères, index, triggers) et une console SQL colorée (Ctrl+Entrée, plusieurs instructions, lecture seule tant que « Allow changes » est éteint) ; un fichier `.sql` se colore et s'exécute dans la base (clic droit) |
| Documentation | Carte au survol (ou `Ctrl+Q` / `Ctrl+K Ctrl+I`) : référence des mots-clés avec exemple, déclaration et commentaire de doc trouvés dans le code, infos du serveur de langage, problèmes, « Explain with AI » ; `Ctrl+clic` va à la déclaration, même sans serveur |
| Code Vision | Comme Rider, au-dessus de chaque type et membre (C#, Rust, Go, JavaScript/TypeScript, C/C++) : nombre d'usages, implémentations, overrides, héritiers et méthodes d'extension, calculés en arrière-plan sur toute la solution (modifications non enregistrées comprises) ; un clic va à l'endroit ou liste les résultats dans un popup près de la souris (flèches, Entrée, épingle vers « Usages »), comme « Find usages » et les définitions multiples ; désactivable dans Réglages > Editor |
| HTML / CSS / Vue | Coloration (tree-sitter) des pages HTML, des feuilles CSS / SCSS / Less et des composants Vue (et Svelte), avec les blocs `<script>` (JavaScript ou TypeScript selon `lang`) et `<style>` colorés dans leur langage ; structure (fonctions des scripts, sélecteurs, `@media`, `@keyframes`) ; avec les serveurs HTML et CSS (installés avec celui du JSON : Réglages > SDK > JavaScript) : complétion des balises, attributs et propriétés avec la documentation MDN, validation (« Unknown property »), formatage ; aperçu en direct d'une page HTML (bouton « Preview », clic droit dans l'éditeur ou l'explorateur) : servie sur 127.0.0.1 avec les CSS, scripts et images du projet, dans le navigateur, et rechargée pendant la frappe, même sans enregistrer |
| YAML / JSON / TOML | Coloration, erreurs de syntaxe en direct et formatage JSON, sans serveur ; avec le serveur JSON (Réglages > SDK > JavaScript) : validation, complétion et survol par schéma (package.json, tsconfig, appsettings, launchSettings… ou `$schema`) |
| Recherche | « Search everywhere » : l'onglet All liste tous les types, membres et fichiers trouvés, les meilleurs d'abord et, parmi eux, les plus proches du fichier ouvert (même fichier, dossier, projet) ; respect de la casse avec `Aa` (Alt+C) ; recherche dans les fichiers, sur un index trigramme FTS5 mis à jour de façon incrémentale |
| Navigation | Comme Rider, « Back » / « Forward » (`Ctrl+-` / `Ctrl+Maj+-` avec Rider et Visual Studio, `Alt+←` / `Alt+→` avec VS Code, boutons arrière / avant de la souris, flèches de la barre du haut, menu Navigate) : l'historique des endroits quittés par un saut (aller à la définition, usages, résultats de recherche, Search everywhere, membres de la structure ou de l'explorateur, changement d'onglet, déplacement du curseur de plus de dix lignes), qui suit les lignes ajoutées ou supprimées et oublie les fichiers disparus ; « Recent files » (`Ctrl+E`) : les fichiers ouverts récemment dans la solution (mémorisés), le plus récent d'abord sans le fichier courant (Entrée revient au précédent), icônes et dossiers estompés, filtre à la frappe, flèches et Entrée, fichiers modifiés marqués (point s'ils ne sont pas enregistrés) et « Edited only » (`Ctrl+E` de nouveau) |
| Signets | Comme Rider : un signet sur la ligne du curseur (`F11` avec Rider, `Ctrl+K Ctrl+K` avec VS Code et Visual Studio, clic droit dans l'éditeur, menu Navigate), marqué d'un ruban dans la gouttière (dans sa propre colonne, entre les icônes de test et les numéros de ligne), suivant / précédent d'un fichier à l'autre (`Alt+F11` / `Alt+Maj+F11`, `Ctrl+K Ctrl+N` / `Ctrl+K Ctrl+P`), liste dans un popup (`Maj+F11`, `Ctrl+K Ctrl+W`) avec la ligne de chaque signet : Entrée ou un clic y va, Suppr ou la croix l'enlève ; mémorisés par solution dans la base, leurs lignes suivent les modifications du fichier ouvert (dans Rider les touches `F11` / `Maj+F11` ne font plus « step into / out », gardés sur `F7` / `Maj+F8`) |
| Live templates | Comme Rider : une abréviation suivie de Tab (ou choisie dans la liste de complétion, où les modèles ont leur icône, leur description et l'aperçu du code) écrit le code avec des champs à remplir ; Tab / Maj+Tab passent d'un champ à l'autre (Tab accepte aussi l'élément de complétion affiché), un champ utilisé deux fois se modifie aux deux endroits (la variable de `for`), Entrée ou Échap termine avec le curseur à la marque de fin, l'indentation suit la ligne et les réglages du fichier ; C# : `prop`, `propg`, `propfull`, `ctor` (nom du type englobant), `cw`, `for`, `forr`, `foreach`, `if`, `else`, `while`, `do`, `try`, `tryf`, `switch`, `using`, `lock`, `class`, `interface`, `enum`, `record`, `struct`, `namespace`, `svm`, `main`, `test` (`[Fact]`, `[Test]` ou `[TestMethod]` selon le projet), `nn`, `ifn`, `todo` ; quelques-uns pour JavaScript / TypeScript, Python, Rust, Go et HTML ; Réglages > Features : activer / désactiver, chaque modèle intégré, et ses propres modèles (ajout, modification, suppression, enregistrés dans la base ; `$nom$`, `$nom=défaut$`, `$END$`, `$CLASS$`) |
| Usages surlignés | Comme Rider, quand le curseur s'arrête sur un nom, chacune de ses occurrences dans le fichier reçoit un fond discret, et un trait dans la minimap : d'après le serveur de langage (`textDocument/documentHighlight`, les écritures dans une autre teinte que les lectures) quand il est prêt, sinon les identifiants identiques trouvés avec l'arbre tree-sitter (hors commentaires et chaînes) ; effacé dès que le texte change, sans clignoter pendant les déplacements dans le mot ; désactivable (Réglages > Editor) |
| Coloration sémantique | Comme Rider, les jetons sémantiques du serveur de langage (`textDocument/semanticTokens`, décodés avec la légende du serveur) s'ajoutent à la coloration tree-sitter : classes, structs, interfaces, enums, paramètres de type, champs, propriétés, événements, méthodes et méthodes d'extension, paramètres, variables locales, constantes et membres d'enum, espaces de noms ont leur couleur dans chaque thème, les membres statiques en italique ; demandés après une pause de la frappe pour chaque version du texte, les précédents suivent les modifications en attendant (aucun clignotement) ; vérifié avec Roslyn (C#), activé pour tout serveur qui annonce une légende ; désactivable (Réglages > Editor) |
| Sélection | « Extend selection » / « Shrink selection » comme Rider (`Ctrl+W` / `Ctrl+Maj+W` avec Rider, `Maj+Alt+→` / `Maj+Alt+←` avec VS Code et Visual Studio, menu Edit) : le mot, puis les nœuds de l'arbre tree-sitter qui l'entourent (le texte d'une chaîne avant la chaîne, les arguments avant les parenthèses, l'appel, l'instruction, le contenu d'un bloc puis le bloc, le membre, le type…) jusqu'au fichier entier ; sans arbre : mot, ligne, paragraphe, fichier ; réduire repasse par les mêmes étapes |
| Curseurs multiples | Comme VS Code et Rider : `Alt+clic` (ou `Alt+Maj+clic`) ajoute ou retire un curseur, `Ctrl+Alt+↑` / `Ctrl+Alt+↓` en ajoutent un au-dessus / au-dessous des autres, « occurrence suivante » de la sélection (`Ctrl+D` avec VS Code, `Alt+J` avec Rider, `Maj+Alt+.` avec Visual Studio ; le mot du curseur d'abord, puis ses occurrences en mot entier, casse respectée), la sauter (`Ctrl+K Ctrl+D`, `Alt+Maj+K`, `Maj+Alt+/`), retirer la dernière ajoutée (`Ctrl+U`, `Alt+Maj+J`, `Maj+Alt+,`), toutes les occurrences (`Ctrl+Maj+L`, `Ctrl+Alt+Maj+J`, `Maj+Alt+;`), `Échap` revient à un seul curseur ; frappe, Entrée (avec l'indentation), Retour arrière / Suppr (et par mot), Tab / Maj+Tab, paires automatiques, commentaire, dupliquer / supprimer / déplacer la ligne (une fois par bloc de lignes), déplacements et sélection au clavier s'appliquent à chaque curseur en une seule étape d'annulation, qui rend tous les curseurs ; coller met une ligne par curseur quand le presse-papiers en a autant, sinon tout le texte à chacun, copier / couper joignent les sélections par des sauts de ligne ; la complétion validée s'insère à chaque curseur ; les popups, l'aide aux paramètres, les live templates et le renommage suivent le curseur principal ; la barre d'état affiche « 3 carets » ; menu Edit |
| Sélection en colonne | `Alt+glisser` ou glisser avec le bouton du milieu, `Ctrl+Maj+Alt+flèches` (et `Maj+Alt+↑` / `↓` avec Visual Studio) : un curseur par ligne, sélection entre les deux colonnes (tabulations comptées), curseur au bout des lignes trop courtes ; « Column selection mode » (menu Edit, `Maj+Alt+Inser`) : le glisser simple et `Maj+flèches` font un rectangle |
| Repliement | Régions trouvées dans l'arbre tree-sitter de chaque langage (corps des types et des membres, accesseurs, lambdas, initialiseurs d'objets et de collections, `switch`, commentaires sur plusieurs lignes et suites de commentaires `//` / `///`, blocs de `using` / `import` / `#include`, `#region` … `#endregion`, objets et tableaux JSON, paires YAML, tables TOML, éléments XML / HTML, règles CSS), titres et blocs de code en Markdown, indentation pour les autres fichiers ; chevrons dans la gouttière au survol (ou toujours : Réglages > Editor), toujours affichés sur une région repliée, un clic replie ou déplie ; la première ligne reste visible, suivie d'une pastille `{…}` (clic : déplier ; survol : aperçu des lignes cachées) ; le curseur ne reste jamais dans une région repliée (les flèches la sautent, un saut vers une ligne cachée — recherche, aller à la ligne ou à la définition, arrêt du débogueur, navigation dans les problèmes — la déplie, une modification des lignes cachées aussi) ; replier / déplier au curseur (`Ctrl+Maj+[` / `Ctrl+Maj+]` partout, aussi `Ctrl+Alt+-` / `Ctrl+=` avec Rider, basculer : `Ctrl+K Ctrl+L`, `Ctrl+M Ctrl+M`, `Ctrl+.`), tout replier sauf les corps des types, comme « collapse to definitions » (`Ctrl+K Ctrl+0`, `Ctrl+M Ctrl+O`, `Ctrl+Maj+Alt+-`), tout déplier (`Ctrl+K Ctrl+J`, `Ctrl+M Ctrl+L`, `Ctrl+Maj+=`), menu Edit ; les régions repliées suivent les modifications et sont mémorisées par fichier avec la session ; numéros de ligne, breakpoints, icônes de test, marques Git, signets, Code Vision, minimap (lignes repliées estompées), barre de défilement, Page préc. / suiv. en tiennent compte |
| Retour à la ligne | Par éditeur (`Alt+Z`, menu Edit) et en réglage (Réglages > Editor : désactivé, activé ou fichiers de texte seulement — Markdown, texte —, par défaut) : les longues lignes continuent sur la ligne visuelle suivante à la largeur de l'éditeur, coupées après une espace ou une ponctuation (sinon à la colonne), avec l'indentation du début de la ligne et sans numéro ; ↑ / ↓ et Page préc. / suiv. par ligne visuelle, Origine / Fin aussi (Origine : début de la ligne visuelle, puis de la ligne ; Fin : fin de la ligne visuelle, puis de la ligne) ; clics, sélection, recherche, diagnostics, inlay hints, usages, couleurs sémantiques et curseurs suivent les lignes visuelles ; pas de défilement horizontal ; la minimap garde les lignes du fichier. Repliement et retour à la ligne passent par une seule mise en page des lignes visuelles (nombre de lignes visuelles de chaque ligne en cache, seules les lignes modifiées remesurées) : en faisant défiler un fichier de 50 000 lignes, l'éditeur prend ~1 ms par image, retour à la ligne ou non (`--bench-scroll N` le mesure) |
| Rechercher et remplacer | Barre de recherche de l'éditeur (`Ctrl+F`) avec une ligne de remplacement (`Ctrl+H`, `Ctrl+R` avec les raccourcis Rider, ou le chevron) : respect de la casse, mot entier, expression régulière (`Alt+C`, `Alt+W`, `Alt+R` ; groupes `$1` / `${nom}` dans le remplacement, motif invalide signalé et jamais appliqué), dans la sélection quand elle couvre plusieurs lignes (`Alt+L`), « 3 of 17 », Entrée / Maj+Entrée pour l'occurrence suivante / précédente, Tab d'un champ à l'autre ; Replace remplace l'occurrence sélectionnée puis passe à la suivante (Entrée dans le champ de remplacement), Replace all remplace tout en une seule étape d'annulation (`Ctrl+Alt+Entrée`) ; rien n'est remplacé dans un document en lecture seule ; dans la fenêtre « Search » (`Ctrl+Shift+H`, `Ctrl+Shift+R` avec Rider, ou son bouton), les mêmes options et un champ de remplacement : chaque ligne trouvée montre le résultat (ancien texte barré en rouge, nouveau en vert), Replace pour une occurrence (au survol), pour un fichier, ou Replace all après confirmation (nombre d'occurrences et de fichiers) ; les fichiers ouverts sont modifiés dans leur éditeur (annulable, à enregistrer ensuite), les autres réécrits sur le disque en arrière-plan en gardant BOM et fins de ligne, chaque occurrence revérifiée (un fichier modifié depuis la recherche n'est pas abîmé, les occurrences disparues sont ignorées et signalées) ; l'index et la liste sont mis à jour, les fichiers ouverts non enregistrés y sont cherchés dans leur texte |
| Build / Run | `dotnet build/run/test`, `cargo`, `go build/run/test`, scripts npm, CMake ; sortie cliquable, liste des problèmes ; configurations de lancement comme Rider (liste dans la barre du haut, « Edit configurations… ») : projet, profil de `launchSettings.json`, framework cible, arguments du programme, dossier de travail, variables d'environnement, build avant le lancement — utilisées par Run (`dotnet run`, ou la chaîne native) et par le débogueur ; une configuration par projet et profil proposée d'office |
| Terminal | Fenêtre d'outil « Terminal » comme Rider / VS Code (`` Ctrl+` `` avec les raccourcis VS Code et Visual Studio, `Alt+F12` avec ceux de Rider, menu Tools, « Search everywhere ») : plusieurs terminaux en onglets (`+` et choix du shell, titre donné par le programme, renommer par double clic, fermeture confirmée quand un programme tourne encore), démarrés dans le dossier de la solution avec le SDK .NET, les chaînes d'outils et le proxy du `workspace/` dans leur environnement (`TERM=xterm-256color`, `COLORTERM=truecolor`) ; shell par défaut (`$SHELL` ; sous Windows, avec ConPTY, PowerShell 7, Windows PowerShell ou cmd, et Git Bash s'il est installé) ou choisi dans Réglages > Terminal (programme, arguments, taille du texte, historique, curseur clignotant) ; couleurs du thème (16 couleurs ANSI lisibles en clair comme en sombre, 256 couleurs, couleurs vraies), gras, atténué, italique, souligné, inversé, programmes plein écran (vi, less, top), souris transmise aux programmes qui la demandent ; historique (molette, `Shift+PgUp` / `Shift+PgDn`, barre de défilement), sélection à la souris (double clic : mot, triple clic : ligne), copier `Ctrl+Shift+C` (ou `Ctrl+C` quand du texte est sélectionné, sinon `Ctrl+C` interrompt le programme), coller `Ctrl+Shift+V`, `Ctrl+V`, `Shift+Inser` ou clic du milieu, menu du clic droit (copier, coller, tout sélectionner, effacer, arrêter le programme), `Ctrl` + molette pour la taille du texte ; avec le focus, toutes les touches vont au shell (`Échap` compris), sauf le raccourci du terminal et les raccourcis de l'IDE choisis dans les réglages ; `Ctrl+clic` sur `fichier:ligne:colonne` ou une URL ; « Open in terminal » au clic droit d'un dossier, d'un projet ou de la solution ; un terminal terminé affiche `[process exited with code N]` et redémarre avec Entrée ; ce qui tourne dans un terminal s'arrête avec lui, avec la solution et avec l'IDE |
| Explorateur | Comme Rider : sélectionner le fichier ouvert, tout replier, et un menu ⋮ d'options (toujours sélectionner le fichier ouvert, ouvrir d'un simple clic, afficher les membres des fichiers avec leur signature, dossiers en premier, afficher tous les fichiers dont bin/obj et dossiers cachés) ; option « Show structure » : la structure du fichier courant sous l'arbre (types et membres avec paramètres et types, `GetTasks() : Task<…>`, `_logger : ILogger<…>`), le membre au curseur surligné, tri par nom, séparateur déplaçable ; clic droit sur un projet ou la solution : « Build », « Rebuild », « Clean » et « Install dependencies » (dotnet restore, npm install, environnement Python), sous-menu « Advanced build » des projets .NET comme Rider (build / rebuild / clean de ce projet seul sans ses références, build avec un journal détaillé, restauration forcée, pack NuGet, publish), « Manage references… » (références entre projets), éditer le `.csproj`, le `.sln` ou le `.slnx` dans un onglet |
| Problèmes | Liste virtualisée et calculée une fois par changement (aucun ralentissement avec des milliers de problèmes) ; fenêtre « Problems » comme Rider, avec trois portées et leurs compteurs : fichier courant, projet du fichier, tous les projets, et des bascules erreurs / avertissements / infos ; problèmes en direct des fichiers ouverts, analyse de toute la solution par Roslyn (`workspace/diagnostic`, erreurs du compilateur de chaque fichier même fermé) et diagnostics poussés pour tout le projet (rust-analyzer, gopls), complétés par le dernier build |
| Tests unitaires | Fenêtre « Tests » comme Rider : tests de chaque projet trouvés dans le code (xUnit, NUnit, MSTest, `#[test]` Rust, `TestX` Go, Vitest, Jest), arbre projet › espace de noms / module / fichier › classe / `describe` › test, lancer tout, une sélection, un projet ou les échecs, résultats en direct, durées, message, pile d'appels cliquable, sortie, cas des tests paramétrés ; icônes ▶ dans la gouttière de l'éditeur ; tests continus (« On save » : off, projets touchés, tous) : après un enregistrement (et la fin d'un build en cours), les tests du projet du fichier et des projets qui le référencent (graphe des références) repartent en silence, une nouvelle sauvegarde annule la passe en cours, état « Continuous: 42 passed, 1 failed » dans la barre d'état (clic → fenêtre Tests) ; arbre groupé par projet, par résultat ou par durée ; export des résultats en JUnit XML |
| Couverture de code | « Run with coverage » (tous les tests, la sélection, un projet ou le menu d'un test) : `dotnet test --collect "XPlat Code Coverage"` (coverlet, rapport Cobertura) et `go test -coverprofile` ; fenêtre « Coverage » : assembly › espace de noms › classe › méthode avec % de lignes (barre) et de branches, tri par nom ou du moins couvert, filtre, clic → source, « Clear coverage », total dans la fenêtre Tests ; fine bande dans la gouttière de l'éditeur (couvert, partiellement couvert, non couvert, détail au survol) qui suit le repliement ; les lignes d'un fichier modifié disparaissent ; projet sans `coverlet.collector` signalé, ajout du paquet en un clic |
| Profileur .NET | Fenêtre « Profiler » sur les outils de diagnostic de Microsoft (`dotnet-counters`, `dotnet-trace`, `dotnet-gcdump`, `dotnet-stack`, installés au premier besoin dans `workspace/tools` par `dotnet tool install`, aussi dans Réglages > SDKs > .NET) : choix d'un processus .NET en cours ou « Profile startup project » (lance la configuration choisie et sélectionne son processus) ; onglet Counters : graphiques en direct du CPU, du tas GC, du débit d'allocation, du working set, des requêtes/s ASP.NET, des exceptions et du thread pool ; onglet CPU : échantillonnage de 5 à 60 s, hot spots (temps propre / total par méthode, recherche), arbre d'appels, flame graph, « CPU time only », piles des threads ; onglet Memory : instantané du tas par type (nombre, taille, tri, filtre) ; onglet Snapshots : compteurs, enregistrements CPU et tas gardés par solution sous le dossier de l'IDE, rouverts d'un clic |
| Endpoints | Fenêtre « Endpoints » comme Rider : les endpoints HTTP de la solution trouvés dans le code (tree-sitter) — actions des contrôleurs (`[ApiController]`, `[Route]`, `[HttpGet("…")]`, `[AcceptVerbs]`, jetons `[controller]` / `[action]`, préfixes combinés), API minimales (`MapGet`, `MapPost`, `MapMethods`, `MapGroup` chaîné ou gardé dans une variable locale), services gRPC (`MapGrpcService<T>` et les rpc des `.proto`) ; colonnes méthode, route, handler (clic → source), projet ; filtre et types ; « Generate request » (dans le `<projet>.http`, à l'adresse du profil de lancement, variables de route) et « Send » ; icône ▶ dans la gouttière devant chaque endpoint d'un fichier C# |
| Sécurité (CVE) | Onglet « CVE » : paquets NuGet (project.assets.json, transitifs compris), crates (Cargo.lock), modules Go et npm (package-lock.json) vérifiés dans la base OSV (CVE, GitHub Advisories, RustSec, Go), sévérité et score CVSS, version corrigée et commande de mise à jour ; dans le code, règles (secrets, TLS désactivé, désérialisation dangereuse, SQL concaténé, commandes shell, XSS, hachages faibles…) et revue par l'IA des fichiers les plus sensibles |
| Chat IA | Panneau à droite comme le chat de VS Code (`Ctrl+Alt+I`, bouton du robot de la barre de droite) : réponses en direct en Markdown, blocs de code à copier ou insérer au curseur, commandes `/explain`, `/fix`, `/tests`, `/doc`, `/optimize`, `/new`, `/help`, contexte du fichier actif ou de la sélection (désactivable), références `#file:`, `#selection`, `#editor`, `#problems`, `#solution` avec complétion, trombone pour ajouter du contexte, choix du modèle, de la taille du contexte (Auto, 4K à 128K) et du niveau de réflexion (Off, Low, Medium, High : `reasoning_effort`, `enable_thinking` pour llama.cpp), aussi dans Réglages > AI, modifier et renvoyer une question, régénérer, historique des conversations par solution ; menu « AI chat » du clic droit dans l'éditeur. Fournisseur OpenAI, compatible (Ollama, LM Studio…) ou modèle local (llama.cpp) : la carte NVIDIA est détectée (nvidia-smi : nom, mémoire vidéo, version CUDA), le runtime CUDA (Windows) ou Vulkan (Linux) est téléchargé et le modèle tourne entièrement sur la carte ; catalogue Qwen2.5-Coder 0.5B à 32B et Qwen3-Coder 30B-A3B, le meilleur pour la mémoire de la carte (ou du PC) étant recommandé |
| Débogage | Protocole DAP : `netcoredbg` pour .NET, `debugpy` pour Python, Delve (`dlv dap`) pour Go, `lldb-dap` (ou `gdb -i dap` ≥ 14) pour Rust, C et C++ — l'adaptateur manquant est signalé avec ce qu'il faut installer, et debugpy (dans l'environnement virtuel du projet) ou Delve (`go install` dans `workspace/tools/go-bin`) s'installent d'un clic ; pas à pas (over / into / out, sur le thread choisi), pause, threads, pile d'appels, variables dépliables et modifiables (double clic ou F2) |
| Points d'arrêt | Comme Rider : clic dans la marge, clic droit pour la fenêtre du point d'arrêt (activé, condition, nombre de passages, message de journal avec `{expression}`, « Suspend » décoché = logpoint qui ne s'arrête pas) ; pictos distincts (conditionnel, logpoint, désactivé, non vérifié avec le message de l'adaptateur en info-bulle) ; liste de tous les points d'arrêt de la solution dans la fenêtre Debug (activer, aller à la ligne, supprimer, tout supprimer) ; points d'arrêt sur exceptions selon les filtres de l'adaptateur (`all`, `user-unhandled` pour netcoredbg), avec l'exception (type, message) dans un bandeau et au bout de la ligne ; enregistrés avec la solution ; les journaux que l'adaptateur ne sait pas faire sont écrits par l'IDE |
| Valeurs | Espions (ajout, modification, suppression, enregistrés par solution, réévalués à chaque arrêt et changement de frame), champ « Evaluate expression » avec historique (Rider `Alt+F8`, Visual Studio `Shift+F9`), « Add to watches » depuis l'éditeur et les variables ; à l'arrêt, valeur au survol d'un nom ou d'une sélection (ou via la documentation rapide) avec ses enfants, et valeurs des variables locales en gris au bout des lignes de la frame (désactivable) |
| Exécution | « Run to cursor » (Rider `Alt+F9`, VS / VS Code `Ctrl+F10`) par un point d'arrêt temporaire ; « Set next statement » quand l'adaptateur le permet (`gotoTargets`, pas netcoredbg) ; déboguer un test .NET (fenêtre Tests et icône de test de la marge : `dotnet test` avec `VSTEST_HOST_DEBUG=1`, puis attachement à l'hôte de test) ; « Attach to process… » (liste des processus, .NET d'abord, filtre) ; « Run with hot reload » : `dotnet watch run` avec le profil et les arguments de la configuration, dans la console Run, avec « Restart » (Ctrl+R envoyé à dotnet watch) |
| Ressources | Détecte ce qui manque à la solution (SDK, runtime, workload MAUI, serveur de langage) et propose de le télécharger dans `workspace/` |
| SDK | Réglages > SDK : un onglet par langage (.NET, C/C++, Rust, Go, JavaScript) avec les outils trouvés, les téléchargements (rustup, Go, Node.js LTS, CMake, LLVM-MinGW) et le serveur de langage |
| Nouveaux projets | Console, bibliothèques, Web API, MVC, Razor Pages, gRPC, Blazor, MAUI, tests — net8.0 à net11.0 |
| Libs (NuGet) | Fenêtre « Libs » : recherche nuget.org, ajout / suppression de paquets ; onglet « Check » : chaque projet est-il restauré et prêt (fichier `project.assets.json` à jour, chaque paquet complètement extrait dans le dossier de paquets, erreurs et avertissements de la restauration, restauration faite par un autre outil dans un autre dossier), bouton « Install dependencies » par projet ou pour tous ; à la première ouverture d'une solution, ses dépendances sont vérifiées et installées s'il en manque (désactivable : Réglages > Features) ; paquets et caches NuGet (HTTP, plugins, fichiers temporaires) dans `workspace/` |
| Thèmes | Material You (couleur dynamique), VS Code, Visual Studio, Rider — clair et sombre ; densité super compacte, compacte, normale ou large (Réglages > Appearance) ; en super compact les icônes sont plus petites et les barres de gauche et de droite deviennent étroites (icônes seules, nom en infobulle) |
| HTTP / REST / gRPC | Fichiers `.http` / `.rest` (format du client HTTP de JetBrains et de REST Client de VS Code, créés par les modèles ASP.NET) : coloration, structure, icône d'exécution devant chaque requête (ou `Ctrl+Entrée`, bouton « Send ») ; variables `@nom = valeur` et `{{nom}}`, variables dynamiques (`{{$uuid}}`, `{{$timestamp}}`, `{{$isoTimestamp}}`, `{{$randomInt}}`, `{{$processEnv X}}`), environnements de `http-client.env.json` (et `http-client.private.env.json`, `$shared`) choisis dans la barre de l'éditeur, corps depuis un fichier (`< ./body.json`) ; scripts JavaScript (QuickJS intégré, 5 s au plus) avant la requête (`< {% … %}`, `< ./script.js`) et sur la réponse (`> {% … %}`, `> ./script.js`) avec l'API du client HTTP de JetBrains : `client.global.set/get/clear/clearAll`, `client.test`, `client.assert`, `client.log`, `client.exit`, `response.status`, `response.body` (objet si JSON), `response.headers.valueOf/valuesOf`, `response.contentType`, `request.variables.set/get`, `request.environment.get` ; variables globales réutilisables en `{{nom}}` (liste et effacement dans la fenêtre), variables de requête de REST Client (`# @name login` puis `{{login.response.body.$.token}}`, `{{login.response.headers.X}}`, la requête nommée est envoyée d'abord si besoin), `# @no-redirect`, `# @no-cookie-jar`, `# @timeout 30`, un cookie jar par environnement, `>> fichier` / `>>! fichier` (corps enregistré), corps multipart avec `< ./fichier` ; « Run all » (dans l'ordre, arrêt au premier échec en option, bilan) ; fenêtre « HTTP Client » : historique gardé par solution (fichiers sous le dossier de l'IDE, index dans la base, taille maximale réglable), recherche et filtres méthode / statut / hôte, statut, durée, taille, corps (JSON indenté), en-têtes, tests et log des scripts (requête rouge si un test échoue), requête envoyée, renvoyer, ouvrir dans un `.http` brouillon, comparer deux réponses ; « Paste cURL » (syntaxe bash et cmd de Windows : `-X`, `-H`, `-d`, `--json`, `-u`, `-F`, `-b`, `--url`, `-G`…) et « Copy as cURL » ; « Import OpenAPI… » (Swagger 2 / OpenAPI 3 en JSON ou YAML, fichier ou adresse) : un `.http` avec une requête par opération groupée par tag, `{{baseUrl}}`, variables de paramètres avec leur exemple, corps JSON tiré du schéma. Requêtes gRPC (`GRPC hôte:port/package.Service/Méthode` + corps JSON) envoyées avec grpcurl, téléchargé dans `workspace/tools` au premier besoin, avec les `.proto` de la solution (ou la réflexion du serveur) |
| Protocol Buffers | Fichiers `.proto` : coloration, structure (messages, enums, services, rpc, champs, oneof) et index ; icône devant chaque rpc qui ajoute au fichier `.http` du projet une requête gRPC avec l'adresse de `launchSettings.json` et un corps JSON à remplir (champs du message) |
| Clavier | Préréglages VS Code, Visual Studio, Rider, y compris les accords (`Ctrl+K Ctrl+D`) et `Shift Shift` ; éditeur de raccourcis comme Rider (Réglages > Keymap) : toutes les commandes par groupe (fichier, navigation, édition, débogage… et outils externes des plugins), recherche par nom ou « Find by shortcut » (on tape les touches), ajouter un raccourci (la touche suivante, ou deux de suite pour un accord ; `Échap`, Entrée, Retour arrière sont des touches comme les autres), le retirer d'un clic, revenir à celui du préréglage, « Reset all » ; un raccourci déjà pris (ou premier temps d'un accord) affiche la commande qui l'a, à réattribuer ou annuler ; les changements sont gardés pour chaque préréglage et s'appliquent partout (menus, infobulles, « Search everywhere », aides des fenêtres) |
| Ressources `.resx` | Éditeur en grille comme Rider (bascule « Grid » / « XML » dans l'en-tête de l'onglet) : une ligne par clé, une colonne par culture trouvée à côté (`Strings.resx`, `Strings.fr.resx`, `Strings.de-DE.resx`…) et le commentaire ; édition sur place (taper sur une cellule, `Entrée` / `F2`, éditeur multiligne par `Maj+Entrée`), ajouter / renommer / supprimer / dupliquer une clé dans toutes les cultures, ajouter une culture (fichier créé avec l'en-tête du fichier neutre), filtre, tri par colonne, traductions manquantes surlignées (puce « Missing »), copier / coller de lignes en TSV, annuler / rétablir de la grille (`Ctrl+Z` / `Ctrl+Y`) ; `Ctrl+S` écrit le fichier et les cultures modifiées en ne réécrivant que les nœuds `<data>` changés (en-tête, schéma, commentaires, ordre, BOM et fins de ligne conservés) ; les ressources non texte (fichiers, images, binaire) sont en lecture seule |
| Entity Framework Core | Clic droit sur un projet qui référence EF Core ▸ Entity Framework Core : fenêtre des migrations (appliquées / en attente, `dotnet ef migrations list --json`), ajouter une migration, supprimer la dernière, mettre à jour la base (jusqu'à la dernière, jusqu'à une migration, ou tout annuler), script SQL ouvert dans un onglet (idempotent en option), supprimer la base (confirmation), scaffolding d'un DbContext depuis une chaîne de connexion (choix du fournisseur) ; projet de démarrage et DbContext au choix (`dotnet ef dbcontext list --json`) ; `dotnet-ef` installé à la demande dans `workspace/tools` (Réglages > SDK > .NET) ; bouton qui ajoute `Microsoft.EntityFrameworkCore.Design` s'il manque ; sortie dans la fenêtre Tools |
| User secrets | Clic droit sur un projet ▸ Manage user secrets : `dotnet user-secrets init` si le projet n'a pas de `UserSecretsId`, puis son `secrets.json` (dans le profil de l'utilisateur, là où l'application le lit) dans un onglet, avec une puce « outside the repository » |
| Publication | Clic droit sur un projet ▸ Publish… : profils `Properties/PublishProfiles/*.pubxml`, nouveau profil dossier (configuration, framework, runtime dont « portable », autonome, fichier unique, ReadyToRun, trimming, dossier de sortie → `.pubxml` standard), `dotnet publish -p:PublishProfile=…` dans la fenêtre Build et « Open output folder » à la fin ; dernier profil retenu par projet (« Advanced build ▸ Publish » reste la publication rapide) |
| Configurations composées | Dans Run/Debug Configurations, « Compound » comme Rider : plusieurs configurations lancées ensemble, dans l'ordre, avec un délai entre elles, arrêtées toutes par Stop, sortie de chacune dans la fenêtre Run préfixée par `[nom]` ; en débogage, la première configuration de projet est déboguée, les autres lancées sans débogueur (une session de débogage à la fois) ; type « Program » : un exécutable, ses arguments et son dossier |
| Docker | Fenêtre « Docker » (CLI `docker … --format json`, rafraîchie toutes les 4 s quand elle est visible, hors du fil de l'interface) : conteneurs (état, ports ; démarrer, arrêter, redémarrer, supprimer, logs suivis et shell `docker exec -it` dans le terminal intégré, inspect dans un onglet), images (lancer, inspecter, supprimer), volumes, réseaux, projets Compose (up, up --build, logs, restart, down) ; clic droit sur un `Dockerfile` ▸ Build image… (tag, contexte) / Run… (ports, variables, nom, `--rm`, construit d'abord), sur un `compose.yaml` / `docker-compose.yml` ▸ Compose up / up (build) / down / logs ; coloration des Dockerfile (instructions, `FROM … AS`, variables, options) ; « Add Docker support » sur un projet .NET : Dockerfile multi-étapes (SDK → runtime de la version du projet, couche de restauration en cache, utilisateur non root) et `.dockerignore` ; message clair quand Docker n'est pas installé ou pas démarré |
| Serveurs de bases | Fenêtre « Database » : PostgreSQL à côté de SQLite — connexions de la solution (enregistrées sans mot de passe, gardé pour la session), chaînes de connexion trouvées dans les `appsettings*.json` (« Add from appsettings », fichiers SQLite ouverts), schémas › tables / vues › colonnes, types, clés, index, données par pages (tri, filtre `WHERE`), console SQL (1 000 lignes au plus par requête lues par un curseur, annulation de la requête en cours), export CSV ; SSL disable / prefer / require / verify-full (rustls) |
| Razor / Blazor | Coloration des `.razor` et `.cshtml` : balisage HTML, transitions `@`, blocs `@code` / `@functions` / `@{ }`, `@if` / `@foreach` / `@switch`… avec leur balisage imbriqué, `@(…)`, expressions implicites `@Model.X`, `@* commentaires *@`, directives (`@page`, `@using`, `@inject`, `@inherits`, `@model`, `@layout`, `@rendermode`…), attributs `@onclick` / `@bind-Value`, composants (balises PascalCase) colorés comme des types ; le C# est coloré par la grammaire C# ; structure : directives et membres des blocs `@code` |
| F# / Visual Basic | Coloration et structure des `.fs` / `.fsi` / `.fsx` et des `.vb` (lexers : mots-clés, chaînes, commentaires, attributs, `#Region`, doc XML) ; `.fsproj` / `.vbproj` traités comme les `.csproj` ; FsAutoComplete (serveur de langage F#, outil .NET installé à la demande, Réglages > SDK > .NET) : complétion, survol, diagnostics, navigation ; Visual Basic : coloration et structure seulement ; « New F# module… » (ajouté au `.fsproj` avant le dernier fichier) et « New VB class… » dans le menu du projet |
| XAML | `.xaml` / `.axaml` (WPF, WinUI, .NET MAUI, Avalonia) : extensions de balisage colorées dans les attributs (`{Binding Path=…, Mode=…}`, `{StaticResource …}`, `{x:Static …}`), arbre des éléments avec `x:Name` / `x:Key` dans la structure, puce « Code-behind » / « Markup » pour passer de `X.xaml` à `X.xaml.cs`, Ctrl+clic sur `x:Class` ou sur un gestionnaire d'événement (`Click="OnSave"`) → classe ou méthode du code-behind |
| .NET MAUI | Choix de l'appareil à côté de la configuration de lancement pour les cibles Android (`adb devices -l`, émulateurs `emulator -list-avds` à démarrer) et iOS (`xcrun simctl`, sous macOS), lancement par `dotnet build -t:Run -f net*-android -p:AdbTarget=-s …` ; workloads manquants détectés (`dotnet workload list`) et installés dans le terminal |
| Moteurs de jeu | Unity (`Assets/` + `ProjectSettings/ProjectVersion.txt`), Godot (`project.godot`), Unreal (`*.uproject`) : bandeau dans l'explorateur (moteur, version, conseils) ; Unity : `Library/`, `Temp/`, `Logs/` hors de l'explorateur, de l'index et de la recherche, `.meta` masqués, solution générée à ouvrir, shaders (`.shader`, `.cginc`, `.hlsl`) colorés ; Godot : configurations « Godot: run game » / « Godot: run editor » (exécutable de Godot, `--path`), coloration et structure GDScript, `.tscn` / `.tres` comme des fichiers INI ; Unreal : association du moteur et modules affichés |
| Corrections rapides | Clic droit sur un problème (erreur, avertissement, suggestion) : jusqu'à trois corrections du serveur de langage en tête du menu, la correction préférée d'abord (ajouter un `using`, simplifier…), sinon des refactorisations ; au survol, l'aperçu des lignes changées (supprimées en rouge, ajoutées en vert) à côté du menu |
| Inlay hints | Comme Rider, activés par défaut : type des `var`, des paramètres de lambdas et des `new()`, noms des paramètres (sauf quand l'argument les dit déjà), affichés dans des pastilles discrètes par le serveur de langage (C#, TypeScript, Go, Rust, C/C++), le type après le nom comme Rider (`var total :int`) ; un clic sur un type ouvre sa déclaration ; chaque sorte se règle dans Réglages > Features |
| Documentation du framework | Survol d'un type ou membre .NET (`DateTime`, `DateTime.UtcNow`) : résumé, paramètres et valeur de retour lus dans la documentation XML des packs de référence du SDK, même sans serveur, avec le lien vers Microsoft Learn ; Ctrl+clic ouvre la source de métadonnées (Roslyn) |
| .editorconfig | Lu pour chaque fichier (sections, globs, `root = true`) : indentation (espaces / tabulations, taille), fin de ligne, BOM UTF-8, espaces de fin supprimés et retour à la ligne final à l'enregistrement, options du formatage ; la barre d'état montre l'indentation et son origine |
| Images, sons, vidéos | Aperçu dans un onglet : image ajustée ou à 100 %, zoom à la molette autour du pointeur, déplacement en glissant, damier pour la transparence (PNG, JPEG, GIF, BMP, WebP, ICO, TIFF…) ; sons et vidéos joués dans l'IDE sous Windows (lecteur du système, position réglable) ; « Open with the default application » et « Open with… » (Windows) au clic droit de l'explorateur, des onglets et dans l'aperçu |
| Fichiers binaires | Ouverts en vue hexadécimale (DLL, exécutables, archives, fichiers de plus de 64 Mo…) : adresse, octets, caractères ; un clic sur un octet affiche sa position et sa valeur ; les gros fichiers sont lus par morceaux |
| Complétion | Comme Rider, en validant un élément : espace après les mots-clés (`public `, `return `), parenthèses après les méthodes (curseur dedans s'il y a des paramètres), `if ()` (curseur entre les parenthèses), nouvelle ligne après `else:` / `try:` en Python et bloc après `try` / `finally` / `do` ; chaque comportement se règle dans Réglages > Features ; après une méthode, l'aide aux paramètres s'ouvre : les flèches ▲ ▼ (ou ↑ ↓ tant qu'elle est affichée) parcourent les surcharges, Tab écrit ses paramètres obligatoires puis passe d'un argument au suivant. La liste montre le type de chaque élément (`IServiceCollection`, type de retour d'une méthode, espace de noms d'un type) et, à côté, la signature colorée et la documentation de l'élément choisi, dont on parcourt les surcharges (flèches ou Alt+↑ / Alt+↓ ; la surcharge choisie est reprise par l'aide aux paramètres) ; un `using` apporté par l'élément est ajouté |
| Refactorisation | « Refactor This » comme Rider (`Ctrl+Shift+R` avec VS Code / Visual Studio, `Ctrl+Alt+Shift+T` avec Rider, menu Edit, clic droit › Refactor) : popup au curseur, regroupé (Extract / Introduce, Inline, Move, Other), filtré en tapant, Entrée applique, aperçu de la modification à côté ; les refactorisations du serveur de langage (`refactor.*` : extraire une méthode, introduire une variable, inline, convertir… selon ce que Roslyn, rust-analyzer, gopls ou tsserver proposent au curseur ou à la sélection) et celles de NextIDE : Rename, « Move type to matching file » et « Rename file to match type » (C#, arbre syntaxique), « Move to folder… » (puis le namespace suit), « Safe delete » (usages cherchés d'abord : supprimé s'il n'y en a aucun, sinon ils sont listés) |
| Génération | « Generate » comme Rider (`Alt+Insert`) pour le type au curseur : les générateurs du serveur (constructeur, Equals / GetHashCode, overrides, implémenter une interface, attribut DebuggerDisplay… : Roslyn les applique avec tous les membres, sans choix, ce que la liste signale) et ceux de NextIDE en C# : `ToString()` listant les propriétés, constructeur à partir des champs et propriétés cochés, `Deconstruct` |
| Fichier ⇄ type | Renommer dans l'explorateur un fichier C# qui porte le nom de son type propose de renommer le type (renommage du serveur : les usages suivent) ; renommer un tel type propose de renommer son fichier ; déplacer un fichier (« Move to folder… ») propose d'ajuster son namespace (refactorisation « Change namespace » du serveur quand il la propose, sinon la ligne `namespace X;` du fichier) ; « Don't ask again » mémorisé (Réglages > Inspections) |
| Nettoyage du code | Dialogue « Code cleanup » (`Ctrl+K Ctrl+E` VS Code / Visual Studio, `Ctrl+Alt+F` Rider) : profils intégrés (Reformat code, Reformat & organize usings, Full cleanup) et profils de l'utilisateur (étapes cochées, sévérité), sur le fichier courant, l'élément sélectionné dans l'explorateur (fichier, dossier, projet) ou la solution ; un fichier passe par le serveur de langage (organiser les usings, formateur) puis `dotnet format --include` pour le reste, les dossiers / projets / solution par `dotnet format` (whitespace, style, analyzers, IDE0005), `cargo fmt` ou `gofmt`, hors du fil de l'interface, sortie dans Tools, fichiers ouverts rechargés ; « Run code cleanup on save » (Réglages > Inspections) |
| Inspections | Réglages > Inspections : portée de l'analyse de Roslyn (analyseurs et erreurs du compilateur : fichiers ouverts, toute la solution, désactivée), sévérité d'un diagnostic écrite dans le `.editorconfig` (`dotnet_diagnostic.<ID>.severity`) et « Suppress with #pragma » depuis le clic droit d'un problème ou Alt+Entrée ; inspections de NextIDE calculées sur l'arbre syntaxique des fichiers C# que le serveur n'analyse pas (NX0001 catch vide, NX0002 `async void` hors gestionnaire d'événement, NX0003 `Thread.Sleep` dans une méthode async, NX0004 `DateTime.Now`, NX0005 `string +=` dans une boucle), chacune désactivable, listées dans Problems |
| TODO | Fenêtre « TODO » comme Rider (`Alt+6` Rider) : commentaires TODO / FIXME / HACK / BUG / NOTE de la solution (mots réglables, casse ignorée, mots entiers, dans les commentaires seulement), par projet › fichier avec les compteurs, filtre, bascule par mot, clic = ligne ; lus hors du fil de l'interface, relus à l'enregistrement ; teintés dans l'éditeur |
| Hiérarchies | Fenêtre « Hierarchy » : hiérarchie des types (supertypes / sous-types, `Ctrl+H` Rider, `Ctrl+Alt+H` VS Code / Visual Studio) et des appels (appelants / appelés, `Ctrl+Alt+H` Rider, `Ctrl+K Ctrl+T` Visual Studio, `Shift+Alt+H` VS Code) en arbre chargé à la demande ; par le serveur de langage quand il les propose (Roslyn, gopls, rust-analyzer pour les appels…), sinon depuis l'index du code (listes de bases C#, appels trouvés par leur nom) |
| Assemblies | Fenêtre « Assemblies » (Assembly Explorer) : les assemblies d'un projet .NET (paquets NuGet de `project.assets.json`, packs de référence du framework), dépliables en namespaces › types › membres ; un type s'ouvre décompilé en C# dans un onglet en lecture seule, par la ligne de commande d'ILSpy (`ilspycmd`, installée à la demande dans `workspace/tools/ilspycmd`, aussi dans Réglages > SDK > .NET) ; « Decompile with ILSpy » dans l'en-tête d'un onglet de métadonnées ; résultats en cache par assembly et date |
| Orthographe | Fautes soulignées d'une vague discrète de leur couleur (pas comptées comme problèmes) dans les commentaires et les chaînes (et les identifiants découpés en camelCase / snake_case, option) ; liste de mots anglaise intégrée (SCOWL de Kevin Atkinson, licence permissive, ~77 000 mots en ~200 Ko), règles de suffixes, termes de programmation, dictionnaire de l'utilisateur et de la solution (`.nextide/dictionary.dic`) ; Alt+Entrée ou clic droit : « Change to … », « Add to dictionary » ; anglais seulement |
| Alt+Entrée | Comme Rider (`Ctrl+.` aussi avec les raccourcis VS Code / Visual Studio) : les corrections et refactorisations proposées au curseur (celles du problème de la ligne d'abord), au clavier ou à la souris, avec l'aperçu de la modification à côté |
| Réseau | Réglages > Network : certificats de la machine, fichier de certificat (PEM/DER) ou sans vérification, proxy — pour les téléchargements et le fournisseur d'IA |
| Onglets d'éditeur | Comme Rider : glisser un onglet sur un bord de l'éditeur le partage (à droite, à gauche, en haut, en bas, plusieurs niveaux), au milieu d'un autre groupe il y passe, dans la barre d'onglets il change de place, hors de la fenêtre il s'ouvre dans une fenêtre à part ; mêmes actions au clic droit (Split right / down, Move to the other group, Open in a new window) ; le bouton de la fenêtre ou sa fermeture remet ses fichiers dans la fenêtre principale ; séparateurs redimensionnables |
| Git | Fenêtre « Git » à gauche (`Ctrl+Shift+G` VS Code, `Ctrl+K` / `Alt+0` Rider, `Ctrl+0 Ctrl+G` Visual Studio), sur le moteur de FalconGit (libgit2) : dépôt trouvé depuis le dossier de la solution (ou « Initialize repository »), état relu hors du fil de l'interface après chaque enregistrement, chaque opération, au retour du focus et toutes les 10 s. **Changes** : fichiers en conflit, indexés et non indexés (lettre d'état, icône, nom + dossier), stage / unstage / discard par fichier, par dossier ou tout (avec confirmation), clic droit (ouvrir, diff, `.gitignore`, historique, copier le chemin, révéler) ; message (résumé + description, `Ctrl+Entrée`), amend (reprend le dernier message), identité lue de la configuration Git (dialogue pour la définir si elle manque), « Commit and push ». **Diff** dans un onglet de l'éditeur : unifié ou côte à côte, coloration tree-sitter, fonds ajout / suppression, mots modifiés surlignés, stage / unstage / discard par hunk ou par ligne (clic dans la gouttière, Maj+clic pour une plage), fichiers nouveaux, supprimés, renommés, binaires, et fichiers d'un commit. **Branches** : locales en arbre (`feature/…`), distantes par remote, tags, stashes (avec leurs fichiers), filtre ; double clic = checkout (changements locaux : stash et réapplication, ou annuler) ; nouvelle branche, renommer, supprimer (aussi sur le remote), merge, rebase, upstream, push, fast-forward, tag, stash apply / pop / drop. **Réseau** : fetch, pull (fast-forward si possible, option rebase), push (upstream au premier push, force-with-lease proposé en cas de rejet), avec progression ; authentification de FalconGit (helpers de credentials, agent SSH, clés `~/.ssh`, `known_hosts`) et dialogues NextIDE pour l'utilisateur / mot de passe, la phrase de passe d'une clé ou une nouvelle clé d'hôte ; erreurs en clair (notification + journal Git). **Log** : graphe des branches, pastilles branches / tags, auteur, date, SHA, recherche, détails et fichiers du commit, virtualisé ; étroit dans la fenêtre (détails dessous), toutes les colonnes quand elle est large ou dans l'onglet « Git Log » de l'éditeur ; clic droit : checkout, branche, tag, cherry-pick, revert, reset soft / mixed / hard. **Éditeur** : lignes ajoutées / modifiées / supprimées par rapport à HEAD dans la gouttière (clic : ancien texte, « Revert »), clic droit « Git » › historique du fichier et blame ; branche courante dans la barre d'état (menu pour en changer) ; noms colorés dans l'explorateur (modifié, nouveau, non suivi, en conflit, ignoré). **Merge / rebase / cherry-pick en cours** : bandeau Continue / Skip / Abort, « accept ours / theirs » et « mark resolved », outil de fusion dans un onglet (chaque conflit avec ses deux côtés : le nôtre, le leur ou les deux, résultat modifiable, « Save and mark resolved ») |
| Fenêtres d'outils | Comme Rider : chaque fenêtre (explorateur, recherche, Libs, Assemblies, Git, chat, problèmes, build, run, débogage, usages, TODO, Hierarchy, tests, couverture, profileur, CVE, outils, base de données, client HTTP, endpoints) se range à gauche, à droite ou en bas, en glissant son bouton ou son onglet sur la zone voulue ; se détache dans une vraie fenêtre (glisser au milieu, ou menu du clic droit / ⋮ « Detach into a window »), se raccroche avec son bouton ou en fermant sa fenêtre ; disposition, position et taille des fenêtres détachées mémorisées, « Reset the tool window layout » pour revenir à la disposition d'origine |
| Fenêtre | Logo Material (icône de l'exécutable Windows, barre des tâches), ouvrir une autre solution ici ou dans une nouvelle fenêtre (choix mémorisable), barre de titre intégrée à la barre du haut, rendu du texte réglable (suit le lissage de Windows, ClearType par défaut), glisser des fichiers de l'explorateur vers d'autres applications ; une erreur interne n'arrête pas l'IDE (message, détails dans `workspace/logs/crash.log`) |
| Plugins | Dossiers déclaratifs `plugin.json` (voir « Plugins » plus bas) : outils externes avec macros (menu Tools > External tools, menus de l'éditeur et de l'explorateur, « Search everywhere », raccourcis modifiables dans Réglages > Keymap ; dans le terminal intégré ou dans la fenêtre Tools avec une notification à la fin ; `$Prompt$` demande une valeur, « save all » avant), serveurs de langage pour de nouvelles extensions (diagnostics, complétion, survol, aller à la définition par le client LSP de l'IDE), live templates, modèles de fichiers (explorateur > New from template), thèmes de couleurs (Réglages > Appearance) ; Réglages > Plugins : liste, activer / désactiver, recharger, erreurs par plugin, nouveau plugin commenté, formulaire « New external tool » ; un plugin d'une solution (`.nextide/plugins`) demande l'accord de l'utilisateur avant sa première commande |
| Développement à distance | Fenêtre « Remote » (partiel, sans serveur à installer) : hôtes SSH de `~/.ssh/config` et ajoutés à la main (utilisateur, port), distributions WSL (Windows), conteneurs Docker en marche ; parcourir les dossiers de la cible, ouvrir un fichier dans l'éditeur (copie locale dans `workspace/cache/remote`, onglet « fichier — ssh: hôte »), l'enregistrer le renvoie sur la cible (notification, erreur en clair, la copie locale reste pour réessayer) ; ouvrir un terminal sur la cible dans le dossier (`ssh -t`, `wsl -d … --cd`, `docker exec -it -w`) ; lancer une commande (build, run, tests) dans le dossier, sortie dans le terminal intégré. Tout passe par les programmes `ssh`, `wsl.exe` et `docker` du système, hors du fil de l'interface ; SSH sans terminal (`BatchMode`) : clé ou agent nécessaires pour lire les fichiers. Pas de serveur de langage ni de débogage à distance, pas de cycle de vie des dev containers. Pour les conteneurs, la fenêtre « Docker » gère leur cycle de vie (démarrer, arrêter, logs, shell) ; « Remote » sert à parcourir et modifier les fichiers d'un conteneur en marche et à y lancer une commande dans un dossier |
| Langue | Interface en anglais ou en français (Réglages > Appearance > Language : System, English, Français), appliquée sans redémarrer ; environ 2 700 textes traduits dans des tables intégrées : menus, barre d'état, réglages, fenêtres d'outils, dialogues, infobulles, notifications et messages composés (« 3 utilisations », « 8 fichiers · 3 symboles ») ; le texte anglais quand une traduction manque ; `--lang fr|en` force la langue au lancement, `--dump-untranslated <fichier>` liste les textes affichés sans traduction |
| Mise à jour | Vérifie les releases GitHub au démarrage puis toutes les heures ; une nouvelle version affiche un bouton vert dans la barre du haut et une notification en haut à droite (nouveautés, Update now / Later), comme Discord ; télécharge, contrôle le SHA-256, remplace l'exécutable, Restart now |

## Plugins

Un plugin est un dossier avec un fichier `plugin.json` (JSON avec commentaires et virgules
finales) : rien n'est chargé dans l'IDE, il déclare seulement ce qu'il ajoute. Emplacements :
`plugins/<nom>/plugin.json` à côté de `nextide.db` (dossier de `NEXTIDE_HOME`), ou
`.nextide/plugins/<nom>/plugin.json` dans une solution pour le partager avec le dépôt. Réglages >
Plugins les liste (ce que chacun apporte, activer / désactiver, « Open plugins folder »,
« Reload », erreurs d'un manifeste invalide affichées sur le plugin), crée un plugin
(« New plugin… » : dossier et `plugin.json` commenté, ouvert dans l'éditeur) et un outil externe
sans écrire de fichier (« New external tool… », enregistré dans le plugin `user`).

```jsonc
{
  "name": "Mes outils", "version": "1.0.0", "description": "…", "author": "…",
  // Outils externes : Tools > External tools, « Search everywhere », raccourci (Réglages > Keymap)
  "externalTools": [{
    "id": "wc", "name": "Count lines",
    "command": "wc -l $FilePath$",         // macros remplacées et citées pour le shell
    "workingDirectory": "$SolutionDir$",
    "runIn": "output",                      // "terminal" (terminal intégré) ou "output" (fenêtre Tools)
    "saveAll": true, "shortcut": "Ctrl+Alt+G",
    "contextMenus": ["editor", "explorer"]  // aussi au clic droit de l'éditeur / de l'explorateur
  }],
  // Serveurs de langage pour des extensions inconnues de NextIDE (diagnostics, complétion,
  // survol, définition… par le client LSP de l'IDE)
  "languageServers": [{ "name": "Lua", "command": "lua-language-server", "args": [],
                        "extensions": ["lua"], "languageId": "lua",
                        "initializationOptions": {}, "settings": {} }],
  "liveTemplates": [{ "abbreviation": "todo", "description": "TODO", "body": "// TODO: $END$", "language": "csharp" }],
  "fileTemplates": [{ "name": "Note", "extension": "md", "body": "# $NAME$\n" }],
  "themes": [{ "name": "Solarized dark", "dark": true,
               "colors": { "background": "#002B36", "text": "#93A1A1", "accent": "#268BD2", "keyword": "#859900" } }]
}
```

Macros : `$FilePath$`, `$FileDir$`, `$FileName$`, `$FileNameWithoutExtension$`, `$SolutionDir$`,
`$ProjectDir$`, `$SelectedText$`, `$LineNumber$`, `$ColumnNumber$`, `$Prompt$` (valeur demandée au
lancement). Les valeurs sont citées selon le shell (`'…'` pour sh / bash / zsh, `"…"` pour cmd,
`'…'` sans expansion pour PowerShell) : un chemin avec des espaces arrive entier. Un `command` de
serveur avec un chemin est relatif au dossier du plugin, sinon cherché dans le `PATH`. Couleurs
d'un thème (les absentes viennent du thème VS Code du même mode) : `background`, `side`, `bars`,
`raised`, `raisedHigh`, `lowest`, `text`, `muted`, `outline`, `outlineVariant`, `accent`,
`onAccent`, `accentContainer`, `onAccentContainer`, `selected`, `onSelected`, `tertiary`, `error`,
`warning`, `success`, `info`, et pour le code `keyword`, `type`, `function`, `string`, `number`,
`comment`, `constant`, `property`, `parameter`, `variable`, `operator`, `punctuation`,
`attribute`, `tag`, `namespace`, `struct`, `interface`, `enum`, `typeParameter`, `field`, `event`,
`extensionMethod`.

Sécurité : un plugin ne lance une commande que quand l'utilisateur déclenche un outil, ou un
serveur quand un fichier de son extension est ouvert. Un plugin d'une solution (`.nextide/`) ne
lance rien avant d'avoir été accepté une fois (dialogue qui montre la commande) ; s'il change, la
question revient (empreinte SHA-256 du manifeste). Un dépôt cloné ne peut donc rien exécuter en
étant seulement ouvert.

## Moteur Git partagé avec FalconGit

`src/git/` est le dossier `src/git/` de [FalconGit](https://github.com/loicdelaunay/FalconGit)
copié **tel quel** (version et commit dans `src/git/UPSTREAM`) : on ne le modifie jamais ici.
Ce que NextIDE ajoute passe par l'API publique du moteur : `src/core/gitbridge.rs` (sans
interface, testé) et `src/ui/git*.rs`. Les helpers d'affichage repris de FalconGit (diff, lanes du
graphe, menus) disent en tête de fichier de quel fichier ils viennent.

Mettre à jour le moteur :

```bash
scripts/sync-falcongit.sh                  # dernier commit de FalconGit (ou un tag : v0.4.0)
FALCONGIT_DIR=../FalconGit scripts/sync-falcongit.sh   # depuis une copie locale
scripts/sync-falcongit.sh --check          # vérifie seulement que src/git n'a pas été modifié
```

Le script copie le moteur, puis affiche les éléments publics apparus ou disparus, les fichiers de
NextIDE qui utilisent le moteur (et où ils utilisent ce qui a disparu) et les crates qui manquent
dans `Cargo.toml`. Ensuite : `cargo build && cargo test`, corriger la colle si besoin, commiter.

## Installation

Téléchargez `NextIDE-windows-x64.exe` depuis les
[releases](https://github.com/loicdelaunay/NextIDE/releases), placez-le dans un dossier
accessible en écriture et lancez-le. Au premier projet ouvert, l'IDE propose de télécharger
le SDK .NET et le serveur de langage nécessaires. Linux : `NextIDE-linux-x64` (`chmod +x`).

macOS : pas d'exécutable publié pour le moment. Le code prévoit macOS (libellés `Cmd`, données
dans `~/Library/Application Support/NextIDE` quand l'exécutable est dans un `.app`, terminal
zsh), mais rien n'a été lancé sur un Mac : compiler soi-même avec `cargo build --release`.

## Compiler

```bash
cargo build --release
```

L'exécutable est `target/release/NextIDE(.exe)`. Tests : `cargo test`.

## Organisation du code

```
src/core/      indépendant de l'interface
  paths.rs     disposition du dossier workspace
  db.rs        SQLite : réglages, récents, onglets, conversations du chat, schéma de l'index
  index.rs     index du code (fichiers, symboles, texte intégral)
  navhistory.rs historique de navigation (Back / Forward)
  recent.rs    fichiers récents d'une solution (Ctrl+E)
  bookmarks.rs signets : lignes qui suivent les modifications, suivant / précédent, stockage
  selection.rs étendre / réduire la sélection (nœuds tree-sitter, sinon mot, ligne, paragraphe)
  occurrences.rs occurrences de l'identifiant au curseur d'après l'arbre (usages surlignés sans serveur)
  livetemplates.rs live templates : modèles intégrés, syntaxe, expansion, champs liés
  semantic.rs  coloration sémantique : légende, décodage des jetons, superposition, suivi des modifications
  replace.rs   rechercher / remplacer : casse, mot entier, expressions régulières, modèles `$1` / `${nom}`, remplacement vérifié dans les fichiers (BOM et fins de ligne gardés)
  project.rs   lecture des solutions et projets
  sdk.rs       détection / téléchargement des SDK, workloads, outils ; ressources manquantes
  toolchain.rs C/C++, Rust, Go, Node.js : détection, téléchargement, serveurs de langage
  build.rs     build, run, analyse de la sortie MSBuild / rustc / gcc / go / tsc
  audit.rs     dépendances des projets et vulnérabilités connues (OSV, CVSS)
  codescan.rs  règles de sécurité sur le code, revue par l'IA (requêtes, lecture des réponses)
  ai.rs        fournisseur d'IA compatible OpenAI : complétion en ligne, chat en streaming, modèle local
  chat.rs      chat IA : conversations, commandes /, références #, construction des requêtes
  unittest.rs  tests unitaires : découverte dans le code, commandes, résultats (TRX, cargo, go -json, JSON Jest/Vitest)
  coverage.rs  couverture : rapports Cobertura (coverlet) et profils go test, arbre assembly › classe › méthode, lignes par fichier
  profiler.rs  profileur .NET : installation des outils de diagnostic, compteurs (CSV), échantillonnage CPU (Speedscope), tas (gcdump), instantanés
  endpoints.rs endpoints HTTP du code C# (contrôleurs, API minimales, gRPC) et requêtes générées
  buffer.rs    tampon de texte (rope, annuler/rétablir, positions LSP)
  carets.rs    curseurs multiples : tri et fusion, modifications suivies d'un curseur à l'autre, collage réparti, sélection en colonne, occurrences
  folding.rs   repliement : régions par langage (arbre, Markdown, indentation), régions repliées qui suivent les modifications, mémorisation
  visual_rows.rs lignes visuelles de l'éditeur : retour à la ligne (coupures), lignes repliées, bandes Code Vision, ligne ↔ y
  syntax.rs    coloration et symboles (tree-sitter, et des lexers pour SQL, .proto et .http)
  codevision.rs Code Vision : usages, implémentations, overrides, héritiers, méthodes d'extension
  completion.rs ce qui suit une complétion validée (espace, parenthèses, nouvelle ligne)
  sqlite.rs    bases SQLite : schéma, pages de lignes, scripts SQL
  dbserver.rs  serveurs PostgreSQL : connexions, chaînes de connexion des appsettings, schéma, pages, scripts (curseur, annulation), CSV
  runconfig.rs configurations de lancement (projet, profil de launchSettings.json, arguments, environnement ; composées, programmes)
  resx.rs      fichiers .resx : lecture, cultures voisines, modifications réécrites nœud par nœud (en-tête, BOM, fins de ligne gardés), TSV
  efcore.rs    Entity Framework Core : commandes dotnet ef, sorties JSON (--prefix-output), fournisseurs du scaffolding
  dotnettool.rs outils .NET de NuGet installés dans workspace/tools (dotnet-ef, FsAutoComplete)
  usersecrets.rs UserSecretsId d'un projet et emplacement de son secrets.json
  publish.rs   profils de publication .pubxml : lecture, profil dossier, dotnet publish -p:PublishProfile
  docker.rs    Docker : sorties JSON de la CLI, lignes de commande, fichiers Compose, Dockerfile et .dockerignore d'un projet .NET
  razor.rs     Razor : découpage balisage / C#, coloration (HTML + C#), structure
  fsharp.rs    F# : lexer, structure par indentation, modules ajoutés au .fsproj
  langs.rs     lexers et structures de Dockerfile, Visual Basic .NET et GDScript
  xaml.rs      XAML : extensions de balisage, arbre des éléments, code-behind, cible d'un attribut
  mobile.rs    .NET MAUI : appareils Android / simulateurs iOS, workloads, dotnet build -t:Run
  engines.rs   Unity, Godot, Unreal : détection, version, dossiers ignorés, configurations Godot
  terminal.rs  terminal intégré : shell dans un pseudo-terminal (ConPTY sous Windows), émulateur VT100, touches et souris en séquences xterm, liens
  httpfile.rs  fichiers .http / .rest : requêtes, scripts, options, variables, environnements, envoi HTTP, gRPC (grpcurl)
  httprun.rs   envoi complet d'une requête : script avant, variables, cookie jar, redirections, script sur la réponse, `>> fichier`
  httpscript.rs scripts JavaScript des .http (QuickJS) : API client / request / response de JetBrains
  httphistory.rs historique persistant du client HTTP (fichiers JSON + index SQLite, filtres, taille maximale)
  curl.rs      commandes cURL ⇄ requêtes (« Paste cURL », « Copy as cURL »)
  openapi.rs   import OpenAPI / Swagger (JSON, YAML lu avec tree-sitter) vers un fichier .http
  proto.rs     Protocol Buffers : coloration, déclarations, corps JSON d'un message
  preview.rs   aperçu web local avec rechargement automatique
  editorconfig.rs lecture des .editorconfig
  media.rs     images, sons, vidéos : type, ouvrir avec, lecture (MCI sous Windows)
  inlay.rs     options des inlay hints et réglages envoyés aux serveurs
  dotnetdocs.rs documentation XML du framework .NET (packs de référence)
  gpu.rs       carte graphique NVIDIA (nvidia-smi) pour le modèle local
  toollayout.rs disposition des fenêtres d'outils (côté, ordre, fenêtres détachées)
  docs.rs      cartes de documentation (Markdown, commentaires de doc, mots-clés)
  net.rs       réglages réseau : certificats, proxy
  textrender.rs rendu du texte (hinting, contraste, lissage de Windows)
  lsp.rs       client du serveur de langage
  dap.rs       client du débogueur (DAP par stdio ou TCP)
  debugadapter.rs adaptateurs de débogage par langage : où les trouver, arguments de launch / attach, installation
  breakpoints.rs points d'arrêt (condition, passages, logpoints), espions et filtres d'exception enregistrés par solution
  processes.rs processus locaux (attacher le débogueur) et PID de l'hôte de test .NET
  hotreload.rs « Run with hot reload » : dotnet watch dans un pseudo-terminal
  update.rs    mise à jour automatique
  keybindings.rs raccourcis de l'utilisateur par préréglage (ajouts, retraits, retour au préréglage, JSON des réglages)
  i18n.rs      langue de l'interface : tr() / trf() par le texte anglais, tr_in() pour un texte à deux sens, tables françaises (i18n_fr.rs et ses extensions i18n_fr_a.rs, _b.rs, _c.rs par zone de l'interface), langue du système, textes non traduits
  remote.rs    cibles distantes (SSH, WSL, Docker) : config SSH, listes WSL / docker ps, commandes, lister / lire / écrire par le shell de la cible
  plugins.rs   plugins déclaratifs : manifeste plugin.json, lecture des dossiers, macros et citation pour le shell, outils, serveurs, thèmes, écriture du plugin « user »
  gitbridge.rs Git côté IDE : dépôt de la solution, état pour l'interface, diffs colorés, lignes modifiées, identité, push et force-with-lease (sur le moteur de src/git)
  todo.rs      commentaires TODO / FIXME… : mots, commentaires de chaque langage (tree-sitter, lexers, repli sur les marqueurs), lecture de la solution
  refactor.rs  refactorisations calculées sur l'arbre syntaxique (déplacer un type, renommer le fichier, namespace d'un dossier, déclaration à supprimer), groupes des actions du serveur
  generate.rs  générateurs C# : ToString, constructeur, Deconstruct
  cleanup.rs   profils de nettoyage du code, commandes dotnet format / cargo fmt / gofmt
  inspections.rs inspections NX0001… sur l'arbre syntaxique, sévérités du .editorconfig, #pragma
  hierarchy.rs hiérarchies de types et d'appels : réponses du serveur, listes de bases C#, membres et appels
  decompiler.rs assemblies d'un projet (project.assets.json, packs de référence), ilspycmd (lister, décompiler, cache)
  spell.rs     correcteur d'orthographe : liste de mots SCOWL (assets/dictionary), suffixes, suggestions, découpage des identifiants
src/git/       moteur Git de FalconGit, copié tel quel (voir « Moteur Git partagé avec FalconGit »)
src/ui/        interface (egui) : thème M3, composants, éditeur (editor_carets.rs curseurs multiples,
               editor_folding.rs repliement et retour à la ligne), panneaux, dialogues ; git*.rs : fenêtre Git
               (git.rs état et opérations, git_changes.rs, git_branches.rs, git_log.rs, git_tabs.rs onglets
               diff / blame / historique / log, git_merge.rs outil de fusion, git_dialogs.rs, git_editor.rs
               gouttière et menu de l'éditeur) ; analysis.rs état et crochets de la refactorisation et de l'analyse,
               refactor.rs popups Refactor This / Generate, typefile.rs fichier ⇄ type, cleanup.rs, inspections.rs,
               todo.rs, hierarchy.rs, assemblies.rs, spell.rs ; httpclient.rs, endpoints.rs, coverage.rs,
               profiler.rs, unittests.rs fenêtres HTTP Client, Endpoints, Coverage, Profiler, Tests ; devtools.rs crochets
               (après un enregistrement, barre d'état) ;
               tech.rs état et crochets des technologies .NET
               (resxview.rs grille .resx, efcore.rs, usersecrets.rs, publish.rs, compound.rs configurations
               composées, docker.rs, dbservers.rs serveurs de bases, xamlview.rs, fsharpserver.rs FsAutoComplete,
               projectkinds.rs moteurs de jeu, appareils MAUI, modèles F# / VB) ; keymap_editor.rs éditeur de
               raccourcis, plugins_ui.rs plugins (réglages, outils externes, confiance, serveurs déclarés),
               language.rs choix de la langue, remote_ui.rs fenêtre Remote
assets/dictionary/ liste de mots anglaise du correcteur (SCOWL taille 60, anglais + américain, gzip ; licence de Kevin Atkinson : copie, modification et distribution permises)
assets/icon/   logo (SVG source, PNG de la fenêtre, .ico intégré à l'exécutable Windows par build.rs)
```

## État et limites connues

- La coloration et l'index fonctionnent sans SDK ; la complétion et les diagnostics
  demandent le serveur de langage (qui tourne sur le runtime .NET 10).
- Razor (`.razor`, `.cshtml`) : coloration et structure seulement ; il n'y a pas de serveur de
  langage Razor, donc ni complétion ni diagnostics dans ces fichiers.
- F#, Visual Basic, Dockerfile, GDScript : colorés par des lexers (pas d'arbre syntaxique :
  le repliement suit l'indentation). La grammaire tree-sitter de F# n'a pas été intégrée (75 Mo
  de C générés, trop lourds à compiler et pour l'exécutable). L'intelligence F# vient de
  FsAutoComplete (installé à la demande). Visual Basic n'a pas de serveur : le serveur Roslyn
  utilisé pour C# ne répond pas pour les fichiers `.vb` (essayé : ni diagnostics ni survol).
- Shaders (`.shader`, `.cginc`, `.hlsl`) : colorés par la grammaire C++ ; si clangd est
  installé, il les analyse aussi et peut y signaler des erreurs.
- Bases de données : PostgreSQL seulement à côté de SQLite. MySQL / MariaDB et SQL Server ne
  sont pas pris en charge (crates `mysql` et `tiberius` non ajoutées : poids et, pour SQL
  Server, un runtime asynchrone) ; leurs chaînes de connexion sont signalées comme telles. Les
  mots de passe ne sont gardés que pour la session (pas de trousseau du système).
- Docker : le démon doit tourner (Docker Desktop, service docker) ; pas de marqueurs dans la
  gouttière des fichiers Compose ; « Run… » d'un Dockerfile enchaîne build et run avec `&&`
  (PowerShell 7 ou cmd sous Windows).
- .NET MAUI : le choix d'appareil, le lancement sur Android / iOS et la détection des
  workloads n'ont pas pu être essayés ici (pas de SDK Android ni de Mac).
- Unity : attacher le débogueur à l'éditeur Unity n'est pas possible (Unity utilise le
  protocole de débogage Mono, que netcoredbg ne parle pas). Unreal : détection seulement
  (pas de génération des fichiers de projet ni de build par les scripts du moteur).
- XAML : pas de complétion des éléments et attributs (aucun serveur XAML).
- Débogage : le hot reload pendant une session de débogage (Edit and Continue) n'existe pas
  avec netcoredbg (« Run with hot reload » lance sans débogueur) ; netcoredbg ne permet pas
  « Set next statement » ; les points d'arrêt ne suivent pas encore les lignes insérées ou
  supprimées pendant l'édition ; pas de points d'arrêt sur fonction ni sur donnée ; JavaScript
  / TypeScript se lancent sans débogueur.
- Git : dans FalconGit mais pas repris ici — pull requests / issues / Jira / Trello, serveur MCP,
  Git Flow, LFS, gestion des sous-modules et des worktrees, rebase interactif, avatars, plusieurs
  dépôts à la fois, undo / redo des opérations, signature des commits.
- Refactorisation : ce que propose « Refactor This » / « Generate » dépend du serveur de langage ; les
  actions de Roslyn qui ouvrent un dialogue dans Visual Studio (Generate constructor…, Extract interface…,
  Change signature…) s'appliquent avec leurs options par défaut (tous les membres) ; « Move to folder… » est
  le seul déplacement de fichier (l'explorateur ne déplace pas par glisser) ; sans serveur, Safe delete
  cherche le nom comme mot entier (prudent : un homonyme empêche la suppression) et la hiérarchie des appels
  trouve les appels par leur nom (surcharges confondues). Le correcteur d'orthographe est anglais seulement
  (pas de liste française, pour la taille de l'exécutable).
- Client HTTP : les scripts tournent dans QuickJS (JavaScript complet) mais seule la partie courante de
  l'API de JetBrains existe (pas de `client.global` typé, de `crypto`, de `$random.*` ni de WebSocket) ; le
  cookie jar et les variables globales durent le temps de la session ; la comparaison de deux réponses est un
  diff ligne à ligne du corps ; l'import OpenAPI ne suit pas les `$ref` vers d'autres fichiers.
- Endpoints : routes par convention des contrôleurs MVC (`{controller}/{action}`) non listées ; un `MapGroup`
  passé en paramètre à une autre méthode n'est pas suivi ; pas de Razor Pages ni de SignalR.
- Couverture : .NET (coverlet) et Go seulement (pas de `cargo llvm-cov`, ni de Jest / pytest) ; les résultats ne
  sont pas gardés d'une session à l'autre.
- Profileur : `dotnet-counters` écrit son fichier par blocs d'environ 10 Ko, les graphiques suivent donc avec
  quelques secondes de retard ; sous Windows, arrêter un enregistrement CPU avant la fin perd les données
  (pas de Ctrl+C envoyable à l'outil) ; l'enregistrement CPU est un échantillonnage des piles (« thread time »
  de dotnet-trace 10), « CPU time only » écarte les attentes ; pas de dotnet-dump.
- Terminal : pas de partage d'un terminal en deux ; les caractères absents des polices de l'IDE (idéogrammes, certains symboles) s'affichent en carrés ; le pavé numérique ne se distingue pas du reste du clavier (mode « application keypad »).
- Langue : restent en anglais dans l'interface française les sorties des outils et des serveurs
  (dotnet, Git, Docker, serveurs de langage), les lignes des journaux Run et Tools, les noms des
  actions et les diagnostics de Roslyn (le serveur n'est pas lancé en français : NextIDE reconnaît
  certaines actions par leur titre anglais), et les messages composés dans `src/core` (résultats
  des opérations Git, résumé d'une requête SQL, résumé de la restauration NuGet, titres des
  ressources à installer, erreurs du profileur et du débogueur, unités de taille). Un nom venant
  des données qui est aussi un texte de l'interface peut être traduit là où il passe par un
  composant commun (un projet nommé « Build » dans le menu des configurations). Un nouveau texte
  reste en anglais tant qu'il n'est pas dans une des tables `src/core/i18n_fr*.rs`
  (`--dump-untranslated` pour les trouver). Plusieurs fenêtres n'ont pas pu être vues en français
  dans l'environnement de développement (formulaire EF Core, appareils MAUI, flux de mise à jour,
  chat avec un vrai fournisseur…) : leurs textes sont traduits mais leur mise en page n'a pas été
  contrôlée.
- Plugins : déclaratifs seulement (pas de code chargé dans l'IDE) ; un serveur de langage de plugin
  n'est utilisé que pour une extension que NextIDE ne connaît pas ; les thèmes de plugin partent de
  la palette VS Code du même mode.
- Développement à distance : pas de serveur de langage, d'index, de recherche ni de débogage sur la
  cible ; les fichiers distants sont des copies locales (pas de surveillance des changements faits
  sur la cible) ; SSH demande une authentification par clé ou agent pour lire les fichiers ; WSL n'a
  été que compilé (Windows), Docker n'a pas été essayé ici (pas de démon).
- macOS : aucun exécutable publié (le job de CI a été retiré) ; le code macOS n'a jamais été
  lancé sur un Mac, seulement compilé et testé une fois par la CI.
