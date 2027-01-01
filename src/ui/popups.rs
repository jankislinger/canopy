use super::centered_rect;
use crate::app::Confirmation;
use ratatui::{
    style::{Color, Style},
    text::Line,
    widgets::{Block, Clear, Paragraph},
};

pub(super) fn confirm_stop(f: &mut ratatui::Frame, confirmation: &Confirmation, label: &str) {
    let Confirmation::StopSession { path, .. } = confirmation;
    let popup = centered_rect(60, 7, f.area());
    f.render_widget(Clear, popup);
    f.render_widget(
        Paragraph::new(vec![
            Line::from(format!("Stop the selected {} session?", label)),
            Line::from(path.display().to_string()),
            Line::from("[y] confirm    [n/Esc] cancel"),
        ])
        .block(Block::bordered().title("Confirm stop")),
        popup,
    );
}

pub(super) fn warning(f: &mut ratatui::Frame) {
    let area = centered_rect(70, 9, f.area());
    f.render_widget(Clear, area);
    let message = concat!(
        "Canopy was started outside tmux or rex.\n\n",
        "Switching to project sessions requires tmux or rex.\n",
        "Start Canopy inside tmux (e.g. tmux new-session canopy) or inside a Rex terminal.\n\n",
        "Enter/Esc: dismiss    q: quit"
    );
    f.render_widget(
        Paragraph::new(message).wrap(ratatui::widgets::Wrap { trim: false }).block(
            Block::bordered()
                .title("Warning: outside tmux / rex")
                .border_style(Style::default().fg(Color::Yellow)),
        ),
        area,
    );
}

pub(super) fn error(f: &mut ratatui::Frame, error: &str) {
    let area = centered_rect(70, 9, f.area());
    f.render_widget(Clear, area);
    f.render_widget(
        Paragraph::new(error)
            .wrap(ratatui::widgets::Wrap { trim: false })
            .block(Block::bordered().title("Settings error")),
        area,
    );
}

#[cfg(test)]
mod tests {
    use crate::ui::draw;
    use crate::ui::fixtures::test_state;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn tmux_warning_is_visible_after_loading_and_can_be_dismissed() {
        let mut state = test_state();
        state.sessions.tmux_warning = true;
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        terminal.draw(|frame| draw(frame, &state, &mut Default::default())).unwrap();
        let text: String =
            terminal.backend().buffer().content.iter().map(|cell| cell.symbol()).collect();
        assert!(text.contains("Warning: outside tmux"));
        assert!(text.contains("tmux new-session canopy"));
        state.sessions.tmux_warning = false;
        terminal.draw(|frame| draw(frame, &state, &mut Default::default())).unwrap();
        let text: String =
            terminal.backend().buffer().content.iter().map(|cell| cell.symbol()).collect();
        assert!(!text.contains("Warning: outside tmux"));
    }

    #[test]
    fn confirmation_uses_the_backend_label_and_yields_to_warnings_and_errors() {
        use crate::{
            app::{AppState, Confirmation},
            backend::sessions::{Multiplexer, SessionBackend},
        };
        for (kind, label) in [(Multiplexer::Tmux, "tmux"), (Multiplexer::Rex, "rex")] {
            let mut state = AppState::with_repositories(
                "/home/test".into(),
                vec![],
                SessionBackend::new_with_multiplexer(kind, "unused"),
                Default::default(),
                None,
            );
            state.sessions.confirmation = Some(Confirmation::StopSession {
                path: "/home/test/repo".into(),
                name: "repo".into(),
                id: "1".into(),
            });
            let render = |s: &AppState| {
                let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
                terminal.draw(|frame| draw(frame, s, &mut Default::default())).unwrap();
                terminal
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .map(|cell| cell.symbol())
                    .collect::<String>()
            };
            assert!(render(&state).contains(&format!("Stop the selected {label} session?")));
            state.sessions.tmux_warning = true;
            let warning = render(&state);
            assert!(warning.contains("Warning: outside tmux"));
            assert!(!warning.contains("Stop the selected"));
            state.error_popup = Some("Invalid configuration".into());
            let error = render(&state);
            assert!(error.contains("Invalid configuration"));
            assert!(!error.contains("Warning: outside tmux"));
        }
    }
}
