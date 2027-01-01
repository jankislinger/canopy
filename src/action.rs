use crossterm::event::KeyCode;

#[derive(Debug)]
pub enum CommandTask {
    Project(crate::backend::commands::CommandKind),
    Recipe(String),
    Upgrade,
}

impl CommandTask {
    pub fn title(&self) -> String {
        match self {
            Self::Project(kind) => kind.title().into(),
            Self::Recipe(input) => format!("Just: {input}"),
            Self::Upgrade => "Upgrade".into(),
        }
    }
}

#[derive(Debug)]
pub enum Action {
    JustPrompt,
    Search,
    ActiveSessions,
    Quit,
    Up,
    Down,
    Left,
    Right,
    ToggleHidden,
    Open,
    NewWindow,
    OpenWindowPrefix,
    WindowDigit(usize),
    Refresh,
    Start,
    Stop,
    Confirm,
    Cancel,
    Test,
    Lint,
    Upgrade,
}

/// Messages share one queue so input and completed work retain their order.
#[derive(Debug)]
pub enum AppEvent {
    Input(TerminalInput),
    Background(TaskResult),
}

#[derive(Debug)]
pub enum TerminalInput {
    Key(crossterm::event::KeyEvent),
    Resize,
}

#[derive(Debug)]
pub enum TaskResult {
    UpdateChecked {
        update: Option<crate::backend::update::UpdateInfo>,
    },
    CommandOutput {
        generation: u64,
        output: String,
    },
    CommandFinished {
        generation: u64,
        command: CommandTask,
        output: String,
        success: bool,
    },
    GitStatusLoaded {
        generation: u64,
        path: std::path::PathBuf,
        result: Result<crate::backend::git::GitStatus, String>,
    },
    SessionsLoaded {
        generation: u64,
        result: Result<Vec<crate::backend::sessions::Session>, String>,
    },
    SessionStartFinished {
        path: std::path::PathBuf,
        result: Result<crate::backend::sessions::CreatedSession, String>,
    },
    SessionRestored {
        path: std::path::PathBuf,
        result: crate::backend::sessions::RestoredSession,
    },
    JustRecipesLoaded {
        generation: u64,
        path: std::path::PathBuf,
        result: Result<Option<String>, String>,
    },
    ProjectsCached {
        repositories: Option<Vec<crate::backend::Repository>>,
    },
    ProjectsLoaded {
        generation: u64,
        result: Result<Vec<crate::backend::Repository>, String>,
    },
}

impl Action {
    /// Converts a terminal key into an application action.
    ///
    /// ```
    /// use crossterm::event::KeyCode;
    /// use canopy::action::Action;
    ///
    /// assert!(matches!(Action::from_key(KeyCode::Char('q')), Some(Action::Quit)));
    /// assert!(Action::from_key(KeyCode::Char('z')).is_none());
    /// ```
    pub fn from_key(code: KeyCode) -> Option<Self> {
        Some(match code {
            KeyCode::Char('q') => Self::Quit,
            KeyCode::Char(':') => Self::JustPrompt,
            KeyCode::Char('/') => Self::Search,
            KeyCode::Char('a') => Self::ActiveSessions,
            KeyCode::Char('r') => Self::Refresh,
            KeyCode::Up => Self::Up,
            KeyCode::Down => Self::Down,
            KeyCode::Left => Self::Left,
            KeyCode::Right => Self::Right,
            KeyCode::Char('H') => Self::ToggleHidden,
            KeyCode::Enter => Self::Open,
            KeyCode::Char('c') => Self::NewWindow,
            KeyCode::Char('o') => Self::OpenWindowPrefix,
            KeyCode::Char(digit @ '0'..='9') => Self::WindowDigit(digit as usize - '0' as usize),
            KeyCode::Char('s') => Self::Start,
            KeyCode::Char('x') => Self::Stop,
            KeyCode::Char('y') => Self::Confirm,
            KeyCode::Char('n') | KeyCode::Esc => Self::Cancel,
            KeyCode::Char('t') => Self::Test,
            KeyCode::Char('l') => Self::Lint,
            KeyCode::Char('u') => Self::Upgrade,
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::Action;
    use crossterm::event::KeyCode;

    #[test]
    fn capital_h_toggles_hidden_entries() {
        assert!(matches!(Action::from_key(KeyCode::Char('H')), Some(Action::ToggleHidden)));
    }

    #[test]
    fn c_opens_a_new_window() {
        assert!(matches!(Action::from_key(KeyCode::Char('c')), Some(Action::NewWindow)));
    }

    #[test]
    fn window_shortcut_recognizes_prefix_and_zero_based_digits() {
        assert!(matches!(Action::from_key(KeyCode::Char('o')), Some(Action::OpenWindowPrefix)));
        for digit in 0..=9 {
            assert!(matches!(Action::from_key(KeyCode::Char(char::from(b'0' + digit))),
                Some(Action::WindowDigit(index)) if index == digit as usize));
        }
    }
}
