use crate::{
    task_api::{Command, Status, Task},
    task_dialogs::optional,
};
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Draft {
    pub(super) title: String,
    pub(super) status: Status,
    pub(super) goal: String,
    pub(super) due: String,
    pub(super) done_when: String,
    pub(super) linked: BTreeSet<String>,
}

impl Draft {
    pub(super) fn from_task(task: &Task) -> Self {
        Self {
            title: task.title.clone(),
            status: task.status,
            goal: task.goal_id.clone().unwrap_or_default(),
            due: task
                .due_ms
                .map(orkestr_v2_ui::message_time::date_input)
                .unwrap_or_default(),
            done_when: task.done_when.clone(),
            linked: task.linked_message_ids.iter().cloned().collect(),
        }
    }

    pub(super) fn rebase(&self, saved: &Self, mut latest: Self) -> Self {
        if self.title.trim() != saved.title.trim() {
            latest.title.clone_from(&self.title);
        }
        if self.status != saved.status {
            latest.status = self.status;
        }
        if self.goal != saved.goal {
            latest.goal.clone_from(&self.goal);
        }
        if self.due != saved.due {
            latest.due.clone_from(&self.due);
        }
        if self.done_when.trim() != saved.done_when.trim() {
            latest.done_when.clone_from(&self.done_when);
        }
        for removed in saved.linked.difference(&self.linked) {
            latest.linked.remove(removed);
        }
        latest
            .linked
            .extend(self.linked.difference(&saved.linked).cloned());
        latest
    }

    pub(super) fn changes(&self, task: &Task) -> Vec<Command> {
        let saved = Self::from_task(task);
        let id = || task.task_id.clone();
        let mut commands = Vec::new();
        let title = self.title.trim();
        let done_when = self.done_when.trim();
        if title != saved.title.trim()
            || self.status != saved.status
            || done_when != saved.done_when.trim()
            || self.due != saved.due
        {
            commands.push(Command::Edit {
                task_id: id(),
                expected_revision: task.revision,
                title: (title != saved.title.trim()).then(|| title.into()),
                status: (self.status != saved.status).then_some(self.status),
                done_when: (done_when != saved.done_when.trim()).then(|| done_when.into()),
                due_ms: (self.due != saved.due)
                    .then(|| orkestr_v2_ui::message_time::end_of_date(&self.due)),
            });
        }
        if self.goal != saved.goal {
            commands.push(Command::SetGoal {
                task_id: id(),
                expected_revision: task.revision,
                goal_id: optional(&self.goal),
            });
        }
        commands.extend(
            saved
                .linked
                .difference(&self.linked)
                .map(|message_id| Command::Unlink {
                    task_id: id(),
                    expected_revision: task.revision,
                    message_id: message_id.clone(),
                }),
        );
        commands.extend(
            self.linked
                .difference(&saved.linked)
                .map(|message_id| Command::Link {
                    task_id: id(),
                    expected_revision: task.revision,
                    message_id: message_id.clone(),
                }),
        );
        commands
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task() -> Task {
        Task {
            task_id: "00000000-0000-4000-8000-000000000001".into(),
            t_ref: "T-1".into(),
            title: "Review samples  ".into(),
            status: Status::Active,
            revision: 7,
            goal_id: None,
            done_when: "Record the results".into(),
            due_ms: None,
            linked_message_ids: vec!["00000000-0000-4000-8000-000000000011".into()],
            linked_messages_truncated: false,
            plan: None,
            evidence: None,
            created_ms: None,
        }
    }

    #[test]
    fn title_only_is_trimmed_and_unchanged_title_is_omitted() {
        let task = task();
        let mut draft = Draft::from_task(&task);
        draft.title = " Review samples ".into();
        assert!(draft.changes(&task).is_empty());
        draft.title = " Review new samples ".into();
        assert_eq!(
            draft.changes(&task),
            [Command::Edit {
                task_id: task.task_id.clone(),
                expected_revision: 7,
                title: Some("Review new samples".into()),
                status: None,
                done_when: None,
                due_ms: None,
            }]
        );
    }

    #[test]
    fn goal_only_is_a_set_goal_command() {
        let task = task();
        let mut draft = Draft::from_task(&task);
        draft.goal = "00000000-0000-4000-8000-000000000003".into();
        assert_eq!(
            draft.changes(&task),
            [Command::SetGoal {
                task_id: task.task_id.clone(),
                expected_revision: 7,
                goal_id: Some(draft.goal.clone()),
            }]
        );
    }

    #[test]
    fn link_diff_unlinks_removed_messages_and_links_added_messages() {
        let task = task();
        let mut draft = Draft::from_task(&task);
        let added = "00000000-0000-4000-8000-000000000012".to_owned();
        draft.linked = BTreeSet::from([added.clone()]);
        assert_eq!(
            draft.changes(&task),
            [
                Command::Unlink {
                    task_id: task.task_id.clone(),
                    expected_revision: 7,
                    message_id: task.linked_message_ids[0].clone(),
                },
                Command::Link {
                    task_id: task.task_id.clone(),
                    expected_revision: 7,
                    message_id: added,
                },
            ]
        );
    }

    #[test]
    fn drop_changes_only_status() {
        let task = task();
        let mut draft = Draft::from_task(&task);
        draft.status = Status::Dropped;
        assert_eq!(
            draft.changes(&task),
            [Command::Edit {
                task_id: task.task_id.clone(),
                expected_revision: 7,
                title: None,
                status: Some(Status::Dropped),
                done_when: None,
                due_ms: None,
            }]
        );
    }

    #[test]
    fn reloading_keeps_only_owner_edits_and_rebases_the_revision() {
        let task = task();
        let saved = Draft::from_task(&task);
        let mut draft = saved.clone();
        draft.title = "Review new samples".into();
        draft.linked.clear();
        let mut latest = task.clone();
        latest.revision = 8;
        latest.status = Status::Waiting;
        let new_link = "00000000-0000-4000-8000-000000000012".to_owned();
        latest.linked_message_ids.push(new_link.clone());
        let current = Draft::from_task(&latest);
        assert_eq!(saved.rebase(&saved, current.clone()), current);
        let rebased = draft.rebase(&saved, current);
        assert_eq!(rebased.status, Status::Waiting);
        assert_eq!(rebased.linked, BTreeSet::from([new_link]));
        assert_eq!(
            rebased.changes(&latest),
            [
                Command::Edit {
                    task_id: task.task_id.clone(),
                    expected_revision: 8,
                    title: Some(draft.title),
                    status: None,
                    done_when: None,
                    due_ms: None,
                },
                Command::Unlink {
                    task_id: task.task_id.clone(),
                    expected_revision: 8,
                    message_id: task.linked_message_ids[0].clone(),
                },
            ]
        );
    }
}
