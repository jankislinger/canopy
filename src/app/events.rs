use super::AppState;
use super::search::FuzzySearch;
use crate::action::{Action, AppEvent, TaskResult, TerminalInput};
use crate::backend::commands::CommandKind;
use crate::ui;
use ratatui::DefaultTerminal;
use std::ops::ControlFlow;
use tokio::sync::mpsc::{Receiver, Sender};
use tokio::time;
use tokio::time::Duration;

impl AppState {
    /// Runs the application event loop until the user quits.
    pub async fn run(
        mut self,
        terminal: &mut DefaultTerminal,
        rx: &mut Receiver<AppEvent>,
        tx: Sender<AppEvent>,
    ) -> color_eyre::Result<()> {
        if let Err(error) = self.sessions.prepare_host() {
            self.status = error.to_string();
        }
        self.sessions.request_refresh(tx.clone());
        if self.tree.initializing {
            let root = self.tree.home.clone();
            let user_home = self.user_home.clone();
            let skipped_dirs = self.settings.skipped_dirs.clone();
            let cache_tx = tx.clone();
            tokio::spawn(async move {
                let repositories = tokio::task::spawn_blocking(move || {
                    crate::backend::cache::load(&user_home, &root, &skipped_dirs)
                })
                .await
                .unwrap_or_default();
                let _ = cache_tx
                    .send(AppEvent::Background(TaskResult::ProjectsCached { repositories }))
                    .await;
            });
        } else {
            self.refresh_selection(tx.clone());
        }
        self.version.request_update(&self.user_home, tx.clone());
        let mut sessions_tick = time::interval(Duration::from_secs(1));
        sessions_tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
        sessions_tick.tick().await;
        let startup_logo_deadline = time::Instant::now() + Duration::from_secs(1);
        let mut startup_logo_visible = self.tree.initializing;
        let mut stash = None;
        // When set, selected-project details are loaded once this instant passes.
        let mut selection_deadline: Option<time::Instant> = None;
        loop {
            terminal.draw(|f| {
                if startup_logo_visible {
                    ui::draw_loading(f, &self.version.build);
                } else {
                    ui::draw(f, &mut self);
                }
            })?;
            tokio::select! {
                _ = time::sleep_until(startup_logo_deadline), if startup_logo_visible => {
                    startup_logo_visible = false;
                }
                _ = async { time::sleep_until(selection_deadline.unwrap()).await },
                    if selection_deadline.is_some() =>
                {
                    selection_deadline = None;
                    self.refresh_selection(tx.clone());
                }
                event = async {
                    match stash.take() {
                        Some(event) => Some(event),
                        None => rx.recv().await,
                    }
                } => {
                    let Some(event) = event else { break; };
                    if let Some(step) = nav_step(&event)
                        && self.can_coalesce_navigation()
                    {
                        let delta = coalesce_navigation(step, rx, &mut stash);
                        if let Some(popup) = self.commands.popup.as_mut() {
                            popup.scroll(delta.clamp(i16::MIN as i32, i16::MAX as i32) as i16);
                        } else {
                            self.tree.move_selection(delta, &self.settings);
                            self.preview_selection();
                            selection_deadline = Some(time::Instant::now() + Duration::from_millis(120));
                        }
                    } else if self.dispatch(event, startup_logo_visible, tx.clone()).is_break() {
                        break;
                    }
                }
                _ = sessions_tick.tick() => self.sessions.request_refresh(tx.clone()),
            }
        }
        Ok(())
    }

    pub(super) fn dispatch(
        &mut self,
        event: AppEvent,
        startup_logo_visible: bool,
        tx: Sender<AppEvent>,
    ) -> ControlFlow<()> {
        match event {
            AppEvent::Background(result) => self.handle_task_result(result, tx),
            AppEvent::Input(TerminalInput::Resize) => {} // The next loop iteration redraws.
            AppEvent::Input(TerminalInput::Key(key)) => {
                if self.recipes.prompt.is_some() {
                    self.handle_recipe_key(key, tx);
                } else if self.fuzzy.is_some() {
                    self.handle_fuzzy_key(key, tx);
                } else if self.active_sessions.is_some() {
                    self.handle_active_sessions_key(key, tx);
                } else if let Some(action) = Action::from_key(key.code) {
                    return self.dispatch_action(action, startup_logo_visible, tx);
                }
            }
        }
        ControlFlow::Continue(())
    }

    fn dispatch_action(
        &mut self,
        action: Action,
        startup_logo_visible: bool,
        tx: Sender<AppEvent>,
    ) -> ControlFlow<()> {
        if self.tree.initializing || startup_logo_visible {
            if matches!(action, Action::Quit) {
                return ControlFlow::Break(());
            }
        } else if self.error_popup.is_some() {
            match action {
                Action::Quit | Action::Cancel | Action::Open => self.error_popup = None,
                _ => {}
            }
        } else if self.sessions.tmux_warning {
            match action {
                Action::Quit => return ControlFlow::Break(()),
                Action::Cancel | Action::Open => self.sessions.tmux_warning = false,
                _ => {}
            }
        } else if self.sessions.confirmation.is_some() {
            self.handle_confirmation_action(action);
        } else if let Some(popup) = self.commands.popup.as_mut() {
            match action {
                Action::Test if popup.success.is_some() => self.run_command(CommandKind::Test, tx),
                Action::Lint if popup.success.is_some() => self.run_command(CommandKind::Lint, tx),
                Action::JustPrompt if popup.success.is_some() => {
                    self.commands.close();
                    self.open_recipe_prompt(tx);
                }
                Action::Quit | Action::Cancel => {
                    self.commands.close();
                    self.sessions.confirmation = None;
                    self.status.clear();
                }
                Action::Up => popup.scroll(-1),
                Action::Down => popup.scroll(1),
                _ => {}
            }
        } else {
            return self.handle_tree_action(action, tx);
        }
        ControlFlow::Continue(())
    }

    fn handle_tree_action(&mut self, action: Action, tx: Sender<AppEvent>) -> ControlFlow<()> {
        let waiting_for_digit = std::mem::take(&mut self.sessions.open_window_pending);
        if waiting_for_digit {
            self.status.clear();
        }
        match action {
            Action::Quit => return ControlFlow::Break(()),
            Action::Up => {
                self.tree.move_selection(-1, &self.settings);
                self.refresh_selection(tx);
            }
            Action::Down => {
                self.tree.move_selection(1, &self.settings);
                self.refresh_selection(tx);
            }
            Action::Left => {
                if self.tree.selected_has_children() {
                    self.tree.expanded.remove(&self.tree.selected);
                }
            }
            Action::Right => {
                if self.tree.selected_has_children() {
                    self.tree.expanded.insert(self.tree.selected.clone());
                }
            }
            Action::ToggleHidden => self.toggle_hidden(tx),
            Action::Open => self.begin_session(tx, true),
            Action::NewWindow => self.open_host_window(),
            Action::Start => self.begin_session(tx, false),
            Action::Stop => self.request_stop_session(),
            Action::Confirm => {}
            Action::Cancel => {
                self.sessions.confirmation = None;
                self.status.clear();
            }
            Action::Test => self.run_command(CommandKind::Test, tx),
            Action::Lint => self.run_command(CommandKind::Lint, tx),
            Action::Upgrade => self.upgrade(tx),
            Action::JustPrompt => self.open_recipe_prompt(tx),
            Action::Search => self.fuzzy = Some(FuzzySearch::default()),
            Action::ActiveSessions => self.open_active_sessions(),
            Action::Refresh => self.request_project_scan(tx),
            Action::OpenWindowPrefix => self.begin_window_shortcut(),
            Action::WindowDigit(index) => {
                if waiting_for_digit {
                    self.activate_window(index);
                }
            }
        }
        ControlFlow::Continue(())
    }

    /// True when Up/Down are plain navigation, with no modal state intercepting them.
    fn can_coalesce_navigation(&self) -> bool {
        !self.tree.initializing
            && self.recipes.prompt.is_none()
            && self.fuzzy.is_none()
            && self.active_sessions.is_none()
            && self.error_popup.is_none()
            && !self.sessions.tmux_warning
            && self.sessions.confirmation.is_none()
            && !self.sessions.open_window_pending
    }
}

fn nav_step(event: &AppEvent) -> Option<i32> {
    let AppEvent::Input(TerminalInput::Key(key)) = event else { return None };
    match Action::from_key(key.code)? {
        Action::Up => Some(-1),
        Action::Down => Some(1),
        _ => None,
    }
}

/// Merge consecutive arrow keys, retaining the first unrelated event for the next draw.
fn coalesce_navigation(
    mut delta: i32,
    rx: &mut Receiver<AppEvent>,
    stash: &mut Option<AppEvent>,
) -> i32 {
    while let Ok(next) = rx.try_recv() {
        let Some(step) = nav_step(&next) else {
            *stash = Some(next);
            break;
        };
        delta += step;
    }
    delta
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{ActiveSessions, Confirmation, RecipePrompt, commands::CommandPopup};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn key(code: KeyCode) -> AppEvent {
        AppEvent::Input(TerminalInput::Key(KeyEvent::new(code, KeyModifiers::NONE)))
    }

    fn test_state() -> AppState {
        AppState::with_repositories(
            "/home/test".into(),
            Vec::new(),
            Default::default(),
            Default::default(),
            None,
        )
    }

    fn send(state: &mut AppState, event: AppEvent, logo: bool) -> ControlFlow<()> {
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        state.dispatch(event, logo, tx)
    }

    fn press(state: &mut AppState, code: KeyCode) {
        assert!(send(state, key(code), false).is_continue());
    }

    fn deliver_refresh(state: &mut AppState, logo: bool) {
        state.sessions.refresh_pending = true;
        let result = TaskResult::SessionsLoaded {
            generation: state.sessions.refresh_generation,
            result: Ok(Vec::new()),
        };
        assert!(send(state, AppEvent::Background(result), logo).is_continue());
        assert!(!state.sessions.refresh_pending);
    }

    #[test]
    fn startup_receives_results_and_only_quit_exits() {
        let mut state = test_state();
        for (initializing, logo) in [(true, false), (false, true)] {
            state.tree.initializing = initializing;
            deliver_refresh(&mut state, logo);
            assert!(send(&mut state, key(KeyCode::Esc), logo).is_continue());
            assert!(send(&mut state, key(KeyCode::Char('q')), logo).is_break());
        }
    }

    #[test]
    fn popup_keys_and_background_results_are_independent() {
        let mut state = test_state();
        state.sessions.tmux_warning = true;
        deliver_refresh(&mut state, false);
        assert!(state.sessions.tmux_warning);
        assert!(send(&mut state, key(KeyCode::Char('q')), false).is_break());
        press(&mut state, KeyCode::Esc);
        assert!(!state.sessions.tmux_warning);

        state.sessions.confirmation = Some(Confirmation::StopSession {
            name: "test".into(),
            id: "$1".into(),
            path: state.tree.selected.clone(),
        });
        deliver_refresh(&mut state, false);
        assert!(state.sessions.confirmation.is_some());
        press(&mut state, KeyCode::Char('q'));
        assert!(state.sessions.confirmation.is_none());

        state.active_sessions = Some(ActiveSessions { selected: 0 });
        deliver_refresh(&mut state, false);
        assert!(state.active_sessions.is_some());
        press(&mut state, KeyCode::Char('q'));
        assert!(state.active_sessions.is_none());

        state.fuzzy = Some(FuzzySearch::default());
        deliver_refresh(&mut state, false);
        press(&mut state, KeyCode::Char('q'));
        assert_eq!(state.fuzzy.as_ref().unwrap().query, "q");
        press(&mut state, KeyCode::Esc);
        assert!(state.fuzzy.is_none());

        state.recipes.prompt =
            Some(RecipePrompt::new(state.tree.selected.clone(), "justfile".into(), 0, None));
        deliver_refresh(&mut state, false);
        press(&mut state, KeyCode::Char('q'));
        assert_eq!(state.recipes.prompt.as_ref().unwrap().input, "q");
        press(&mut state, KeyCode::Esc);
        assert!(state.recipes.prompt.is_none());
    }

    #[test]
    fn navigation_batch_stops_at_a_background_result() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let mut stash = None;
        for code in [KeyCode::Down, KeyCode::Down, KeyCode::Up] {
            tx.try_send(key(code)).unwrap();
        }
        tx.try_send(AppEvent::Background(TaskResult::UpdateChecked { update: None })).unwrap();
        tx.try_send(key(KeyCode::Up)).unwrap();
        assert_eq!(coalesce_navigation(1, &mut rx, &mut stash), 2);
        assert!(matches!(stash, Some(AppEvent::Background(TaskResult::UpdateChecked { .. }))));
        assert_eq!(nav_step(&rx.try_recv().unwrap()), Some(-1));
    }

    #[test]
    fn quit_dismisses_the_topmost_popup_before_exiting() {
        let mut state = test_state();
        state.error_popup = Some("Settings error".into());
        state.commands.popup = Some(CommandPopup {
            title: "Test".into(),
            output: String::new(),
            scroll: 0,
            follow: true,
            success: None,
        });
        deliver_refresh(&mut state, false);
        assert!(state.error_popup.is_some());
        press(&mut state, KeyCode::Char('q'));
        assert!(state.error_popup.is_none());

        let output = TaskResult::CommandOutput { generation: 0, output: "once".into() };
        assert!(send(&mut state, AppEvent::Background(output), false).is_continue());
        assert_eq!(state.commands.popup.as_ref().unwrap().output, "once");
        press(&mut state, KeyCode::Char('q'));
        assert!(state.commands.popup.is_none());
        assert!(send(&mut state, key(KeyCode::Char('q')), false).is_break());
    }
}
