use std::{
    path::{Path, PathBuf},
    time::Duration,
};

mod process;
mod rex;
mod tmux;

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
            Self::Rex => rex::resolve_executable(),
        }
    }
}

/// A session known to the local multiplexer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub id: String,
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

    /// Overrides how long each multiplexer command may run before it fails.
    #[cfg(test)]
    pub fn with_command_timeout(mut self, timeout: Duration) -> Self {
        self.command_timeout = timeout;
        self
    }

    /// Lists sessions for project lookup. Excludes unmarked tmux sessions.
    pub fn list(&self) -> Result<Vec<Session>, SessionError> {
        match self.multiplexer {
            Multiplexer::Tmux => self.tmux_list(),
            Multiplexer::Rex => self.rex_list(),
        }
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

    fn verify_target(&self, name: &str, id: &str) -> Result<(), SessionError> {
        let matches = match self.multiplexer {
            Multiplexer::Tmux => self.tmux_matches(name, id)?,
            Multiplexer::Rex => self.rex_session_id(name)? == id,
        };
        if !matches {
            return Err(SessionError::Command(format!("session changed or disappeared: {name}")));
        }
        Ok(())
    }

    /// Switches to the captured session, preserving its active pane unless a window is requested.
    pub fn switch_to(
        &self,
        name: &str,
        id: &str,
        window: Option<&str>,
    ) -> Result<(), SessionError> {
        match self.multiplexer {
            Multiplexer::Tmux => self.tmux_switch_to(name, id, window),
            Multiplexer::Rex => self.rex_switch_to(name, id, window),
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
            Multiplexer::Tmux => self.tmux_open_host_window(name, directory),
            Multiplexer::Rex => self.rex_open_host_window(name, directory),
        }
    }

    /// Stop only the session that was shown when confirmation opened.
    pub fn stop(&self, name: &str, id: &str) -> Result<(), SessionError> {
        self.verify_target(name, id)?;
        match self.multiplexer {
            Multiplexer::Tmux => self.tmux_stop(id),
            Multiplexer::Rex => self.rex_stop(id),
        }
    }

    /// Names the current window `canopy` and, when the only session is the
    /// default unnamed one, renames that session to `main`.
    pub fn prepare_host_session(&self) -> Result<(), SessionError> {
        match self.multiplexer {
            Multiplexer::Tmux => self.tmux_prepare_host_session(),
            Multiplexer::Rex => self.rex_prepare_host_session(),
        }
    }
}

fn default_windows<'a>(editor: &'a str, agent: &'a str) -> [(&'static str, Option<&'a str>); 4] {
    [("editor", Some(editor)), ("agent", Some(agent)), ("terminal", None), ("git", Some("lazygit"))]
}

fn failure_reason(error: &SessionError) -> String {
    match error {
        SessionError::Command(message) => message.clone(),
        other => other.to_string(),
    }
}

impl Session {
    /// Include the full canonical path in the digest, even for nested projects.
    pub fn name_for_path(path: &Path) -> String {
        use sha2::{Digest, Sha256};
        let canonical = path.canonicalize().ok();
        let path = canonical.as_deref().unwrap_or(path);
        let digest = format!("{:x}", Sha256::digest(path.as_os_str().as_encoded_bytes()));
        let label: String = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .chars()
            .take(32)
            .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '-' })
            .collect();
        format!("canopy-{label}-{}", &digest[..32])
    }
}

#[cfg(test)]
mod tests;
