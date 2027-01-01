use super::centered_rect;
use crate::app::{ActiveSessionProject, FuzzyResult};
use ratatui::{
    layout::{Constraint, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, List, ListItem, Paragraph},
};

pub(super) fn active_sessions(
    f: &mut ratatui::Frame,
    projects: &[ActiveSessionProject],
    selected: usize,
) {
    let list_rows = projects.len().clamp(1, 12) as u16;
    let height = (list_rows + 3).min(f.area().height.saturating_sub(2)).max(5);
    let area = centered_rect(70, height, f.area());
    f.render_widget(Clear, area);
    let block = Block::bordered()
        .title(format!("Active sessions ({})", projects.len()))
        .border_style(Style::default().fg(Color::Cyan));
    let inner = block.inner(area);
    f.render_widget(block, area);
    let sections = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).split(inner);
    if projects.is_empty() {
        f.render_widget(Paragraph::new("No projects have an active session"), sections[0]);
    } else {
        let items = projects
            .iter()
            .map(|project| {
                let windows = match project.window_count {
                    1 => "1 window".to_owned(),
                    count => format!("{count} windows"),
                };
                let status = if let Some(work) = project.work {
                    work.status().to_owned()
                } else if project.attached_clients > 0 {
                    format!("attached ({})", project.attached_clients)
                } else {
                    "running".to_owned()
                };
                ListItem::new(Line::from(format!("{}  {status} · {windows}", project.display)))
            })
            .collect::<Vec<_>>();
        let mut state = ratatui::widgets::ListState::default();
        state.select(Some(selected.min(items.len() - 1)));
        f.render_stateful_widget(
            List::new(items)
                .highlight_symbol("› ")
                .highlight_style(Style::default().bg(Color::DarkGray).add_modifier(Modifier::BOLD))
                .scroll_padding(1),
            sections[0],
            &mut state,
        );
    }
    f.render_widget(
        Paragraph::new("Enter: switch    Esc: close").style(Style::default().fg(Color::DarkGray)),
        sections[1],
    );
}

pub(super) fn fuzzy(
    f: &mut ratatui::Frame,
    results: &[FuzzyResult],
    query: &str,
    selected: usize,
    total: usize,
) {
    let area = centered_rect(80, f.area().height.saturating_sub(4).clamp(5, 20), f.area());
    f.render_widget(Clear, area);
    let block = Block::bordered()
        .title(format!("Find project {}/{}", results.len(), total))
        .border_style(Style::default().fg(Color::Cyan));
    let inner = block.inner(area);
    f.render_widget(block, area);
    let sections = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).split(inner);
    let items = results
        .iter()
        .map(|result| {
            let spans = result
                .display
                .chars()
                .enumerate()
                .map(|(index, character)| {
                    if result.positions.contains(&index) {
                        Span::styled(
                            character.to_string(),
                            Style::default().fg(Color::Green).add_modifier(Modifier::BOLD),
                        )
                    } else {
                        Span::raw(character.to_string())
                    }
                })
                .collect::<Vec<_>>();
            ListItem::new(Line::from(spans))
        })
        .collect::<Vec<_>>();
    let mut state = ratatui::widgets::ListState::default();
    state.select((!items.is_empty()).then(|| selected.min(items.len() - 1)));
    f.render_stateful_widget(
        List::new(items)
            .highlight_symbol("› ")
            .highlight_style(Style::default().bg(Color::DarkGray))
            .scroll_padding(1),
        sections[0],
        &mut state,
    );
    f.render_widget(
        Paragraph::new(format!("/ {query}")).style(Style::default().fg(Color::Cyan)),
        sections[1],
    );
    f.set_cursor_position((
        sections[1].x
            + (Line::from(format!("/ {query}")).width() as u16)
                .min(sections[1].width.saturating_sub(1)),
        sections[1].y,
    ));
}

#[cfg(test)]
mod tests {
    use crate::ui::fixtures::test_state;
    use crate::{
        backend::{Project, ProjectKind, Repository},
        ui::draw,
    };
    use ratatui::{Terminal, backend::TestBackend};
    use std::path::PathBuf;

    #[test]
    fn active_sessions_popup_lists_projects_with_sessions() {
        use crate::{
            app::ActiveSessions,
            backend::sessions::{Session, Window},
            config::{DirectoryOverride, DisplayMode},
        };
        let mut state = test_state();
        let running = PathBuf::from("/home/test/repo");
        let attached = PathBuf::from("/home/test/repo/service");
        let idle = PathBuf::from("/home/test/other");
        state.tree.repositories.push(Repository {
            path: running.clone(),
            projects: vec![
                Project::new(running.clone(), vec![ProjectKind::Git], None),
                Project::new(attached.clone(), vec![ProjectKind::Rust], None),
                Project::new(idle.clone(), vec![ProjectKind::Python], None),
            ],
        });
        state.settings.directory_overrides.insert(
            attached.clone(),
            DirectoryOverride { display: Some(DisplayMode::Hidden), ..Default::default() },
        );
        state.tree.expanded.insert(running.clone());
        assert!(!state.tree.visible_rows(&state.settings).iter().any(|row| row.path == attached));
        state.sessions.items = vec![
            Session {
                id: "$1".into(),
                name: Session::name_for_path(&running),
                attached_clients: 0,
                working_directory: running,
                windows: vec![Window {
                    index: 0,
                    id: "@1".into(),
                    name: "editor".into(),
                    active: true,
                    pane_count: 1,
                    command: "nvim".into(),
                    working_directory: PathBuf::from("/home/test/repo"),
                }],
            },
            Session {
                id: "$1".into(),
                name: Session::name_for_path(&attached),
                attached_clients: 2,
                working_directory: attached,
                windows: vec![],
            },
        ];
        state.active_sessions = Some(ActiveSessions { selected: 1 });
        let mut terminal = Terminal::new(TestBackend::new(80, 16)).unwrap();
        terminal.draw(|frame| draw(frame, &state, &mut Default::default())).unwrap();
        let text: String =
            terminal.backend().buffer().content.iter().map(|cell| cell.symbol()).collect();
        assert!(text.contains("Active sessions (2)"));
        assert!(text.contains("repo  running · 1 window"));
        assert!(text.contains("repo/service  attached (2) · 0 windows"));
        assert!(text.contains("Enter: switch"));
    }
}
