use crate::action::AppEvent;
#[cfg(test)]
use crate::backend::Repository;
#[cfg(test)]
use crate::backend::sessions::SessionBackend;
use crate::config::Settings;
use commands::Commands;
pub(crate) use git::GitState;
use recipes::Recipes;
use search::FuzzySearch;
pub(crate) use sessions::{ProjectSession, Sessions};
use std::path::PathBuf;
use tokio::sync::mpsc::Sender;
pub(crate) use tree::ProjectTree;
pub(crate) use version::Version;

mod background;
mod commands;
mod events;
mod git;
mod recipes;
mod search;
mod sessions;
#[cfg(test)]
mod tests;
mod tree;
mod version;

pub(crate) use commands::CommandPopup;
pub(crate) use recipes::RecipePrompt;
pub use search::ActiveSessions;
pub(crate) use search::{ActiveSessionProject, FuzzyResult};
pub use sessions::{Confirmation, SessionWork};

pub struct AppState {
    pub tree: ProjectTree,
    pub sessions: Sessions,
    pub commands: Commands,
    pub git: GitState,
    pub recipes: Recipes,
    selection_generation: u64,
    pub settings: Settings,
    pub version: Version,
    user_home: PathBuf,
    pub error_popup: Option<String>,
    pub status: String,
    pub fuzzy: Option<FuzzySearch>,
    pub active_sessions: Option<ActiveSessions>,
}

impl AppState {
    /// Start discovery under root while keeping caches relative to the user's home.
    pub fn new(
        root: PathBuf,
        user_home: PathBuf,
        settings: Settings,
        settings_error: Option<String>,
    ) -> Self {
        let tree = ProjectTree::new(root, None, &settings);
        let sessions = Sessions::detect();
        Self::from_parts(tree, user_home, sessions, settings, settings_error)
    }

    #[cfg(test)]
    pub(crate) fn with_repositories(
        home: PathBuf,
        repositories: Vec<Repository>,
        backend: SessionBackend,
        settings: Settings,
        settings_error: Option<String>,
    ) -> Self {
        let tree = ProjectTree::new(home.clone(), Some(repositories), &settings);
        Self::from_parts(
            tree,
            home,
            Sessions { backend, ..Default::default() },
            settings,
            settings_error,
        )
    }

    fn from_parts(
        tree: ProjectTree,
        user_home: PathBuf,
        sessions: Sessions,
        settings: Settings,
        settings_error: Option<String>,
    ) -> Self {
        Self {
            tree,
            sessions,
            user_home,
            settings,
            commands: Commands::default(),
            git: GitState::default(),
            recipes: Recipes::default(),
            selection_generation: 0,
            version: Version::default(),
            error_popup: settings_error,
            status: String::new(),
            fuzzy: None,
            active_sessions: None,
        }
    }

    /// Invalidate both pending loads immediately, even during key repeat.
    fn preview_selection(&mut self) {
        self.selection_generation += 1;
        self.recipes.listing = None;
        self.git.preview(self.tree.selected_project());
    }

    fn refresh_selection(&mut self, tx: Sender<AppEvent>) {
        self.preview_selection();
        let Some(project) = self.tree.selected_project() else {
            return;
        };
        recipes::request_listing(project.path.clone(), self.selection_generation, tx.clone());
        git::request_status(project.path.clone(), self.selection_generation, tx);
    }
}
