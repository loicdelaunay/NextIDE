//! "Manage user secrets" of a project: `dotnet user-secrets init` when the project has no
//! `UserSecretsId` yet, then its `secrets.json` (in the user's profile) in an editor tab.

use super::app::{App, Tool};
use crate::core::i18n::trf;
use crate::core::process::{self, CancelToken};
use crate::core::usersecrets;
use std::path::{Path, PathBuf};

impl App {
    pub(super) fn manage_user_secrets(&mut self, project: &Path) {
        let text = std::fs::read_to_string(project).unwrap_or_default();
        if let Some(id) = usersecrets::secrets_id(&text) {
            self.open_user_secrets(&id);
            return;
        }
        // `dotnet user-secrets init` adds the id to the project file.
        let project = project.to_path_buf();
        let env = self.env.clone();
        self.tools_log.push((format!("— Initialize user secrets of {} —", project.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()), crate::core::build::OutputKind::Command));
        self.show_tool(Tool::Tools);
        self.spawn(move |tx, ctx| {
            let (line_tx, line_ctx) = (tx.clone(), ctx.clone());
            let result = (|| {
                let path = project.to_string_lossy().to_string();
                let spec = env.dotnet(&["user-secrets", "init", "--project", &path], project.parent())?;
                let _ = tx.send(super::app::Msg::Output(super::app::Log::Tools, spec.display(), crate::core::build::OutputKind::Command));
                let code = process::run(&spec, &CancelToken::new(), move |line, is_error| {
                    let _ = line_tx.send(super::app::Msg::Output(super::app::Log::Tools, line.to_string(), if is_error { crate::core::build::OutputKind::Error } else { crate::core::build::OutputKind::Standard }));
                    line_ctx.request_repaint();
                })?;
                if code != Some(0) {
                    return Err(trf("dotnet user-secrets init exited with code {0}.", &[&code.unwrap_or(-1).to_string()]));
                }
                let text = std::fs::read_to_string(&project).map_err(|e| e.to_string())?;
                usersecrets::secrets_id(&text).ok_or_else(|| "dotnet user-secrets init did not add a UserSecretsId.".to_string())
            })();
            super::tech::send(tx, move |app| match result {
                Ok(id) => {
                    app.reload_solution();
                    app.open_user_secrets(&id);
                }
                Err(error) => app.error(error),
            });
        });
    }

    fn open_user_secrets(&mut self, id: &str) {
        let Some(root) = usersecrets::system_root() else {
            self.error("Neither HOME nor APPDATA is set: the user secrets folder is unknown.");
            return;
        };
        let file: PathBuf = usersecrets::secrets_file(&root, id);
        if !file.is_file() {
            let created = file.parent().map(std::fs::create_dir_all).unwrap_or(Ok(())).and_then(|_| std::fs::write(&file, "{\n}\n"));
            if let Err(error) = created {
                self.error(trf("Could not create {0}: {1}", &[&file.display().to_string(), &error.to_string()]));
                return;
            }
        }
        self.open_file(&file);
    }
}
