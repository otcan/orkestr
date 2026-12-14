use crate::{
    task_api::{goal_id, message_id, Command, Status, Task},
    transport::Failure,
};
use orkestr_v2_contracts::ledger::{TaskMessageLink, TaskOwnerEdit, TaskSetGoal};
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

    pub(super) fn changes(&self, task: &Task) -> Result<Vec<Command>, Failure> {
        let saved = Self::from_task(task);
        let mut commands = Vec::new();
        let title = self.title.trim();
        let done_when = self.done_when.trim();
        let status = self
            .status
            .owner_status()
            .filter(|_| self.status != saved.status);
        if title != saved.title.trim()
            || status.is_some()
            || done_when != saved.done_when.trim()
            || self.due != saved.due
        {
            commands.push(Command::TaskOwnerEdit(TaskOwnerEdit {
                task_id: task.task_id,
                expected_revision: task.revision,
                title: (title != saved.title.trim()).then(|| title.into()),
                status,
                done_when: (done_when != saved.done_when.trim()).then(|| done_when.into()),
                due_ms: (self.due != saved.due)
                    .then(|| orkestr_v2_ui::message_time::end_of_date(&self.due)),
                goal_id: None,
            }));
        }
        if self.goal != saved.goal {
            commands.push(Command::TaskSetGoal(TaskSetGoal {
                task_id: task.task_id,
                expected_revision: task.revision,
                goal_id: goal_id(&self.goal)?,
            }));
        }
        for id in saved.linked.difference(&self.linked) {
            commands.push(Command::TaskUnlinkMessage(TaskMessageLink {
                task_id: task.task_id,
                expected_revision: task.revision,
                message_id: message_id(id)?,
            }));
        }
        for id in self.linked.difference(&saved.linked) {
            commands.push(Command::TaskLinkMessage(TaskMessageLink {
                task_id: task.task_id,
                expected_revision: task.revision,
                message_id: message_id(id)?,
            }));
        }
        Ok(commands)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orkestr_v2_contracts::ledger::{LedgerTaskId, OwnerTaskStatus};
    use orkestr_v2_contracts::task_center::TaskCenterState;

    fn task() -> Task {
        Task {
            task_id: LedgerTaskId("00000000-0000-4000-8000-000000000001".parse().unwrap()),
            t_ref: "T-1".into(),
            title: "Review samples  ".into(),
            status: Status::Active,
            task_center_state: TaskCenterState::Working,
            revision: 7,
            goal_id: None,
            done_when: "Record the results".into(),
            due_ms: None,
            linked_message_ids: vec!["00000000-0000-4000-8000-000000000011".into()],
            linked_messages_truncated: false,
            evidence: None,
            work: Default::default(),
        }
    }

    #[test]
    fn title_only_is_trimmed_and_unchanged_title_is_omitted() {
        let task = task();
        let mut draft = Draft::from_task(&task);
        draft.title = " Review samples ".into();
        assert!(draft.changes(&task).unwrap().is_empty());
        draft.title = " Review new samples ".into();
        assert_eq!(
            draft.changes(&task).unwrap(),
            [Command::TaskOwnerEdit(TaskOwnerEdit {
                task_id: task.task_id,
                expected_revision: 7,
                title: Some("Review new samples".into()),
                status: None,
                done_when: None,
                due_ms: None,
                goal_id: None,
            })]
        );
    }

    #[test]
    fn goal_only_is_a_set_goal_command() {
        let task = task();
        let mut draft = Draft::from_task(&task);
        draft.goal = "00000000-0000-4000-8000-000000000003".into();
        assert_eq!(
            draft.changes(&task).unwrap(),
            [Command::TaskSetGoal(TaskSetGoal {
                task_id: task.task_id,
                expected_revision: 7,
                goal_id: goal_id(&draft.goal).unwrap(),
            })]
        );
    }

    #[test]
    fn link_diff_unlinks_removed_messages_and_links_added_messages() {
        let task = task();
        let mut draft = Draft::from_task(&task);
        let added = "00000000-0000-4000-8000-000000000012".to_owned();
        draft.linked = BTreeSet::from([added.clone()]);
        assert_eq!(
            draft.changes(&task).unwrap(),
            [
                Command::TaskUnlinkMessage(TaskMessageLink {
                    task_id: task.task_id,
                    expected_revision: 7,
                    message_id: message_id(&task.linked_message_ids[0]).unwrap(),
                }),
                Command::TaskLinkMessage(TaskMessageLink {
                    task_id: task.task_id,
                    expected_revision: 7,
                    message_id: message_id(&added).unwrap(),
                }),
            ]
        );
    }

    #[test]
    fn drop_changes_only_status() {
        let task = task();
        let mut draft = Draft::from_task(&task);
        draft.status = Status::Dropped;
        assert_eq!(
            draft.changes(&task).unwrap(),
            [Command::TaskOwnerEdit(TaskOwnerEdit {
                task_id: task.task_id,
                expected_revision: 7,
                title: None,
                status: Some(OwnerTaskStatus::Dropped),
                done_when: None,
                due_ms: None,
                goal_id: None,
            })]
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
            rebased.changes(&latest).unwrap(),
            [
                Command::TaskOwnerEdit(TaskOwnerEdit {
                    task_id: task.task_id,
                    expected_revision: 8,
                    title: Some(draft.title),
                    status: None,
                    done_when: None,
                    due_ms: None,
                    goal_id: None,
                }),
                Command::TaskUnlinkMessage(TaskMessageLink {
                    task_id: task.task_id,
                    expected_revision: 8,
                    message_id: message_id(&task.linked_message_ids[0]).unwrap(),
                }),
            ]
        );
    }
}
