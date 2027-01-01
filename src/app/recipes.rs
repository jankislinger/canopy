use super::AppState;
use crate::action::{AppEvent, CommandTask, TaskResult};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::widgets::ListState;
use std::path::PathBuf;
use tokio::sync::mpsc::Sender;

#[derive(Default)]
pub struct Recipes {
    pub listing: Option<Result<String, String>>,
    pub prompt: Option<RecipePrompt>,
}

impl Recipes {
    pub(super) fn finish(
        &mut self,
        generation: u64,
        path: PathBuf,
        result: Result<Option<String>, String>,
        current: bool,
    ) {
        if let Some(prompt) = self.prompt.as_mut()
            && generation == prompt.generation
            && path == prompt.path
        {
            let listing = match &result {
                Ok(Some(listing)) => Some(listing.clone()),
                Ok(None) => {
                    prompt.error = Some("No justfile in this project".into());
                    Some(String::new())
                }
                Err(error) => {
                    prompt.error = Some(format!("Could not list recipes: {error}"));
                    Some(String::new())
                }
            };
            prompt.update_listing(listing);
        }
        if current {
            self.listing = result.transpose();
        }
    }
}

pub(super) fn request_listing(path: PathBuf, generation: u64, tx: Sender<AppEvent>) {
    tokio::spawn(async move {
        let load_path = path.clone();
        let result =
            tokio::task::spawn_blocking(move || crate::backend::just::list_recipes(&load_path))
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
        let _ = tx
            .send(AppEvent::Background(TaskResult::JustRecipesLoaded { generation, path, result }))
            .await;
    });
}

pub struct RecipePrompt {
    pub path: PathBuf,
    pub justfile: PathBuf,
    pub generation: u64,
    pub listing: Option<String>,
    pub input: String,
    pub cursor: usize,
    pub list_state: ListState,
    pub selected: Option<usize>,
    pub manually_selected: bool,
    pub arguments: String,
    pub argument_cursor: usize,
    pub editing_arguments: bool,
    pub error: Option<String>,
}

impl RecipePrompt {
    pub fn new(path: PathBuf, justfile: PathBuf, generation: u64, listing: Option<String>) -> Self {
        let mut prompt = Self {
            path,
            justfile,
            generation,
            listing,
            input: String::new(),
            cursor: 0,
            list_state: ListState::default(),
            selected: None,
            manually_selected: false,
            arguments: String::new(),
            argument_cursor: 0,
            editing_arguments: false,
            error: None,
        };
        prompt.reconcile_selection();
        prompt
    }

    pub fn filtered_recipes(&self) -> Vec<(usize, crate::backend::just::Recipe)> {
        let mut matches: Vec<_> =
            crate::backend::just::Recipe::parse_listing(self.listing.as_deref().unwrap_or(""))
                .into_iter()
                .enumerate()
                .filter(|(_, recipe)| recipe.matches(&self.input))
                .collect();
        matches.sort_by(|(_, left), (_, right)| left.name.cmp(&right.name));
        matches
    }

    pub(super) fn reconcile_selection(&mut self) {
        let matches = self.filtered_recipes();
        if self.selected.is_some_and(|selected| matches.iter().any(|(index, _)| *index == selected))
        {
            return;
        }
        self.selected = self
            .selected
            .and_then(|selected| {
                matches.iter().filter(|(index, _)| *index < selected).map(|(index, _)| *index).max()
            })
            .or_else(|| matches.first().map(|(index, _)| *index));
    }

    fn filter_changed(&mut self, previous_matches: &[(usize, crate::backend::just::Recipe)]) {
        let matches = self.filtered_recipes();
        // Exact names win; otherwise a prefix selects the first alphabetical
        // match until the user takes control with arrows.
        if self.input.trim().is_empty() {
            self.manually_selected = false;
        }
        if let Some((index, _)) =
            matches.iter().find(|(_, recipe)| recipe.is_exact_match(&self.input))
        {
            self.selected = Some(*index);
            self.manually_selected = false;
            return;
        }
        if !self.manually_selected
            && let Some((index, _)) =
                matches.iter().find(|(_, recipe)| recipe.is_name_prefix(&self.input))
        {
            self.selected = Some(*index);
            return;
        }
        if self.selected.is_some_and(|selected| matches.iter().any(|(index, _)| *index == selected))
        {
            return;
        }
        self.selected = self
            .selected
            .and_then(|selected| {
                let position = previous_matches.iter().position(|(index, _)| *index == selected)?;
                previous_matches[..position]
                    .iter()
                    .rev()
                    .find(|(index, _)| matches.iter().any(|(survivor, _)| survivor == index))
                    .map(|(index, _)| *index)
            })
            .or_else(|| matches.first().map(|(index, _)| *index));
    }

    pub(super) fn move_recipe(&mut self, delta: isize) {
        self.reconcile_selection();
        let matches = self.filtered_recipes();
        if let Some(position) = matches.iter().position(|(index, _)| Some(*index) == self.selected)
        {
            let next = position.saturating_add_signed(delta).min(matches.len() - 1);
            self.selected = Some(matches[next].0);
            self.manually_selected = true;
        }
    }

    pub(super) fn update_listing(&mut self, listing: Option<String>) {
        let previous_matches = self.filtered_recipes();
        let selected_name = self
            .filtered_recipes()
            .into_iter()
            .find(|(index, _)| Some(*index) == self.selected)
            .map(|(_, recipe)| recipe.name);
        self.listing = listing;
        if let Some(name) = selected_name {
            self.selected =
                crate::backend::just::Recipe::parse_listing(self.listing.as_deref().unwrap_or(""))
                    .iter()
                    .position(|recipe| recipe.name == name);
        }
        if self.selected.is_none() {
            self.filter_changed(&previous_matches);
        } else {
            self.reconcile_selection();
        }
    }
}

impl AppState {
    pub(super) fn open_recipe_prompt(&mut self, tx: Sender<AppEvent>) {
        if self.tree.selected_project().is_none() {
            self.status = "Select a project to run Just recipes".into();
            return;
        }
        let Some(justfile) = crate::backend::just::justfile(&self.tree.selected) else {
            self.status = "No justfile in this project".into();
            return;
        };
        let listing =
            self.recipes.listing.as_ref().and_then(|result| result.as_ref().ok()).cloned();
        self.refresh_selection(tx);
        self.recipes.prompt = Some(RecipePrompt::new(
            self.tree.selected.clone(),
            justfile,
            self.selection_generation,
            listing,
        ));
    }

    pub(super) fn handle_recipe_key(&mut self, key: KeyEvent, tx: Sender<AppEvent>) {
        if key.code == KeyCode::Esc
            || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL))
        {
            self.recipes.prompt = None;
            return;
        }
        if key.code == KeyCode::Enter {
            self.submit_recipe(tx);
            return;
        }
        let Some(prompt) = self.recipes.prompt.as_mut() else {
            return;
        };
        prompt.error = None;
        let previous_matches = prompt.filtered_recipes();
        let previous_input = prompt.input.clone();
        match key.code {
            KeyCode::Up => {
                prompt.move_recipe(-1);
                return;
            }
            KeyCode::Down => {
                prompt.move_recipe(1);
                return;
            }
            KeyCode::Tab | KeyCode::BackTab => {
                prompt.editing_arguments = !prompt.editing_arguments;
                return;
            }
            _ => {}
        }
        let (input, cursor) = if prompt.editing_arguments {
            (&mut prompt.arguments, &mut prompt.argument_cursor)
        } else {
            (&mut prompt.input, &mut prompt.cursor)
        };
        match key.code {
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                input.clear();
                *cursor = 0;
            }
            KeyCode::Home => *cursor = 0,
            KeyCode::End => *cursor = input.len(),
            KeyCode::Left => {
                *cursor = input[..*cursor]
                    .char_indices()
                    .next_back()
                    .map(|(index, _)| index)
                    .unwrap_or(0);
            }
            KeyCode::Right => {
                if let Some(character) = input[*cursor..].chars().next() {
                    *cursor += character.len_utf8();
                }
            }
            KeyCode::Backspace => {
                if let Some((index, _)) = input[..*cursor].char_indices().next_back() {
                    input.drain(index..*cursor);
                    *cursor = index;
                }
            }
            KeyCode::Delete => {
                if let Some(character) = input[*cursor..].chars().next() {
                    input.drain(*cursor..*cursor + character.len_utf8());
                }
            }
            KeyCode::Char(character)
                if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                input.insert(*cursor, character);
                *cursor += character.len_utf8();
            }
            _ => {}
        }
        if prompt.input != previous_input {
            prompt.filter_changed(&previous_matches);
        }
    }

    fn submit_recipe(&mut self, tx: Sender<AppEvent>) {
        let Some(prompt) = self.recipes.prompt.as_mut() else {
            return;
        };
        prompt.reconcile_selection();
        let Some((_, recipe)) = prompt
            .filtered_recipes()
            .into_iter()
            .find(|(index, _)| Some(*index) == prompt.selected)
        else {
            prompt.error = Some("No matching recipe selected".into());
            return;
        };
        let input = format!("{} {}", shell_words::quote(&recipe.name), prompt.arguments);
        let command = match crate::backend::just::recipe_command(&prompt.justfile, &input) {
            Ok(command) => command,
            Err(error) => {
                prompt.error = Some(error);
                return;
            }
        };
        let prompt = self.recipes.prompt.take().unwrap();
        let task = CommandTask::Recipe(input.trim_end().to_owned());
        self.commands.start(prompt.path, task, vec![command], tx);
    }
}
