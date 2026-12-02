# NextIDE

IDE autonome pour **C#, ASP.NET Core, Blazor et .NET MAUI** (.NET 8 à .NET 11), écrit en
**Rust**. Un seul exécutable, une base **SQLite** à côté, et un dossier `workspace/` où l'IDE
télécharge à la demande ce dont il a besoin. Interface **Material Design 3**.

```
NextIDE.exe
nextide.db                 réglages, historique, onglets, index du code (SQLite, WAL)
workspace/
  sdks/dotnet/             SDK et runtimes .NET privés (8 → 11), workloads
  packages/nuget/          cache NuGet
  tools/                   serveur de langage C#, débogueur
  templates/  cache/  logs/  projects/
```

Rien n'est installé ailleurs sur la machine : les processus `dotnet` lancés par l'IDE
reçoivent `DOTNET_ROOT`, `NUGET_PACKAGES`, `DOTNET_CLI_HOME`… pointant dans `workspace/`.

## Fonctionnalités

| Domaine | Détail |
| --- | --- |
| Solutions | `.sln`, `.slnx`, `.csproj` ou simple dossier ; détection Console / ASP.NET / Blazor / MAUI / Tests |
| Éditeur | Rendu virtualisé (seules les lignes visibles), rope, annuler/rétablir, coloration incrémentale tree-sitter (C#, JSON, XML/csproj/XAML) |
| Intelligence C# | Complétion, diagnostics en direct, survol, aide aux paramètres, aller à la définition, usages, renommage, formatage — via le serveur Roslyn officiel (`roslyn-language-server`) |
| Recherche | « Search everywhere » (fichiers + symboles) et recherche dans les fichiers, sur un index trigramme FTS5 mis à jour de façon incrémentale |
| Build / Run | `dotnet build/run/test`, sortie cliquable, liste des problèmes |
| Débogage | Points d'arrêt, pas à pas (over / into / out), pile d'appels, variables — protocole DAP avec `netcoredbg` |
| Ressources | Détecte ce qui manque à la solution (SDK, runtime, workload MAUI, serveur de langage) et propose de le télécharger dans `workspace/` |
| Nouveaux projets | Console, bibliothèques, Web API, MVC, Razor Pages, gRPC, Blazor, MAUI, tests — net8.0 à net11.0 |
| NuGet | Recherche nuget.org, ajout / suppression de paquets |
| Thèmes | Material You (couleur dynamique), VS Code, Visual Studio, Rider — clair et sombre |
| Clavier | Préréglages VS Code, Visual Studio, Rider, y compris les accords (`Ctrl+K Ctrl+D`) et `Shift Shift` |
| Mise à jour | Vérifie les releases GitHub, télécharge, contrôle le SHA-256, remplace l'exécutable |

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
  db.rs        SQLite : réglages, récents, onglets, schéma de l'index
  index.rs     index du code (fichiers, symboles, texte intégral)
  project.rs   lecture des solutions et projets
  sdk.rs       détection / téléchargement des SDK, workloads, outils ; ressources manquantes
  build.rs     build, run, analyse de la sortie MSBuild
  buffer.rs    tampon de texte (rope, annuler/rétablir, positions LSP)
  syntax.rs    coloration et symboles (tree-sitter)
  lsp.rs       client du serveur de langage
  dap.rs       client du débogueur
  update.rs    mise à jour automatique
src/ui/        interface (egui) : thème M3, composants, éditeur, panneaux, dialogues
```

## État et limites connues

- La coloration et l'index fonctionnent sans SDK ; la complétion et les diagnostics
  demandent le serveur de langage (qui tourne sur le runtime .NET 10).
- Les fichiers `.razor` / `.cshtml` s'ouvrent comme du texte (pas encore de coloration ni
  d'intelligence Razor).
- Débogage : variables et pile d'appels en lecture ; pas encore d'espions ni de points
  d'arrêt conditionnels.
- Pas encore d'intégration Git ni de terminal intégré.
