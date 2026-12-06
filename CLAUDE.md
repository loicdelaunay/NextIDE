# NextIDE

IDE C#/.NET autonome écrit en Rust (egui). Voir `README.md` pour l'architecture.

## Vérifier un changement

```bash
cargo build && cargo test
```

Aucune erreur ni warning ne doit rester. Le test de bout en bout du serveur de langage est
facultatif : `NEXTIDE_TEST_LSP=/chemin/vers/roslyn-language-server cargo test --test lsp_integration`.

Pour voir l'interface dans une session sans écran :
`NEXTIDE_HOME=<dossier> xvfb-run -a ./target/debug/NextIDE --open <solution> --screenshot out.png --wait 3`
(options de scénario dans `src/main.rs`).

## Publier une release

Depuis une session cloud, pousser un tag ou créer une release par l'API est bloqué. La CI
(`.github/workflows/build.yml`) publie la release quand le message du commit poussé contient
`[release]` : tests, build Windows et Linux, build macOS (Apple silicon, job `build-macos` :
build, tests, paquet), puis release `v<version de Cargo.toml>` avec `NextIDE-windows-x64.exe`
et `NextIDE-linux-x64`, plus `NextIDE-macos-arm64` et `NextIDE-macos-arm64.app.zip` quand le
job macOS a réussi. Un échec du job macOS ne bloque pas la release (elle part sans les deux
assets macOS, avec un avertissement dans le log du job `release`) ; le run apparaît quand même
en échec. La mise à jour intégrée à l'application lit cette release (`src/core/update.rs`) : les
noms d'assets ne doivent pas changer.

1. Incrémenter `version` dans `Cargo.toml` (le tag `v<version>` ne doit pas exister :
   `gh api repos/loicdelaunay/NextIDE/releases --jq '.[].tag_name'`).
2. `cargo build` (met à jour `Cargo.lock`, la CI utilise `--locked`) puis `cargo test`.
3. Commit dont le message résume les changements et contient `[release]`.
4. `git push -u origin <branche de la session>`.
5. Suivre la CI sans `sleep` : `gh api "repos/loicdelaunay/NextIDE/actions/runs?head_sha=<sha>"`
   puis `.../actions/runs/<id>/jobs`, jusqu'à `completed`.
6. Vérifier `gh api repos/loicdelaunay/NextIDE/releases/latest` (tag, 2 assets — 4 si le job
   macOS a réussi —, digests sha256). Si `build-macos` a échoué, lire ses logs à part : la
   release Windows / Linux est déjà publiée, corriger pour la version suivante.

Si un job échoue : lire ses logs, corriger, monter la version si le tag a été créé, recommencer.
