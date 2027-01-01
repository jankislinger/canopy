use crate::app::AppState;
use ratatui::{
    layout::{Constraint, Layout},
    widgets::ListState,
};

mod commands;
mod details;
#[cfg(test)]
mod fixtures;
mod loading;
mod popups;
mod recipes;
mod search;
mod tree;

pub(crate) use loading::draw_loading;

#[derive(Default)]
pub(crate) struct WidgetState {
    projects: ListState,
    recipes: ListState,
}

/// Renders the project tree, details pane, and command hints.
pub(crate) fn draw(f: &mut ratatui::Frame, s: &AppState, widgets: &mut WidgetState) {
    if s.tree.initializing {
        draw_loading(f, &s.version.build);
        return;
    }
    let rows = Layout::vertical([Constraint::Min(8), Constraint::Length(5)]).split(f.area());
    let panes =
        Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]).split(rows[0]);

    tree::draw(f, panes[0], &s.tree, &s.settings, &s.sessions, &mut widgets.projects);
    f.render_widget(
        details::details(
            &s.tree.selected,
            &s.git,
            s.selected_project_session(),
            s.sessions.label(),
            s.recipes.listing.as_ref(),
        ),
        panes[1],
    );
    let status = if s.sessions.confirmation.is_some() { "Confirm stop: y/n" } else { &s.status };
    commands::draw(f, rows[1], &s.version, status);

    // Draw overlays back to front so warnings and errors remain visible.
    if let Some(confirmation) = &s.sessions.confirmation {
        popups::confirm_stop(f, confirmation, s.sessions.label());
    }
    if let Some(popup) = &s.commands.popup {
        commands::output(f, popup);
    }
    if let Some(prompt) = &s.recipes.prompt {
        recipes::draw(f, prompt, &mut widgets.recipes);
    } else {
        widgets.recipes = ListState::default();
    }
    if let Some(search) = &s.fuzzy {
        search::fuzzy(
            f,
            &s.fuzzy_results(),
            &search.query,
            search.selected,
            s.tree.project_count(),
        );
    }
    if let Some(popup) = &s.active_sessions {
        search::active_sessions(f, &s.active_session_projects(), popup.selected);
    }
    if s.sessions.tmux_warning {
        popups::warning(f);
    }
    if let Some(error) = &s.error_popup {
        popups::error(f, error);
    }
}

fn centered_rect(
    width_percent: u16,
    height: u16,
    area: ratatui::layout::Rect,
) -> ratatui::layout::Rect {
    let vertical =
        Layout::vertical([Constraint::Fill(1), Constraint::Length(height), Constraint::Fill(1)])
            .split(area);
    Layout::horizontal([
        Constraint::Fill(1),
        Constraint::Percentage(width_percent),
        Constraint::Fill(1),
    ])
    .split(vertical[1])[1]
}
