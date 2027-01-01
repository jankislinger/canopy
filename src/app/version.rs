use super::AppState;
use crate::action::{AppEvent, CommandTask, TaskResult};
use crate::backend::update::{self, BuildInfo, UpdateInfo};
use std::path::Path;
use tokio::sync::mpsc::Sender;

#[derive(Default)]
pub struct Version {
    pub build: BuildInfo,
    pub update: Option<UpdateInfo>,
    /// The new version is installed but this process is still the old binary.
    pub upgraded: bool,
}

impl Version {
    pub(super) fn request_update(&self, home: &Path, tx: Sender<AppEvent>) {
        if self.build.sha.is_empty() {
            return;
        }
        let home = home.to_owned();
        let build = self.build.clone();
        tokio::spawn(async move {
            let update = tokio::task::spawn_blocking(move || update::check(&home, &build))
                .await
                .unwrap_or_default();
            let _ = tx.send(AppEvent::Background(TaskResult::UpdateChecked { update })).await;
        });
    }

    pub(super) fn mark_upgraded(&mut self, output: &mut String) {
        output.push_str(
            "\nThe new version is installed, but this Canopy is still the old one.\n\
                         Close this popup (Esc), quit Canopy (q), and start it again to use it.\n",
        );
        self.update = None;
        self.upgraded = true;
    }
}

impl AppState {
    /// Reinstalls the latest master. Dev builds only show the hint, since installing would
    /// replace the central binary.
    pub(super) fn upgrade(&mut self, tx: Sender<AppEvent>) {
        if self.version.update.is_none() || self.version.build.dev {
            return;
        }
        use crate::backend::update::{BRANCH, REPOSITORY_URL};
        let command = ["cargo", "install", "--locked", "--git", REPOSITORY_URL, "--branch", BRANCH];
        let commands = vec![command.iter().map(|arg| (*arg).to_owned()).collect()];
        self.commands.start(self.tree.home.clone(), CommandTask::Upgrade, commands, tx);
    }
}
