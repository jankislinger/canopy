use super::AppState;
use crate::action::{AppEvent, TaskResult};
use crate::backend::{Project, ProjectKind, Repository};
use crate::config::{DisplayMode, Settings};
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use tokio::sync::mpsc::Sender;

pub struct ProjectTree {
    pub repositories: Vec<Repository>,
    pub home: PathBuf,
    pub selected: PathBuf,
    pub expanded: HashSet<PathBuf>,
    pub show_hidden: bool,
    pub(super) scan_generation: u64,
    pub initializing: bool,
    pub(super) scan_pending: bool,
}

pub struct Row {
    pub path: PathBuf,
    pub depth: usize,
    pub kinds: Option<Vec<ProjectKind>>,
    pub hidden: bool,
}

impl ProjectTree {
    pub(super) fn new(
        home: PathBuf,
        repositories: Option<Vec<Repository>>,
        settings: &Settings,
    ) -> Self {
        let mut tree = Self {
            selected: home.clone(),
            home,
            initializing: repositories.is_none(),
            repositories: repositories.unwrap_or_default(),
            expanded: HashSet::new(),
            show_hidden: false,
            scan_generation: 0,
            scan_pending: false,
        };
        tree.reset_view(settings);
        tree
    }

    fn reset_view(&mut self, settings: &Settings) {
        self.expanded = self.initially_expanded_directories(settings);
        self.selected = self
            .visible_rows(settings)
            .first()
            .map(|row| row.path.clone())
            .unwrap_or_else(|| self.home.clone());
    }

    pub(super) fn load_cached(&mut self, repositories: Vec<Repository>, settings: &Settings) {
        self.repositories = repositories;
        self.reset_view(settings);
        self.initializing = false;
    }

    /// Returns false for a stale scan, leaving the active scan untouched.
    pub(super) fn finish_scan(
        &mut self,
        generation: u64,
        result: Result<Vec<Repository>, String>,
        settings: &Settings,
    ) -> Result<bool, String> {
        if generation != self.scan_generation {
            return Ok(false);
        }
        self.scan_pending = false;
        let initial = std::mem::take(&mut self.initializing);
        self.replace_repositories(result?, initial, settings);
        Ok(true)
    }

    fn replace_repositories(
        &mut self,
        repositories: Vec<Repository>,
        initial: bool,
        settings: &Settings,
    ) {
        self.repositories = repositories;
        if initial {
            self.expanded = self.initially_expanded_directories(settings);
        } else {
            let available = self.tree_directories();
            self.expanded.retain(|path| available.contains(path));
        }
        self.expanded.insert(self.home.clone());
        let visible = self.visible_rows(settings);
        if !visible.iter().any(|row| row.path == self.selected) {
            self.selected =
                visible.first().map(|row| row.path.clone()).unwrap_or_else(|| self.home.clone());
        }
    }

    /// Reports whether the selected directory contains a discovered project below it.
    pub(super) fn selected_has_children(&self) -> bool {
        self.expansion(&self.selected).is_some()
    }

    pub fn project_count(&self) -> usize {
        self.repositories.iter().map(|repo| repo.projects.len()).sum()
    }

    pub fn expansion(&self, path: &Path) -> Option<bool> {
        self.repositories
            .iter()
            .flat_map(|r| &r.projects)
            .any(|p| p.path != path && p.path.starts_with(path))
            .then(|| self.expanded.contains(path))
    }

    /// Moves selection through the currently visible tree rows.
    pub(super) fn move_selection(&mut self, delta: i32, settings: &Settings) {
        let rows = self.visible_rows(settings);
        if let Some(index) = rows.iter().position(|row| row.path == self.selected) {
            let next = (index as i32 + delta).clamp(0, rows.len() as i32 - 1) as usize;
            self.selected = rows[next].path.clone();
        }
    }

    /// Produces the currently visible rows of the project tree.
    pub fn visible_rows(&self, settings: &Settings) -> Vec<Row> {
        let home = self.home.as_path();
        let set: BTreeSet<_> = self.tree_directories().into_iter().collect();
        set.into_iter()
            .filter_map(|p| {
                if p == home {
                    return None;
                }
                let is_hidden = settings.display_for(&p) == DisplayMode::Hidden;
                let has_hidden_ancestor = p
                    .ancestors()
                    .take_while(|ancestor| *ancestor != home)
                    .any(|ancestor| settings.display_for(ancestor) == DisplayMode::Hidden);
                if !self.show_hidden && (is_hidden || has_hidden_ancestor) {
                    return None;
                }
                if p != home
                    && !p
                        .ancestors()
                        .skip(1)
                        .all(|a| !a.starts_with(home) || self.expanded.contains(a))
                {
                    return None;
                }
                let depth = p
                    .strip_prefix(home)
                    .map(|x| x.components().count())
                    .unwrap_or(1)
                    .saturating_sub(1);
                Some(Row {
                    path: p.clone(),
                    depth,
                    kinds: self.project_at(&p).map(|x| x.kinds().to_vec()),
                    hidden: is_hidden,
                })
            })
            .collect()
    }

    /// Finds the project metadata associated with a path.
    pub(super) fn project_at(&self, path: &Path) -> Option<&Project> {
        self.repositories
            .iter()
            .flat_map(|repo| &repo.projects)
            .find(|project| project.path == path)
    }

    pub(super) fn selected_project(&self) -> Option<&Project> {
        self.project_at(&self.selected)
    }

    /// Collects every directory needed to render the project tree.
    fn tree_directories(&self) -> HashSet<PathBuf> {
        let mut directories = HashSet::new();
        for project in self.repositories.iter().flat_map(|repo| &repo.projects) {
            for path in project.path.ancestors().take_while(|path| path.starts_with(&self.home)) {
                directories.insert(path.to_path_buf());
            }
        }
        directories
    }

    pub(super) fn initially_expanded_directories(&self, settings: &Settings) -> HashSet<PathBuf> {
        let mut expanded = self.tree_directories();
        for path in expanded.clone() {
            match settings.display_for(&path) {
                DisplayMode::Hidden | DisplayMode::Expanded => {
                    expanded.insert(path);
                }
                DisplayMode::Collapsed => {
                    expanded.remove(&path);
                }
            }
        }
        expanded
    }
}

impl AppState {
    /// Starts a background scan of the project tree.
    pub(super) fn request_project_scan(&mut self, tx: Sender<AppEvent>) {
        if self.tree.scan_pending {
            return;
        }
        self.tree.scan_pending = true;
        self.tree.scan_generation += 1;
        let generation = self.tree.scan_generation;
        let root = self.tree.home.clone();
        let user_home = self.user_home.clone();
        let skipped_dirs = self.settings.skipped_dirs.clone();
        tokio::spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                let repositories = Repository::discover(&root, &skipped_dirs)?;
                let _ =
                    crate::backend::cache::save(&user_home, &root, &skipped_dirs, &repositories);
                Ok::<_, color_eyre::Report>(repositories)
            })
            .await
            .map_err(|error| error.to_string())
            .and_then(|result| result.map_err(|error| error.to_string()));
            let _ = tx
                .send(AppEvent::Background(TaskResult::ProjectsLoaded { generation, result }))
                .await;
        });
        self.status = "Scanning projects...".into();
    }

    pub(super) fn toggle_hidden(&mut self, tx: Sender<AppEvent>) {
        self.tree.show_hidden = !self.tree.show_hidden;
        let visible = self.tree.visible_rows(&self.settings);
        if !visible.iter().any(|row| row.path == self.tree.selected) {
            let mut ancestor = self.tree.selected.parent();
            self.tree.selected = std::iter::from_fn(|| {
                let path = ancestor?;
                ancestor = path.parent();
                Some(path.to_path_buf())
            })
            .find(|path| visible.iter().any(|row| row.path == *path))
            .or_else(|| visible.first().map(|row| row.path.clone()))
            .unwrap_or_else(|| self.tree.home.clone());
            self.refresh_selection(tx);
        }
    }
}
