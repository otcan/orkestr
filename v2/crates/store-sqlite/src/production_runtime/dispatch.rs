use super::*;
use crate::runtime::ledger::{self, hash, Ledger};

mod text;

impl Store {
    pub(crate) async fn production_consume(
        &self,
        claim: &DispatchClaim,
    ) -> Result<DispatchConsumption> {
        Ok(match self.consume_execution(claim).await? {
            ExecutionConsumption::Dispatch(_) => DispatchConsumption::DispatchNow,
            ExecutionConsumption::ReconciliationRequired => {
                DispatchConsumption::ReconciliationRequired
            }
        })
    }
    /// Trusted runtime/Executor bridge. Caller text cannot replace durable message
    /// input. Lost reply leaves DeliveryUnknown and no replacement capability.
    pub async fn consume_execution(&self, claim: &DispatchClaim) -> Result<ExecutionConsumption> {
        #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
        let workspace = self
            .check_binding_before_writer(&claim.provider.binding)
            .await?;
        #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
        let store = &*workspace;
        #[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
        let store = self;
        let mut tx = store.begin_writer().await?;
        let row = store
            .production_authorized_run(&mut tx, &claim.provider)
            .await?;
        if claim.provider.run.purpose != AdmissionPurpose::Execution {
            return Err(RuntimeStoreError::Fenced);
        }
        match row.get::<&str, _>("dispatch_state") {
            "delivery_unknown" | "quarantined" => {
                return Ok(ExecutionConsumption::ReconciliationRequired)
            }
            "reserved" => {}
            _ => return Err(RuntimeStoreError::Conflict),
        }
        if claim.reservation_key.len() != 64
            || !claim.reservation_key.bytes().all(|b| b.is_ascii_hexdigit())
            || row.get::<Option<String>, _>("reservation_hash")
                != Some(hash("production-reservation-v1", &[&claim.reservation_key]))
        {
            return Err(RuntimeStoreError::Conflict);
        }
        if let Err(error) = store
            .check_cut_retry_before_consume(
                &mut tx,
                &claim.provider.run.conversation_id,
                row.get("event_id"),
            )
            .await
        {
            if error == RuntimeStoreError::Fenced {
                // The exact reservation was never consumed. Revoke its
                // locator before releasing the writer so a later policy
                // change cannot make it usable again. Window reconciliation
                // settles the run and its binding.
                sqlx::query("UPDATE production_runs SET dispatch_state='quarantined',candidate_hash=NULL,reservation_hash=NULL,reserve_key=NULL WHERE id=?")
                    .bind(claim.provider.run.run_id.to_string())
                    .execute(&mut *tx).await.map_err(db)?;
                tx.commit().await.map_err(db)?;
            }
            return Err(error);
        }
        let context = store.context()?;
        let message_id: String = row.get("message_id");
        let text = match store.worker_task_input_in(&mut tx, &row).await? {
            Some(instructions) => instructions,
            None => sqlx::query_scalar(
                "SELECT text FROM messages WHERE id=? AND owner_id=? AND conversation_id=?",
            )
            .bind(&message_id)
            .bind(context.owner.to_string())
            .bind(claim.provider.run.conversation_id.to_string())
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?,
        };
        // A pre-ledger upgrade fixture cannot carry numbered reply context.
        #[cfg(test)]
        let legacy =
            super::execution_window::provider_handoff_migration_fixture::legacy_dispatch_fixture(
                &mut tx,
            )
            .await?;
        #[cfg(not(test))]
        let legacy = false;
        let answers = if legacy || claim.provider.run.role == Role::Worker {
            Vec::new()
        } else {
            crate::ledger::whatsapp_turn::answers_for_dispatch(
                &mut tx,
                row.get("owner_id"),
                row.get("conversation_id"),
                row.get("id"),
                &message_id,
                row.get("scope_sequence"),
            )
            .await
            .map_err(|_| RuntimeStoreError::Unavailable)?
        };
        // A continuation of an accepted turn lists its results under one note
        // (continuation_groups); a grouped Deep turn answers every input it
        // consumed, numbered.
        let text = match super::continuation_groups::text(&mut tx, &row, &answers).await? {
            Some(results) => results,
            None => match super::deep_groups::text(&mut tx, &row, &answers).await? {
                Some(grouped) => grouped,
                None => crate::ledger::whatsapp_turn::annotate(&answers, &message_id, text),
            },
        };
        // ORK-902: input this process released from a release cut's hold,
        // answered after a newer message, is read as such.
        let text = match super::cut_release_note::update_note(&mut tx, &row, &store.changes).await?
        {
            Some(note) => super::cut_release_note::with_update_note(&text, note),
            None => text,
        };
        // A Deep turn without the adapter's chat rules line (typed in the web
        // app, a timer, accepted results) reads the chat's rules like a
        // WhatsApp-typed one: the line of the latest earlier adapter intake
        // (ORK-804). Placed where the adapter's own line sits.
        let text = if claim.provider.run.role == orkestr_v2_contracts::runtime::Role::Deep
            && !super::web_rules::carries(&text)
        {
            let line = super::web_rules::earlier_line(
                &mut tx,
                &context.owner.to_string(),
                &claim.provider.run.conversation_id.to_string(),
                &message_id,
            )
            .await?;
            super::web_rules::with_line(line, text)
        } else {
            text
        };
        // A read-only parallel slot turn gets its note; the writer's turn the
        // parallel answers accepted since its previous one. Unchanged while
        // no slot run exists (the owner's switch off).
        let text = super::parallel_deep_turns::turn_text(&mut tx, &row, text).await?;
        // A timer occurrence executes in Deep only. Its Fast presentation keeps
        // the window's Fast lifecycle but never receives the scheduled
        // instructions, so they cannot run (or cause side effects) twice. A
        // task ledger system continuation (ORK-896) is Deep-only the same way.
        let text = if claim.provider.run.role == orkestr_v2_contracts::runtime::Role::Fast
            && sqlx::query_scalar::<_, i64>(
                "SELECT (SELECT count(*) FROM dormant_timer_inputs WHERE message_id=?1)+(SELECT count(*) FROM ledger_system_continuations WHERE message_id=?1)",
            )
            .bind(&message_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?
                != 0
        {
            FAST_TIMER_TEXT.to_owned()
        } else {
            text
        };
        let parent_run = match row.get::<Option<String>, _>("worker_delegation_id") {
            Some(delegation) => {
                let parent: String = sqlx::query_scalar(
                    "SELECT parent_run_id FROM worker_provider_delegations WHERE id=? AND admitted_run_id=?",
                ).bind(delegation).bind(claim.provider.run.run_id.to_string())
                 .fetch_one(&mut *tx).await.map_err(db)?;
                Some(orkestr_v2_contracts::RunId(parent.parse().map_err(db)?))
            }
            None => None,
        };
        let launch = match claim.provider.run.role {
            orkestr_v2_contracts::runtime::Role::Fast => {
                crate::conversation_resources::fast_settings::turn_launch(
                    &mut tx,
                    &claim.provider.run.conversation_id,
                )
                .await
                .map_err(|_| RuntimeStoreError::Unavailable)?
            }
            // A Codex Deep or Worker turn always names its model: the owner's,
            // else the configured default, never the native's catalog default.
            _ => Some(
                crate::conversation_resources::codex_default::with_codex_default(
                    crate::conversation_resources::settings::turn_launch(
                        &mut tx,
                        &claim.provider.run.conversation_id,
                    )
                    .await
                    .map_err(|_| RuntimeStoreError::Unavailable)?,
                    &crate::conversation_resources::codex_default::codex_default_model(),
                ),
            ),
        };
        let launch = super::parallel_deep_turns::slot_launch(&mut tx, &row, launch).await?;
        let text = store
            .dispatch_text(&mut tx, &claim.provider, &row, text)
            .await?;
        // The window's work deadline for a Deep turn (ORK-860): context for the
        // turn's prompt only; the window enforces it, this read changes nothing.
        // Historical unit fixtures dispatch on a database from before windows
        // existed (see handoff_context::attach); production always reads.
        let work_deadline_ms = if !legacy
            && claim.provider.run.role == orkestr_v2_contracts::runtime::Role::Deep
        {
            let deadline: Option<i64> = sqlx::query_scalar("SELECT work_deadline_ms FROM execution_windows WHERE owner_id=? AND conversation_id=? AND context_id=? AND incarnation_id=? AND state='active' ORDER BY generation DESC LIMIT 1")
                    .bind(row.get::<String, _>("owner_id"))
                    .bind(row.get::<String, _>("conversation_id"))
                    .bind(row.get::<String, _>("context_id"))
                    .bind(row.get::<String, _>("incarnation_id"))
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(db)?;
            match deadline {
                Some(deadline) => Some((deadline, super::now(&mut tx).await?)),
                None => None,
            }
        } else {
            None
        };
        // ORK-887: only a Deep turn of an enrolled conversation learns the
        // task ledger tool. A failed lookup (for example a database from
        // before the ledger) counts as not enrolled.
        let ledger_enrolled = claim.provider.run.role == orkestr_v2_contracts::runtime::Role::Deep
            && super::parallel_deep_turns::slot_of(&mut tx, &row).await? == 0
            && crate::ledger::enrolled(&mut tx, row.get("owner_id"), row.get("conversation_id"))
                .await
                .unwrap_or(false);
        let goals_enabled = ledger_enrolled
            && crate::ledger::goals_enabled(
                &mut tx,
                &row.get::<String, _>("owner_id"),
                &row.get::<String, _>("conversation_id"),
            )
            .await
            .unwrap_or(false);
        let won = ledger::consume(
            &mut tx,
            Ledger::Production,
            &claim.provider.run.run_id.to_string(),
        )
        .await?;
        // The carried inputs share the run's one-shot delivery fence. If
        // launch fails or the capability is lost after this commit, delivery
        // is unknown and a later turn does not replay those inputs.
        let text = if won
            && !legacy
            && row.get::<&str, _>("role") == "deep"
            && row.get::<i64, _>("deep_slot") == 0
        {
            super::cut_release::host_results::attach(&mut tx, &row, text).await?
        } else {
            text
        };
        if won && ledger_enrolled && row.try_get::<i64, _>("deep_slot").unwrap_or(0) == 0 {
            crate::ledger::disposition::start(
                &mut tx,
                row.get("owner_id"),
                row.get("conversation_id"),
                &claim.provider.run.run_id.to_string(),
                &message_id,
                crate::conversation_resources::now_ms(),
            )
            .await
            .map_err(|_| RuntimeStoreError::Unavailable)?;
        }
        // Capture after starting this turn obligation, so orientation includes its current revision.
        let work_context = crate::ledger::orientation::capture(
            &mut tx,
            &context.owner,
            &claim.provider.run.conversation_id,
            claim.provider.run.run_id.0,
            Uuid::parse_str(&message_id).map_err(db)?,
            claim.provider.run.role,
            claim.provider.run.role == Role::Fast
                || row.try_get::<i64, _>("deep_slot").unwrap_or(1) > 0,
        )
        .await;
        let source = Uuid::parse_str(&message_id).map_err(db)?;
        let current_work = crate::ledger::orientation::current_work(&work_context);
        let mut capability = ConsumedProviderDispatch {
            current_work,
            launch,
            work_deadline_ms,
            extension_ceiling_ms: None,
            ledger_enrolled,
            goals_enabled,
            goal_notice: false,
            work_context,
            parent_run,
            provider: claim.provider.clone(),
            message_id: orkestr_v2_contracts::MessageId(source),
            source_event_id: orkestr_v2_contracts::EventId(
                row.get::<String, _>("event_id").parse().map_err(db)?,
            ),
            text,
            namespace: context.namespace.clone(),
            incarnation: context.incarnation.clone(),
        };
        let notice = orkestr_v2_contracts::ledger::GOAL_CHANGE_NOTE;
        capability.goal_notice = won
            && goals_enabled
            && !capability
                .text()
                .starts_with(super::parallel_deep_turns::SLOT_NOTE)
            && capability.text().len() + notice.len() + 2 <= super::capability::PROVIDER_INPUT_MAX
            && crate::ledger::take_goal_notice(
                &mut tx,
                row.get("owner_id"),
                row.get("conversation_id"),
            )
            .await
            .unwrap_or(false);
        #[cfg(all(test, unix))]
        super::process_tests::checkpoint("consume-before-commit");
        #[cfg(feature = "fixture-test-controls")]
        self.production_checkpoint("consume-before-commit").await?;
        tx.commit().await.map_err(db)?;
        #[cfg(all(test, unix))]
        super::process_tests::checkpoint("consume-after-commit");
        #[cfg(feature = "fixture-test-controls")]
        self.production_checkpoint("consume-after-commit").await?;
        Ok(if won {
            ExecutionConsumption::Dispatch(Box::new(capability))
        } else {
            ExecutionConsumption::ReconciliationRequired
        })
    }
}

/// Fast presentation of a timer occurrence: no scheduled instructions.
pub const FAST_TIMER_TEXT: &str =
    "[Scheduled timer occurrence. The Deep turn executes it; this Fast turn \
must not run any command or tool and must not act on it. Reply with exactly NO_REPLY.]";
