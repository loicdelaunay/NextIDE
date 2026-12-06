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
| Rechercher et remplacer | Barre de recherche de l'éditeur (`Ctrl+F`) avec une ligne de remplacement (`Ctrl+H`, `Ctrl+R` avec les raccourcis Rider, ou le chevron) : respect de la casse, mot entier, expression régulière (`Alt+C`, `Alt+W`, `Alt+R` ; groupes `$1` / `${nom}` dans le remplacement, motif invalide signalé et jamais appliqué), dans la sélection quand elle couvre plusieurs lignes (`Alt+L`), « 3 of 17 », Entrée / Maj+Entrée pour l'occurrence suivante / précédente, Tab d'un champ à l'autre ; Replace remplace l'occurrence sélectionnée puis passe à la suivante (Entrée dans le champ de remplacement), Replace all remplace tout en une seule étape d'annulation (`Ctrl+Alt+Entrée`) ; rien n'est remplacé dans un document en lecture seule ; dans la fenêtre « Search » (`Ctrl+Shift+H`, `Ctrl+Shift+R` avec Rider, ou son bouton), les mêmes options et un champ de remplacement : chaque ligne trouvée montre le résultat (ancien texte barré en rouge, nouveau en vert), Replace pour une occurrence (au survol), pour un fichier, ou Replace all après confirmation (nombre d'occurrences et de fichiers) ; les fichiers ouverts sont modifiés dans leur éditeur (annulable, à enregistrer ensuite), les autres réécrits sur le disque en arrière-plan en gardant BOM et fins de ligne, chaque occurrence revérifiée (un fichier modifié depuis la recherche n'est pas abîmé, les occurrences disparues sont ignorées et signalées) ; l'index et la liste sont mis à jour, les fichiers ouverts non enregistrés y sont cherchés dans leur texte |
| Build / Run | `dotnet build/run/test`, `cargo`, `go build/run/test`, scripts npm, CMake ; sortie cliquable, liste des problèmes ; configurations de lancement comme Rider (liste dans la barre du haut, « Edit configurations… ») : projet, profil de `launchSettings.json`, framework cible, arguments du programme, dossier de travail, variables d'environnement, build avant le lancement — utilisées par Run (`dotnet run`, ou la chaîne native) et par le débogueur ; une configuration par projet et profil proposée d'office |
| Terminal | Fenêtre d'outil « Terminal » comme Rider / VS Code (`` Ctrl+` `` avec les raccourcis VS Code et Visual Studio, `Alt+F12` avec ceux de Rider, menu Tools, « Search everywhere ») : plusieurs terminaux en onglets (`+` et choix du shell, titre donné par le programme, renommer par double clic, fermeture confirmée quand un programme tourne encore), démarrés dans le dossier de la solution avec le SDK .NET, les chaînes d'outils et le proxy du `workspace/` dans leur environnement (`TERM=xterm-256color`, `COLORTERM=truecolor`) ; shell par défaut (`$SHELL` ; sous Windows, avec ConPTY, PowerShell 7, Windows PowerShell ou cmd, et Git Bash s'il est installé) ou choisi dans Réglages > Terminal (programme, arguments, taille du texte, historique, curseur clignotant) ; couleurs du thème (16 couleurs ANSI lisibles en clair comme en sombre, 256 couleurs, couleurs vraies), gras, atténué, italique, souligné, inversé, programmes plein écran (vi, less, top), souris transmise aux programmes qui la demandent ; historique (molette, `Shift+PgUp` / `Shift+PgDn`, barre de défilement), sélection à la souris (double clic : mot, triple clic : ligne), copier `Ctrl+Shift+C` (ou `Ctrl+C` quand du texte est sélectionné, sinon `Ctrl+C` interrompt le programme), coller `Ctrl+Shift+V`, `Ctrl+V`, `Shift+Inser` ou clic du milieu, menu du clic droit (copier, coller, tout sélectionner, effacer, arrêter le programme), `Ctrl` + molette pour la taille du texte ; avec le focus, toutes les touches vont au shell (`Échap` compris), sauf le raccourci du terminal et les raccourcis de l'IDE choisis dans les réglages ; `Ctrl+clic` sur `fichier:ligne:colonne` ou une URL ; « Open in terminal » au clic droit d'un dossier, d'un projet ou de la solution ; un terminal terminé affiche `[process exited with code N]` et redémarre avec Entrée ; ce qui tourne dans un terminal s'arrête avec lui, avec la solution et avec l'IDE |
| Explorateur | Comme Rider : sélectionner le fichier ouvert, tout replier, et un menu ⋮ d'options (toujours sélectionner le fichier ouvert, ouvrir d'un simple clic, afficher les membres des fichiers avec leur signature, dossiers en premier, afficher tous les fichiers dont bin/obj et dossiers cachés) ; option « Show structure » : la structure du fichier courant sous l'arbre (types et membres avec paramètres et types, `GetTasks() : Task<…>`, `_logger : ILogger<…>`), le membre au curseur surligné, tri par nom, séparateur déplaçable ; clic droit sur un projet ou la solution : « Build », « Rebuild », « Clean » et « Install dependencies » (dotnet restore, npm install, environnement Python), sous-menu « Advanced build » des projets .NET comme Rider (build / rebuild / clean de ce projet seul sans ses références, build avec un journal détaillé, restauration forcée, pack NuGet, publish), « Manage references… » (références entre projets), éditer le `.csproj`, le `.sln` ou le `.slnx` dans un onglet |
| Problèmes | Liste virtualisée et calculée une fois par changement (aucun ralentissement avec des milliers de problèmes) ; fenêtre « Problems » comme Rider, avec trois portées et leurs compteurs : fichier courant, projet du fichier, tous les projets, et des bascules erreurs / avertissements / infos ; problèmes en direct des fichiers ouverts, analyse de toute la solution par Roslyn (`workspace/diagnostic`, erreurs du compilateur de chaque fichier même fermé) et diagnostics poussés pour tout le projet (rust-analyzer, gopls), complétés par le dernier build |
| Tests unitaires | Fenêtre « Tests » comme Rider : tests de chaque projet trouvés dans le code (xUnit, NUnit, MSTest, `#[test]` Rust, `TestX` Go, Vitest, Jest), arbre projet › espace de noms / module / fichier › classe / `describe` › test, lancer tout, une sélection, un projet ou les échecs, résultats en direct, durées, message, pile d'appels cliquable, sortie, cas des tests paramétrés ; icônes ▶ dans la gouttière de l'éditeur |
| Sécurité (CVE) | Onglet « CVE » : paquets NuGet (project.assets.json, transitifs compris), crates (Cargo.lock), modules Go et npm (package-lock.json) vérifiés dans la base OSV (CVE, GitHub Advisories, RustSec, Go), sévérité et score CVSS, version corrigée et commande de mise à jour ; dans le code, règles (secrets, TLS désactivé, désérialisation dangereuse, SQL concaténé, commandes shell, XSS, hachages faibles…) et revue par l'IA des fichiers les plus sensibles |
| Chat IA | Panneau à droite comme le chat de VS Code (`Ctrl+Alt+I`, bouton du robot de la barre de droite) : réponses en direct en Markdown, blocs de code à copier ou insérer au curseur, commandes `/explain`, `/fix`, `/tests`, `/doc`, `/optimize`, `/new`, `/help`, contexte du fichier actif ou de la sélection (désactivable), références `#file:`, `#selection`, `#editor`, `#problems`, `#solution` avec complétion, trombone pour ajouter du contexte, choix du modèle, de la taille du contexte (Auto, 4K à 128K) et du niveau de réflexion (Off, Low, Medium, High : `reasoning_effort`, `enable_thinking` pour llama.cpp), aussi dans Réglages > AI, modifier et renvoyer une question, régénérer, historique des conversations par solution ; menu « AI chat » du clic droit dans l'éditeur. Fournisseur OpenAI, compatible (Ollama, LM Studio…) ou modèle local (llama.cpp) : la carte NVIDIA est détectée (nvidia-smi : nom, mémoire vidéo, version CUDA), le runtime CUDA (Windows) ou Vulkan (Linux) est téléchargé et le modèle tourne entièrement sur la carte ; catalogue Qwen2.5-Coder 0.5B à 32B et Qwen3-Coder 30B-A3B, le meilleur pour la mémoire de la carte (ou du PC) étant recommandé |
| Débogage | Points d'arrêt, pas à pas (over / into / out), pile d'appels, variables — protocole DAP avec `netcoredbg` |
| Ressources | Détecte ce qui manque à la solution (SDK, runtime, workload MAUI, serveur de langage) et propose de le télécharger dans `workspace/` |
| SDK | Réglages > SDK : un onglet par langage (.NET, C/C++, Rust, Go, JavaScript) avec les outils trouvés, les téléchargements (rustup, Go, Node.js LTS, CMake, LLVM-MinGW) et le serveur de langage |
| Nouveaux projets | Console, bibliothèques, Web API, MVC, Razor Pages, gRPC, Blazor, MAUI, tests — net8.0 à net11.0 |
| Libs (NuGet) | Fenêtre « Libs » : recherche nuget.org, ajout / suppression de paquets ; onglet « Check » : chaque projet est-il restauré et prêt (fichier `project.assets.json` à jour, chaque paquet complètement extrait dans le dossier de paquets, erreurs et avertissements de la restauration, restauration faite par un autre outil dans un autre dossier), bouton « Install dependencies » par projet ou pour tous ; à la première ouverture d'une solution, ses dépendances sont vérifiées et installées s'il en manque (désactivable : Réglages > Features) ; paquets et caches NuGet (HTTP, plugins, fichiers temporaires) dans `workspace/` |
| Thèmes | Material You (couleur dynamique), VS Code, Visual Studio, Rider — clair et sombre ; densité super compacte, compacte, normale ou large (Réglages > Appearance) ; en super compact les icônes sont plus petites et les barres de gauche et de droite deviennent étroites (icônes seules, nom en infobulle) |
| HTTP / REST / gRPC | Fichiers `.http` / `.rest` (format du client HTTP de JetBrains et de REST Client de VS Code, créés par les modèles ASP.NET) : coloration, structure, icône d'exécution devant chaque requête (ou `Ctrl+Entrée`, bouton « Send ») ; variables `@nom = valeur` et `{{nom}}`, variables dynamiques (`{{$uuid}}`, `{{$timestamp}}`, `{{$isoTimestamp}}`, `{{$randomInt}}`, `{{$processEnv X}}`), environnements de `http-client.env.json` (et `http-client.private.env.json`, `$shared`) choisis dans la barre de l'éditeur, corps depuis un fichier (`< ./body.json`) ; fenêtre « HTTP Client » : historique, statut, durée, taille, corps (JSON indenté), en-têtes et requête envoyée. Requêtes gRPC (`GRPC hôte:port/package.Service/Méthode` + corps JSON) envoyées avec grpcurl, téléchargé dans `workspace/tools` au premier besoin, avec les `.proto` de la solution (ou la réflexion du serveur) |
| Protocol Buffers | Fichiers `.proto` : coloration, structure (messages, enums, services, rpc, champs, oneof) et index ; icône devant chaque rpc qui ajoute au fichier `.http` du projet une requête gRPC avec l'adresse de `launchSettings.json` et un corps JSON à remplir (champs du message) |
| Clavier | Préréglages VS Code, Visual Studio, Rider, y compris les accords (`Ctrl+K Ctrl+D`) et `Shift Shift` |
| Corrections rapides | Clic droit sur un problème (erreur, avertissement, suggestion) : jusqu'à trois corrections du serveur de langage en tête du menu, la correction préférée d'abord (ajouter un `using`, simplifier…), sinon des refactorisations ; au survol, l'aperçu des lignes changées (supprimées en rouge, ajoutées en vert) à côté du menu |
| Inlay hints | Comme Rider, activés par défaut : type des `var`, des paramètres de lambdas et des `new()`, noms des paramètres (sauf quand l'argument les dit déjà), affichés dans des pastilles discrètes par le serveur de langage (C#, TypeScript, Go, Rust, C/C++), le type après le nom comme Rider (`var total :int`) ; un clic sur un type ouvre sa déclaration ; chaque sorte se règle dans Réglages > Features |
| Documentation du framework | Survol d'un type ou membre .NET (`DateTime`, `DateTime.UtcNow`) : résumé, paramètres et valeur de retour lus dans la documentation XML des packs de référence du SDK, même sans serveur, avec le lien vers Microsoft Learn ; Ctrl+clic ouvre la source de métadonnées (Roslyn) |
| .editorconfig | Lu pour chaque fichier (sections, globs, `root = true`) : indentation (espaces / tabulations, taille), fin de ligne, BOM UTF-8, espaces de fin supprimés et retour à la ligne final à l'enregistrement, options du formatage ; la barre d'état montre l'indentation et son origine |
| Images, sons, vidéos | Aperçu dans un onglet : image ajustée ou à 100 %, zoom à la molette autour du pointeur, déplacement en glissant, damier pour la transparence (PNG, JPEG, GIF, BMP, WebP, ICO, TIFF…) ; sons et vidéos joués dans l'IDE sous Windows (lecteur du système, position réglable) ; « Open with the default application » et « Open with… » (Windows) au clic droit de l'explorateur, des onglets et dans l'aperçu |
| Fichiers binaires | Ouverts en vue hexadécimale (DLL, exécutables, archives, fichiers de plus de 64 Mo…) : adresse, octets, caractères ; un clic sur un octet affiche sa position et sa valeur ; les gros fichiers sont lus par morceaux |
| Complétion | Comme Rider, en validant un élément : espace après les mots-clés (`public `, `return `), parenthèses après les méthodes (curseur dedans s'il y a des paramètres), `if ()` (curseur entre les parenthèses), nouvelle ligne après `else:` / `try:` en Python et bloc après `try` / `finally` / `do` ; chaque comportement se règle dans Réglages > Features ; après une méthode, l'aide aux paramètres s'ouvre : les flèches ▲ ▼ (ou ↑ ↓ tant qu'elle est affichée) parcourent les surcharges, Tab écrit ses paramètres obligatoires puis passe d'un argument au suivant. La liste montre le type de chaque élément (`IServiceCollection`, type de retour d'une méthode, espace de noms d'un type) et, à côté, la signature colorée et la documentation de l'élément choisi, dont on parcourt les surcharges (flèches ou Alt+↑ / Alt+↓ ; la surcharge choisie est reprise par l'aide aux paramètres) ; un `using` apporté par l'élément est ajouté |
| Alt+Entrée | Comme Rider (`Ctrl+.` aussi avec les raccourcis VS Code / Visual Studio) : les corrections et refactorisations proposées au curseur (celles du problème de la ligne d'abord), au clavier ou à la souris, avec l'aperçu de la modification à côté |
| Réseau | Réglages > Network : certificats de la machine, fichier de certificat (PEM/DER) ou sans vérification, proxy — pour les téléchargements et le fournisseur d'IA |
| Onglets d'éditeur | Comme Rider : glisser un onglet sur un bord de l'éditeur le partage (à droite, à gauche, en haut, en bas, plusieurs niveaux), au milieu d'un autre groupe il y passe, dans la barre d'onglets il change de place, hors de la fenêtre il s'ouvre dans une fenêtre à part ; mêmes actions au clic droit (Split right / down, Move to the other group, Open in a new window) ; le bouton de la fenêtre ou sa fermeture remet ses fichiers dans la fenêtre principale ; séparateurs redimensionnables |
| Git | Fenêtre « Git » à gauche (`Ctrl+Shift+G` VS Code, `Ctrl+K` / `Alt+0` Rider, `Ctrl+0 Ctrl+G` Visual Studio), sur le moteur de FalconGit (libgit2) : dépôt trouvé depuis le dossier de la solution (ou « Initialize repository »), état relu hors du fil de l'interface après chaque enregistrement, chaque opération, au retour du focus et toutes les 10 s. **Changes** : fichiers en conflit, indexés et non indexés (lettre d'état, icône, nom + dossier), stage / unstage / discard par fichier, par dossier ou tout (avec confirmation), clic droit (ouvrir, diff, `.gitignore`, historique, copier le chemin, révéler) ; message (résumé + description, `Ctrl+Entrée`), amend (reprend le dernier message), identité lue de la configuration Git (dialogue pour la définir si elle manque), « Commit and push ». **Diff** dans un onglet de l'éditeur : unifié ou côte à côte, coloration tree-sitter, fonds ajout / suppression, mots modifiés surlignés, stage / unstage / discard par hunk ou par ligne (clic dans la gouttière, Maj+clic pour une plage), fichiers nouveaux, supprimés, renommés, binaires, et fichiers d'un commit. **Branches** : locales en arbre (`feature/…`), distantes par remote, tags, stashes (avec leurs fichiers), filtre ; double clic = checkout (changements locaux : stash et réapplication, ou annuler) ; nouvelle branche, renommer, supprimer (aussi sur le remote), merge, rebase, upstream, push, fast-forward, tag, stash apply / pop / drop. **Réseau** : fetch, pull (fast-forward si possible, option rebase), push (upstream au premier push, force-with-lease proposé en cas de rejet), avec progression ; authentification de FalconGit (helpers de credentials, agent SSH, clés `~/.ssh`, `known_hosts`) et dialogues NextIDE pour l'utilisateur / mot de passe, la phrase de passe d'une clé ou une nouvelle clé d'hôte ; erreurs en clair (notification + journal Git). **Log** : graphe des branches, pastilles branches / tags, auteur, date, SHA, recherche, détails et fichiers du commit, virtualisé ; étroit dans la fenêtre (détails dessous), toutes les colonnes quand elle est large ou dans l'onglet « Git Log » de l'éditeur ; clic droit : checkout, branche, tag, cherry-pick, revert, reset soft / mixed / hard. **Éditeur** : lignes ajoutées / modifiées / supprimées par rapport à HEAD dans la gouttière (clic : ancien texte, « Revert »), clic droit « Git » › historique du fichier et blame ; branche courante dans la barre d'état (menu pour en changer) ; noms colorés dans l'explorateur (modifié, nouveau, non suivi, en conflit, ignoré). **Merge / rebase / cherry-pick en cours** : bandeau Continue / Skip / Abort, « accept ours / theirs » et « mark resolved », outil de fusion dans un onglet (chaque conflit avec ses deux côtés : le nôtre, le leur ou les deux, résultat modifiable, « Save and mark resolved ») |
| Fenêtres d'outils | Comme Rider : chaque fenêtre (explorateur, recherche, Libs, Git, chat, problèmes, build, run, débogage, usages, tests, CVE, outils, base de données, client HTTP) se range à gauche, à droite ou en bas, en glissant son bouton ou son onglet sur la zone voulue ; se détache dans une vraie fenêtre (glisser au milieu, ou menu du clic droit / ⋮ « Detach into a window »), se raccroche avec son bouton ou en fermant sa fenêtre ; disposition, position et taille des fenêtres détachées mémorisées, « Reset the tool window layout » pour revenir à la disposition d'origine |
| Fenêtre | Logo Material (icône de l'exécutable Windows, barre des tâches), ouvrir une autre solution ici ou dans une nouvelle fenêtre (choix mémorisable), barre de titre intégrée à la barre du haut, rendu du texte réglable (suit le lissage de Windows, ClearType par défaut), glisser des fichiers de l'explorateur vers d'autres applications ; une erreur interne n'arrête pas l'IDE (message, détails dans `workspace/logs/crash.log`) |
| Mise à jour | Vérifie les releases GitHub au démarrage puis toutes les heures ; une nouvelle version affiche un bouton vert dans la barre du haut et une notification en haut à droite (nouveautés, Update now / Later), comme Discord ; télécharge, contrôle le SHA-256, remplace l'exécutable, Restart now |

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
le SDK .NET et le serveur de langage nécessaires.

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
  buffer.rs    tampon de texte (rope, annuler/rétablir, positions LSP)
  syntax.rs    coloration et symboles (tree-sitter, et des lexers pour SQL, .proto et .http)
  codevision.rs Code Vision : usages, implémentations, overrides, héritiers, méthodes d'extension
  completion.rs ce qui suit une complétion validée (espace, parenthèses, nouvelle ligne)
  sqlite.rs    bases SQLite : schéma, pages de lignes, scripts SQL
  runconfig.rs configurations de lancement (projet, profil de launchSettings.json, arguments, environnement)
  terminal.rs  terminal intégré : shell dans un pseudo-terminal (ConPTY sous Windows), émulateur VT100, touches et souris en séquences xterm, liens
  httpfile.rs  fichiers .http / .rest : requêtes, variables, environnements, envoi HTTP, gRPC (grpcurl)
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
  dap.rs       client du débogueur
  update.rs    mise à jour automatique
  gitbridge.rs Git côté IDE : dépôt de la solution, état pour l'interface, diffs colorés, lignes modifiées, identité, push et force-with-lease (sur le moteur de src/git)
src/git/       moteur Git de FalconGit, copié tel quel (voir « Moteur Git partagé avec FalconGit »)
src/ui/        interface (egui) : thème M3, composants, éditeur, panneaux, dialogues ; git*.rs : fenêtre Git
               (git.rs état et opérations, git_changes.rs, git_branches.rs, git_log.rs, git_tabs.rs onglets
               diff / blame / historique / log, git_merge.rs outil de fusion, git_dialogs.rs, git_editor.rs
               gouttière et menu de l'éditeur)
assets/icon/   logo (SVG source, PNG de la fenêtre, .ico intégré à l'exécutable Windows par build.rs)
```

## État et limites connues

- La coloration et l'index fonctionnent sans SDK ; la complétion et les diagnostics
  demandent le serveur de langage (qui tourne sur le runtime .NET 10).
- Les fichiers `.razor` / `.cshtml` s'ouvrent comme du texte (pas encore de coloration ni
  d'intelligence Razor).
- Débogage : variables et pile d'appels en lecture ; pas encore d'espions ni de points
  d'arrêt conditionnels.
- Git : dans FalconGit mais pas repris ici — pull requests / issues / Jira / Trello, serveur MCP,
  Git Flow, LFS, gestion des sous-modules et des worktrees, rebase interactif, avatars, plusieurs
  dépôts à la fois, undo / redo des opérations, signature des commits.
- Terminal : pas de partage d'un terminal en deux ; les caractères absents des polices de l'IDE (idéogrammes, certains symboles) s'affichent en carrés ; le pavé numérique ne se distingue pas du reste du clavier (mode « application keypad »).
