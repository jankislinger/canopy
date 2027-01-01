use super::{
    CreatedSession, PreparedSession, RestoredSession, Session, SessionBackend, SessionError,
    Window, default_windows, failure_reason,
};
use serde::Deserialize;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::Duration,
};

pub(super) fn resolve_executable() -> PathBuf {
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

impl SessionBackend {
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

    pub(super) fn rex_list(&self) -> Result<Vec<Session>, SessionError> {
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
                id: raw.session_id.clone(),
                attached_clients: attached.get(&raw.session_id).copied().unwrap_or(0),
                working_directory: PathBuf::new(),
                windows,
            });
        }
        Ok(sessions)
    }

    pub(super) fn rex_session_id(&self, session_name: &str) -> Result<String, SessionError> {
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
    pub(super) fn rex_stop(&self, id: &str) -> Result<(), SessionError> {
        let mut error = SessionError::Command(format!("session {id} still exists after kill"));
        for attempt in 0..3 {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(250));
            }
            if let Err(failure) = self.command(["session", "kill", id]) {
                error = failure;
            }
            match self.rex_list_sessions() {
                Ok(sessions) if !sessions.iter().any(|s| s.session_id == id) => return Ok(()),
                Err(failure) => error = failure,
                _ => {}
            }
        }
        Err(error)
    }

    pub(super) fn rex_create(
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

    pub(super) fn rex_start_or_restore(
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

    pub(super) fn rex_switch_to(
        &self,
        name: &str,
        session_id: &str,
        window_id: Option<&str>,
    ) -> Result<(), SessionError> {
        self.verify_target(name, session_id)?;
        if std::env::var_os("REX_BLOCK").is_none() {
            return Err(SessionError::OutsideRex);
        }
        let mut args =
            vec!["do".into(), "session.select".into(), format!("session_id={session_id}")];
        if let Some(wid) = window_id {
            args.push(format!("window_id={wid}"));
        }
        self.command_owned(args).map(|_| ())
    }

    pub(super) fn rex_prepare_host_session(&self) -> Result<(), SessionError> {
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

    pub(super) fn rex_open_host_window(
        &self,
        name: String,
        directory: String,
    ) -> Result<(), SessionError> {
        if std::env::var_os("REX_BLOCK").is_none() {
            return Err(SessionError::OutsideRex);
        }
        self.command_owned(vec!["window".into(), "new".into(), name, "-c".into(), directory])
            .map(|_| ())
    }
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

#[cfg(test)]
mod tests;
