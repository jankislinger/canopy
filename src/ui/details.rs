use crate::app::{GitState, ProjectSession};
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};
use std::path::Path;

pub(super) fn details<'a>(
    path: &Path,
    git: &'a GitState,
    target: Option<ProjectSession<'a>>,
    label: &str,
    listing: Option<&'a Result<String, String>>,
) -> Paragraph<'a> {
    let mut lines = vec![Line::from(path.display().to_string())];
    if git.loading {
        lines.push(Line::from("Loading Git history..."));
    } else if let Some(status) = &git.status {
        let (indicator, description, color) = match status.working_tree {
            crate::backend::git::WorkingTree::Clean => ("✓", "clean", Color::Green),
            crate::backend::git::WorkingTree::ChangesOutsideProject => {
                ("●", "changes outside", Color::Yellow)
            }
            crate::backend::git::WorkingTree::ChangesInProject => {
                ("●", "changes in project", Color::Red)
            }
        };
        lines.push(Line::from(vec![
            Span::raw("branch: "),
            Span::styled(&status.branch, Style::default().add_modifier(Modifier::BOLD)),
            Span::raw("  "),
            Span::styled(format!("{indicator} {description}"), Style::default().fg(color)),
        ]));
        lines.push(Line::from(""));
        for commit in &status.commits {
            let foreground =
                if commit.authored_by_user { Color::Cyan } else { Color::Rgb(110, 135, 180) };
            let text_style = if commit.authored_by_user {
                Style::default()
            } else {
                Style::default().fg(Color::Gray)
            };
            lines.push(Line::from(vec![
                Span::styled(&commit.sha, Style::default().fg(foreground)),
                Span::styled(
                    format!("  {:<3}  {:<14} {}", commit.author, commit.age, commit.message),
                    text_style,
                ),
            ]));
        }
    } else {
        lines.push(Line::from("Not in a Git repository"));
    }
    if let Some(ProjectSession { name, session, work }) = target
        && (work.is_some() || session.is_some())
    {
        let session_state = if let Some(work) = work {
            work.status().to_owned()
        } else if let Some(session) = session
            && session.attached_clients > 0
        {
            format!("attached ({} clients)", session.attached_clients)
        } else {
            "running".into()
        };
        lines.push(Line::from(""));
        lines.push(Line::from(format!("{}: {session_state} · {name}", label)));
        for window in session.map(|session| session.windows.as_slice()).unwrap_or(&[]) {
            lines.push(Line::from(vec![
                Span::styled(
                    format!(
                        "  {}: {}{}",
                        window.index,
                        window.name,
                        if window.active { " *" } else { "" }
                    ),
                    if window.active { Style::default().fg(Color::Cyan) } else { Style::default() },
                ),
                Span::raw(format!(
                    " · {} {} · {}",
                    window.pane_count,
                    if window.pane_count == 1 { "pane" } else { "panes" },
                    window.command
                )),
            ]));
        }
    }
    if let Some(listing) = listing {
        lines.push(Line::from(""));
        lines.push(Line::from("Just recipes:"));
        match listing {
            Ok(listing) => lines.extend(listing.lines().map(Line::from)),
            Err(error) => lines.push(Line::from(format!("  Could not list recipes: {error}"))),
        }
    }
    Paragraph::new(lines).block(Block::bordered().title("Details"))
}

#[cfg(test)]
mod tests {
    use crate::ui::fixtures::test_state;
    use crate::{
        app::{AppState, SessionWork},
        backend::{Project, ProjectKind, Repository},
        ui::draw,
    };
    use ratatui::{Terminal, backend::TestBackend};

    fn details(s: &AppState) -> ratatui::widgets::Paragraph<'_> {
        super::details(
            &s.tree.selected,
            &s.git,
            s.selected_project_session(),
            s.sessions.label(),
            s.recipes.listing.as_ref(),
        )
    }

    #[test]
    fn details_renders_six_characters_for_every_commit_sha() {
        let state = test_state();
        let backend = TestBackend::new(100, 10);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| frame.render_widget(details(&state), frame.area())).unwrap();

        let buffer = terminal.backend().buffer();
        for (y, expected) in [(4, "123456"), (5, "abcdef")] {
            let rendered: String = (1..7).map(|x| buffer[(x, y)].symbol()).collect();
            assert_eq!(rendered, expected);
        }
    }

    #[test]
    fn details_shows_windows_for_running_and_attached_sessions() {
        use crate::backend::sessions::{Session, Window};
        let mut state = test_state();
        state.tree.repositories.push(Repository {
            path: state.tree.selected.clone(),
            projects: vec![Project::new(state.tree.selected.clone(), vec![ProjectKind::Git], None)],
        });
        state.sessions.items.push(Session {
            id: "$1".into(),
            name: Session::name_for_path(&state.tree.selected),
            attached_clients: 0,
            working_directory: state.tree.selected.clone(),
            windows: vec![Window {
                index: 3,
                id: "@42".into(),
                name: "agent".into(),
                active: true,
                pane_count: 2,
                command: "codex".into(),
                working_directory: state.tree.selected.clone(),
            }],
        });
        for clients in [0, 2] {
            state.sessions.items[0].attached_clients = clients;
            let mut terminal = Terminal::new(TestBackend::new(100, 16)).unwrap();
            terminal.draw(|frame| frame.render_widget(details(&state), frame.area())).unwrap();
            let text: String =
                terminal.backend().buffer().content.iter().map(|cell| cell.symbol()).collect();
            assert!(text.contains(if clients == 0 { "running" } else { "attached (2 clients)" }));
            assert!(text.contains("3: agent * · 2 panes · codex"));
            assert!(text.contains("123456"));
        }
    }

    #[test]
    fn starting_project_uses_a_distinct_indicator() {
        use crate::{
            app::ActiveSessions,
            backend::sessions::{Session, Window},
        };
        let mut state = test_state();
        state.tree.repositories.push(Repository {
            path: state.tree.selected.clone(),
            projects: vec![Project::new(state.tree.selected.clone(), vec![ProjectKind::Git], None)],
        });
        for ancestor in state.tree.selected.ancestors().skip(1) {
            state.tree.expanded.insert(ancestor.to_path_buf());
        }
        state.sessions.items.push(Session {
            id: "$1".into(),
            name: Session::name_for_path(&state.tree.selected),
            attached_clients: 2,
            working_directory: state.tree.selected.clone(),
            windows: vec![Window {
                index: 1,
                id: "@1".into(),
                name: "editor".into(),
                active: true,
                pane_count: 1,
                command: "nvim".into(),
                working_directory: state.tree.selected.clone(),
            }],
        });
        state.sessions.work.insert(state.tree.selected.clone(), SessionWork::Open);
        state.active_sessions = Some(ActiveSessions { selected: 0 });
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| draw(frame, &state, &mut Default::default())).unwrap();
        let text: String =
            terminal.backend().buffer().content.iter().map(|cell| cell.symbol()).collect();
        assert!(text.contains("◐  starting"), "{text}");
        assert!(text.contains("tmux:"));
        assert!(text.contains("tmux: starting"));
        assert!(!text.contains("attached"));
        assert!(text.contains("starting · 1 window"));
    }

    #[test]
    fn details_omits_missing_justfile_and_separates_recipe_listing_from_commits() {
        let mut state = test_state();
        let mut terminal = Terminal::new(TestBackend::new(100, 16)).unwrap();
        terminal.draw(|frame| frame.render_widget(details(&state), frame.area())).unwrap();
        let text: String =
            terminal.backend().buffer().content.iter().map(|cell| cell.symbol()).collect();
        assert!(!text.contains("Just recipes:"));

        state.recipes.listing =
            Some(Ok("  deploy target  # Deploy to target\n  test           # Run tests".into()));
        terminal.draw(|frame| frame.render_widget(details(&state), frame.area())).unwrap();
        let buffer = terminal.backend().buffer();
        let row = |y| (1..99).map(|x| buffer[(x, y)].symbol()).collect::<String>();
        assert!(row(5).contains("abcdef"));
        assert!(row(6).trim().is_empty());
        assert!(row(7).contains("Just recipes:"));
        assert!(row(8).contains("deploy target  # Deploy to target"));
        assert!(row(9).contains("test           # Run tests"));
    }
}
