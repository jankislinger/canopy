use super::AppState;
use super::search::FuzzySearch;
use crate::action::Action;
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
        rx: &mut Receiver<Action>,
        tx: Sender<Action>,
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
                let _ = cache_tx.send(Action::ProjectsCached { repositories }).await;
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
        // Actions pulled from the channel while coalescing navigation keys.
        let mut stash: Option<Action> = None;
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
                action = async {
                    match stash.take() {
                        Some(action) => Some(action),
                        None => rx.recv().await,
                    }
                } => {
                    let action = match action {
                        Some(Action::Key(key)) => {
                            if self.recipes.prompt.is_some() {
                                self.handle_recipe_key(key, tx.clone());
                                continue;
                            }
                            if self.fuzzy.is_some() {
                                self.handle_fuzzy_key(key, tx.clone());
                                continue;
                            }
                            if self.active_sessions.is_some() {
                                self.handle_active_sessions_key(key, tx.clone());
                                continue;
                            }
                            let Some(action) = Action::from_key(key.code) else { continue; };
                            if matches!(action, Action::Up | Action::Down)
                                && self.can_coalesce_navigation()
                            {
                                // Merge queued Up/Down presses into one move so a key-repeat
                                // backlog cannot keep scrolling after the key is released.
                                let mut delta = nav_step(&action);
                                while let Ok(next) = rx.try_recv() {
                                    match next {
                                        Action::Key(key)
                                            if matches!(
                                                Action::from_key(key.code),
                                                Some(Action::Up | Action::Down)
                                            ) =>
                                        {
                                            delta += nav_step(&Action::from_key(key.code).unwrap());
                                        }
                                        other => {
                                            stash = Some(other);
                                            break;
                                        }
                                    }
                                }
                                if let Some(popup) = self.commands.popup.as_mut() {
                                    popup.scroll(delta.clamp(i16::MIN as i32, i16::MAX as i32) as i16);
                                } else {
                                    self.tree.move_selection(delta, &self.settings);
                                    self.preview_selection();
                                    selection_deadline = Some(
                                        time::Instant::now() + Duration::from_millis(120),
                                    );
                                }
                                continue;
                            }
                            Some(action)
                        }
                        action => action,
                    };
                    let Some(action) = action else { break; };
                    if self.dispatch(action, startup_logo_visible, tx.clone()).is_break() {
                        break;
                    }
                }
                _ = sessions_tick.tick() => self.sessions.request_refresh(tx.clone()),
            }
        }
        Ok(())
    }

    fn dispatch(
        &mut self,
        action: Action,
        startup_logo_visible: bool,
        tx: Sender<Action>,
    ) -> ControlFlow<()> {
        if self.tree.initializing || startup_logo_visible {
            if matches!(action, Action::Quit) {
                return ControlFlow::Break(());
            }
            let _ = self.handle_background_action(action, tx);
        } else if self.error_popup.is_some() {
            match action {
                Action::Quit | Action::Cancel | Action::Open => self.error_popup = None,
                action => {
                    let _ = self.handle_background_action(action, tx);
                }
            }
        } else if self.sessions.tmux_warning {
            match action {
                Action::Quit => return ControlFlow::Break(()),
                Action::Cancel | Action::Open => self.sessions.tmux_warning = false,
                action => {
                    let _ = self.handle_background_action(action, tx);
                }
            }
        } else if self.sessions.confirmation.is_some() {
            self.handle_confirmation_action(action, tx);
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
                action => {
                    let _ = self.handle_background_action(action, tx);
                }
            }
        } else {
            return self.handle_tree_action(action, tx);
        }
        ControlFlow::Continue(())
    }

    fn handle_tree_action(&mut self, action: Action, tx: Sender<Action>) -> ControlFlow<()> {
        let Some(action) = self.handle_window_shortcut(action) else {
            return ControlFlow::Continue(());
        };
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
            action => {
                let _ = self.handle_background_action(action, tx);
            }
        }
        ControlFlow::Continue(())
    }

    /// True when Up/Down are plain navigation, with no modal state intercepting them.
    fn can_coalesce_navigation(&self) -> bool {
        !self.tree.initializing
            && self.error_popup.is_none()
            && !self.sessions.tmux_warning
            && self.sessions.confirmation.is_none()
            && !self.sessions.open_window_pending
    }
}

fn nav_step(action: &Action) -> i32 {
    if matches!(action, Action::Up) { -1 } else { 1 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::commands::CommandPopup;

    #[test]
    fn quit_dismisses_the_topmost_popup_before_exiting() {
        let mut state = AppState::with_repositories(
            "/home/test".into(),
            Vec::new(),
            Default::default(),
            Default::default(),
            Some("Settings error".into()),
        );
        state.commands.popup = Some(CommandPopup {
            title: "Test".into(),
            output: String::new(),
            scroll: 0,
            follow: true,
            success: None,
        });
        let (tx, _rx) = tokio::sync::mpsc::channel(1);

        assert!(state.dispatch(Action::Quit, false, tx.clone()).is_continue());
        assert!(state.error_popup.is_none());
        assert!(state.commands.popup.is_some());

        assert!(state.dispatch(Action::Quit, false, tx.clone()).is_continue());
        assert!(state.commands.popup.is_none());
        assert!(state.dispatch(Action::Quit, false, tx).is_break());
    }
}
