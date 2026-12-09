# NextIDE

IDE C#/.NET autonome écrit en Rust (egui). Voir `README.md` pour l'architecture.

## Sous-agents

Ne jamais lancer de sous-agents (outil Agent, workflows, sessions parallèles), même pour du
travail parallélisable, sauf si l'utilisateur le demande explicitement. Faire le travail
soi-même dans la session.

## Annuler / rétablir

Ctrl+Z / Ctrl+Y (Annuler / Rétablir) doivent marcher pour toutes les fonctions qui modifient du
code ou des fichiers de l'utilisateur : frappe, complétion, formatage, actions rapides, refactorings
(renommage compris, dans tous les fichiers touchés, ouverts ou non), génération, IA, nettoyage…
Une modification d'un onglet ouvert passe par une étape d'annulation du buffer (`begin` /
`replace` / `commit`, ou `replace_doc_text`), jamais par une réécriture qui vide l'historique.
Plusieurs fichiers modifiés d'un coup (dont des fichiers non ouverts) passent par
`App::write_plan` (journal des refactorings, `src/ui/refactorpreview.rs`) : Ctrl+Z sur l'un
annule tout. Toute nouvelle fonction qui écrit du code doit suivre ces règles, et son test doit
vérifier l'annulation.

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
`[release]` : tests, build Windows et Linux, puis release `v<version de Cargo.toml>` avec
`NextIDE-windows-x64.exe` et `NextIDE-linux-x64`. La mise à jour intégrée à l'application lit
cette release (`src/core/update.rs`) : les noms d'assets ne doivent pas changer.

1. Incrémenter `version` dans `Cargo.toml` (le tag `v<version>` ne doit pas exister :
   `gh api repos/loicdelaunay/NextIDE/releases --jq '.[].tag_name'`).
2. `cargo build` (met à jour `Cargo.lock`, la CI utilise `--locked`) puis `cargo test`.
3. Commit dont le message résume les changements et contient `[release]`.
4. `git push -u origin <branche de la session>`.
5. Suivre la CI sans `sleep` : `gh api "repos/loicdelaunay/NextIDE/actions/runs?head_sha=<sha>"`
   puis `.../actions/runs/<id>/jobs`, jusqu'à `completed`.
6. Vérifier `gh api repos/loicdelaunay/NextIDE/releases/latest` (tag, 2 assets, digests sha256).

Si un job échoue : lire ses logs, corriger, monter la version si le tag a été créé, recommencer.
