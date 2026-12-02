//! Step and run selection shared by every result tab.

use super::{Run, Tab, Task, View, display_agent, egui, theme};

fn agent<'a>(task: &'a Task, run: &'a Run) -> &'a str {
    display_agent(run.backend.as_deref().unwrap_or(&task.backend))
}

fn run_count(count: usize) -> String {
    let noun = match (count % 100, count % 10) {
        (11..=14, _) => "запусков",
        (_, 1) => "запуск",
        (_, 2..=4) => "запуска",
        _ => "запусков",
    };
    format!("{count} {noun}")
}

fn step_title(run: &Run) -> String {
    let line = run.step.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("Вложения");
    format!("Шаг {} · {}", run.step_number(), hub_core::render::truncate(line, 72))
}

fn caption(task: &Task, run: &Run) -> String {
    format!("Запуск {} · {}", run.id, agent(task, run))
}

impl View {
    pub(in crate::gui::tasks) fn selected_run<'a>(&self, task: &'a Task) -> Option<&'a Run> {
        self.selected_id
            .filter(|_| self.task == Some(task.id))
            .and_then(|id| task.runs.iter().find(|run| run.id == id))
            .or_else(|| Self::review_run(task))
    }

    pub(in crate::gui::tasks) fn is_latest_run(&self, task: &Task) -> bool {
        self.selected_run(task)
            .is_some_and(|run| task.runs.last().is_some_and(|last| last.id == run.id))
    }

    /// Keep a deliberate selection pinned while another run finishes or new results arrive.
    pub(super) fn select_run(&mut self, tab: Tab, task: &Task, run: &Run) {
        self.select(tab, Some(task.id));
        self.selected_id = Some(run.id);
    }

    pub(super) fn run_selector(&mut self, ui: &mut egui::Ui, task: &Task) {
        let Some(current) = self.selected_run(task) else { return };
        let steps = task.steps();
        let current_step = current.step_number();
        if self.tab == Tab::History {
            let draw = |ui: &mut egui::Ui| {
                for runs in steps.values().rev() {
                    let (Some(first), Some(last)) = (runs.first(), runs.last()) else { continue };
                    let selected_step = current_step == first.step_number();
                    ui.push_id(("history.step", task.id, first.step_number()), |ui| {
                        ui.horizontal_wrapped(|ui| {
                            if ui.selectable_label(selected_step, step_title(first)).clicked() {
                                self.selected_id = Some(last.id);
                            }
                            ui.small(group_status(task, last, runs.len()));
                        });
                        if selected_step && runs.len() > 1 {
                            ui.indent("launches", |ui| {
                                for run in runs.iter().rev() {
                                    ui.horizontal_wrapped(|ui| {
                                        if ui
                                            .selectable_label(
                                                current.id == run.id,
                                                caption(task, run),
                                            )
                                            .clicked()
                                        {
                                            self.selected_id = Some(run.id);
                                        }
                                        ui.small(run_detail(run));
                                    });
                                }
                            });
                        }
                    });
                }
            };
            egui::ScrollArea::vertical()
                .id_salt(("history.steps", task.id))
                .max_height(190.0)
                .auto_shrink([false, true])
                .show(ui, draw);
            return;
        }
        if task.runs.len() == 1 {
            return;
        }
        let mut selected_step = current_step;
        if steps.len() > 1 {
            let choices = steps
                .iter()
                .rev()
                .filter_map(|(&number, runs)| {
                    let first = runs.first()?;
                    let last = runs.last()?;
                    Some(theme::Choice::new(
                        number,
                        step_title(first),
                        group_status(task, last, runs.len()),
                    ))
                })
                .collect::<Vec<_>>();
            if let Some(number) =
                theme::detailed_select(ui, "Шаг", "", &current_step, &choices, 460.0)
                && let Some(last) = steps.get(number).and_then(|runs| runs.last())
            {
                selected_step = *number;
                self.selected_id = Some(last.id);
            }
        }
        let Some(runs) = steps.get(&selected_step) else { return };
        let Some(selected) = self.selected_run(task) else { return };
        if runs.len() > 1 {
            let choices = runs
                .iter()
                .rev()
                .map(|run| theme::Choice::new(run.id, caption(task, run), run_detail(run)))
                .collect::<Vec<_>>();
            if let Some(id) =
                theme::detailed_select(ui, "Запуск", "", &selected.id, &choices, 460.0)
            {
                self.selected_id = Some(*id);
            }
        } else {
            ui.small(format!("{} · {}", caption(task, selected), run_detail(selected)));
        }
    }
}

fn group_status(task: &Task, latest: &Run, count: usize) -> String {
    format!("{} · {} · {}", latest.state.label(), agent(task, latest), run_count(count))
}

fn run_detail(run: &Run) -> String {
    match &run.options {
        Some(options) => format!("{} · {}", run.state.label(), options.summary()),
        None => run.state.label().to_owned(),
    }
}

pub(super) fn provenance(ui: &mut egui::Ui, task: &Task, run: &Run) -> Option<u32> {
    let mut target = None;
    ui.strong(caption(task, run));
    ui.small(run.state.label());
    if let Some(source) = run.retry_of
        && ui.link(format!("Повтор запуска {source}")).clicked()
    {
        target = Some(source);
    }
    if let Some(source) = run.rework_of
        && ui.link(format!("Доработка по результату запуска {source}")).clicked()
    {
        target = Some(source);
    }
    if let Some(options) = &run.options {
        ui.label(options.summary());
    } else {
        ui.weak("Параметры модели для этого запуска не записаны.");
    }
    target
}
