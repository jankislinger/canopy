use super::{
    CreatedSession, PreparedSession, RestoredSession, Session, SessionBackend, SessionError,
    Window, default_windows, failure_reason,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

const WINDOW_LIST_FORMAT: &str = "#{session_name}\t#{window_index}\t#{window_id}\t#{window_active}\t#{window_panes}\t#{pane_current_command}\t#{window_name}\t#{pane_current_path}";

impl SessionBackend {
    fn tmux_projects(&self) -> Result<Vec<Session>, SessionError> {
        let listing = self.list_sessions("#{session_id}\t#{@canopy-project}\t#{session_name}\t#{session_attached}\t#{session_path}")?;
        Session::parse_listing(&listing)
    }

    pub(super) fn tmux_list(&self) -> Result<Vec<Session>, SessionError> {
        let mut sessions = self.tmux_projects()?;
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

    pub(super) fn tmux_create(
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
        let mut session_id: Option<String> = None;
        for (window, command) in default_windows(editor_command, agent_command) {
            // If the first window fails, retry creation with the next one.
            // Never add a window to a session located by name.
            let mut args = match &session_id {
                Some(id) => vec!["new-window".into(), "-t".into(), format!("{id}:")],
                None => vec![
                    "new-session".into(),
                    "-d".into(),
                    "-P".into(),
                    "-F".into(),
                    "#{session_id}".into(),
                    "-s".into(),
                    name.clone(),
                ],
            };
            args.extend(window_args(window, &directory, command));
            match self.command_owned(args) {
                Ok(output) if session_id.is_none() => {
                    let id = tmux_id(output.trim())?;
                    self.command(["set-option", "-t", id, "@canopy-project", &name])?;
                    session_id = Some(id.to_owned());
                }
                Ok(_) => {}
                Err(error) if failure_reason(&error).starts_with("duplicate session: ") => {
                    return Err(error);
                }
                Err(error) => errors.push(format!(
                    "{project} failed to open window {window}: {}",
                    failure_reason(&error)
                )),
            }
        }
        if let Some(id) = session_id
            && let Err(error) = self.command(["select-window", "-t", &format!("{id}:^")])
        {
            errors.push(format!("{project} failed to open window: {}", failure_reason(&error)));
        }
        Ok(CreatedSession { name, errors })
    }

    pub(super) fn tmux_start_or_restore(
        &self,
        project_path: &Path,
        editor_command: &str,
        agent_command: &str,
    ) -> Result<PreparedSession, SessionError> {
        let path = project_path.canonicalize().map_err(|error| {
            SessionError::Command(format!("cannot resolve {}: {error}", project_path.display()))
        })?;
        let name = Session::name_for_path(&path);
        if let Some(session) = self.tmux_projects()?.into_iter().find(|s| s.name == name) {
            let id = &session.id;
            let defaults = default_windows(editor_command, agent_command);
            Ok(PreparedSession::Restored(self.restore(&path, name, id, &defaults)?))
        } else {
            self.tmux_create(&path, editor_command, agent_command).map(PreparedSession::Created)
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

    pub(super) fn tmux_matches(&self, name: &str, id: &str) -> Result<bool, SessionError> {
        Ok(self.tmux_projects()?.iter().any(|s| s.name == name && s.id == id))
    }

    pub(super) fn tmux_switch_to(
        &self,
        name: &str,
        id: &str,
        window: Option<&str>,
    ) -> Result<(), SessionError> {
        if std::env::var_os("TMUX").is_none() {
            return Err(SessionError::OutsideTmux);
        }
        self.verify_target(name, id)?;
        let target = window.map_or_else(|| id.to_owned(), |window| format!("{id}:{window}"));
        self.command(["switch-client", "-t", &target]).map(|_| ())
    }

    pub(super) fn tmux_open_host_window(
        &self,
        name: String,
        directory: String,
    ) -> Result<(), SessionError> {
        if std::env::var_os("TMUX").is_none() {
            return Err(SessionError::OutsideTmux);
        }
        self.command_owned(vec!["new-window".into(), "-n".into(), name, "-c".into(), directory])
            .map(|_| ())
    }

    pub(super) fn tmux_stop(&self, id: &str) -> Result<(), SessionError> {
        self.command(["kill-session", "-t", id]).map(|_| ())
    }

    pub(super) fn tmux_prepare_host_session(&self) -> Result<(), SessionError> {
        if std::env::var_os("TMUX").is_none() {
            return Err(SessionError::OutsideTmux);
        }
        self.command(["rename-window", "canopy"])?;
        let names = self.list_sessions("#{session_name}")?;
        if names.lines().eq(["0"]) {
            self.command(["rename-session", "-t", "=0", "main"])?;
        }
        Ok(())
    }
}

fn window_args(name: &str, directory: &str, command: Option<&str>) -> Vec<String> {
    let mut args = vec!["-n".into(), name.into(), "-c".into(), directory.into()];
    args.extend(command.map(str::to_owned));
    args
}

fn tmux_id(value: &str) -> Result<&str, SessionError> {
    if value.strip_prefix('$').is_some_and(|id| id.parse::<u64>().is_ok()) {
        Ok(value)
    } else {
        Err(SessionError::InvalidListing(value.into()))
    }
}

impl Session {
    fn parse_listing(listing: &str) -> Result<Vec<Self>, SessionError> {
        listing
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                let mut fields = line.splitn(5, '\t');
                let id = tmux_id(fields.next().unwrap_or_default())?;
                let owner =
                    fields.next().ok_or_else(|| SessionError::InvalidListing(line.into()))?;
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
                Ok((owner == name && !owner.is_empty()).then(|| Self {
                    id: id.into(),
                    name: name.into(),
                    attached_clients: attached,
                    working_directory: path.into(),
                    windows: Vec::new(),
                }))
            })
            .filter_map(Result::transpose)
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
mod tests;
