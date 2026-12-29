use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const WINDOW_LIST_FORMAT: &str = "#{session_name}\t#{window_index}\t#{window_id}\t#{window_active}\t#{window_panes}\t#{pane_current_command}\t#{window_name}\t#{pane_current_path}";
const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

/// Supported terminal multiplexers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Multiplexer {
    #[default]
    Tmux,
    Rex,
}

impl Multiplexer {
    /// Detects the active multiplexer from the current process environment.
    pub fn detect() -> Option<Self> {
        if std::env::var_os("TMUX").is_some() {
            Some(Self::Tmux)
        } else if std::env::var_os("REX_BLOCK").is_some() {
            Some(Self::Rex)
        } else {
            None
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Tmux => "tmux",
            Self::Rex => "rex",
        }
    }

    /// Resolves the multiplexer executable, preferring Superlogical Rex over
    /// unrelated `rex` binaries (such as Perl Rex in Homebrew) on `PATH`.
    pub fn resolve_executable(self) -> PathBuf {
        match self {
            Self::Tmux => PathBuf::from("tmux"),
            Self::Rex => resolve_rex_executable(),
        }
    }
}

fn resolve_rex_executable() -> PathBuf {
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join("rex");
            let text = candidate.to_string_lossy();
            if (text.contains("superlogical")
                || text.contains("Rex Server")
                || text.contains("Rex.app"))
                && candidate.is_file()
            {
                return candidate;
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let app_support = PathBuf::from(home).join(
            "Library/Application Support/com.superlogical.rex/RexServer/Versions/Current/Rex Server.app/Contents/MacOS/rex",
        );
        if app_support.is_file() {
            return app_support;
        }
    }
    let app_bundle =
        PathBuf::from("/Applications/Rex.app/Contents/Helpers/Rex Server.rex/Contents/MacOS/rex");
    if app_bundle.is_file() {
        return app_bundle;
    }
    PathBuf::from("rex")
}

/// A tmux session known to the local tmux server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub name: String,
    pub attached_clients: usize,
    pub working_directory: PathBuf,
    pub windows: Vec<Window>,
}

/// A window and its active pane in a project session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
    pub index: usize,
    pub id: String,
    pub name: String,
    pub active: bool,
    pub pane_count: usize,
    pub command: String,
    pub working_directory: PathBuf,
}

/// A project session after every window has been opened or has failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatedSession {
    pub name: String,
    /// One entry per window that failed, including timeouts.
    pub errors: Vec<String>,
}

#[derive(Debug)]
pub struct RestoredSession {
    pub name: String,
    pub changed: bool,
    pub errors: Vec<String>,
}

pub enum PreparedSession {
    Created(CreatedSession),
    Restored(RestoredSession),
}

/// Errors returned by the session backend.
#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("multiplexer is not available: {0}")]
    Unavailable(String),
    #[error("multiplexer command failed: {0}")]
    Command(String),
    #[error("cannot switch tmux sessions because the application is not running inside tmux")]
    OutsideTmux,
    #[error("cannot switch rex sessions because the application is not running inside rex")]
    OutsideRex,
    #[error("invalid session listing: {0}")]
    InvalidListing(String),
}

/// Provides operations against the local tmux or rex server.
#[derive(Clone, Debug)]
pub struct SessionBackend {
    multiplexer: Multiplexer,
    executable: PathBuf,
    command_timeout: Duration,
}

impl Default for SessionBackend {
    fn default() -> Self {
        Self::new("tmux")
    }
}

impl SessionBackend {
    /// Creates a tmux backend using the supplied executable.
    pub fn new(executable: impl Into<PathBuf>) -> Self {
        Self::new_with_multiplexer(Multiplexer::Tmux, executable)
    }

    /// Creates a backend for the given multiplexer using its resolved executable.
    pub fn for_multiplexer(multiplexer: Multiplexer) -> Self {
        Self::new_with_multiplexer(multiplexer, multiplexer.resolve_executable())
    }

    /// Creates a backend for the given multiplexer using the supplied executable.
    pub fn new_with_multiplexer(multiplexer: Multiplexer, executable: impl Into<PathBuf>) -> Self {
        Self {
            multiplexer,
            executable: executable.into(),
            command_timeout: DEFAULT_COMMAND_TIMEOUT,
        }
    }

    /// Returns the multiplexer targeted by this backend.
    pub fn multiplexer(&self) -> Multiplexer {
        self.multiplexer
    }

    /// Overrides how long each tmux command may run before it fails.
    #[cfg(test)]
    pub fn with_command_timeout(mut self, timeout: Duration) -> Self {
        self.command_timeout = timeout;
        self
    }

    /// Lists sessions currently known to the multiplexer server.
    pub fn list(&self) -> Result<Vec<Session>, SessionError> {
        match self.multiplexer {
            Multiplexer::Tmux => self.tmux_list(),
            Multiplexer::Rex => self.rex_list(),
        }
    }

    fn tmux_list(&self) -> Result<Vec<Session>, SessionError> {
        let output = self.list_sessions("#{session_name}\t#{session_attached}\t#{session_path}")?;
        let mut sessions = Session::parse_listing(&output)?;
        if !sessions.is_empty() {
            let windows = self.command(["list-windows", "-a", "-F", WINDOW_LIST_FORMAT])?;
            for line in windows.lines().filter(|line| !line.trim().is_empty()) {
                let (name, window) = Window::parse_line(line)?;
                if let Some(session) = sessions.iter_mut().find(|session| session.name == name) {
                    session.windows.push(window);
                }
            }
            for session in &mut sessions {
                session.windows.sort_by_key(|window| window.index);
            }
        }
        Ok(sessions)
    }

    /// Creates a detached project session rooted at `project_path`.
    ///
    /// The first two windows run the supplied editor and agent commands,
    /// followed by a shell window and a `git` window running `lazygit`. A failed
    /// or timed-out window is recorded and the remaining windows are still opened.
    /// The session is ready only after every window has been attempted.
    pub fn create(
        &self,
        project_path: &Path,
        editor_command: &str,
        agent_command: &str,
    ) -> Result<CreatedSession, SessionError> {
        match self.multiplexer {
            Multiplexer::Tmux => self.tmux_create(project_path, editor_command, agent_command),
            Multiplexer::Rex => self.rex_create(project_path, editor_command, agent_command),
        }
    }

    fn tmux_create(
        &self,
        project_path: &Path,
        editor_command: &str,
        agent_command: &str,
    ) -> Result<CreatedSession, SessionError> {
        let path = project_path.canonicalize().map_err(|error| {
            SessionError::Command(format!("cannot resolve {}: {error}", project_path.display()))
        })?;
        let name = Session::name_for_path(&path);
        let project = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
        let directory = path.display().to_string();
        let mut errors = Vec::new();
        let mut opened = false;
        for (index, (window, command)) in
            default_windows(editor_command, agent_command).into_iter().enumerate()
        {
            let mut args = if index == 0 {
                vec!["new-session".into(), "-d".into(), "-s".into(), name.clone()]
            } else {
                vec!["new-window".into(), "-t".into(), format!("={name}:")]
            };
            args.extend(window_args(window, &directory, command));
            match self.command_owned(args) {
                Ok(_) => opened = true,
                Err(error) => {
                    if index == 0 && failure_reason(&error).starts_with("duplicate session: ") {
                        return Err(error);
                    }
                    errors.push(format!(
                        "{project} failed to open window {window}: {}",
                        failure_reason(&error)
                    ));
                }
            }
        }
        // `new-window` activates the window it creates; start from the first one.
        if opened
            && let Err(error) =
                self.command_owned(vec!["select-window".into(), "-t".into(), format!("={name}:^")])
        {
            errors.push(format!("{project} failed to open window: {}", failure_reason(&error)));
        }
        Ok(CreatedSession { name, errors })
    }

    /// Starts a stopped project or repairs its running session without switching clients.
    pub fn start_or_restore(
        &self,
        project_path: &Path,
        editor_command: &str,
        agent_command: &str,
    ) -> Result<PreparedSession, SessionError> {
        match self.multiplexer {
            Multiplexer::Tmux => {
                self.tmux_start_or_restore(project_path, editor_command, agent_command)
            }
            Multiplexer::Rex => {
                self.rex_start_or_restore(project_path, editor_command, agent_command)
            }
        }
    }

    fn tmux_start_or_restore(
        &self,
        project_path: &Path,
        editor_command: &str,
        agent_command: &str,
    ) -> Result<PreparedSession, SessionError> {
        let path = project_path.canonicalize().map_err(|error| {
            SessionError::Command(format!("cannot resolve {}: {error}", project_path.display()))
        })?;
        let name = Session::name_for_path(&path);
        let sessions = self.list_sessions("#{session_id} #{session_name}")?;
        if let Some(id) = sessions.lines().find_map(|line| {
            let (id, session_name) = line.split_once(' ')?;
            (session_name == name).then_some(id)
        }) {
            let defaults = default_windows(editor_command, agent_command);
            Ok(PreparedSession::Restored(self.restore(&path, name, id, &defaults)?))
        } else {
            self.create(&path, editor_command, agent_command).map(PreparedSession::Created)
        }
    }

    fn list_sessions(&self, format: &str) -> Result<String, SessionError> {
        match self.command(["list-sessions", "-F", format]) {
            Err(SessionError::Command(message))
                if message.starts_with("no server running on ")
                    || (message.starts_with("error connecting to ")
                        && message.ends_with("(No such file or directory)")) =>
            {
                Ok(String::new())
            }
            result => result,
        }
    }

    fn restore(
        &self,
        project_path: &Path,
        name: String,
        session_id: &str,
        defaults: &[(&str, Option<&str>)],
    ) -> Result<RestoredSession, SessionError> {
        let base_index = self.command(["show-options", "-Av", "-t", session_id, "base-index"])?;
        let base_index = base_index
            .trim()
            .parse::<i32>()
            .ok()
            .filter(|index| *index >= 0)
            .ok_or_else(|| SessionError::InvalidListing(base_index.clone()))?
            as usize;
        let original = self.session_windows(session_id)?;
        let active_id = original.iter().find(|window| window.active).map(|window| &window.id);
        let mut layout = BTreeMap::new();
        let mut missing = Vec::new();
        for (offset, &(name, command)) in defaults.iter().enumerate() {
            let index = base_index + offset;
            if let Some(window) = original.iter().find(|window| window.name == name) {
                layout.insert(index, window);
            } else {
                missing.push((index, name, command));
            }
        }

        let default_ids: BTreeSet<_> = layout.values().map(|window| &window.id).collect();
        let first_custom = base_index + defaults.len();
        let mut next_custom = first_custom;
        for window in original.iter().filter(|window| !default_ids.contains(&window.id)) {
            let index = window.index.max(next_custom);
            layout.insert(index, window);
            next_custom = index + 1;
        }
        if layout.last_key_value().is_some_and(|(&index, _)| index > i32::MAX as usize)
            || missing.last().is_some_and(|(index, ..)| *index > i32::MAX as usize)
        {
            return Err(SessionError::Command(
                "restored window indices exceed tmux's range".into(),
            ));
        }

        let mut result = RestoredSession { name, changed: false, errors: Vec::new() };
        let mut expected: BTreeMap<_, _> = layout
            .iter()
            .map(|(&index, window)| {
                let default_name = (index < first_custom).then(|| window.name.clone());
                (index, (window.id.clone(), default_name))
            })
            .collect();
        match self.reorder_windows(session_id, &original, &layout) {
            Ok(changed) => {
                result.changed = changed;
                let directory = project_path.to_string_lossy();
                for (index, name, command) in missing {
                    let mut args = vec![
                        "new-window".into(),
                        "-d".into(),
                        "-P".into(),
                        "-F".into(),
                        "#{window_id}".into(),
                        "-t".into(),
                        format!("{session_id}:{index}"),
                    ];
                    args.extend(window_args(name, &directory, command));
                    match self.command_owned(args) {
                        Ok(id) if id.trim().starts_with('@') => {
                            expected.insert(index, (id.trim().to_owned(), Some(name.to_owned())));
                            result.changed = true;
                        }
                        Ok(_) => result.errors.push(format!("could not verify window {name}")),
                        Err(error) => result.errors.push(format!(
                            "failed to open window {name}: {}",
                            failure_reason(&error)
                        )),
                    }
                }
            }
            Err(error) => {
                result.errors.push(format!("could not reorder windows: {}", failure_reason(&error)))
            }
        }

        match self.session_windows(session_id) {
            Ok(windows) => {
                let layout_matches = windows.len() == expected.len()
                    && windows.iter().all(|window| {
                        expected.get(&window.index).is_some_and(|(id, name)| {
                            window.id == *id
                                && name.as_ref().is_none_or(|name| window.name == *name)
                        })
                    });
                if !layout_matches && result.errors.is_empty() {
                    result.errors.push("the window layout changed during restore".into());
                }
                if let Some(id) = active_id
                    && windows.iter().any(|window| &window.id == id && !window.active)
                    && let Err(error) =
                        self.command(["select-window", "-t", &format!("{session_id}:{id}")])
                {
                    result.errors.push(format!(
                        "could not restore the active window: {}",
                        failure_reason(&error)
                    ));
                }
            }
            Err(error) => result
                .errors
                .push(format!("could not verify restored windows: {}", failure_reason(&error))),
        }
        Ok(result)
    }

    fn session_windows(&self, session_id: &str) -> Result<Vec<Window>, SessionError> {
        let output = self.command(["list-windows", "-t", session_id, "-F", WINDOW_LIST_FORMAT])?;
        let mut windows = output
            .lines()
            .map(|line| Window::parse_line(line).map(|(_, window)| window))
            .collect::<Result<Vec<_>, _>>()?;
        windows.sort_by_key(|window| window.index);
        Ok(windows)
    }

    fn reorder_windows(
        &self,
        session_id: &str,
        original: &[Window],
        layout: &BTreeMap<usize, &Window>,
    ) -> Result<bool, SessionError> {
        let mut positions: BTreeMap<_, _> =
            original.iter().map(|window| (window.index, window.id.as_str())).collect();
        let mut changed = false;
        for (&target, window) in layout {
            let id = window.id.as_str();
            let source = positions
                .iter()
                .find_map(|(&index, &item)| (item == id).then_some(index))
                .expect("the layout is built from the original windows");
            if source == target {
                continue;
            }

            let source_target = format!("{session_id}:{id}");
            if let Some(other) = positions.get(&target).copied() {
                self.command([
                    "swap-window",
                    "-d",
                    "-s",
                    &source_target,
                    "-t",
                    &format!("{session_id}:{other}"),
                ])?;
                positions.insert(source, other);
            } else {
                self.command([
                    "move-window",
                    "-d",
                    "-s",
                    &source_target,
                    "-t",
                    &format!("{session_id}:{target}"),
                ])?;
                positions.remove(&source);
            }
            positions.insert(target, id);
            changed = true;
        }
        Ok(changed)
    }

    /// Switches to the exact session, preserving its active window and pane.
    pub fn switch_to(&self, session_name: &str) -> Result<(), SessionError> {
        match self.multiplexer {
            Multiplexer::Tmux => {
                if std::env::var_os("TMUX").is_none() {
                    return Err(SessionError::OutsideTmux);
                }
                self.command_owned(vec![
                    "switch-client".into(),
                    "-t".into(),
                    format!("={session_name}"),
                ])
                .map(|_| ())
            }
            Multiplexer::Rex => self.rex_switch_to(session_name, None),
        }
    }

    /// Opens and activates a terminal window in the session containing Canopy.
    pub fn open_host_window(&self, project_path: &Path) -> Result<(), SessionError> {
        let path = project_path.canonicalize().map_err(|error| {
            SessionError::Command(format!("cannot resolve {}: {error}", project_path.display()))
        })?;
        let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
        let directory = path.display().to_string();
        match self.multiplexer {
            Multiplexer::Tmux => {
                if std::env::var_os("TMUX").is_none() {
                    return Err(SessionError::OutsideTmux);
                }
                self.command_owned(vec![
                    "new-window".into(),
                    "-n".into(),
                    name,
                    "-c".into(),
                    directory,
                ])
                .map(|_| ())
            }
            Multiplexer::Rex => {
                if std::env::var_os("REX_BLOCK").is_none() {
                    return Err(SessionError::OutsideRex);
                }
                self.command_owned(vec![
                    "window".into(),
                    "new".into(),
                    name,
                    "-c".into(),
                    directory,
                ])
                .map(|_| ())
            }
        }
    }

    /// Switches the current client to a specific window in an exact session.
    pub fn switch_to_window(
        &self,
        session_name: &str,
        window_id: &str,
    ) -> Result<(), SessionError> {
        match self.multiplexer {
            Multiplexer::Tmux => {
                if std::env::var_os("TMUX").is_none() {
                    return Err(SessionError::OutsideTmux);
                }
                self.command_owned(vec![
                    "switch-client".into(),
                    "-t".into(),
                    format!("={session_name}:{window_id}"),
                ])
                .map(|_| ())
            }
            Multiplexer::Rex => self.rex_switch_to(session_name, Some(window_id)),
        }
    }

    /// Stops and removes a session.
    pub fn stop(&self, session_name: &str) -> Result<(), SessionError> {
        match self.multiplexer {
            Multiplexer::Tmux => self
                .command_owned(vec!["kill-session".into(), "-t".into(), session_name.into()])
                .map(|_| ()),
            Multiplexer::Rex => self.rex_stop(session_name),
        }
    }

    /// Names the current window `canopy` and, when the only session is the
    /// default unnamed one, renames that session to `main`.
    pub fn prepare_host_session(&self) -> Result<(), SessionError> {
        match self.multiplexer {
            Multiplexer::Tmux => {
                if std::env::var_os("TMUX").is_none() {
                    return Err(SessionError::OutsideTmux);
                }
                self.command(["rename-window", "canopy"])?;
                let sessions = self.list()?;
                if sessions.len() == 1 && sessions[0].name == "0" {
                    self.command(["rename-session", "-t", "=0", "main"])?;
                }
                Ok(())
            }
            Multiplexer::Rex => self.rex_prepare_host_session(),
        }
    }

    fn rex_list_sessions(&self) -> Result<Vec<RexSessionInfo>, SessionError> {
        let output = self.command(["session", "ls", "--json"])?;
        let parsed: RexSessionList = serde_json::from_str(&output)
            .map_err(|error| SessionError::InvalidListing(error.to_string()))?;
        Ok(parsed.sessions)
    }

    fn rex_attached_client_counts(&self) -> Result<HashMap<String, usize>, SessionError> {
        let output = self.command(["client", "ls", "--json"])?;
        let parsed: RexClientList = serde_json::from_str(&output)
            .map_err(|error| SessionError::InvalidListing(error.to_string()))?;
        let mut counts = HashMap::new();
        for client in parsed.clients {
            if client.info.and_then(|info| info.kind).as_deref() == Some("app") {
                for session_id in client.session_ids {
                    *counts.entry(session_id).or_insert(0) += 1;
                }
            }
        }
        Ok(counts)
    }

    fn rex_session_windows(&self, session_id: &str) -> Result<Vec<Window>, SessionError> {
        let output = self.command(["window", "ls", "-s", session_id, "--json"])?;
        let parsed: RexWindowList = serde_json::from_str(&output)
            .map_err(|error| SessionError::InvalidListing(error.to_string()))?;
        Ok(parsed
            .windows
            .into_iter()
            .enumerate()
            .map(|(index, window)| {
                let active = parsed.active_window_id.as_deref() == Some(window.window_id.as_str());
                let blocks: Vec<_> =
                    window.layers.into_iter().flat_map(|layer| layer.blocks).collect();
                let pane_count = blocks.len();
                let command = window
                    .focused_block_id
                    .as_deref()
                    .and_then(|focused| {
                        blocks.iter().find(|block| block.block_id == focused).map(|b| &b.label)
                    })
                    .or_else(|| blocks.first().map(|block| &block.label))
                    .cloned()
                    .unwrap_or_default();
                Window {
                    index: index + 1,
                    id: window.window_id,
                    name: window.label,
                    active,
                    pane_count,
                    command,
                    working_directory: PathBuf::new(),
                }
            })
            .collect())
    }

    fn rex_list(&self) -> Result<Vec<Session>, SessionError> {
        let raw_sessions = self.rex_list_sessions()?;
        let attached = if raw_sessions.is_empty() {
            HashMap::new()
        } else {
            self.rex_attached_client_counts().unwrap_or_default()
        };
        let mut sessions = Vec::with_capacity(raw_sessions.len());
        for raw in raw_sessions {
            let windows = self.rex_session_windows(&raw.session_id)?;
            sessions.push(Session {
                name: raw.label,
                attached_clients: attached.get(&raw.session_id).copied().unwrap_or(0),
                working_directory: PathBuf::new(),
                windows,
            });
        }
        Ok(sessions)
    }

    fn rex_session_id(&self, session_name: &str) -> Result<String, SessionError> {
        let sessions = self.rex_list_sessions()?;
        sessions
            .into_iter()
            .find(|session| session.label == session_name)
            .map(|session| session.session_id)
            .ok_or_else(|| SessionError::Command(format!("can't find session: {session_name}")))
    }

    /// Kills a Rex session and verifies it is gone, retrying transient failures.
    ///
    /// A single `session kill` can fail transiently (for example while the
    /// server is busy or restarting), which would leave the session running
    /// even though the user confirmed the stop. Retry a few times and only
    /// report success once the session no longer appears in the listing.
    fn rex_stop(&self, session_name: &str) -> Result<(), SessionError> {
        const ATTEMPTS: usize = 3;
        let mut last_error: Option<SessionError> = None;
        for attempt in 0..ATTEMPTS {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(250));
            }
            match self.rex_session_id(session_name) {
                Ok(session_id) => {
                    match self.command_owned(vec!["session".into(), "kill".into(), session_id]) {
                        Ok(_) => match self.rex_list_sessions() {
                            Ok(sessions) if !sessions.iter().any(|s| s.label == session_name) => {
                                return Ok(());
                            }
                            Ok(_) => {
                                last_error = Some(SessionError::Command(format!(
                                    "session {session_name} still exists after kill"
                                )));
                            }
                            Err(error) => last_error = Some(error),
                        },
                        Err(error) => last_error = Some(error),
                    }
                }
                // The session is already gone (for example a previous attempt
                // killed it but verification failed): treat that as stopped.
                Err(SessionError::Command(message))
                    if message.starts_with("can't find session: ") && attempt > 0 =>
                {
                    return Ok(());
                }
                Err(error) => return Err(error),
            }
        }
        Err(last_error.unwrap_or_else(|| {
            SessionError::Command(format!("could not stop session {session_name}"))
        }))
    }

    fn rex_create(
        &self,
        project_path: &Path,
        editor_command: &str,
        agent_command: &str,
    ) -> Result<CreatedSession, SessionError> {
        let path = project_path.canonicalize().map_err(|error| {
            SessionError::Command(format!("cannot resolve {}: {error}", project_path.display()))
        })?;
        let name = Session::name_for_path(&path);
        if self.rex_list_sessions()?.iter().any(|session| session.label == name) {
            return Err(SessionError::Command(format!("duplicate session: {name}")));
        }
        let project = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
        let directory = path.display().to_string();
        let mut errors = Vec::new();
        let mut session_id: Option<String> = None;

        for (index, (window, command)) in
            default_windows(editor_command, agent_command).into_iter().enumerate()
        {
            if index == 0 {
                let mut args = vec![
                    "session".into(),
                    "new".into(),
                    name.clone(),
                    "--window".into(),
                    window.into(),
                    "-c".into(),
                    directory.clone(),
                    "--json".into(),
                ];
                append_rex_command(&mut args, command);
                match self.command_owned(args) {
                    Ok(output) => {
                        let created: RexCreatedSession = serde_json::from_str(&output)
                            .map_err(|error| SessionError::InvalidListing(error.to_string()))?;
                        session_id = Some(created.session_id);
                    }
                    Err(error) => {
                        errors.push(format!(
                            "{project} failed to open window {window}: {}",
                            failure_reason(&error)
                        ));
                    }
                }
            } else if let Some(ref sid) = session_id {
                let mut args = vec![
                    "window".into(),
                    "new".into(),
                    "-s".into(),
                    sid.clone(),
                    window.into(),
                    "-c".into(),
                    directory.clone(),
                    "--focus=false".into(),
                ];
                append_rex_command(&mut args, command);
                if let Err(error) = self.command_owned(args) {
                    errors.push(format!(
                        "{project} failed to open window {window}: {}",
                        failure_reason(&error)
                    ));
                }
            } else {
                let mut args = vec![
                    "session".into(),
                    "new".into(),
                    name.clone(),
                    "--window".into(),
                    window.into(),
                    "-c".into(),
                    directory.clone(),
                    "--json".into(),
                ];
                append_rex_command(&mut args, command);
                match self.command_owned(args) {
                    Ok(output) => {
                        let created: RexCreatedSession = serde_json::from_str(&output)
                            .map_err(|error| SessionError::InvalidListing(error.to_string()))?;
                        session_id = Some(created.session_id);
                    }
                    Err(error) => {
                        errors.push(format!(
                            "{project} failed to open window {window}: {}",
                            failure_reason(&error)
                        ));
                    }
                }
            }
        }
        // Ensure the first window (editor) is active, matching tmux's `select-window -t =<name>:^`.
        if let Some(ref sid) = session_id
            && let Err(error) = self.command(["window", "focus", "-s", sid, "1"])
        {
            errors.push(format!("{project} failed to open window: {}", failure_reason(&error)));
        }
        Ok(CreatedSession { name, errors })
    }

    fn rex_start_or_restore(
        &self,
        project_path: &Path,
        editor_command: &str,
        agent_command: &str,
    ) -> Result<PreparedSession, SessionError> {
        let path = project_path.canonicalize().map_err(|error| {
            SessionError::Command(format!("cannot resolve {}: {error}", project_path.display()))
        })?;
        let name = Session::name_for_path(&path);
        let sessions = self.rex_list_sessions()?;
        if let Some(session) = sessions.into_iter().find(|session| session.label == name) {
            let defaults = default_windows(editor_command, agent_command);
            Ok(PreparedSession::Restored(self.rex_restore(
                &path,
                name,
                &session.session_id,
                &defaults,
            )?))
        } else {
            self.rex_create(&path, editor_command, agent_command).map(PreparedSession::Created)
        }
    }

    fn rex_restore(
        &self,
        project_path: &Path,
        name: String,
        session_id: &str,
        defaults: &[(&str, Option<&str>)],
    ) -> Result<RestoredSession, SessionError> {
        let original = self.rex_session_windows(session_id)?;
        let active_id =
            original.iter().find(|window| window.active).map(|window| window.id.clone());
        let mut result = RestoredSession { name, changed: false, errors: Vec::new() };
        let directory = project_path.to_string_lossy().into_owned();

        // Track the target IDs for positions 1..=defaults.len()
        let mut target_ids: Vec<(usize, String)> = Vec::new();
        for (offset, &(window_name, command)) in defaults.iter().enumerate() {
            let target_pos = offset + 1;
            if let Some(existing) = original.iter().find(|window| window.name == window_name) {
                target_ids.push((target_pos, existing.id.clone()));
            } else {
                let mut args = vec![
                    "window".into(),
                    "new".into(),
                    "-s".into(),
                    session_id.into(),
                    window_name.into(),
                    "-c".into(),
                    directory.clone(),
                    "--focus=false".into(),
                    "--json".into(),
                ];
                append_rex_command(&mut args, command);
                match self.command_owned(args) {
                    Ok(output) => match serde_json::from_str::<RexCreatedWindow>(&output) {
                        Ok(created) => {
                            target_ids.push((target_pos, created.window_id));
                            result.changed = true;
                        }
                        Err(_) => {
                            result.errors.push(format!("could not verify window {window_name}"));
                        }
                    },
                    Err(error) => {
                        result.errors.push(format!(
                            "failed to open window {window_name}: {}",
                            failure_reason(&error)
                        ));
                    }
                }
            }
        }

        // Reorder each default window into its target 1-based position.
        if let Ok(mut current) = self.rex_session_windows(session_id) {
            for (target_pos, window_id) in &target_ids {
                let current_pos = current
                    .iter()
                    .find(|window| &window.id == window_id)
                    .map(|window| window.index);
                if current_pos != Some(*target_pos) {
                    match self.command([
                        "window",
                        "move",
                        "-s",
                        session_id,
                        window_id,
                        "--index",
                        &target_pos.to_string(),
                    ]) {
                        Ok(_) => {
                            result.changed = true;
                            if let Ok(updated) = self.rex_session_windows(session_id) {
                                current = updated;
                            }
                        }
                        Err(error) => {
                            result.errors.push(format!(
                                "could not reorder windows: {}",
                                failure_reason(&error)
                            ));
                            break;
                        }
                    }
                }
            }
        }

        if let Some(id) = active_id
            && let Ok(windows) = self.rex_session_windows(session_id)
            && windows.iter().any(|window| window.id == id && !window.active)
            && let Err(error) = self.command(["window", "focus", "-s", session_id, &id])
        {
            result
                .errors
                .push(format!("could not restore the active window: {}", failure_reason(&error)));
        }

        Ok(result)
    }

    fn rex_switch_to(
        &self,
        session_name: &str,
        window_id: Option<&str>,
    ) -> Result<(), SessionError> {
        if std::env::var_os("REX_BLOCK").is_none() {
            return Err(SessionError::OutsideRex);
        }
        let session_id = self.rex_session_id(session_name)?;
        let mut args =
            vec!["do".into(), "session.select".into(), format!("session_id={session_id}")];
        if let Some(wid) = window_id {
            args.push(format!("window_id={wid}"));
        }
        self.command_owned(args).map(|_| ())
    }

    fn rex_prepare_host_session(&self) -> Result<(), SessionError> {
        if std::env::var_os("REX_BLOCK").is_none() {
            return Err(SessionError::OutsideRex);
        }
        self.command(["window", "rename", "canopy"])?;
        let sessions = self.rex_list_sessions()?;
        if sessions.len() == 1
            && (sessions[0].label.is_empty()
                || sessions[0].label == "0"
                || sessions[0].label.starts_with("Session "))
        {
            self.command(["session", "rename", &sessions[0].session_id, "main"])?;
        }
        Ok(())
    }

    fn command<'a, I>(&self, args: I) -> Result<String, SessionError>
    where
        I: IntoIterator<Item = &'a str>,
    {
        self.command_owned(args.into_iter().map(str::to_owned).collect())
    }
    fn command_owned(&self, args: Vec<String>) -> Result<String, SessionError> {
        let mut command = Command::new(&self.executable);
        command.args(&args).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child =
            command.spawn().map_err(|error| SessionError::Unavailable(error.to_string()))?;
        let started = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    let mut stdout = String::new();
                    let mut stderr = String::new();
                    if let Some(mut pipe) = child.stdout.take() {
                        let _ = pipe.read_to_string(&mut stdout);
                    }
                    if let Some(mut pipe) = child.stderr.take() {
                        let _ = pipe.read_to_string(&mut stderr);
                    }
                    if !status.success() {
                        let message = stderr.trim();
                        return Err(SessionError::Command(if message.is_empty() {
                            "command failed".into()
                        } else {
                            message.to_owned()
                        }));
                    }
                    return Ok(stdout);
                }
                Ok(None) if started.elapsed() >= self.command_timeout => {
                    kill_child(&child);
                    let _ = child.wait();
                    return Err(SessionError::Command("timed out".into()));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                Err(error) => return Err(SessionError::Unavailable(error.to_string())),
            }
        }
    }
}

fn default_windows<'a>(editor: &'a str, agent: &'a str) -> [(&'static str, Option<&'a str>); 4] {
    [("editor", Some(editor)), ("agent", Some(agent)), ("terminal", None), ("git", Some("lazygit"))]
}

fn window_args(name: &str, directory: &str, command: Option<&str>) -> Vec<String> {
    let mut args = vec!["-n".into(), name.into(), "-c".into(), directory.into()];
    args.extend(command.map(str::to_owned));
    args
}

fn append_rex_command(args: &mut Vec<String>, command: Option<&str>) {
    if let Some(command) = command {
        args.push("--".into());
        args.push("sh".into());
        args.push("-c".into());
        args.push(command.into());
    }
}

#[derive(Deserialize)]
struct RexSessionList {
    #[serde(default)]
    sessions: Vec<RexSessionInfo>,
}

#[derive(Deserialize)]
struct RexSessionInfo {
    session_id: String,
    #[serde(default)]
    label: String,
}

#[derive(Deserialize)]
struct RexCreatedSession {
    session_id: String,
}

#[derive(Deserialize)]
struct RexCreatedWindow {
    window_id: String,
}

#[derive(Deserialize)]
struct RexClientList {
    #[serde(default)]
    clients: Vec<RexClientInfo>,
}

#[derive(Deserialize)]
struct RexClientInfo {
    info: Option<RexClientDetails>,
    #[serde(default)]
    session_ids: Vec<String>,
}

#[derive(Deserialize)]
struct RexClientDetails {
    kind: Option<String>,
}

#[derive(Deserialize)]
struct RexWindowList {
    active_window_id: Option<String>,
    #[serde(default)]
    windows: Vec<RexWindowInfo>,
}

#[derive(Deserialize)]
struct RexWindowInfo {
    window_id: String,
    #[serde(default)]
    label: String,
    focused_block_id: Option<String>,
    #[serde(default)]
    layers: Vec<RexLayerInfo>,
}

#[derive(Deserialize)]
struct RexLayerInfo {
    #[serde(default)]
    blocks: Vec<RexBlockInfo>,
}

#[derive(Deserialize)]
struct RexBlockInfo {
    block_id: String,
    #[serde(default)]
    label: String,
}

fn failure_reason(error: &SessionError) -> String {
    match error {
        SessionError::Command(message) => message.clone(),
        other => other.to_string(),
    }
}

fn kill_child(child: &std::process::Child) {
    #[cfg(unix)]
    {
        let _ = unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
    }
    #[cfg(not(unix))]
    {
        let _ = child.kill();
    }
}

fn sanitize_name(name: &str) -> String {
    name.chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') {
                character
            } else {
                '-'
            }
        })
        .collect()
}

impl Session {
    /// Derives a readable tmux session name from a project path.
    ///
    /// A repository root is named after its directory. A project below a Git
    /// repository is named `repository/project`.
    pub fn name_for_path(path: &Path) -> String {
        let project_name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
        let mut current = Some(path);
        while let Some(directory) = current {
            if super::git::is_git_checkout(directory) {
                let repository_name =
                    directory.file_name().unwrap_or(directory.as_os_str()).to_string_lossy();
                return if directory == path {
                    sanitize_name(&repository_name)
                } else {
                    format!("{}/{}", sanitize_name(&repository_name), sanitize_name(&project_name))
                };
            }
            current = directory.parent();
        }
        sanitize_name(&project_name)
    }

    fn parse_listing(listing: &str) -> Result<Vec<Self>, SessionError> {
        listing
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                let mut fields = line.splitn(3, '\t');
                let name =
                    fields.next().ok_or_else(|| SessionError::InvalidListing(line.into()))?;
                let attached = fields
                    .next()
                    .and_then(|value| value.parse().ok())
                    .ok_or_else(|| SessionError::InvalidListing(line.into()))?;
                let path = fields
                    .next()
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| SessionError::InvalidListing(line.into()))?;
                Ok(Self {
                    name: name.into(),
                    attached_clients: attached,
                    working_directory: path.into(),
                    windows: Vec::new(),
                })
            })
            .collect()
    }
}

impl Window {
    fn parse_line(line: &str) -> Result<(&str, Self), SessionError> {
        let fields: Vec<_> = line.splitn(8, '\t').collect();
        let invalid = || SessionError::InvalidListing(line.into());
        if fields.len() != 8 || !fields[2].starts_with('@') {
            return Err(invalid());
        }
        Ok((
            fields[0],
            Self {
                index: fields[1].parse().map_err(|_| invalid())?,
                id: fields[2].into(),
                active: match fields[3] {
                    "0" => false,
                    "1" => true,
                    _ => return Err(invalid()),
                },
                pane_count: fields[4].parse().map_err(|_| invalid())?,
                command: fields[5].into(),
                name: fields[6].into(),
                working_directory: fields[7].into(),
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn session_names_use_repository_and_project_names() {
        let root = std::env::temp_dir().join("my-monorepo");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        let project = root.join("my-utils");
        std::fs::create_dir_all(&project).unwrap();
        assert_eq!(Session::name_for_path(&root), "my-monorepo");
        assert_eq!(Session::name_for_path(&project), "my-monorepo/my-utils");
        let _ = std::fs::remove_dir_all(root);

        let worktree = std::env::temp_dir().join("my-worktree");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(worktree.join(".git"), "gitdir: /tmp/repo.git/worktrees/my-worktree\n")
            .unwrap();
        assert_eq!(Session::name_for_path(&worktree), "my-worktree");
        let _ = std::fs::remove_dir_all(worktree);
    }
    #[test]
    fn parses_session_listing() {
        let sessions =
            Session::parse_listing("editor\t1\t/home/jan/project\nidle\t0\t/home/jan/other\n")
                .unwrap();
        assert_eq!(
            sessions,
            vec![
                Session {
                    name: "editor".into(),
                    attached_clients: 1,
                    working_directory: "/home/jan/project".into(),
                    windows: Vec::new(),
                },
                Session {
                    name: "idle".into(),
                    attached_clients: 0,
                    working_directory: "/home/jan/other".into(),
                    windows: Vec::new(),
                }
            ]
        );
    }
    #[test]
    fn rejects_malformed_session_listing() {
        assert!(matches!(Session::parse_listing("broken"), Err(SessionError::InvalidListing(_))));
    }

    #[test]
    fn parses_window_index_and_active_pane_details() {
        let (session, window) =
            Window::parse_line("project\t12\t@42\t1\t3\tnvim\teditor\t/home/jan/my project")
                .unwrap();
        assert_eq!(session, "project");
        assert_eq!(window.index, 12);
        assert_eq!(window.id, "@42");
        assert!(window.active);
        assert_eq!(window.pane_count, 3);
        assert_eq!(window.command, "nvim");
        assert_eq!(window.name, "editor");
        assert_eq!(window.working_directory, PathBuf::from("/home/jan/my project"));
    }

    #[test]
    fn rejects_malformed_window_listing() {
        for line in [
            "broken",
            "project\tx\t@1\t1\t2\tsh\tterminal\t/tmp",
            "project\t0\t@1\t2\t2\tsh\tterminal\t/tmp",
        ] {
            assert!(matches!(Window::parse_line(line), Err(SessionError::InvalidListing(_))));
        }
    }

    #[cfg(unix)]
    #[test]
    fn switch_to_preserves_the_active_window() {
        use std::{
            fs,
            os::unix::fs::PermissionsExt,
            time::{SystemTime, UNIX_EPOCH},
        };
        // Run with a private environment rather than mutating TMUX while other
        // tests run concurrently. The fake executable rejects window targets.
        const EXECUTABLE_ENV: &str = "CANOPY_TEST_SESSION_SWITCH_EXECUTABLE";
        if let Some(executable) = std::env::var_os(EXECUTABLE_ENV) {
            SessionBackend::new(executable).switch_to("project").unwrap();
            return;
        }
        let temp = std::env::temp_dir().join(format!(
            "canopy-switch-test-{}",
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        fs::create_dir_all(&temp).unwrap();
        let executable = temp.join("tmux");
        fs::write(&executable, "#!/bin/sh\n[ \"$#\" = 3 ] && [ \"$1\" = switch-client ] && [ \"$2\" = -t ] && [ \"$3\" = '=project' ]\n").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "backend::sessions::tests::switch_to_preserves_the_active_window"])
            .env("TMUX", "/tmp/canopy-test-socket,1,0")
            .env(EXECUTABLE_ENV, &executable)
            .output()
            .unwrap();
        fs::remove_dir_all(temp).unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[cfg(unix)]
    #[test]
    fn open_host_window_uses_current_tmux_or_rex_session() {
        use std::{
            fs,
            os::unix::fs::PermissionsExt,
            time::{SystemTime, UNIX_EPOCH},
        };
        const EXECUTABLE_ENV: &str = "CANOPY_TEST_HOST_WINDOW_EXECUTABLE";
        const PROJECT_ENV: &str = "CANOPY_TEST_HOST_WINDOW_PROJECT";
        const MULTIPLEXER_ENV: &str = "CANOPY_TEST_HOST_WINDOW_MULTIPLEXER";
        if let Some(executable) = std::env::var_os(EXECUTABLE_ENV) {
            let project = PathBuf::from(std::env::var_os(PROJECT_ENV).unwrap());
            let multiplexer = match std::env::var(MULTIPLEXER_ENV).unwrap().as_str() {
                "tmux" => Multiplexer::Tmux,
                "rex" => Multiplexer::Rex,
                value => panic!("unexpected multiplexer {value}"),
            };
            SessionBackend::new_with_multiplexer(multiplexer, executable)
                .open_host_window(&project)
                .unwrap();
            return;
        }
        let temp = std::env::temp_dir().join(format!(
            "canopy-host-window-test-{}",
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        let project = temp.join("my-project");
        fs::create_dir_all(&project).unwrap();
        let executable = temp.join("multiplexer");
        let log = temp.join("commands.log");
        fs::write(&executable, format!("#!/bin/sh\nprintf '%s\\n' \"$*\" > '{}'\n", log.display()))
            .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        for multiplexer in ["tmux", "rex"] {
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "backend::sessions::tests::open_host_window_uses_current_tmux_or_rex_session",
                ])
                .env(EXECUTABLE_ENV, &executable)
                .env(PROJECT_ENV, &project)
                .env(MULTIPLEXER_ENV, multiplexer)
                .env_remove("TMUX")
                .env_remove("REX_BLOCK");
            command.env(if multiplexer == "tmux" { "TMUX" } else { "REX_BLOCK" }, "host-context");
            let output = command.output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            let expected = if multiplexer == "tmux" {
                format!("new-window -n my-project -c {}", project.display())
            } else {
                format!("window new my-project -c {}", project.display())
            };
            assert_eq!(fs::read_to_string(&log).unwrap().trim(), expected);
        }
        fs::remove_dir_all(temp).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn lists_and_sorts_windows_in_their_own_sessions() {
        use std::{
            fs,
            os::unix::fs::PermissionsExt,
            time::{SystemTime, UNIX_EPOCH},
        };
        let temp = std::env::temp_dir().join(format!(
            "canopy-windows-test-{}",
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        fs::create_dir_all(&temp).unwrap();
        let executable = temp.join("tmux");
        fs::write(&executable, concat!(
            "#!/bin/sh\ncase \"$1\" in\n",
            "list-sessions) printf 'project\\t1\\t/tmp/project\\nother\\t0\\t/tmp/other\\n' ;;\n",
            "list-windows) [ \"$2\" = -a ] || exit 1\n",
            "printf 'project\\t3\\t@2\\t0\\t1\\tcodex\\tagent\\t/tmp/project\\n",
            "other\\t0\\t@3\\t1\\t2\\tbash\\tterminal\\t/tmp/other\\n",
            "project\\t1\\t@1\\t1\\t1\\tnvim\\teditor\\t/tmp/project\\n' ;;\n",
            "*) exit 1 ;;\nesac\n",
        )).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let sessions = SessionBackend::new(executable).list().unwrap();
        assert_eq!(
            sessions[0].windows.iter().map(|window| window.index).collect::<Vec<_>>(),
            vec![1, 3]
        );
        assert_eq!(sessions[0].windows[0].name, "editor");
        assert_eq!(sessions[1].windows[0].name, "terminal");
        assert_eq!(sessions[1].windows[0].index, 0);
        fs::remove_dir_all(temp).unwrap();
    }

    #[cfg(unix)]
    fn prepare_host_session_with_listing(listing: &str, tmux: Option<&str>) -> String {
        use std::{
            fs,
            os::unix::fs::PermissionsExt,
            time::{SystemTime, UNIX_EPOCH},
        };
        const EXECUTABLE_ENV: &str = "CANOPY_TEST_PREPARE_HOST_EXECUTABLE";
        const LISTING_ENV: &str = "CANOPY_TEST_PREPARE_HOST_LISTING";
        const LOG_ENV: &str = "CANOPY_TEST_PREPARE_HOST_LOG";
        if let Some(executable) = std::env::var_os(EXECUTABLE_ENV) {
            let result = SessionBackend::new(executable).prepare_host_session();
            if std::env::var_os("CANOPY_TEST_PREPARE_HOST_EXPECT_OUTSIDE").is_some() {
                assert!(matches!(result, Err(SessionError::OutsideTmux)));
            } else {
                result.unwrap();
            }
            std::process::exit(0);
        }
        let temp = std::env::temp_dir().join(format!(
            "canopy-prepare-host-test-{}",
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        fs::create_dir_all(&temp).unwrap();
        let executable = temp.join("tmux");
        let log = temp.join("commands.log");
        fs::write(
            &executable,
            concat!(
                "#!/bin/sh\n",
                "printf '%s\\n' \"$*\" >> \"$CANOPY_TEST_PREPARE_HOST_LOG\"\n",
                "case \"$1\" in\n",
                "rename-window) [ \"$2\" = canopy ] || exit 1 ;;\n",
                "list-sessions) printf '%s' \"$CANOPY_TEST_PREPARE_HOST_LISTING\" ;;\n",
                "list-windows) : ;;\n",
                "rename-session) [ \"$2\" = -t ] && [ \"$3\" = '=0' ] && [ \"$4\" = main ] || exit 1 ;;\n",
                "*) exit 1 ;;\nesac\n",
            ),
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", std::thread::current().name().unwrap()])
            .env(EXECUTABLE_ENV, &executable)
            .env(LISTING_ENV, listing)
            .env(LOG_ENV, &log)
            .env_remove("CANOPY_TEST_PREPARE_HOST_EXPECT_OUTSIDE");
        match tmux {
            Some(value) => {
                command.env("TMUX", value);
            }
            None => {
                command.env_remove("TMUX").env("CANOPY_TEST_PREPARE_HOST_EXPECT_OUTSIDE", "1");
            }
        }
        let output = command.output().unwrap();
        let recorded = fs::read_to_string(&log).unwrap_or_default();
        fs::remove_dir_all(temp).unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        recorded
    }

    #[cfg(unix)]
    #[test]
    fn prepare_host_session_renames_window_and_default_session() {
        let recorded = prepare_host_session_with_listing("0\t1\t/tmp\n", Some("/tmp/tmux,1,0"));
        assert!(recorded.lines().any(|line| line == "rename-window canopy"));
        assert!(recorded.lines().any(|line| line == "rename-session -t =0 main"));
    }

    #[cfg(unix)]
    #[test]
    fn prepare_host_session_skips_session_rename_when_not_only_default() {
        let named = prepare_host_session_with_listing("main\t1\t/tmp\n", Some("/tmp/tmux,1,0"));
        assert!(named.lines().any(|line| line == "rename-window canopy"));
        assert!(!named.contains("rename-session"));
        let extra = prepare_host_session_with_listing(
            "0\t1\t/tmp\nproject\t0\t/tmp/p\n",
            Some("/tmp/tmux,1,0"),
        );
        assert!(extra.lines().any(|line| line == "rename-window canopy"));
        assert!(!extra.contains("rename-session"));
    }

    #[cfg(unix)]
    #[test]
    fn prepare_host_session_requires_tmux() {
        let recorded = prepare_host_session_with_listing("0\t1\t/tmp\n", None);
        assert!(recorded.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn start_or_restore_repairs_a_live_layout_and_can_retry_after_failure() {
        use std::{
            fs,
            os::unix::fs::PermissionsExt,
            time::{SystemTime, UNIX_EPOCH},
        };

        if Command::new("tmux").arg("-V").output().is_err() {
            return;
        }
        struct TestServer {
            directory: PathBuf,
            backend: SessionBackend,
        }
        impl Drop for TestServer {
            fn drop(&mut self) {
                let _ = self.backend.command(["kill-server"]);
                let _ = fs::remove_dir_all(&self.directory);
            }
        }

        let directory = std::env::temp_dir().join(format!(
            "canopy-restore-{}",
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        let project = directory.join("project");
        let session_name = Session::name_for_path(&project);
        fs::create_dir_all(&project).unwrap();
        fs::write(directory.join("lazygit"), "#!/bin/sh\nexec sleep 120\n").unwrap();
        fs::set_permissions(directory.join("lazygit"), fs::Permissions::from_mode(0o755)).unwrap();
        let executable = directory.join("tmux-wrapper");
        fs::write(
            &executable,
            format!(
                r#"#!/bin/sh
root=$(dirname "$0")
PATH="$root:$PATH"
export PATH
unset TMUX
if [ "$1" = new-window ] && [ -f "$root/fail-agent" ]; then
    previous=
    for argument do
        if [ "$previous" = -n ] && [ "$argument" = agent ]; then
            echo 'agent launch failed' >&2
            exit 1
        fi
        previous=$argument
    done
fi
if [ "$1" = swap-window ] && [ -f "$root/close-session" ]; then
    tmux -S "$root/socket" kill-session -t '={session_name}'
fi
exec tmux -S "$root/socket" -f /dev/null "$@"
"#
            ),
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();

        let server = TestServer { directory, backend: SessionBackend::new(executable) };
        let backend = &server.backend;
        assert!(backend.list().unwrap().is_empty());
        let prepare =
            || backend.start_or_restore(&project, "exec sleep 120", "exec sleep 120").unwrap();
        let PreparedSession::Created(created) = prepare() else { panic!("expected a new session") };
        assert!(created.errors.is_empty(), "{:?}", created.errors);
        let command = |args: &[&str]| {
            backend
                .command(args.iter().copied())
                .unwrap_or_else(|error| panic!("{args:?}: {error}"))
        };
        let session = format!("={session_name}:");
        let target = |index| format!("={session_name}:{index}");
        let windows = || backend.session_windows(&session).unwrap();
        let first = windows();
        assert_eq!(
            first.iter().map(|window| window.name.as_str()).collect::<Vec<_>>(),
            ["editor", "agent", "terminal", "git"]
        );
        let editor = &first[0].id;
        let git = &first[3].id;
        command(&["kill-window", "-t", &target(1)]);
        command(&["rename-window", "-t", &target(2), "notes"]);
        let notes = &first[2].id;
        command(&["set-option", "-t", "$0", "base-index", "1"]);
        command(&["new-window", "-d", "-t", &target(7), "-n", "editor"]);
        command(&["new-window", "-d", "-t", &target(10), "-n", "logs"]);
        command(&["split-window", "-t", &target(2), "exec sleep 120"]);
        command(&["select-window", "-t", &target(2)]);
        let pane = || command(&["display-message", "-p", "-t", &session, "#{pane_id}"]);
        let active_pane = pane();
        let pane_ids = || command(&["list-panes", "-s", "-t", &session, "-F", "#{pane_id}"]);
        let original_panes = pane_ids();
        let before = windows();
        command(&["set-option", "-t", "$0", "renumber-windows", "on"]);

        fs::write(server.directory.join("fail-agent"), "").unwrap();
        let PreparedSession::Restored(partial) = prepare() else { panic!("expected restore") };
        assert_eq!(partial.errors, ["failed to open window agent: agent launch failed"]);
        assert!(windows().iter().any(|window| window.index == 3 && window.name == "terminal"));

        fs::remove_file(server.directory.join("fail-agent")).unwrap();
        let PreparedSession::Restored(restored) = prepare() else { panic!("expected restore") };
        assert!(restored.errors.is_empty(), "{:?}", restored.errors);
        assert!(restored.changed);
        let after = windows();
        assert_eq!(
            after.iter().map(|window| (window.index, window.name.as_str())).collect::<Vec<_>>(),
            [
                (1, "editor"),
                (2, "agent"),
                (3, "terminal"),
                (4, "git"),
                (5, "notes"),
                (7, "editor"),
                (10, "logs")
            ]
        );
        assert_eq!(&after[0].id, editor);
        assert_eq!(&after[3].id, git);
        assert_eq!(&after[4].id, notes);
        for window in before {
            let preserved = after.iter().find(|other| other.id == window.id).unwrap();
            assert_eq!(preserved.pane_count, window.pane_count);
        }
        assert_eq!(pane(), active_pane);
        let restored_panes = pane_ids();
        for pane in original_panes.lines() {
            assert!(restored_panes.lines().any(|current| current == pane));
        }

        let PreparedSession::Restored(unchanged) = prepare() else { panic!("expected restore") };
        assert!(unchanged.errors.is_empty());
        assert!(!unchanged.changed);
        assert_eq!(windows(), after);

        command(&["swap-window", "-d", "-s", &target(1), "-t", &target(4)]);
        fs::write(server.directory.join("close-session"), "").unwrap();
        let PreparedSession::Restored(interrupted) = prepare() else { panic!("expected restore") };
        assert!(interrupted.errors.iter().any(|error| error.contains("could not reorder windows")));
        assert!(backend.list().unwrap().is_empty());
        fs::remove_file(server.directory.join("close-session")).unwrap();
        let PreparedSession::Created(restarted) = prepare() else {
            panic!("expected a new session")
        };
        assert!(restarted.errors.is_empty(), "{:?}", restarted.errors);
    }

    #[cfg(unix)]
    fn create_with_fake_tmux(agent: &str) -> (String, CreatedSession, String) {
        use std::{
            fs,
            os::unix::fs::PermissionsExt,
            time::{SystemTime, UNIX_EPOCH},
        };
        // Tests run in parallel, so a timestamp alone can name the same directory twice.
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let temp = std::env::temp_dir().join(format!(
            "canopy-create-test-{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        fs::create_dir_all(temp.join(".git")).unwrap();
        let executable = temp.join("tmux");
        let log = temp.join("commands.log");
        let agent_body = match agent {
            "timeout" => "if [ \"$window\" = agent ]; then sleep 5; fi\n",
            "error" => "if [ \"$window\" = agent ]; then echo agent failed >&2; exit 1; fi\n",
            _ => "",
        };
        fs::write(
            &executable,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{log}'\nwindow=\nprev=\nfor arg in \"$@\"; do\n  if [ \"$prev\" = -n ]; then window=\"$arg\"; fi\n  prev=\"$arg\"\ndone\n{agent_body}case \"$1\" in new-session|new-window|select-window) ;; *) exit 1 ;; esac\n",
                log = log.display(),
                agent_body = agent_body,
            ),
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let created = SessionBackend::new(&executable)
            // The first exec of a freshly written script can take several hundred
            // milliseconds on macOS while the system scans it.
            .with_command_timeout(Duration::from_millis(1500))
            .create(&temp, "nvim", "codex")
            .unwrap();
        let recorded = fs::read_to_string(&log).unwrap_or_default();
        let project = temp.file_name().unwrap().to_string_lossy().into_owned();
        fs::remove_dir_all(&temp).unwrap();
        (project, created, recorded)
    }

    #[cfg(unix)]
    #[test]
    fn create_opens_remaining_windows_when_one_fails() {
        let (project, created, recorded) = create_with_fake_tmux("error");
        assert!(recorded.lines().any(|line| line.contains("-n terminal")));
        assert!(recorded.lines().any(|line| line.contains("-n git")));
        assert!(recorded.lines().any(|line| line.starts_with("select-window ")));
        assert_eq!(
            created.errors,
            vec![format!("{project} failed to open window agent: agent failed")]
        );
    }

    #[cfg(unix)]
    #[test]
    fn create_reports_a_timed_out_window_and_opens_the_rest() {
        let (project, created, recorded) = create_with_fake_tmux("timeout");
        assert!(recorded.lines().any(|line| line.contains("-n terminal")));
        assert!(recorded.lines().any(|line| line.contains("-n git")));
        assert_eq!(
            created.errors,
            vec![format!("{project} failed to open window agent: timed out")]
        );
    }

    #[cfg(unix)]
    #[test]
    fn rex_lists_sessions_windows_and_attached_app_clients() {
        use std::{
            fs,
            os::unix::fs::PermissionsExt,
            time::{SystemTime, UNIX_EPOCH},
        };
        let temp = std::env::temp_dir().join(format!(
            "canopy-rex-list-test-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        fs::create_dir_all(&temp).unwrap();
        let executable = temp.join("rex");
        fs::write(
            &executable,
            r#"#!/bin/sh
case "$1 $2" in
"session ls")
  printf '{"sessions":[{"session_id":"session:1","label":"project"},{"session_id":"session:2","label":"other"}]}\n'
  ;;
"client ls")
  printf '{"clients":[{"info":{"kind":"app"},"session_ids":["session:1"]},{"info":{"kind":"cli"},"session_ids":["session:1","session:2"]}]}\n'
  ;;
"window ls")
  if [ "$4" = "session:1" ]; then
    printf '{"active_window_id":"window:b","windows":[{"window_id":"window:a","label":"editor","focused_block_id":"block:1","layers":[{"blocks":[{"block_id":"block:1","label":"nvim"}]}]},{"window_id":"window:b","label":"agent","focused_block_id":"block:3","layers":[{"blocks":[{"block_id":"block:2","label":"sh"},{"block_id":"block:3","label":"codex"}]}]}]}\n'
  else
    printf '{"active_window_id":"window:c","windows":[{"window_id":"window:c","label":"terminal","layers":[{"blocks":[{"block_id":"block:4","label":"zsh"}]}]}]}\n'
  fi
  ;;
*) exit 1 ;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();

        let sessions =
            SessionBackend::new_with_multiplexer(Multiplexer::Rex, executable).list().unwrap();
        fs::remove_dir_all(temp).unwrap();

        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].name, "project");
        assert_eq!(sessions[0].attached_clients, 1);
        assert_eq!(sessions[0].windows.len(), 2);
        assert_eq!(sessions[0].windows[0].index, 1);
        assert_eq!(sessions[0].windows[0].name, "editor");
        assert!(!sessions[0].windows[0].active);
        assert_eq!(sessions[0].windows[0].pane_count, 1);
        assert_eq!(sessions[0].windows[0].command, "nvim");
        assert_eq!(sessions[0].windows[1].index, 2);
        assert_eq!(sessions[0].windows[1].name, "agent");
        assert!(sessions[0].windows[1].active);
        assert_eq!(sessions[0].windows[1].pane_count, 2);
        assert_eq!(sessions[0].windows[1].command, "codex");

        assert_eq!(sessions[1].name, "other");
        assert_eq!(sessions[1].attached_clients, 0);
        assert_eq!(sessions[1].windows[0].index, 1);
        assert!(sessions[1].windows[0].active);
    }

    #[cfg(unix)]
    #[test]
    fn rex_create_switch_stop_and_prepare_host_session() {
        use std::{
            fs,
            os::unix::fs::PermissionsExt,
            time::{SystemTime, UNIX_EPOCH},
        };
        const EXECUTABLE_ENV: &str = "CANOPY_TEST_REX_EXECUTABLE";
        const PROJECT_ENV: &str = "CANOPY_TEST_REX_PROJECT";
        if let Some(executable) = std::env::var_os(EXECUTABLE_ENV) {
            let project = PathBuf::from(std::env::var_os(PROJECT_ENV).unwrap());
            let backend = SessionBackend::new_with_multiplexer(Multiplexer::Rex, executable);
            let created = backend.create(&project, "nvim", "codex").unwrap();
            assert!(created.errors.is_empty(), "{:?}", created.errors);
            backend.switch_to(&created.name).unwrap();
            backend.switch_to_window(&created.name, "window:2").unwrap();
            backend.stop(&created.name).unwrap();
            backend.prepare_host_session().unwrap();
            return;
        }
        let temp = std::env::temp_dir().join(format!(
            "canopy-rex-ops-test-{}",
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        let project = temp.join("my-repo");
        fs::create_dir_all(project.join(".git")).unwrap();
        let executable = temp.join("rex");
        let log = temp.join("commands.log");
        let created_flag = temp.join("created");
        fs::write(
            &executable,
            format!(
                r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
case "$1 $2" in
"session ls")
  if [ -f '{created_flag}' ]; then
    printf '{{"sessions":[{{"session_id":"session:abc","label":"my-repo"}}]}}\n'
  else
    printf '{{"sessions":[]}}\n'
  fi
  ;;
"session new")
  touch '{created_flag}'
  printf '{{"session_id":"session:abc"}}\n'
  ;;
"session kill")
  rm -f '{created_flag}'
  ;;
"window new"|"window focus"|"do session.select"|"window rename"|"session rename")
  ;;
*) exit 1 ;;
esac
"#,
                log = log.display(),
                created_flag = created_flag.display(),
            ),
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();

        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "backend::sessions::tests::rex_create_switch_stop_and_prepare_host_session",
            ])
            .env("REX_BLOCK", "block:host")
            .env_remove("TMUX")
            .env(EXECUTABLE_ENV, &executable)
            .env(PROJECT_ENV, &project)
            .output()
            .unwrap();
        let recorded = fs::read_to_string(&log).unwrap_or_default();
        fs::remove_dir_all(temp).unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            recorded.lines().any(|line| line.starts_with("session new my-repo --window editor"))
        );
        assert!(recorded.lines().any(|line| line.starts_with("window new -s session:abc agent")));
        assert!(
            recorded.lines().any(|line| line.starts_with("window new -s session:abc terminal"))
        );
        assert!(recorded.lines().any(|line| line.starts_with("window new -s session:abc git")));
        assert!(recorded.lines().any(|line| line == "window focus -s session:abc 1"));
        assert!(recorded.lines().any(|line| line == "do session.select session_id=session:abc"));
        assert!(
            recorded
                .lines()
                .any(|line| line == "do session.select session_id=session:abc window_id=window:2")
        );
        assert!(recorded.lines().any(|line| line == "session kill session:abc"));
        assert!(recorded.lines().any(|line| line == "window rename canopy"));
    }

    #[cfg(unix)]
    #[test]
    fn rex_stop_retries_a_transient_kill_failure_and_verifies_the_session_is_gone() {
        use std::{
            fs,
            os::unix::fs::PermissionsExt,
            time::{SystemTime, UNIX_EPOCH},
        };
        let temp = std::env::temp_dir().join(format!(
            "canopy-rex-stop-retry-test-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        fs::create_dir_all(&temp).unwrap();
        let executable = temp.join("rex");
        let killed = temp.join("killed");
        let attempts = temp.join("attempts");
        fs::write(
            &executable,
            format!(
                r#"#!/bin/sh
case "$1 $2" in
"session ls")
  if [ -f '{killed}' ]; then
    printf '{{"sessions":[]}}\n'
  else
    printf '{{"sessions":[{{"session_id":"session:abc","label":"my-repo"}}]}}\n'
  fi
  ;;
"session kill")
  count=$(cat '{attempts}' 2>/dev/null || echo 0)
  count=$((count + 1))
  printf '%s' "$count" > '{attempts}'
  if [ "$count" -lt 2 ]; then
    echo 'transient failure' >&2
    exit 1
  fi
  touch '{killed}'
  ;;
*) exit 1 ;;
esac
"#,
                killed = killed.display(),
                attempts = attempts.display(),
            ),
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();

        let backend = SessionBackend::new_with_multiplexer(Multiplexer::Rex, &executable);
        backend.stop("my-repo").unwrap();
        assert_eq!(fs::read_to_string(&attempts).unwrap(), "2");

        // A kill that always fails must surface an error after every retry.
        let always = temp.join("rex-always-fails");
        fs::write(
            &always,
            format!(
                r#"#!/bin/sh
case "$1 $2" in
"session ls")
  printf '{{"sessions":[{{"session_id":"session:abc","label":"my-repo"}}]}}\n'
  ;;
"session kill")
  count=$(cat '{attempts}' 2>/dev/null || echo 0)
  printf '%s' $((count + 1)) > '{attempts}'
  echo 'still failing' >&2
  exit 1
  ;;
*) exit 1 ;;
esac
"#,
                attempts = attempts.display(),
            ),
        )
        .unwrap();
        fs::set_permissions(&always, fs::Permissions::from_mode(0o755)).unwrap();
        let failing = SessionBackend::new_with_multiplexer(Multiplexer::Rex, &always);
        assert!(matches!(failing.stop("my-repo"), Err(SessionError::Command(_))));
        // Two attempts above plus three retries here.
        assert_eq!(fs::read_to_string(&attempts).unwrap(), "5");
        fs::remove_dir_all(temp).unwrap();
    }
}
