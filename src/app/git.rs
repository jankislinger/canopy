use crate::action::{AppEvent, TaskResult};
use crate::backend::Project;
use crate::backend::git::GitStatus;
use std::collections::HashMap;
use std::path::PathBuf;
use tokio::sync::mpsc::Sender;

#[derive(Default)]
pub struct GitState {
    pub status: Option<GitStatus>,
    cache: HashMap<PathBuf, GitStatus>,
    pub loading: bool,
}

impl GitState {
    /// Use cached status while the selection is changing.
    pub(super) fn preview(&mut self, project: Option<&Project>) {
        let Some(project) = project else {
            self.status = None;
            self.loading = false;
            return;
        };
        let cached = self.cache.get(&project.path).cloned();
        self.loading = cached.is_none();
        self.status = cached;
    }

    pub(super) fn finish(&mut self, path: PathBuf, result: Result<GitStatus, String>) {
        self.loading = false;
        if let Ok(status) = result {
            self.cache.insert(path, status.clone());
            self.status = Some(status);
        }
    }
}

pub(super) fn request_status(path: PathBuf, generation: u64, tx: Sender<AppEvent>) {
    let load_path = path.clone();
    tokio::spawn(async move {
        let result = tokio::task::spawn_blocking(move || GitStatus::load(&load_path))
            .await
            .map_err(|error| error.to_string())
            .and_then(|result| result);
        let _ = tx
            .send(AppEvent::Background(TaskResult::GitStatusLoaded { generation, path, result }))
            .await;
    });
}
