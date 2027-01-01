use super::AppState;
use super::SessionWork;
use crate::action::AppEvent;
use crate::config::DisplayMode;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::PathBuf;
use tokio::sync::mpsc::Sender;

/// fzf-style project search state.
#[derive(Default)]
pub struct FuzzySearch {
    pub query: String,
    pub selected: usize,
}

/// Popup that lists projects with a running tmux session.
pub struct ActiveSessions {
    pub selected: usize,
}

/// A project whose tmux session is currently running.
pub struct ActiveSessionProject {
    pub path: PathBuf,
    pub display: String,
    pub attached_clients: usize,
    pub window_count: usize,
    pub work: Option<SessionWork>,
}

pub struct FuzzyResult {
    pub path: PathBuf,
    pub display: String,
    pub positions: Vec<usize>,
}

impl AppState {
    /// Ranks projects (by path relative to Home) against the current query.
    pub fn fuzzy_results(&self) -> Vec<FuzzyResult> {
        let Some(search) = &self.fuzzy else { return Vec::new() };
        let mut results: Vec<(i64, FuzzyResult)> = self
            .tree
            .repositories
            .iter()
            .flat_map(|repo| &repo.projects)
            .filter(|project| {
                self.tree.show_hidden
                    || !project
                        .path
                        .ancestors()
                        .take_while(|a| a.starts_with(&self.tree.home) && *a != self.tree.home)
                        .any(|a| self.settings.display_for(a) == DisplayMode::Hidden)
            })
            .filter_map(|project| {
                let display = project
                    .path
                    .strip_prefix(&self.tree.home)
                    .unwrap_or(&project.path)
                    .display()
                    .to_string();
                let found = crate::fuzzy::fuzzy_match(&search.query, &display)?;
                Some((
                    found.score,
                    FuzzyResult { path: project.path.clone(), display, positions: found.positions },
                ))
            })
            .collect();
        results.sort_by(|(a, left), (b, right)| {
            b.cmp(a)
                .then(left.display.len().cmp(&right.display.len()))
                .then(left.display.cmp(&right.display))
        });
        results.into_iter().map(|(_, result)| result).collect()
    }

    /// Projects that currently have a tmux session, including hidden ones.
    pub fn active_session_projects(&self) -> Vec<ActiveSessionProject> {
        let mut projects: Vec<_> = self
            .tree
            .repositories
            .iter()
            .flat_map(|repository| &repository.projects)
            .filter_map(|project| {
                let target = self.sessions.for_project(&project.path);
                let session = target.session?;
                let display = project
                    .path
                    .strip_prefix(&self.tree.home)
                    .unwrap_or(&project.path)
                    .display()
                    .to_string();
                Some(ActiveSessionProject {
                    path: project.path.clone(),
                    display,
                    attached_clients: session.attached_clients,
                    window_count: session.windows.len(),
                    work: target.work,
                })
            })
            .collect();
        projects.sort_by(|left, right| left.display.cmp(&right.display));
        projects
    }

    pub(super) fn open_active_sessions(&mut self) {
        let selected = self
            .active_session_projects()
            .iter()
            .position(|project| project.path == self.tree.selected)
            .unwrap_or(0);
        self.active_sessions = Some(ActiveSessions { selected });
    }

    pub(super) fn handle_active_sessions_key(&mut self, key: KeyEvent, tx: Sender<AppEvent>) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if key.code == KeyCode::Esc
            || key.code == KeyCode::Char('q')
            || (ctrl && matches!(key.code, KeyCode::Char('c' | 'g')))
        {
            self.active_sessions = None;
            return;
        }
        let count = self.active_session_projects().len();
        let Some(popup) = self.active_sessions.as_mut() else { return };
        if count == 0 {
            return;
        }
        popup.selected = popup.selected.min(count - 1);
        match key.code {
            KeyCode::Up | KeyCode::BackTab => popup.selected = popup.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Tab => {
                popup.selected = (popup.selected + 1).min(count - 1);
            }
            KeyCode::Enter => {}
            _ => return,
        }
        if key.code != KeyCode::Enter {
            return;
        }
        let index = self.active_sessions.as_ref().map(|popup| popup.selected).unwrap_or(0);
        let path =
            self.active_session_projects().into_iter().nth(index).map(|project| project.path);
        if path.as_ref().is_some_and(|path| self.sessions.work.contains_key(path)) {
            return;
        }
        self.active_sessions = None;
        if let Some(path) = path {
            let concealed = path
                .ancestors()
                .take_while(|ancestor| {
                    ancestor.starts_with(&self.tree.home) && *ancestor != self.tree.home
                })
                .any(|ancestor| self.settings.display_for(ancestor) == DisplayMode::Hidden);
            if concealed {
                self.tree.show_hidden = true;
            }
            self.select_path(path, tx.clone());
            self.begin_session(tx, true);
        }
    }

    pub(super) fn handle_fuzzy_key(&mut self, key: KeyEvent, tx: Sender<AppEvent>) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let count = self.fuzzy_results().len();
        let Some(search) = self.fuzzy.as_mut() else { return };
        match key.code {
            KeyCode::Esc => self.fuzzy = None,
            KeyCode::Char('c' | 'g') if ctrl => self.fuzzy = None,
            KeyCode::Enter => {
                let index = search.selected;
                let target = self.fuzzy_results().into_iter().nth(index);
                self.fuzzy = None;
                if let Some(target) = target {
                    self.select_path(target.path, tx);
                }
            }
            KeyCode::Up | KeyCode::BackTab => search.selected = search.selected.saturating_sub(1),
            KeyCode::Char('p' | 'k') if ctrl => search.selected = search.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Tab => {
                search.selected = (search.selected + 1).min(count.saturating_sub(1));
            }
            KeyCode::Char('n' | 'j') if ctrl => {
                search.selected = (search.selected + 1).min(count.saturating_sub(1));
            }
            KeyCode::Char('u') if ctrl => {
                search.query.clear();
                search.selected = 0;
            }
            KeyCode::Char('w') if ctrl => {
                let trimmed = search.query.trim_end().len();
                let start = search.query[..trimmed].rfind(' ').map_or(0, |i| i + 1);
                search.query.truncate(start);
                search.selected = 0;
            }
            KeyCode::Backspace => {
                search.query.pop();
                search.selected = 0;
            }
            KeyCode::Char(character)
                if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                search.query.push(character);
                search.selected = 0;
            }
            _ => {}
        }
    }

    /// Selects a project, expanding its ancestors so it is visible in the tree.
    fn select_path(&mut self, path: PathBuf, tx: Sender<AppEvent>) {
        for ancestor in path.ancestors().skip(1).take_while(|a| a.starts_with(&self.tree.home)) {
            self.tree.expanded.insert(ancestor.to_path_buf());
        }
        self.tree.selected = path;
        self.refresh_selection(tx);
    }
}
