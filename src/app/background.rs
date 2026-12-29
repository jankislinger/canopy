use super::AppState;
use crate::action::{Action, CommandTask};
use tokio::sync::mpsc::Sender;

impl AppState {
    /// Handles asynchronous events that can arrive with or without an open popup.
    pub(super) fn handle_background_action(
        &mut self,
        action: Action,
        tx: Sender<Action>,
    ) -> Result<(), Action> {
        match action {
            Action::Resize => {}
            Action::UpdateChecked { update } => {
                if !self.version.upgraded {
                    self.version.update = update;
                }
            }
            Action::CommandFinished { generation, command, mut output, success } => {
                if generation == self.commands.generation {
                    if success && matches!(command, CommandTask::Upgrade) {
                        self.version.mark_upgraded(&mut output);
                    }
                    self.commands.finish(command.title(), output, success);
                }
            }
            Action::CommandOutput { generation, output } => {
                self.commands.append_output(generation, &output)
            }
            Action::GitStatusLoaded { generation, path, result } => {
                if generation == self.selection_generation && path == self.tree.selected {
                    self.git.finish(path, result);
                }
            }
            Action::SessionsLoaded { generation, result } => {
                self.sessions.finish_refresh(generation, result);
            }
            Action::SessionStartFinished { path, result } => {
                if result.is_err() {
                    self.sessions.restart_refresh(tx);
                }
                self.finish_session_start(path, result)
            }
            Action::SessionRestored { path, result } => {
                self.status = self.sessions.finish_restore(path, result, tx);
            }
            Action::JustRecipesLoaded { generation, path, result } => {
                let current = generation == self.selection_generation && path == self.tree.selected;
                self.recipes.finish(generation, path, result, current);
            }
            Action::ProjectsCached { repositories } => {
                if let Some(repositories) = repositories {
                    self.tree.load_cached(repositories, &self.settings);
                    self.refresh_selection(tx.clone());
                }
                self.request_project_scan(tx);
            }
            Action::ProjectsLoaded { generation, result } => {
                match self.tree.finish_scan(generation, result, &self.settings) {
                    Ok(true) => {
                        self.refresh_selection(tx);
                        self.status = "Projects refreshed".into();
                    }
                    Ok(false) => {}
                    Err(error) => self.status = format!("Project scan failed: {error}"),
                }
            }
            action => return Err(action),
        }
        Ok(())
    }
}
