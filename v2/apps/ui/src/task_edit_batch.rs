use crate::{
    task_api::{set_revision, Command},
    transport::Failure,
};
use std::collections::VecDeque;

pub(super) struct SaveBatch {
    remaining: VecDeque<Command>,
    pub(super) applied: usize,
}

impl SaveBatch {
    pub(super) fn new(commands: Vec<Command>) -> Self {
        Self {
            remaining: commands.into(),
            applied: 0,
        }
    }

    pub(super) async fn run(
        &mut self,
        mut send: impl AsyncFnMut(&Command) -> Result<i64, Failure>,
    ) -> Result<(), Failure> {
        while let Some(command) = self.remaining.front() {
            let revision = send(command).await?;
            self.applied += 1;
            self.remaining.pop_front();
            if let Some(next) = self.remaining.front_mut() {
                set_revision(next, revision);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orkestr_v2_contracts::ledger::{LedgerTaskId, TaskMessageLink, TaskOwnerEdit, TaskSetGoal};
    use std::{
        future::Future,
        task::{Context, Poll, Waker},
    };

    fn ready<T>(future: impl Future<Output = T>) -> T {
        match std::pin::pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(value) => value,
            Poll::Pending => panic!("fake transport should answer immediately"),
        }
    }

    #[test]
    fn retry_reuses_the_failed_command_and_stops_the_suffix_on_conflict() {
        let task_id = LedgerTaskId("00000000-0000-4000-8000-000000000001".parse().unwrap());
        let edit = Command::TaskOwnerEdit(TaskOwnerEdit {
            task_id,
            expected_revision: 7,
            title: Some("Review samples".into()),
            status: None,
            done_when: None,
            due_ms: None,
            goal_id: None,
        });
        let set_goal = Command::TaskSetGoal(TaskSetGoal {
            task_id,
            expected_revision: 7,
            goal_id: None,
        });
        let link = Command::TaskLinkMessage(TaskMessageLink {
            task_id,
            expected_revision: 7,
            message_id: "00000000-0000-4000-8000-000000000003".parse().unwrap(),
        });
        let mut batch = SaveBatch::new(vec![edit.clone(), set_goal.clone(), link.clone()]);
        let mut calls = Vec::new();
        let first = ready(batch.run(async |command| {
            calls.push(command.clone());
            if calls.len() == 1 {
                Ok(8)
            } else {
                Err(Failure {
                    status: 503,
                    message: "Synthetic interruption".into(),
                })
            }
        }));
        assert_eq!(first.unwrap_err().status, 503);
        assert_eq!(batch.applied, 1);
        let mut rebased_goal = set_goal;
        set_revision(&mut rebased_goal, 8);
        assert_eq!(calls, [edit.clone(), rebased_goal.clone()]);

        let second = ready(batch.run(async |command| {
            calls.push(command.clone());
            Err(Failure {
                status: 409,
                message: "Synthetic revision changed".into(),
            })
        }));
        assert_eq!(second.unwrap_err().status, 409);
        assert_eq!(batch.applied, 1);
        assert_eq!(calls, [edit, rebased_goal.clone(), rebased_goal]);
    }
}
