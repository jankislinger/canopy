use super::AppState;
use crate::action::Action;
use crate::backend::sessions::{
    CreatedSession, PreparedSession, RestoredSession, Session, SessionBackend,
};
use std::collections::HashMap;
use std::path::PathBuf;
use tokio::sync::mpsc::Sender;

#[derive(Default)]
pub struct Sessions {
    pub items: Vec<Session>,
    pub work: HashMap<PathBuf, SessionWork>,
    pub open_window_pending: bool,
    pub backend: SessionBackend,
    pub confirmation: Option<Confirmation>,
    pub(super) refresh_generation: u64,
    pub(super) refresh_pending: bool,
    pub tmux_warning: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Confirmation {
    StopSession { name: String, id: String, path: PathBuf },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionWork {
    Open,
    Start,
    Restore,
}

impl SessionWork {
    pub fn status(self) -> &'static str {
        match self {
            Self::Open | Self::Start => "starting",
            Self::Restore => "restoring",
        }
    }
}

impl AppState {
    fn refresh_sessions(&mut self) {
        self.sessions.refresh_generation += 1;
        self.sessions.refresh_pending = false;
        match self.sessions.backend.list() {
            Ok(sessions) if sessions != self.sessions.items => self.sessions.items = sessions,
            Ok(_) => {}
            Err(error) => self.status = error.to_string(),
        }
    }

    fn selected_session_name(&self) -> Option<String> {
        if self.tree.selected_project().is_some() {
            Some(Session::name_for_path(&self.tree.selected))
        } else {
            None
        }
    }

    pub fn selected_session(&self) -> Option<&Session> {
        let name = self.selected_session_name()?;
        self.sessions.items.iter().find(|session| session.name == name)
    }

    pub(super) fn handle_window_shortcut(&mut self, action: Action) -> Option<Action> {
        if self.sessions.open_window_pending {
            match action {
                Action::WindowDigit(index) => {
                    self.sessions.open_window_pending = false;
                    self.activate_window(index);
                    return None;
                }
                Action::Resize
                | Action::SessionsLoaded { .. }
                | Action::GitStatusLoaded { .. }
                | Action::JustRecipesLoaded { .. }
                | Action::ProjectsCached { .. }
                | Action::ProjectsLoaded { .. }
                | Action::UpdateChecked { .. }
                | Action::CommandOutput { .. }
                | Action::CommandFinished { .. }
                | Action::SessionStartFinished { .. }
                | Action::SessionRestored { .. } => {}
                _ => {
                    self.sessions.open_window_pending = false;
                    self.status.clear();
                }
            }
        }
        match action {
            Action::OpenWindowPrefix => {
                if let Some(work) = self.sessions.work.get(&self.tree.selected) {
                    self.status = format!("Session is still {}", work.status());
                } else if self.selected_session().is_some() {
                    self.sessions.open_window_pending = true;
                    let (label, range) = match self.sessions.backend.multiplexer() {
                        crate::backend::sessions::Multiplexer::Tmux => ("tmux", "0–9"),
                        crate::backend::sessions::Multiplexer::Rex => ("rex", "1–9"),
                    };
                    self.status = format!("Open window: press {label} index {range} (Esc cancels)");
                } else {
                    self.status = "No running session for this project; Enter creates one".into();
                }
                None
            }
            Action::WindowDigit(_) => None,
            action => Some(action),
        }
    }

    fn activate_window(&mut self, index: usize) {
        let Some(session) = self.selected_session() else {
            self.status = "No running session for this project".into();
            return;
        };
        let Some(window) = session.windows.iter().find(|window| window.index == index) else {
            self.status = format!("No window {index} in {}", session.name);
            return;
        };
        self.status =
            match self.sessions.backend.switch_to(&session.name, &session.id, Some(&window.id)) {
                Ok(()) => format!("Switched to {}:{index} ({})", session.name, window.name),
                Err(error) => error.to_string(),
            };
        self.refresh_sessions();
    }

    pub(super) fn open_host_window(&mut self) {
        let Some(project) = self.tree.selected_project() else {
            self.status = "Select a project to open a terminal window".into();
            return;
        };
        let path = project.path.clone();
        let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
        self.status = match self.sessions.backend.open_host_window(&path) {
            Ok(()) => format!("Opened {name} in Canopy's session"),
            Err(error) => error.to_string(),
        };
    }

    /// Opens a project or starts or restores its session in the background.
    pub(super) fn begin_session(&mut self, tx: Sender<Action>, switch: bool) {
        let Some(name) = self.selected_session_name() else {
            return;
        };
        if self.sessions.work.contains_key(&self.tree.selected) {
            return;
        }
        let running = self.sessions.items.iter().find(|session| session.name == name);
        if switch && let Some(session) = running {
            self.status = match self.sessions.backend.switch_to(&name, &session.id, None) {
                Ok(()) => format!("Switched to {name}"),
                Err(error) => error.to_string(),
            };
            self.refresh_sessions();
            return;
        }
        let running = running.is_some();
        let work = if switch {
            SessionWork::Open
        } else if running {
            SessionWork::Restore
        } else {
            SessionWork::Start
        };
        self.sessions.work.insert(self.tree.selected.clone(), work);
        self.status =
            if running { format!("Restoring {name}") } else { format!("Starting {name}") };
        let path = self.tree.selected.clone();
        let project_path = path.clone();
        let backend = self.sessions.backend.clone();
        let editor = self.settings.editor_for(&path).to_owned();
        let agent = self.settings.agent_for(&path).to_owned();
        tokio::spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                if switch {
                    backend.create(&project_path, &editor, &agent).map(PreparedSession::Created)
                } else {
                    backend.start_or_restore(&project_path, &editor, &agent)
                }
            })
            .await
            .map_err(|error| error.to_string())
            .and_then(|result| result.map_err(|error| error.to_string()));
            let action = match result {
                Ok(PreparedSession::Restored(result)) => Action::SessionRestored { path, result },
                Ok(PreparedSession::Created(created)) => {
                    Action::SessionStartFinished { path, result: Ok(created) }
                }
                Err(error) => Action::SessionStartFinished { path, result: Err(error) },
            };
            let _ = tx.send(action).await;
        });
    }

    pub(super) fn finish_session_start(
        &mut self,
        path: PathBuf,
        result: Result<CreatedSession, String>,
    ) {
        let switch = self.sessions.work.remove(&path) == Some(SessionWork::Open);
        let created = match result {
            Ok(created) => created,
            Err(error) => {
                self.status = error;
                return;
            }
        };
        self.refresh_sessions();
        let session = self.sessions.items.iter().find(|session| session.name == created.name);
        let session_exists = session.is_some();
        let switched = if switch && let Some(session) = session {
            let switched = self.sessions.backend.switch_to(&created.name, &session.id, None);
            self.refresh_sessions();
            Some(switched)
        } else {
            None
        };
        self.status = if !created.errors.is_empty() {
            let mut status = created.errors.join("; ");
            if let Some(Err(error)) = &switched {
                status.push_str("; ");
                status.push_str(&error.to_string());
            }
            status
        } else if let Some(Err(error)) = &switched {
            error.to_string()
        } else if switched.is_some() {
            format!("Switched to {}", created.name)
        } else if session_exists {
            format!("Started {}", created.name)
        } else {
            format!("{} failed to open a session", created.name)
        };
    }

    pub(super) fn request_stop_session(&mut self) {
        if self.sessions.work.contains_key(&self.tree.selected) {
            return;
        }
        if let Some(session) = self.selected_session() {
            self.sessions.confirmation = Some(Confirmation::StopSession {
                name: session.name.clone(),
                id: session.id.clone(),
                path: self.tree.selected.clone(),
            });
            self.status = "Stop session? y/n".into();
        }
    }

    pub(super) fn handle_confirmation_action(&mut self, action: Action, tx: Sender<Action>) {
        match action {
            Action::Confirm => {
                if let Some(Confirmation::StopSession { name, id, .. }) =
                    self.sessions.confirmation.take()
                {
                    self.stop_session(&name, &id);
                }
            }
            Action::Cancel | Action::Quit => {
                self.sessions.confirmation = None;
                self.status.clear();
            }
            action => {
                let _ = self.handle_background_action(action, tx);
            }
        }
    }

    fn stop_session(&mut self, name: &str, id: &str) {
        match self.sessions.backend.stop(name, id) {
            Ok(()) => {
                self.refresh_sessions();
                self.status = format!("Stopped {name}");
            }
            Err(error) => self.status = error.to_string(),
        }
    }
}

impl Sessions {
    pub(super) fn detect() -> Self {
        match crate::backend::sessions::Multiplexer::detect() {
            Some(multiplexer) => {
                Self { backend: SessionBackend::for_multiplexer(multiplexer), ..Self::default() }
            }
            None => Self { tmux_warning: true, ..Self::default() },
        }
    }

    pub(super) fn prepare_host(&self) -> Result<(), crate::backend::sessions::SessionError> {
        if self.tmux_warning {
            return Ok(());
        }
        self.backend.prepare_host_session()
    }

    pub(super) fn finish_refresh(&mut self, generation: u64, result: Result<Vec<Session>, String>) {
        if generation == self.refresh_generation {
            self.refresh_pending = false;
            if let Ok(sessions) = result
                && sessions != self.items
            {
                self.items = sessions;
            }
        }
    }

    pub(super) fn restart_refresh(&mut self, tx: Sender<Action>) {
        self.refresh_pending = false;
        self.request_refresh(tx);
    }

    pub(super) fn finish_restore(
        &mut self,
        path: PathBuf,
        result: RestoredSession,
        tx: Sender<Action>,
    ) -> String {
        self.work.remove(&path);
        self.restart_refresh(tx);
        if !result.errors.is_empty() {
            format!("Restore incomplete for {}. {}", result.name, result.errors.join(". "))
        } else if result.changed {
            format!("Restored windows for {}", result.name)
        } else {
            format!("{} already has the default window layout", result.name)
        }
    }

    /// Refreshes multiplexer sessions without blocking the application event loop.
    pub(super) fn request_refresh(&mut self, tx: Sender<Action>) {
        if self.refresh_pending {
            return;
        }
        self.refresh_generation += 1;
        self.refresh_pending = true;
        let generation = self.refresh_generation;
        let backend = self.backend.clone();
        tokio::spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                backend.list().map_err(|error| error.to_string())
            })
            .await
            .map_err(|error| error.to_string())
            .and_then(|result| result);
            let _ = tx.send(Action::SessionsLoaded { generation, result }).await;
        });
    }
}
