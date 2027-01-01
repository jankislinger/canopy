use super::AppState;
use crate::action::{AppEvent, CommandTask, TaskResult};
use tokio::sync::mpsc::Sender;

impl AppState {
    /// Handles asynchronous events that can arrive with or without an open popup.
    pub(super) fn handle_task_result(&mut self, result: TaskResult, tx: Sender<AppEvent>) {
        match result {
            TaskResult::UpdateChecked { update } => {
                if !self.version.upgraded {
                    self.version.update = update;
                }
            }
            TaskResult::CommandFinished { generation, command, mut output, success } => {
                if generation == self.commands.generation {
                    if success && matches!(command, CommandTask::Upgrade) {
                        self.version.mark_upgraded(&mut output);
                    }
                    self.commands.finish(command.title(), output, success);
                }
            }
            TaskResult::CommandOutput { generation, output } => {
                self.commands.append_output(generation, &output)
            }
            TaskResult::GitStatusLoaded { generation, path, result } => {
                if generation == self.selection_generation && path == self.tree.selected {
                    self.git.finish(path, result);
                }
            }
            TaskResult::SessionsLoaded { generation, result } => {
                self.sessions.finish_refresh(generation, result);
            }
            TaskResult::SessionStartFinished { path, result } => {
                if result.is_err() {
                    self.sessions.restart_refresh(tx);
                }
                self.finish_session_start(path, result)
            }
            TaskResult::SessionRestored { path, result } => {
                self.status = self.sessions.finish_restore(path, result, tx);
            }
            TaskResult::JustRecipesLoaded { generation, path, result } => {
                let current = generation == self.selection_generation && path == self.tree.selected;
                self.recipes.finish(generation, path, result, current);
            }
            TaskResult::ProjectsCached { repositories } => {
                if let Some(repositories) = repositories {
                    self.tree.load_cached(repositories, &self.settings);
                    self.refresh_selection(tx.clone());
                }
                self.request_project_scan(tx);
            }
            TaskResult::ProjectsLoaded { generation, result } => {
                match self.tree.finish_scan(generation, result, &self.settings) {
                    Ok(true) => {
                        self.refresh_selection(tx);
                        self.status = "Projects refreshed".into();
                    }
                    Ok(false) => {}
                    Err(error) => self.status = format!("Project scan failed: {error}"),
                }
            }
        }
    }
}
