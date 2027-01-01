use super::centered_rect;
use crate::app::{CommandPopup, Version};
use ansi_to_tui::IntoText;
use ratatui::{
    layout::Rect,
    style::{Color, Style},
    text::Line,
    widgets::{Block, Clear, Paragraph},
};

fn commands_block(version: &Version) -> Block<'static> {
    let block = Block::bordered().title("Commands");
    if version.upgraded {
        let hint = " Upgraded: restart Canopy to apply ";
        return block
            .title(Line::from(hint).right_aligned().style(Style::default().fg(Color::Green)));
    }
    let Some(update) = &version.update else { return block };
    let commits = if update.ahead_by == 1 { "commit" } else { "commits" };
    let hint = if version.build.dev {
        format!(" {} is {} {commits} ahead ", crate::backend::update::BRANCH, update.ahead_by)
    } else {
        let short = update.latest.get(..7).unwrap_or(&update.latest);
        format!(" New version available ({} {commits}, {short})  u: upgrade ", update.ahead_by)
    };
    block.title(Line::from(hint).right_aligned().style(Style::default().fg(Color::Yellow)))
}

pub(super) fn draw(f: &mut ratatui::Frame, area: Rect, version: &Version, status: &str) {
    f.render_widget(
        Paragraph::new(vec![
            Line::from("Enter: switch  c: new window  o0–9: window  s: start/restore  x: stop"),
            Line::from("t: test  l: lint  :: Just  r: refresh  H: hidden"),
            Line::from("/: find  a: sessions  Esc: close popup  q: quit"),
            Line::from(status),
        ])
        .block(commands_block(version)),
        area,
    );
}

pub(super) fn output(f: &mut ratatui::Frame, popup: &CommandPopup) {
    let area = centered_rect(85, 20, f.area());
    f.render_widget(Clear, area);
    let border_color = match popup.success {
        Some(true) => Color::Green,
        Some(false) => Color::Red,
        None => Color::Yellow,
    };
    f.render_widget(
        Paragraph::new(
            popup.output.as_bytes().into_text().unwrap_or_else(|_| popup.output.as_str().into()),
        )
        .block(
            Block::bordered()
                .title(popup.title.as_str())
                .border_style(Style::default().fg(border_color)),
        )
        .scroll((popup.scroll, 0))
        .wrap(ratatui::widgets::Wrap { trim: false }),
        area,
    );
}

#[cfg(test)]
mod tests {
    use crate::ui::fixtures::test_state;
    use crate::{app::AppState, ui::draw};
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn commands_panel_suggests_upgrade_only_when_master_is_ahead() {
        use crate::backend::update::UpdateInfo;
        let mut state = test_state();
        let render = |state: &AppState| {
            let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
            terminal.draw(|frame| draw(frame, state, &mut Default::default())).unwrap();
            terminal.backend().buffer().content.iter().map(|cell| cell.symbol()).collect::<String>()
        };
        let text = render(&state);
        assert!(!text.contains("u: upgrade") && !text.contains("ahead"));
        state.version.build.dev = false;
        state.version.update = Some(UpdateInfo { latest: "abcdef123456".into(), ahead_by: 3 });
        assert!(render(&state).contains("New version available (3 commits, abcdef1)  u: upgrade"));
        state.version.build.dev = true;
        let text = render(&state);
        assert!(text.contains(&format!("{} is 3 commits ahead", crate::backend::update::BRANCH)));
        assert!(!text.contains("u: upgrade"));
        state.version.build.dev = false;
        state.version.upgraded = true;
        let text = render(&state);
        assert!(text.contains("Upgraded: restart Canopy to apply"));
        assert!(!text.contains("u: upgrade"));
    }
}
