use super::AppState;
use crate::action::{AppEvent, CommandTask, TaskResult};
use crate::backend::commands::CommandKind;
use crate::backend::runner;
use crate::backend::runner::CommandCancellation;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::mpsc::Sender;
use tokio::time::Duration;

#[derive(Default)]
pub struct Commands {
    pub popup: Option<CommandPopup>,
    pub generation: u64,
    pub cancellation: Option<CommandCancellation>,
}

pub struct CommandPopup {
    pub title: String,
    pub output: String,
    pub scroll: u16,
    pub follow: bool,
    pub success: Option<bool>,
}

impl CommandPopup {
    fn bottom_offset(&self) -> u16 {
        self.output.lines().count().saturating_sub(18).min(u16::MAX as usize) as u16
    }

    fn scroll_to_bottom(&mut self) {
        self.scroll = self.bottom_offset();
    }

    pub(super) fn scroll(&mut self, delta: i16) {
        if delta.is_negative() {
            self.scroll = self.scroll.saturating_sub(delta.unsigned_abs());
            self.follow = false;
        } else {
            let bottom = self.bottom_offset();
            self.scroll = self.scroll.saturating_add(delta as u16).min(bottom);
            self.follow = self.scroll == bottom;
        }
    }
}

impl Commands {
    pub(super) fn close(&mut self) {
        self.cancellation = None;
        self.popup = None;
        self.generation += 1;
    }
}

impl AppState {
    pub(super) fn run_command(&mut self, command: CommandKind, tx: Sender<AppEvent>) {
        let Some(project) = self.tree.selected_project() else {
            return;
        };
        let project = project.clone();
        let commands = project
            .commands(command)
            .iter()
            .map(|command| command.iter().map(|arg| (*arg).to_owned()).collect())
            .collect();
        self.commands.start(project.path, CommandTask::Project(command), commands, tx);
    }
}

impl Commands {
    pub(super) fn finish(&mut self, title: String, output: String, success: bool) {
        self.cancellation = None;
        if let Some(popup) = self.popup.as_mut() {
            popup.title = title;
            popup.output = output;
            popup.success = Some(success);
            if popup.follow {
                popup.scroll_to_bottom();
            }
        } else {
            self.popup = Some(CommandPopup {
                title,
                output,
                scroll: 0,
                follow: true,
                success: Some(success),
            });
        }
    }

    pub(super) fn append_output(&mut self, generation: u64, output: &str) {
        if generation == self.generation
            && let Some(popup) = self.popup.as_mut()
        {
            popup.output.push_str(output);
            if popup.follow {
                popup.scroll_to_bottom();
            }
        }
    }

    pub(super) fn start(
        &mut self,
        path: PathBuf,
        command: CommandTask,
        commands: Vec<Vec<String>>,
        tx: Sender<AppEvent>,
    ) {
        self.generation += 1;
        let generation = self.generation;
        self.popup = Some(CommandPopup {
            title: command.title(),
            output: "Running...\n".into(),
            scroll: 0,
            follow: true,
            success: None,
        });
        let cancellation = CommandCancellation::new();
        let cancelled = cancellation.flag();
        self.cancellation = Some(cancellation);
        let output_tx = tx.clone();
        tokio::spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                execute_commands_streaming(&path, &commands, generation, output_tx, &cancelled)
            })
            .await
            .unwrap_or_else(|error| (format!("Command task failed: {error}"), false));
            let _ = tx
                .send(AppEvent::Background(TaskResult::CommandFinished {
                    generation,
                    command,
                    output: result.0,
                    success: result.1,
                }))
                .await;
        });
    }
}

fn execute_commands_streaming(
    path: &Path,
    commands: &[Vec<String>],
    generation: u64,
    tx: Sender<AppEvent>,
    cancelled: &AtomicBool,
) -> (String, bool) {
    if commands.is_empty() {
        return ("No test or lint command is defined for this project.".into(), false);
    }
    let mut output = String::new();
    let mut success = true;
    for command in commands {
        if cancelled.load(Ordering::Relaxed) {
            return (output, false);
        }
        let header = format!("$ {}\n", shell_words::join(command));
        output.push_str(&header);
        if !send_command_output(&tx, generation, header, cancelled) {
            return (output, false);
        }
        let args: Vec<_> = command.iter().map(String::as_str).collect();
        match runner::execute(path, &args, cancelled, |chunk| {
            send_command_output(&tx, generation, chunk, cancelled)
        }) {
            Ok((command_output, command_success)) => {
                output.push_str(&command_output);
                success &= command_success;
            }
            Err(error) => {
                let text = format!("failed to start command: {error}\n\n");
                output.push_str(&text);
                success = false;
                if !send_command_output(&tx, generation, text, cancelled) {
                    return (output, false);
                }
            }
        }
    }
    (output, success)
}

pub(super) fn send_command_output(
    tx: &Sender<AppEvent>,
    generation: u64,
    output: String,
    cancelled: &AtomicBool,
) -> bool {
    let mut event = AppEvent::Background(TaskResult::CommandOutput { generation, output });
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return false;
        }
        match tx.try_send(event) {
            Ok(()) => return true,
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => return false,
            Err(tokio::sync::mpsc::error::TrySendError::Full(pending)) => {
                event = pending;
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}
