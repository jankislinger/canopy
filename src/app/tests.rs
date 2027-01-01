use super::commands::{CommandPopup, send_command_output};
use super::{AppState, Confirmation, RecipePrompt, SessionWork};
use crate::action::{Action, AppEvent, CommandTask, TaskResult, TerminalInput};
use crate::backend::runner::CommandCancellation;
use crate::backend::sessions::{Session, SessionBackend};
use crate::backend::update::UpdateInfo;
use crate::backend::{Project, ProjectKind, Repository};
use crate::config::{DirectoryOverride, DisplayMode, Settings};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use tokio::time::Duration;

fn tree() -> (PathBuf, Vec<Repository>, PathBuf, PathBuf) {
    let home = PathBuf::from("/home/test");
    let repository = home.join("my-repo");
    let intermediate = repository.join("python_libs");
    let project = intermediate.join("my-lib");
    let repositories = vec![Repository {
        path: repository.clone(),
        projects: vec![
            Project::new(repository.clone(), vec![ProjectKind::Git], None),
            Project::new(project.clone(), vec![ProjectKind::Python], None),
        ],
    }];
    (home, repositories, intermediate, project)
}

#[tokio::test]
async fn active_sessions_popup_lists_running_projects_and_selects_one() {
    let (home, repositories, intermediate, project) = tree();
    let repository = home.join("my-repo");
    let mut settings = Settings::default();
    settings.directory_overrides.insert(
        intermediate.clone(),
        DirectoryOverride { display: Some(DisplayMode::Hidden), ..Default::default() },
    );
    let mut state = AppState::with_repositories(
        home,
        repositories,
        SessionBackend::new("/nonexistent-canopy-test-tmux"),
        settings,
        None,
    );
    state.tree.selected = repository.clone();
    state.sessions.items = vec![
        Session {
            id: "$1".into(),
            name: Session::name_for_path(&repository),
            attached_clients: 0,
            working_directory: repository.clone(),
            windows: vec![],
        },
        Session {
            id: "$1".into(),
            name: Session::name_for_path(&project),
            attached_clients: 2,
            working_directory: project.clone(),
            windows: vec![crate::backend::sessions::Window {
                index: 1,
                id: "@1".into(),
                name: "editor".into(),
                active: true,
                pane_count: 1,
                command: "nvim".into(),
                working_directory: project.clone(),
            }],
        },
        Session {
            id: "$1".into(),
            name: "unrelated".into(),
            attached_clients: 1,
            working_directory: PathBuf::from("/tmp/other"),
            windows: vec![],
        },
    ];
    state.open_active_sessions();
    assert_eq!(
        state
            .active_session_projects()
            .iter()
            .map(|project| project.display.as_str())
            .collect::<Vec<_>>(),
        ["my-repo", "my-repo/python_libs/my-lib"]
    );
    assert_eq!(state.active_sessions.as_ref().unwrap().selected, 0);
    let (tx, _rx) = tokio::sync::mpsc::channel(8);
    state.handle_active_sessions_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), tx.clone());
    assert_eq!(state.active_sessions.as_ref().unwrap().selected, 1);
    state.handle_active_sessions_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), tx);
    assert!(state.active_sessions.is_none());
    assert_eq!(state.tree.selected, project);
    assert!(state.tree.show_hidden);
}

#[tokio::test]
async fn window_shortcut_preserves_tmux_indices_and_cancels_on_navigation() {
    let (home, repositories, _, _) = tree();
    let mut state = AppState::with_repositories(
        home,
        repositories,
        SessionBackend::new("/nonexistent-canopy-test-tmux"),
        Settings::default(),
        None,
    );
    state.sessions.items.push(Session {
        id: "$1".into(),
        name: Session::name_for_path(&state.tree.selected),
        attached_clients: 0,
        working_directory: state.tree.selected.clone(),
        windows: vec![crate::backend::sessions::Window {
            index: 3,
            id: "@42".into(),
            name: "agent".into(),
            active: true,
            pane_count: 1,
            command: "codex".into(),
            working_directory: state.tree.selected.clone(),
        }],
    });
    let (tx, _rx) = tokio::sync::mpsc::channel(8);
    let press = |state: &mut AppState, code| {
        let event = AppEvent::Input(TerminalInput::Key(KeyEvent::new(code, KeyModifiers::NONE)));
        assert!(state.dispatch(event, false, tx.clone()).is_continue());
    };
    press(&mut state, KeyCode::Char('o'));
    assert!(state.sessions.open_window_pending);
    let result = TaskResult::JustRecipesLoaded {
        generation: state.selection_generation,
        path: state.tree.selected.clone(),
        result: Ok(Some("test".into())),
    };
    assert!(state.dispatch(AppEvent::Background(result), false, tx.clone()).is_continue());
    assert_eq!(state.recipes.listing, Some(Ok("test".into())));
    assert!(
        state.dispatch(AppEvent::Input(TerminalInput::Resize), false, tx.clone()).is_continue()
    );
    assert!(state.sessions.open_window_pending);
    press(&mut state, KeyCode::Char('1'));
    assert!(!state.sessions.open_window_pending);
    assert!(state.status.starts_with("No window 1"));
    press(&mut state, KeyCode::Char('o'));
    press(&mut state, KeyCode::Esc);
    assert!(!state.sessions.open_window_pending);
    assert!(state.status.is_empty());
    press(&mut state, KeyCode::Char('o'));
    press(&mut state, KeyCode::Down);
    assert!(!state.sessions.open_window_pending);
    state.sessions.items.clear();
    press(&mut state, KeyCode::Char('o'));
    assert!(state.status.starts_with("No running session"));
}

#[test]
fn just_listing_rejects_stale_results_and_clears_when_justfile_is_missing() {
    let (home, repositories, _, _) = tree();
    let mut state = AppState::with_repositories(
        home,
        repositories,
        SessionBackend::default(),
        Settings::default(),
        None,
    );
    state.selection_generation = 5;
    state.recipes.listing = Some(Ok("current".into()));
    let (tx, _rx) = tokio::sync::mpsc::channel(8);
    for (generation, path) in [(4, state.tree.selected.clone()), (5, state.tree.home.join("other"))]
    {
        state.handle_task_result(
            TaskResult::JustRecipesLoaded { generation, path, result: Ok(Some("stale".into())) },
            tx.clone(),
        );
        assert_eq!(state.recipes.listing, Some(Ok("current".into())));
    }
    state.handle_task_result(
        TaskResult::JustRecipesLoaded {
            generation: 5,
            path: state.tree.selected.clone(),
            result: Ok(None),
        },
        tx,
    );
    assert!(state.recipes.listing.is_none());
}

#[test]
fn recipe_prompt_edits_text_instead_of_triggering_project_shortcuts() {
    let (home, repositories, _, _) = tree();
    let mut state = AppState::with_repositories(
        home,
        repositories,
        SessionBackend::default(),
        Settings::default(),
        None,
    );
    let selected = state.tree.selected.clone();
    state.recipes.prompt = Some(RecipePrompt::new(
        selected.clone(),
        selected.join("justfile"),
        0,
        Some("  test\n  lint".into()),
    ));
    let (tx, _rx) = tokio::sync::mpsc::channel(8);
    for character in "qtlé".chars() {
        state.handle_recipe_key(
            KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE),
            tx.clone(),
        );
    }
    for code in [
        KeyCode::Left,
        KeyCode::Backspace,
        KeyCode::Char('-'),
        KeyCode::Right,
        KeyCode::Home,
        KeyCode::Delete,
    ] {
        state.handle_recipe_key(KeyEvent::new(code, KeyModifiers::NONE), tx.clone());
    }
    assert_eq!(state.recipes.prompt.as_ref().unwrap().input, "t-é");
    state.handle_recipe_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE), tx.clone());
    state.handle_recipe_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE), tx.clone());
    assert_eq!(state.recipes.prompt.as_ref().unwrap().input, "t-");
    state.handle_recipe_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), tx.clone());
    assert_eq!(state.tree.selected, selected);
    assert!(state.recipes.prompt.as_ref().unwrap().selected.is_none());
    state.handle_recipe_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), tx.clone());
    assert!(state.recipes.prompt.as_ref().unwrap().error.is_some());
    assert!(state.commands.popup.is_none());
    state.handle_recipe_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL), tx.clone());
    state.handle_recipe_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), tx.clone());
    assert_eq!(state.recipes.prompt.as_ref().unwrap().selected, Some(0));
    state.handle_recipe_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), tx.clone());
    state.handle_recipe_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE), tx.clone());
    assert_eq!(state.recipes.prompt.as_ref().unwrap().arguments, "x");
    assert!(state.recipes.prompt.as_ref().unwrap().input.is_empty());
    state.handle_recipe_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), tx);
    assert!(state.recipes.prompt.is_none());
}

#[test]
fn recipe_picker_uses_stable_order_and_name_highlights() {
    let scenarios = [
        (
            "  check # Run tests and lint\n  lint # Lint\n  test # Run tests",
            "te",
            0,
            0,
            Some("test"),
        ),
        ("  check # Run tests and lint\n  test # Run tests", "test", 0, 0, Some("test")),
        (
            "  check # Run tests and lint\n  lint # Lint\n  test # Run tests",
            "t",
            0,
            0,
            Some("test"),
        ),
        ("  check # Run tests\n  test-unit\n  test", "t", 0, 1, Some("test-unit")),
        ("  test-unit\n  test\n  test-integration", "test", 0, 1, Some("test-integration")),
        (
            "  build # Compile application\n  check # Run tests and lint\n  test # Run tests",
            "run tests",
            0,
            0,
            Some("check"),
        ),
        (
            "  alpha # apples\n  bravo # bananas\n  charlie # apples\n  delta # bananas\n  echo # apples",
            "apls",
            3,
            0,
            Some("charlie"),
        ),
        ("  deploy target\n  deploy-preview", "deploy staging", 0, 0, None),
    ];
    for (listing, query, before, after, expected) in scenarios {
        let (home, repositories, _, _) = tree();
        let mut state = AppState::with_repositories(
            home,
            repositories,
            SessionBackend::default(),
            Settings::default(),
            None,
        );
        state.recipes.prompt = Some(RecipePrompt::new(
            state.tree.selected.clone(),
            state.tree.selected.join("justfile"),
            0,
            Some(listing.into()),
        ));
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        let down = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
        for _ in 0..before {
            state.handle_recipe_key(down, tx.clone());
        }
        for character in query.chars() {
            state.handle_recipe_key(
                KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE),
                tx.clone(),
            );
        }
        for _ in 0..after {
            state.handle_recipe_key(down, tx.clone());
        }
        // Moving the text cursor must not undo a manual recipe selection.
        state.handle_recipe_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE), tx.clone());
        let prompt = state.recipes.prompt.as_ref().unwrap();
        let matches = prompt.filtered_recipes();
        assert!(
            matches.windows(2).all(|pair| pair[0].1.name <= pair[1].1.name),
            "filter must not reorder matches by relevance: {query}"
        );
        let selected = matches.iter().find(|(index, _)| Some(*index) == prompt.selected);
        assert_eq!(selected.map(|(_, recipe)| recipe.name.as_str()), expected, "query: {query}");
        if let Some(expected) = expected {
            assert_eq!(
                crate::backend::just::recipe_command(&prompt.justfile, &selected.unwrap().1.name)
                    .unwrap()
                    .last()
                    .unwrap(),
                expected
            );
        } else {
            state.handle_recipe_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), tx);
            assert!(state.commands.popup.is_none());
            assert!(state.recipes.prompt.as_ref().unwrap().error.is_some());
        }
    }
}

#[test]
fn exact_match_is_highlighted_when_recipes_finish_loading() {
    let mut prompt = RecipePrompt::new(
        PathBuf::from("/tmp/project"),
        PathBuf::from("/tmp/project/justfile"),
        0,
        None,
    );
    prompt.input = "TEST".into();
    prompt.cursor = prompt.input.len();
    prompt.update_listing(Some("  check # Run tests\n  test # Run tests".into()));
    assert_eq!(
        prompt
            .filtered_recipes()
            .iter()
            .map(|(_, recipe)| recipe.name.as_str())
            .collect::<Vec<_>>(),
        ["check", "test"]
    );
    assert_eq!(prompt.selected, Some(1));
    prompt.move_recipe(-1);
    prompt.update_listing(Some("  check # Run tests\n  test # Run tests".into()));
    assert_eq!(prompt.selected, Some(0)); // Refresh must not undo arrow navigation.
}

#[test]
fn filtering_preserves_selection_or_moves_to_nearest_surviving_recipe_above() {
    let mut prompt = RecipePrompt::new(PathBuf::from("/tmp/project"), PathBuf::from("/tmp/project/justfile"), 0,
            Some("  alpha # apples\n  bravo # bananas\n  charlie # apples\n  delta # bananas\n  echo # apples".into()));
    for _ in 0..3 {
        prompt.move_recipe(1);
    }
    assert_eq!(prompt.selected, Some(3));
    prompt.input = "APLS".into();
    prompt.reconcile_selection();
    assert_eq!(
        prompt.filtered_recipes().iter().map(|(index, _)| *index).collect::<Vec<_>>(),
        [0, 2, 4]
    );
    assert_eq!(prompt.selected, Some(2));
    prompt.input = "apls chrl".into();
    prompt.reconcile_selection();
    assert_eq!(prompt.selected, Some(2));
    prompt.input = "ech".into();
    prompt.reconcile_selection();
    assert_eq!(prompt.selected, Some(4)); // No match above: first surviving match.
    prompt.input.clear();
    prompt.reconcile_selection();
    assert_eq!(prompt.selected, Some(4)); // Broadening preserves the active recipe.
    prompt.input = "no recipe matches this".into();
    prompt.reconcile_selection();
    assert!(prompt.selected.is_none());
    prompt.move_recipe(-1);
    assert!(prompt.selected.is_none());
    prompt.input.clear();
    prompt.reconcile_selection();
    assert_eq!(prompt.selected, Some(0));
    prompt.move_recipe(-1);
    assert_eq!(prompt.selected, Some(0));
    prompt.move_recipe(1);
    assert_eq!(prompt.selected, Some(1));
    prompt.update_listing(Some("  alpha # apples\n  beta # new recipe\n  bravo # bananas".into()));
    assert_eq!(prompt.selected, Some(2)); // Refreshes preserve recipe identity.
}

#[tokio::test]
async fn initial_scan_opens_configured_tree_and_recovers_from_failure() {
    let (home, repositories, _, _) = tree();
    let mut state = AppState::with_repositories(
        home,
        Vec::new(),
        SessionBackend::default(),
        Settings::default(),
        None,
    );
    state.tree.initializing = true;
    state.tree.scan_pending = true;
    state.tree.scan_generation = 1;
    let (tx, _rx) = tokio::sync::mpsc::channel(8);
    state.handle_task_result(
        TaskResult::ProjectsLoaded { generation: 0, result: Ok(Vec::new()) },
        tx.clone(),
    );
    assert!(state.tree.initializing);
    state.handle_task_result(
        TaskResult::ProjectsLoaded { generation: 1, result: Ok(repositories) },
        tx.clone(),
    );
    assert!(!state.tree.initializing);
    assert!(!state.tree.scan_pending);
    assert_eq!(state.tree.expanded, state.tree.initially_expanded_directories(&state.settings));
    assert!(!state.tree.repositories.is_empty());
    state.tree.initializing = true;
    state.handle_task_result(
        TaskResult::ProjectsLoaded { generation: 1, result: Err("unavailable".into()) },
        tx,
    );
    assert!(!state.tree.initializing);
    assert!(state.status.contains("unavailable"));
}

#[tokio::test]
async fn successful_upgrade_asks_for_restart_and_hides_the_upgrade() {
    let mut state = AppState::with_repositories(
        PathBuf::from("/home/test"),
        Vec::new(),
        SessionBackend::default(),
        Settings::default(),
        None,
    );
    let (tx, _rx) = tokio::sync::mpsc::channel(8);
    let update = || Some(UpdateInfo { latest: "abcdef1".into(), ahead_by: 1 });
    let finished = |generation, success| TaskResult::CommandFinished {
        generation,
        command: CommandTask::Upgrade,
        output: "Installed\n".into(),
        success,
    };
    state.handle_task_result(TaskResult::UpdateChecked { update: update() }, tx.clone());
    state.commands.generation = 1;
    state.handle_task_result(finished(1, false), tx.clone());
    assert!(state.version.update.is_some() && !state.version.upgraded);
    state.handle_task_result(finished(0, true), tx.clone());
    assert!(state.version.update.is_some() && !state.version.upgraded);
    state.handle_task_result(finished(1, true), tx.clone());
    assert!(state.version.update.is_none() && state.version.upgraded);
    assert!(state.commands.popup.as_ref().unwrap().output.contains("start it again"));
    state.handle_task_result(TaskResult::UpdateChecked { update: update() }, tx);
    assert!(state.version.update.is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn confirmation_blocks_navigation_and_stops_the_original_session() {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        time::{SystemTime, UNIX_EPOCH},
    };
    let temp = std::env::temp_dir().join(format!(
        "canopy-confirm-test-{}",
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
    ));
    fs::create_dir_all(&temp).unwrap();
    let executable = temp.join("tmux");
    fs::write(
        &executable,
        r#"#!/bin/sh
case "$1" in
    list-sessions) if [ ! -f "$0.stopped" ]; then cat "$0.list"; fi ;;
    kill-session)
        touch "$0.waiting"
        for i in $(seq 1 300); do
            if [ -f "$0.release" ]; then
                printf '%s' "$3" > "$0.stopped"
                exit 0
            fi
            sleep 0.01
        done
        exit 1 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    let (home, repositories, _, project) = tree();
    let mut state = AppState::with_repositories(
        home,
        repositories,
        SessionBackend::new(executable),
        Settings::default(),
        None,
    );
    state.sessions.items.push(Session {
        id: "$1".into(),
        name: Session::name_for_path(&state.tree.selected),
        attached_clients: 0,
        working_directory: state.tree.selected.clone(),
        windows: Vec::new(),
    });
    let name = &state.sessions.items[0].name;
    fs::write(temp.join("tmux.list"), format!("$1\t{name}\t{name}\t0\t/tmp\n")).unwrap();
    state.request_stop_session();
    let original = state.tree.selected.clone();
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    state.handle_confirmation_action(Action::Down, tx.clone());
    state.handle_confirmation_action(Action::Start, tx.clone());
    assert_eq!(state.tree.selected, original);
    assert_eq!(
        state.sessions.confirmation,
        Some(Confirmation::StopSession {
            name: Session::name_for_path(&original),
            id: "$1".into(),
            path: original
        })
    );
    // A background refresh may change selection even while the prompt is open.
    state.tree.selected = project;
    let old_generation = state.sessions.refresh_generation;
    state.handle_confirmation_action(Action::Confirm, tx.clone());
    assert!(state.sessions.confirmation.is_none());
    tokio::time::timeout(Duration::from_secs(2), async {
        while !temp.join("tmux.waiting").exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();

    // While the backend waits, input can still open a prompt and draw a frame.
    let key = KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE);
    assert!(
        state.dispatch(AppEvent::Input(TerminalInput::Key(key)), false, tx.clone()).is_continue()
    );
    assert!(state.status.starts_with("No running session"));
    let latest_status = state.status.clone();
    for c in "/zzz".chars() {
        let key = KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
        assert!(
            state
                .dispatch(AppEvent::Input(TerminalInput::Key(key)), false, tx.clone())
                .is_continue()
        );
    }
    assert!(state.fuzzy_results().is_empty());
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    terminal.draw(|frame| crate::ui::draw(frame, &state, &mut Default::default())).unwrap();
    let text: String =
        terminal.backend().buffer().content.iter().map(|cell| cell.symbol()).collect();
    assert!(text.contains("/ zzz"));
    assert!(rx.try_recv().is_err());
    let old_sessions = state.sessions.items.clone();
    fs::write(temp.join("tmux.release"), "").unwrap();
    let event = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await.unwrap().unwrap();
    assert!(state.dispatch(event, false, tx.clone()).is_continue());
    assert_eq!(state.status, latest_status);
    assert!(state.sessions.items.is_empty());
    state.handle_task_result(
        TaskResult::SessionsLoaded { generation: old_generation, result: Ok(old_sessions) },
        tx,
    );
    assert!(state.sessions.items.is_empty());
    assert_eq!(fs::read_to_string(temp.join("tmux.stopped")).unwrap(), "$1");
    assert!(state.sessions.confirmation.is_none());
    fs::remove_dir_all(temp).unwrap();
}

#[test]
fn cancelled_output_delivery_does_not_block_on_a_full_action_channel() {
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    tx.try_send(AppEvent::Input(TerminalInput::Resize)).unwrap();
    let cancellation = CommandCancellation::new();
    let flag = cancellation.flag();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        done_tx.send(send_command_output(&tx, 1, "output".into(), &flag)).unwrap();
    });
    drop(cancellation);
    assert!(!done_rx.recv_timeout(Duration::from_secs(2)).unwrap());
}

#[test]
fn closing_popup_cancels_the_command_and_rejects_late_output() {
    let (home, repositories, _, _) = tree();
    let mut state = AppState::with_repositories(
        home,
        repositories,
        SessionBackend::new("/nonexistent-canopy-test-tmux"),
        Settings::default(),
        None,
    );
    let cancellation = CommandCancellation::new();
    let flag = cancellation.flag();
    state.commands.cancellation = Some(cancellation);
    state.commands.popup = Some(CommandPopup {
        title: "Test".into(),
        output: String::new(),
        scroll: 0,
        follow: true,
        success: None,
    });
    state.commands.close();
    assert!(flag.load(Ordering::Relaxed));
    let (tx, _rx) = tokio::sync::mpsc::channel(8);
    state.handle_task_result(
        TaskResult::CommandFinished {
            generation: 0,
            command: CommandTask::Project(crate::backend::commands::CommandKind::Test),
            output: "late".into(),
            success: true,
        },
        tx,
    );
    assert!(state.commands.popup.is_none());
}

#[test]
fn collapsed_override_starts_closed() {
    let (home, repositories, intermediate, _) = tree();
    let mut settings = Settings::default();
    settings.directory_overrides.insert(
        intermediate.clone(),
        DirectoryOverride { display: Some(DisplayMode::Collapsed), ..Default::default() },
    );

    let state = AppState::with_repositories(
        home.clone(),
        repositories,
        SessionBackend::new("/nonexistent-canopy-test-tmux"),
        settings,
        None,
    );
    let expanded = state.tree.expanded;
    assert!(!expanded.contains(&intermediate));
    assert!(expanded.contains(&home.join("my-repo")));
}

#[test]
fn hidden_override_hides_subtree_until_revealed() {
    let (home, repositories, intermediate, project) = tree();
    let mut settings = Settings::default();
    settings.directory_overrides.insert(
        intermediate.clone(),
        DirectoryOverride { display: Some(DisplayMode::Hidden), ..Default::default() },
    );
    let mut state = AppState::with_repositories(
        home,
        repositories,
        SessionBackend::new("/nonexistent-canopy-test-tmux"),
        settings,
        None,
    );
    let concealed = state.tree.visible_rows(&state.settings);
    assert!(!concealed.iter().any(|row| row.path == intermediate || row.path == project));

    state.tree.show_hidden = true;
    let revealed = state.tree.visible_rows(&state.settings);
    assert!(revealed.iter().any(|row| row.path == intermediate && row.hidden));
    assert!(revealed.iter().any(|row| row.path == project && !row.hidden));
}

#[test]
fn enter_does_not_open_a_session_that_is_still_starting() {
    let (home, repositories, _, _) = tree();
    let repository = home.join("my-repo");
    let mut state = AppState::with_repositories(
        home,
        repositories,
        SessionBackend::new("/nonexistent-canopy-test-tmux"),
        Settings::default(),
        None,
    );
    state.tree.selected = repository.clone();
    state.sessions.items.push(Session {
        id: "$1".into(),
        name: Session::name_for_path(&repository),
        attached_clients: 0,
        working_directory: repository.clone(),
        windows: Vec::new(),
    });
    state.sessions.work.insert(repository, SessionWork::Open);
    state.status = "Starting my-repo".into();
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    state.begin_session(tx.clone(), true);
    assert_eq!(state.status, "Starting my-repo");
    assert!(state.sessions.work.values().any(|work| *work == SessionWork::Open));
    state.open_active_sessions();
    state.handle_active_sessions_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), tx);
    assert!(state.active_sessions.is_some());
    assert_eq!(state.status, "Starting my-repo");
}

#[test]
fn failed_listing_preserves_window_errors_and_never_switches_from_stale_data() {
    let created = crate::backend::sessions::CreatedSession {
        name: "my-repo".into(),
        errors: vec!["my-repo failed to open window agent: timed out".into()],
    };
    let backend = SessionBackend::new("/nonexistent-canopy-test-tmux");
    let error = super::sessions::finish_created(&backend, created, true).unwrap_err();
    assert!(error.contains("agent: timed out; multiplexer is not available"));
    assert!(!error.contains("cannot switch"));
}

#[cfg(unix)]
#[tokio::test]
async fn opening_a_project_stays_starting_until_every_window_is_attempted() {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        time::{SystemTime, UNIX_EPOCH},
    };
    let root = std::env::temp_dir().join(format!(
        "canopy-start-test-{}",
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
    ));
    let project = root.join("project");
    fs::create_dir_all(project.join(".git")).unwrap();
    let project = project.canonicalize().unwrap();
    let executable = root.join("tmux");
    let log = root.join("commands.log");
    let name = Session::name_for_path(&project);
    fs::write(
            &executable,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{log}'\ncase \"$1\" in\nnew-session) echo '$1' ;;\nlist-sessions) printf '$1\\t{name}\\t{name}\\t0\\t{project}\\n' ;;\nset-option) : ;;\nlist-windows) printf '{name}\\t0\\t@1\\t1\\t1\\tnvim\\teditor\\t{project}\\n' ;;\n*)\n  window=\n  prev=\n  for arg in \"$@\"; do\n    if [ \"$prev\" = -n ]; then window=\"$arg\"; fi\n    prev=\"$arg\"\n  done\n  if [ \"$window\" = agent ]; then echo agent failed >&2; exit 1; fi\n  ;;\nesac\n",
                log = log.display(),
                name = name,
                project = project.display(),
            ),
        )
        .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    let mut state = AppState::with_repositories(
        root.clone(),
        vec![Repository {
            path: project.clone(),
            projects: vec![Project::new(project.clone(), vec![ProjectKind::Git], None)],
        }],
        SessionBackend::new(&executable),
        Settings::default(),
        None,
    );
    state.tree.selected = project.clone();
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    state.begin_session(tx.clone(), true);
    assert_eq!(state.sessions.work.get(&project), Some(&SessionWork::Open));
    let status = state.status.clone();
    state.begin_session(tx.clone(), true);
    state.begin_session(tx.clone(), false);
    assert_eq!(state.status, status);
    assert_eq!(state.sessions.work.len(), 1);
    let action = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await.unwrap().unwrap();
    assert!(state.dispatch(action, false, tx).is_continue());
    assert!(!state.sessions.work.contains_key(&project));
    let project_name = project.file_name().unwrap().to_string_lossy();
    assert!(state.status.contains(&format!("{project_name} failed to open window agent")));
    let recorded = fs::read_to_string(&log).unwrap();
    assert!(
        recorded.contains("switch-client") || state.status.contains("cannot switch"),
        "status: {}\nlog:\n{recorded}",
        state.status
    );
    assert_eq!(state.sessions.items.len(), 1);
    assert_eq!(recorded.matches("new-session").count(), 1);
    let first_list = recorded.find("list-sessions").unwrap();
    let last_list = recorded.rfind("list-sessions").unwrap();
    assert!(recorded.find("select-window").unwrap() < first_list);
    assert!(first_list < last_list);
    if let Some(switch) = recorded.find("switch-client -t $1") {
        assert!(first_list < switch && switch < last_list);
    }
    assert!(recorded.contains("-n terminal"));
    assert!(recorded.contains("-n git"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn stale_git_results_do_not_clear_loading_for_a_new_selection() {
    let (home, repositories, _, project) = tree();
    let mut state = AppState::with_repositories(
        home,
        repositories,
        SessionBackend::default(),
        Settings::default(),
        None,
    );
    state.tree.selected = project.clone();
    state.preview_selection();
    let generation = state.selection_generation;
    state.preview_selection();
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    let response = |generation, path| TaskResult::GitStatusLoaded {
        generation,
        path,
        result: Err("unavailable".into()),
    };
    state.handle_task_result(response(generation, project.clone()), tx.clone());
    assert!(state.git.loading);
    state.handle_task_result(
        response(state.selection_generation, state.tree.home.clone()),
        tx.clone(),
    );
    assert!(state.git.loading);
    state.handle_task_result(response(state.selection_generation, project), tx);
    assert!(!state.git.loading);
}

#[test]
fn startup_keeps_project_root_separate_from_user_home() {
    let root = PathBuf::from("/work/projects");
    let home = PathBuf::from("/home/test");
    let state =
        AppState::new(root.clone(), home.clone(), Settings::default(), Some("bad settings".into()));
    assert_eq!(state.tree.home, root);
    assert_eq!(state.user_home, home);
    assert!(state.tree.initializing);
    assert_eq!(state.error_popup.as_deref(), Some("bad settings"));
    assert_eq!(state.version.build, crate::backend::update::BuildInfo::current());
}

#[test]
fn listing_errors_are_distinct_from_recipe_text() {
    let mut recipes = super::recipes::Recipes::default();
    let path = PathBuf::from("/project");
    recipes.finish(1, path.clone(), Err("just unavailable".into()), true);
    assert_eq!(recipes.listing, Some(Err("just unavailable".into())));
    let text = "Could not list recipes: example".to_string();
    recipes.finish(2, path, Ok(Some(text.clone())), true);
    assert_eq!(recipes.listing, Some(Ok(text)));
}

#[cfg(unix)]
#[tokio::test]
async fn queued_multiplexer_operations_keep_their_targets_and_order() {
    use std::{fs, os::unix::fs::PermissionsExt, process::Command};

    // Supply TMUX only to this test, without changing other tests' environment.
    const CHILD: &str = "CANOPY_TEST_QUEUED_OPERATIONS";
    if std::env::var_os(CHILD).is_none() {
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env(CHILD, "1")
            .env("TMUX", "test")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }

    let root = std::env::temp_dir().join(format!("canopy-queue-{}", std::process::id()));
    let project = root.join("repo");
    fs::create_dir_all(&project).unwrap();
    let project = project.canonicalize().unwrap();
    let name = Session::name_for_path(&project);
    let executable = root.join("tmux");
    fs::write(
        &executable,
        format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> "$0.log"
case "$1" in
    list-sessions) printf '$7\t{name}\t{name}\t1\t/tmp\n' ;;
    list-windows) printf '{name}\t3\t@42\t1\t1\tsh\tshell\t/tmp\n' ;;
    rename-window|new-window|switch-client) ;;
    *) exit 1 ;;
esac
"#
        ),
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    let mut state = AppState::with_repositories(
        root.clone(),
        vec![Repository {
            path: project.clone(),
            projects: vec![Project::new(project.clone(), vec![ProjectKind::Git], None)],
        }],
        SessionBackend::new(&executable),
        Settings::default(),
        None,
    );
    state.tree.selected = project.clone();
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    state.prepare_host(tx.clone());
    let event = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await.unwrap().unwrap();
    assert!(state.dispatch(event, false, tx.clone()).is_continue());
    assert_eq!(state.sessions.items.len(), 1);
    state.begin_session(tx.clone(), true);
    state.activate_window(3, tx.clone());
    state.open_host_window(tx.clone());
    let generation = state.sessions.refresh_generation;
    state.sessions.request_refresh(tx.clone());
    assert_eq!(generation, state.sessions.refresh_generation);
    state.tree.selected = root.clone();
    state.preview_selection();
    state.status = "New selection".into();
    for _ in 0..3 {
        let event = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await.unwrap().unwrap();
        assert!(state.dispatch(event, false, tx.clone()).is_continue());
        assert_eq!(state.status, "New selection");
    }
    assert!(state.sessions.pending.is_empty());
    let log = fs::read_to_string(root.join("tmux.log")).unwrap();
    assert!(log.starts_with("rename-window canopy\nlist-sessions"));
    let targets: Vec<_> = log
        .lines()
        .filter(|line| line.starts_with("switch-client") || line.starts_with("new-window"))
        .collect();
    assert_eq!(
        targets,
        [
            "switch-client -t $7",
            "switch-client -t $7:@42",
            &format!("new-window -n repo -c {}", project.display())
        ]
    );
    fs::remove_dir_all(root).unwrap();
}
