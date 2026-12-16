//! The search field edits a draft. A submitted search or a changed project
//! starts a fresh server page. Older gateways retain local filtering.
use super::{egui, styled_button, AppState, Chats, Deserialize, Entry, Ui, UiAction};

#[derive(Debug, Deserialize)]
pub(crate) struct Names {
    projects: Vec<String>,
    next_project: Option<String>,
}

pub(super) fn validate(
    names: &[String],
    next: Option<&str>,
    after: &str,
) -> Result<(), &'static str> {
    if names.first().is_some_and(|first| first.as_str() <= after)
        || names.windows(2).any(|pair| pair[0] >= pair[1])
        || names.iter().any(|name| name.chars().count() > 64)
        || next.is_some_and(|n| names.last().map(String::as_str) != Some(n))
    {
        return Err("The project list changed. Refresh and try again.");
    }
    Ok(())
}

impl Chats {
    pub(crate) fn load_projects(&mut self, after: &str, page: Names) -> Result<(), &'static str> {
        validate(&page.projects, page.next_project.as_deref(), after)?;
        let projects = self
            .page
            .projects
            .as_mut()
            .filter(|_| self.page.next_project.as_deref() == Some(after))
            .ok_or("Refresh before loading more projects.")?;
        projects.extend(page.projects);
        self.page.next_project = page.next_project;
        Ok(())
    }
}

pub(super) fn search(ui: &mut Ui, state: &mut AppState) {
    let chats = &mut state.chats;
    let global = chats.page.projects.is_some();
    let label = ui.label("Search");
    let input = ui
        .add_enabled(
            !chats.busy,
            egui::TextEdit::singleline(&mut chats.filter)
                .char_limit(128)
                .desired_width(175.0)
                .hint_text(if global {
                    "Title, preview or project"
                } else {
                    "Filter loaded chats"
                }),
        )
        .labelled_by(label.id);
    let find = global
        && !chats.busy
        && (ui.button("Find").clicked()
            || input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
    let messages = chats.page.search_messages.is_some()
        && ui
            .add_enabled(
                !chats.busy && !chats.filter.trim().is_empty(),
                egui::Button::new("Find including messages"),
            )
            .clicked();
    let clear = (!chats.filter.is_empty() || !chats.query.is_empty())
        && ui
            .add_enabled(!chats.busy, egui::Button::new("Clear"))
            .clicked();
    if clear {
        chats.filter.clear();
    }
    if (global || chats.search_messages) && (find || messages || clear) {
        chats.search_messages = messages;
        chats.query = chats.filter.trim().to_owned();
        reload(state);
    }
}

fn reload(state: &mut AppState) {
    state.chats.page.sessions.clear();
    state.chats.page.search_incomplete = false;
    state.chats.page.next_offset = None;
    state.chats.page.next_cursor = None;
    state.actions.push(UiAction::ListChats(0));
}

pub(super) fn filter(ui: &mut Ui, state: &mut AppState) {
    use super::View;
    if state.chats.page.chat_view.is_some() {
        let previous = state.chats.view;
        ui.add_enabled_ui(!state.chats.busy, |ui| {
            ui.horizontal_wrapped(|ui| {
                let view = &mut state.chats.view;
                ui.selectable_value(view, View::Active, "Active");
                ui.selectable_value(view, View::Pinned, "Pinned");
                ui.selectable_value(view, View::Archived, "Archived");
            });
        });
        if previous != state.chats.view {
            reload(state);
        }
    }
    let chats = &state.chats;
    let Some(names) = chats.page.projects.as_ref() else {
        return;
    };
    if names.is_empty() && chats.project.is_none() {
        return;
    }
    let mut selected = chats.project.clone();
    ui.add_enabled_ui(!chats.busy, |ui| {
        ui.horizontal_wrapped(|ui| {
            let label = match selected.as_deref() {
                None => "All projects".to_owned(),
                Some("") => "Unassigned".to_owned(),
                Some(name) => format!("Project · {name}"),
            };
            let selector = egui::ComboBox::from_id_salt("filter-projects")
                .selected_text(label)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut selected, None, "All projects");
                    ui.selectable_value(&mut selected, Some(String::new()), "Unassigned");
                    for name in names {
                        ui.selectable_value(
                            &mut selected,
                            Some(name.clone()),
                            format!("Project · {name}"),
                        );
                    }
                })
                .response;
            ui.ctx()
                .accesskit_node_builder(selector.id, |node| node.set_label("Filter by project"));
            more(ui, &chats.page.next_project, &mut state.actions);
        });
    });
    if selected != chats.project {
        state.chats.project = selected;
        reload(state);
    }
}

fn more(ui: &mut Ui, after: &Option<String>, actions: &mut Vec<UiAction>) {
    if let Some(name) = after {
        if ui.button("Load more projects").clicked() {
            actions.push(UiAction::MoreProjects(name.clone()));
        }
    }
}

#[derive(Debug)]
pub(crate) struct Editor {
    title: String,
    id: String,
    previous: String,
    name: String,
}

impl Editor {
    pub(super) fn new(entry: &Entry, title: &str) -> Self {
        Self {
            id: entry.id.clone(),
            title: title.to_owned(),
            previous: entry.project.clone(),
            name: entry.project.clone(),
        }
    }
}

pub(super) fn edit(ui: &mut Ui, state: &mut AppState) {
    let chats = &mut state.chats;
    let Some(edit) = &mut chats.editing else {
        return;
    };
    ui.heading("Set project");
    ui.strong(&edit.title);
    ui.label("Projects group saved chats. Your working folder stays the same.");
    if let Some(error) = chats.error {
        ui.label(error);
    }
    if chats.busy {
        ui.spinner();
    }
    let mut cancel = false;
    ui.add_enabled_ui(!chats.busy, |ui| {
        let label = ui.label("Project name");
        let input = ui
            .add(
                egui::TextEdit::singleline(&mut edit.name)
                    .char_limit(64)
                    .hint_text("Enter a project name"),
            )
            .labelled_by(label.id);
        if let Some(names) = chats.page.projects.as_ref().filter(|v| !v.is_empty()) {
            ui.horizontal_wrapped(|ui| {
                let selector = egui::ComboBox::from_id_salt("assign-project")
                    .selected_text("Choose an existing project")
                    .show_ui(ui, |ui| {
                        for name in names {
                            ui.selectable_value(&mut edit.name, name.clone(), name);
                        }
                    })
                    .response;
                ui.ctx().accesskit_node_builder(selector.id, |node| {
                    node.set_label("Existing projects")
                });
                more(ui, &chats.page.next_project, &mut state.actions);
            });
        }
        let name = edit.name.split_whitespace().collect::<Vec<_>>().join(" ");
        let changed = !name.is_empty() && name != edit.previous;
        ui.horizontal_wrapped(|ui| {
            let save = ui
                .add_enabled(changed, styled_button("Save project"))
                .clicked()
                || enter_saves(
                    changed,
                    input.lost_focus(),
                    ui.input(|i| i.key_pressed(egui::Key::Enter)),
                );
            let clear = !edit.previous.is_empty() && ui.button("Remove from project").clicked();
            if save || clear {
                state.actions.push(UiAction::SetProject {
                    id: edit.id.clone(),
                    previous: edit.previous.clone(),
                    project: if clear { String::new() } else { name },
                });
            }
            cancel = ui.button("Cancel").clicked();
        });
    });
    if cancel {
        chats.editing = None;
        chats.error = None;
    }
}

pub(super) fn enter_saves(changed: bool, lost_focus: bool, enter_pressed: bool) -> bool {
    changed && lost_focus && enter_pressed
}
