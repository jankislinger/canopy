use super::centered_rect;
use crate::app::RecipePrompt;
use ratatui::{
    layout::{Constraint, Layout},
    style::{Color, Modifier, Style},
    text::Line,
    widgets::{Block, Clear, List, ListItem, ListState, Paragraph},
};

pub(super) fn draw(f: &mut ratatui::Frame, prompt: &RecipePrompt, list_state: &mut ListState) {
    let matches = prompt.filtered_recipes();
    let selected = matches.iter().position(|(index, _)| Some(*index) == prompt.selected);
    let recipe_name = selected.map(|position| matches[position].1.name.as_str()).unwrap_or("");
    let height = prompt.listing.as_deref().unwrap_or("").lines().count().clamp(1, 8) as u16 + 10;
    let area = centered_rect(75, height, f.area());
    f.render_widget(Clear, area);
    let block =
        Block::bordered().title("Just recipes").border_style(Style::default().fg(Color::Cyan));
    let inner = block.inner(area);
    f.render_widget(block, area);
    let sections = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(3),
        Constraint::Length(3),
    ])
    .split(inner);
    list_state.select(selected);
    let items =
        matches.iter().map(|(_, recipe)| ListItem::new(recipe.display.clone())).collect::<Vec<_>>();
    if items.is_empty() {
        f.render_widget(
            Paragraph::new(if prompt.listing.is_none() {
                "Loading recipes..."
            } else {
                "No matching recipes"
            }),
            sections[0],
        );
    } else {
        f.render_stateful_widget(
            List::new(items)
                .highlight_symbol("› ")
                .highlight_style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD))
                .scroll_padding(1),
            sections[0],
            list_state,
        );
    }
    f.render_widget(
        Paragraph::new("↑/↓: select  Tab: filter/args  Enter: run  Esc: cancel")
            .style(Style::default().fg(Color::DarkGray)),
        sections[1],
    );
    f.render_widget(
        Paragraph::new(prompt.error.as_deref().unwrap_or(""))
            .style(Style::default().fg(Color::Red)),
        sections[2],
    );
    let input_block = Block::bordered().title("Filter recipes");
    let input_area = input_block.inner(sections[3]);
    let input = format!("> {}", prompt.input);
    let cursor_column = Line::from(format!("> {}", &prompt.input[..prompt.cursor])).width();
    let horizontal_scroll = cursor_column
        .saturating_sub(input_area.width.saturating_sub(1) as usize)
        .min(u16::MAX as usize) as u16;
    f.render_widget(
        Paragraph::new(input).block(input_block).scroll((0, horizontal_scroll)),
        sections[3],
    );
    if !prompt.editing_arguments && input_area.width > 0 && input_area.height > 0 {
        f.set_cursor_position((
            input_area.x
                + (cursor_column - horizontal_scroll as usize).min(input_area.width as usize - 1)
                    as u16,
            input_area.y,
        ));
    }
    let arguments_block = Block::bordered().title("Arguments (Tab)");
    let arguments_area = arguments_block.inner(sections[4]);
    let arguments = format!("just {recipe_name} {}", prompt.arguments);
    let cursor_column =
        Line::from(format!("just {recipe_name} {}", &prompt.arguments[..prompt.argument_cursor]))
            .width();
    let horizontal_scroll = cursor_column
        .saturating_sub(arguments_area.width.saturating_sub(1) as usize)
        .min(u16::MAX as usize) as u16;
    f.render_widget(
        Paragraph::new(arguments).block(arguments_block).scroll((0, horizontal_scroll)),
        sections[4],
    );
    if prompt.editing_arguments && arguments_area.width > 0 && arguments_area.height > 0 {
        f.set_cursor_position((
            arguments_area.x
                + (cursor_column - horizontal_scroll as usize)
                    .min(arguments_area.width as usize - 1) as u16,
            arguments_area.y,
        ));
    }
}

#[cfg(test)]
mod tests {
    use crate::ui::draw;
    use crate::ui::fixtures::test_state;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn recipe_prompt_shows_recipes_and_command_input_at_different_sizes() {
        let mut state = test_state();
        state.recipes.prompt = Some(crate::app::RecipePrompt::new(
            state.tree.selected.clone(),
            state.tree.selected.join("justfile"),
            0,
            Some("  deploy target  # Deploy\n  test           # Test".into()),
        ));
        let prompt = state.recipes.prompt.as_mut().unwrap();
        prompt.input = "dply".into();
        prompt.cursor = prompt.input.len();
        prompt.arguments = "'a long target name'".into();
        prompt.argument_cursor = prompt.arguments.len();
        prompt.editing_arguments = true;
        for (width, height) in [(100, 24), (32, 12), (1, 1)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| draw(frame, &state, &mut Default::default())).unwrap();
            if width == 100 {
                let text: String =
                    terminal.backend().buffer().content.iter().map(|cell| cell.symbol()).collect();
                assert!(text.contains("Just recipes"));
                assert!(text.contains("deploy target  # Deploy"));
                assert!(text.contains("just deploy 'a long target name'"));
            }
            if width > 1 {
                let cursor = terminal.get_cursor_position().unwrap();
                assert!(cursor.x < width && cursor.y < height);
            }
        }
    }
}
