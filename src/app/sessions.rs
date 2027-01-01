use super::AppState;
use crate::action::{Action, AppEvent, TaskResult};
use crate::backend::sessions::{
    CreatedSession, PreparedSession, RestoredSession, Session, SessionBackend,
};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use tokio::sync::mpsc::Sender;

#[derive(Default)]
pub struct Sessions {
    pub items: Vec<Session>,
    pub work: HashMap<PathBuf, SessionWork>,
    pub open_window_pending: bool,
    pub(super) backend: SessionBackend,
    pub confirmation: Option<Confirmation>,
    pub(super) refresh_generation: u64,
    pub(super) refresh_pending: bool,
    pub tmux_warning: bool,
    // The front operation is in flight. All targets are captured at input time.
    pub(super) pending: VecDeque<PendingOperation>,
}

pub(super) struct PendingOperation {
    operation: Operation,
    selection: u64,
    status: String,
}

#[derive(Clone)]
enum Operation {
    PrepareHost,
    HostWindow(PathBuf),
    Switch { name: String, id: String, window: Option<String>, message: String },
    Stop { name: String, id: String },
    Start { path: PathBuf, editor: String, agent: String, switch: bool },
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
    fn queue_operation(&mut self, operation: Operation, tx: Sender<AppEvent>) {
        match &operation {
            Operation::Switch { name, .. } => self.status = format!("Switching to {name}"),
            Operation::HostWindow(_) => self.status = "Opening terminal window".into(),
            _ => {}
        }
        self.sessions.pending.push_back(PendingOperation {
            operation,
            selection: self.selection_generation,
            status: self.status.clone(),
        });
        if self.sessions.pending.len() == 1 {
            self.sessions.run_next(tx);
        }
    }

    pub(super) fn prepare_host(&mut self, tx: Sender<AppEvent>) {
        if self.sessions.tmux_warning {
            self.sessions.request_refresh(tx);
        } else {
            self.queue_operation(Operation::PrepareHost, tx);
        }
    }

    pub(super) fn finish_session_operation(
        &mut self,
        generation: u64,
        result: Result<Option<String>, String>,
        sessions: Option<Vec<Session>>,
        tx: Sender<AppEvent>,
    ) {
        if generation != self.sessions.refresh_generation {
            return;
        }
        let Some(pending) = self.sessions.pending.pop_front() else { return };
        if let Operation::Start { path, .. } = &pending.operation {
            self.sessions.work.remove(path);
        }
        if let Some(items) = sessions {
            self.sessions.items = items;
        }
        // A newer command, prompt or selection owns the status line.
        if self.sessions.pending.is_empty() && self.status == pending.status {
            if pending.selection == self.selection_generation
                || matches!(pending.operation, Operation::PrepareHost)
            {
                if let Some(message) = result.unwrap_or_else(Some) {
                    self.status = message;
                }
            } else {
                self.status.clear();
            }
        }
        self.sessions.run_next(tx);
    }

    pub fn selected_project_session(&self) -> Option<ProjectSession<'_>> {
        let project = self.tree.selected_project()?;
        Some(self.sessions.for_project(&project.path))
    }

    fn selected_session(&self) -> Option<&Session> {
        self.selected_project_session()?.session
    }

    pub(super) fn begin_window_shortcut(&mut self) {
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
    }

    pub(super) fn activate_window(&mut self, index: usize, tx: Sender<AppEvent>) {
        let Some(session) = self.selected_session() else {
            self.status = "No running session for this project".into();
            return;
        };
        let Some(window) = session.windows.iter().find(|window| window.index == index) else {
            self.status = format!("No window {index} in {}", session.name);
            return;
        };
        self.queue_operation(
            Operation::Switch {
                name: session.name.clone(),
                id: session.id.clone(),
                window: Some(window.id.clone()),
                message: format!("Switched to {}:{index} ({})", session.name, window.name),
            },
            tx,
        );
    }

    pub(super) fn open_host_window(&mut self, tx: Sender<AppEvent>) {
        let Some(project) = self.tree.selected_project() else {
            self.status = "Select a project to open a terminal window".into();
            return;
        };
        self.queue_operation(Operation::HostWindow(project.path.clone()), tx);
    }

    /// Opens a project or starts or restores its session in the background.
    pub(super) fn begin_session(&mut self, tx: Sender<AppEvent>, switch: bool) {
        let Some(ProjectSession { name, session: running, work }) = self.selected_project_session()
        else {
            return;
        };
        if work.is_some() {
            return;
        }
        if switch && let Some(session) = running {
            self.queue_operation(
                Operation::Switch {
                    message: format!("Switched to {name}"),
                    name,
                    id: session.id.clone(),
                    window: None,
                },
                tx,
            );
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
        let editor = self.settings.editor_for(&path).to_owned();
        let agent = self.settings.agent_for(&path).to_owned();
        self.queue_operation(Operation::Start { path, editor, agent, switch }, tx);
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

    pub(super) fn handle_confirmation_action(&mut self, action: Action, tx: Sender<AppEvent>) {
        match action {
            Action::Confirm => {
                if let Some(Confirmation::StopSession { name, id, .. }) =
                    self.sessions.confirmation.take()
                {
                    self.status = format!("Stopping {name}");
                    self.queue_operation(Operation::Stop { name, id }, tx);
                }
            }
            Action::Cancel | Action::Quit => {
                self.sessions.confirmation = None;
                self.status.clear();
            }
            _ => {}
        }
    }
}

impl Operation {
    fn execute(self, backend: &SessionBackend) -> Result<Option<String>, String> {
        match self {
            Self::PrepareHost => backend.prepare_host_session().map(|()| None),
            Self::HostWindow(path) => {
                let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
                backend
                    .open_host_window(&path)
                    .map(|()| Some(format!("Opened {name} in Canopy's session")))
            }
            Self::Switch { name, id, window, message } => {
                backend.switch_to(&name, &id, window.as_deref()).map(|()| Some(message))
            }
            Self::Stop { name, id } => {
                backend.stop(&name, &id).map(|()| Some(format!("Stopped {name}")))
            }
            Self::Start { path, editor, agent, switch } => {
                let prepared = if switch {
                    backend.create(&path, &editor, &agent).map(PreparedSession::Created)
                } else {
                    backend.start_or_restore(&path, &editor, &agent)
                }
                .map_err(|error| error.to_string())?;
                return match prepared {
                    PreparedSession::Created(created) => {
                        finish_created(backend, created, switch).map(Some)
                    }
                    PreparedSession::Restored(result) => Ok(Some(restore_status(result))),
                };
            }
        }
        .map_err(|error| error.to_string())
    }
}

/// Resolve the newly created session before switching, even after partial window failures.
pub(super) fn finish_created(
    backend: &SessionBackend,
    created: CreatedSession,
    switch: bool,
) -> Result<String, String> {
    let CreatedSession { name, mut errors } = created;
    let result = backend.list().map_err(|error| error.to_string()).and_then(|sessions| {
        let session = sessions
            .iter()
            .find(|session| session.name == name)
            .ok_or_else(|| format!("{name} failed to open a session"))?;
        if switch {
            backend.switch_to(&name, &session.id, None).map_err(|error| error.to_string())?;
        }
        Ok(())
    });
    if let Err(error) = result {
        errors.push(error);
    }
    if !errors.is_empty() {
        Err(errors.join("; "))
    } else if switch {
        Ok(format!("Switched to {name}"))
    } else {
        Ok(format!("Started {name}"))
    }
}

fn restore_status(result: RestoredSession) -> String {
    if !result.errors.is_empty() {
        format!("Restore incomplete for {}. {}", result.name, result.errors.join(". "))
    } else if result.changed {
        format!("Restored windows for {}", result.name)
    } else {
        format!("{} already has the default window layout", result.name)
    }
}

pub(crate) struct ProjectSession<'a> {
    pub name: String,
    pub session: Option<&'a Session>,
    pub work: Option<SessionWork>,
}

impl Sessions {
    pub fn for_project(&self, path: &Path) -> ProjectSession<'_> {
        let name = Session::name_for_path(path);
        let session = self.items.iter().find(|s| s.name == name);
        ProjectSession { name, session, work: self.work.get(path).copied() }
    }

    pub fn label(&self) -> &'static str {
        self.backend.multiplexer().label()
    }

    pub(super) fn detect() -> Self {
        match crate::backend::sessions::Multiplexer::detect() {
            Some(multiplexer) => {
                Self { backend: SessionBackend::for_multiplexer(multiplexer), ..Self::default() }
            }
            None => Self { tmux_warning: true, ..Self::default() },
        }
    }

    /// Serialize mutations and their refreshes. An older poll may still be in flight.
    fn run_next(&mut self, tx: Sender<AppEvent>) {
        let Some(pending) = self.pending.front() else { return };
        let operation = pending.operation.clone();
        self.refresh_generation += 1;
        self.refresh_pending = false;
        let generation = self.refresh_generation;
        let backend = self.backend.clone();
        tokio::spawn(async move {
            let (result, sessions) = tokio::task::spawn_blocking(move || {
                let refresh = !matches!(operation, Operation::HostWindow(_));
                let result = operation.execute(&backend);
                if !refresh {
                    return (result, None);
                }
                match backend.list() {
                    Ok(items) => (result, Some(items)),
                    Err(error) => (result.and(Err(error.to_string())), None),
                }
            })
            .await
            .unwrap_or_else(|error| (Err(error.to_string()), None));
            let _ = tx
                .send(AppEvent::Background(TaskResult::SessionOperationFinished {
                    generation,
                    result,
                    sessions,
                }))
                .await;
        });
    }

    pub(super) fn finish_refresh(&mut self, generation: u64, result: Result<Vec<Session>, String>) {
        if generation == self.refresh_generation && self.pending.is_empty() {
            self.refresh_pending = false;
            if let Ok(sessions) = result
                && sessions != self.items
            {
                self.items = sessions;
            }
        }
    }

    /// Refreshes multiplexer sessions without blocking the application event loop.
    pub(super) fn request_refresh(&mut self, tx: Sender<AppEvent>) {
        if self.refresh_pending || !self.pending.is_empty() {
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
            let _ = tx
                .send(AppEvent::Background(TaskResult::SessionsLoaded { generation, result }))
                .await;
        });
    }
}
