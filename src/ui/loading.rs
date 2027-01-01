use crate::backend::update::BuildInfo;
use ratatui::{
    style::{Color, Style},
    text::Line,
    widgets::Paragraph,
};

/// Shows a centered wordmark while the initial project list loads.
pub(crate) fn draw_loading(f: &mut ratatui::Frame, build: &BuildInfo) {
    let logo = [
        " ██████╗ █████╗ ███╗   ██╗ ██████╗ ██████╗ ██╗   ██╗",
        "██╔════╝██╔══██╗████╗  ██║██╔═══██╗██╔══██╗╚██╗ ██╔╝",
        "██║     ███████║██╔██╗ ██║██║   ██║██████╔╝ ╚████╔╝ ",
        "██║     ██╔══██║██║╚██╗██║██║   ██║██╔═══╝   ╚██╔╝  ",
        "╚██████╗██║  ██║██║ ╚████║╚██████╔╝██║        ██║   ",
        " ╚═════╝╚═╝  ╚═╝╚═╝  ╚═══╝ ╚═════╝ ╚═╝        ╚═╝   ",
    ];
    let area = f.area();
    let mut lines: Vec<Line> = if area.width >= 54 {
        logo.into_iter().map(Line::from).collect()
    } else {
        vec![Line::from("canopy")]
    };
    lines.push(Line::from(""));
    lines.push(Line::from("Loading projects…"));
    lines.push(Line::from("q: quit"));
    lines.push(Line::from(build.label()).style(Style::default().fg(Color::DarkGray)));
    let height = lines.len() as u16;
    let rect = ratatui::layout::Rect::new(
        area.x,
        area.y + area.height.saturating_sub(height) / 2,
        area.width,
        height.min(area.height),
    );
    f.render_widget(
        Paragraph::new(lines)
            .alignment(ratatui::layout::Alignment::Center)
            .style(Style::default().fg(Color::Cyan)),
        rect,
    );
}

#[cfg(test)]
mod tests {
    use crate::ui::draw;
    use crate::ui::fixtures::test_state;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn startup_screen_handles_large_and_small_terminals() {
        let mut state = test_state();
        state.tree.initializing = true;
        state.sessions.tmux_warning = true;
        for (width, height) in [(100, 24), (30, 10), (1, 1)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| draw(frame, &state, &mut Default::default())).unwrap();
            let buffer = terminal.backend().buffer();
            let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
            assert!(!text.contains("Projects"));
            assert!(!text.contains("outside tmux"));
            if width > 1 {
                assert!(text.contains("Loading projects…"));
                assert!(height < 10 || text.contains(&state.version.build.label()));
                if width < 54 {
                    assert!(text.contains("canopy"));
                } else {
                    assert!(text.contains("██████"));
                }
            }
        }
    }
}
