use crate::{
    app::{ProjectTree, SessionWork, Sessions},
    backend::{ProjectKind, sessions::Session},
    config::Settings,
};
use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
    text::Line,
    widgets::{Block, List, ListItem, ListState},
};

fn session_status(
    work: Option<SessionWork>,
    session: Option<&Session>,
    compact: bool,
) -> &'static str {
    match work {
        Some(_) if compact => return "◐",
        Some(SessionWork::Restore) => return "◐ restoring",
        Some(SessionWork::Open | SessionWork::Start) => return "◐  starting",
        None => {}
    }
    match session {
        Some(_) if compact => "●",
        None if compact => "○",
        Some(session) if session.attached_clients > 0 => "●  attached",
        Some(_) => "●   running",
        None => "○   stopped",
    }
}

pub(super) fn draw(
    f: &mut ratatui::Frame,
    area: Rect,
    tree: &ProjectTree,
    settings: &Settings,
    sessions: &Sessions,
    state: &mut ListState,
) {
    let rows = tree.visible_rows(settings);
    let list_width = area.width.saturating_sub(2) as usize;
    // Budget for the widest visible project, including its depth below Home.
    // Use the longest status so attaching a client doesn't change the layout.
    let compact_status = rows
        .iter()
        .filter_map(|row| {
            let kinds = row.kinds.as_ref()?;
            let name = row.path.file_name().unwrap_or(row.path.as_os_str()).to_string_lossy();
            let labels = kinds.iter().map(ProjectKind::label).collect::<Vec<_>>().join(",");
            Some(
                3 + row.depth * 2
                    + Line::from(name.as_ref()).width()
                    + 1
                    + Line::from(format!("[{labels}]  ●  attached")).width(),
            )
        })
        .max()
        .unwrap_or(0)
        > list_width;
    let items = rows
        .iter()
        .map(|r| {
            let marker = match tree.expansion(&r.path) {
                Some(true) => "▾",
                Some(false) => "▸",
                None => " ",
            };
            let name = r.path.file_name().unwrap_or(r.path.as_os_str()).to_string_lossy();
            let session_status = r
                .kinds
                .as_ref()
                .map(|_| {
                    let project = sessions.for_project(&r.path);
                    session_status(project.work, project.session, compact_status)
                })
                .unwrap_or("");
            let mut left = format!(
                "{}{:indent$}{marker} {name}",
                if r.path == tree.selected { "›" } else { " " },
                "",
                indent = r.depth * 2
            );
            let labels = r
                .kinds
                .as_ref()
                .map(|kinds| kinds.iter().map(ProjectKind::label).collect::<Vec<_>>().join(","));
            let mut right = match (labels, session_status.is_empty()) {
                (Some(labels), false) => format!("[{labels}]  {session_status}"),
                (Some(labels), true) => format!("[{labels}]"),
                (None, false) => session_status.to_owned(),
                (None, true) => String::new(),
            };
            // Keep the state indicator visible even when names or indentation
            // exceed the available width. Drop labels only as a last resort.
            if compact_status && Line::from(right.as_str()).width() + 1 >= list_width {
                right = session_status.to_owned();
            }
            if !right.is_empty() {
                let left_width = list_width.saturating_sub(Line::from(right.as_str()).width() + 1);
                left = truncate_project_name(&left, left_width);
            }
            let gap = if right.is_empty() {
                String::new()
            } else {
                " ".repeat(
                    list_width
                        .saturating_sub(
                            Line::from(left.as_str()).width() + Line::from(right.as_str()).width(),
                        )
                        .max(usize::from(!left.is_empty())),
                )
            };
            let style = if r.hidden {
                let style = Style::default().fg(Color::DarkGray);
                if r.path == tree.selected { style.add_modifier(Modifier::BOLD) } else { style }
            } else if r.path == tree.selected {
                Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            ListItem::new(Line::from(format!("{left}{gap}{right}")).style(style))
        })
        .collect::<Vec<_>>();
    state.select(rows.iter().position(|row| row.path == tree.selected));
    f.render_stateful_widget(
        List::new(items).block(Block::bordered().title("Projects")).scroll_padding(1),
        area,
        state,
    );
}
fn truncate_project_name(text: &str, width: usize) -> String {
    if Line::from(text).width() <= width {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let mut truncated = String::new();
    let mut used = 0;
    for character in text.chars() {
        let character_width = Line::from(character.to_string()).width();
        if used + character_width > width - 1 {
            break;
        }
        truncated.push(character);
        used += character_width;
    }
    truncated.push('…');
    truncated
}

#[cfg(test)]
mod tests {
    use crate::ui::fixtures::test_state;
    use crate::{
        backend::{Project, ProjectKind, Repository},
        ui::draw,
    };
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn directory_arrows_show_collapsed_and_expanded_states() {
        let mut state = test_state();
        let repository = state.tree.selected.clone();
        state.tree.repositories = vec![Repository {
            path: repository.clone(),
            projects: vec![
                Project::new(repository.clone(), vec![ProjectKind::Git], None),
                Project::new(repository.join("library"), vec![ProjectKind::Rust], None),
            ],
        }];
        state.tree.expanded.insert(state.tree.home.clone());
        let mut terminal = Terminal::new(TestBackend::new(100, 15)).unwrap();

        terminal.draw(|frame| draw(frame, &state, &mut Default::default())).unwrap();
        assert_eq!(terminal.backend().buffer()[(2, 1)].symbol(), "▸");

        state.tree.expanded.insert(repository);
        terminal.draw(|frame| draw(frame, &state, &mut Default::default())).unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(2, 1)].symbol(), "▾");
        assert_eq!(buffer[(4, 2)].symbol(), " ");
    }

    #[test]
    fn project_status_compacts_based_on_names_depth_and_available_width() {
        use crate::backend::sessions::Session;
        // A top-level "repo" with [Git] needs 26 columns including full status.
        for (path, inner_width, compact) in [
            ("repo", 26, false),
            ("repo", 25, true),
            ("work/repos/repo", 26, true),
            ("some-long-project", 26, true),
            ("工具工具", 26, true),
            ("some-long-project", 12, true),
            ("repo", 8, true),
            ("repo", 1, true),
        ] {
            let mut state = test_state();
            state.tree.selected = state.tree.home.join(path);
            state.tree.repositories = vec![Repository {
                path: state.tree.selected.clone(),
                projects: vec![Project::new(
                    state.tree.selected.clone(),
                    vec![ProjectKind::Git],
                    None,
                )],
            }];
            for ancestor in state.tree.selected.ancestors().skip(1) {
                state.tree.expanded.insert(ancestor.to_path_buf());
            }
            let row = state
                .tree
                .visible_rows(&state.settings)
                .iter()
                .position(|row| row.path == state.tree.selected)
                .unwrap() as u16
                + 1;
            for clients in [None, Some(0), Some(1)] {
                state.sessions.items = clients
                    .map(|attached_clients| Session {
                        id: "$1".into(),
                        name: Session::name_for_path(&state.tree.selected),
                        attached_clients,
                        working_directory: state.tree.selected.clone(),
                        windows: Vec::new(),
                    })
                    .into_iter()
                    .collect();
                let mut terminal =
                    Terminal::new(TestBackend::new((inner_width + 2) * 2, 24)).unwrap();
                terminal.draw(|frame| draw(frame, &state, &mut Default::default())).unwrap();
                let buffer = terminal.backend().buffer();
                let text: String = (1..=inner_width).map(|x| buffer[(x, row)].symbol()).collect();
                let indicator = if clients.is_some() { "●" } else { "○" };
                assert!(text.contains(indicator), "{path} at {inner_width}: {text}");
                let status = match clients {
                    None => "stopped",
                    Some(0) => "running",
                    Some(_) => "attached",
                };
                assert_eq!(text.contains(status), !compact, "{path} at {inner_width}: {text}");
                if !compact {
                    assert!(text.contains("repo"));
                }
                if path == "some-long-project" && inner_width == 12 {
                    assert!(text.contains('…'));
                }
            }
        }
    }

    #[test]
    fn project_list_scrolls_before_selection_reaches_the_bottom() {
        let mut state = test_state();
        let mut widgets = crate::ui::WidgetState::default();
        let projects: Vec<_> = (0..20)
            .map(|index| {
                Project::new(
                    state.tree.home.join(format!("project-{index:02}")),
                    vec![ProjectKind::Git],
                    None,
                )
            })
            .collect();
        state.tree.repositories = vec![Repository { path: state.tree.home.clone(), projects }];
        state.tree.expanded.insert(state.tree.home.clone());
        let mut terminal = Terminal::new(TestBackend::new(100, 15)).unwrap();

        for (index, expected_offset) in [(0, 0), (6, 0), (7, 1), (15, 9), (0, 0)] {
            state.tree.selected = state.tree.home.join(format!("project-{index:02}"));
            terminal.draw(|frame| draw(frame, &state, &mut widgets)).unwrap();
            assert_eq!(widgets.projects.offset(), expected_offset);
            let selected_y = 1 + (index - expected_offset) as u16;
            let buffer = terminal.backend().buffer();
            assert_eq!(buffer[(1, selected_y)].symbol(), "›");
            let below: String = (1..49).map(|x| buffer[(x, selected_y + 1)].symbol()).collect();
            assert!(below.contains(&format!("project-{:02}", index + 1)));
        }

        // A smaller viewport must still show the next project below the selected one.
        state.tree.selected = state.tree.home.join("project-15");
        terminal.backend_mut().resize(100, 13);
        terminal.draw(|frame| draw(frame, &state, &mut widgets)).unwrap();
        assert_eq!(widgets.projects.offset(), 11);
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(1, 5)].symbol(), "›");
        let below: String = (1..49).map(|x| buffer[(x, 6)].symbol()).collect();
        assert!(below.contains("project-16"));
    }
}
