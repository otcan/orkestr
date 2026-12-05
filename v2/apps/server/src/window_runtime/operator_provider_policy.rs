//! Standing operator handoff under the controller admission lock. The current
//! canonical input stays queued; prior input/run identities are never replayed.
use super::*;
use orkestr_v2_contracts::{ConversationProvider, ProviderHandoffRequest};
pub(in crate::window_runtime) enum PolicyRoute {
    Admit(ExecutionWindowRequest),
    Waiting,
    Changed,
}

impl Controller {
    pub(in crate::window_runtime) async fn route_operator_policy(
        &self,
        browser: &str,
        owner: &OwnerId,
        conversation: &ConversationId,
        input: &ExecutionWindowRequest,
    ) -> Result<PolicyRoute, &'static str> {
        let Some(policy) = &self.config.provider_routing else {
            return Ok(PolicyRoute::Admit(input.clone()));
        };
        let text = self
            .store
            .conversation_routing_input(browser, owner, conversation, &input.input_message_id)
            .await
            .map_err(|_| "provider policy input unavailable")?;
        let settings = self
            .store
            .conversation_settings(browser, owner, conversation)
            .await
            .map_err(|_| "provider policy settings unavailable")?;
        let selected = if settings.provider == ConversationProvider::Codex
            && settings.revision == 0
            && self.config.claude.as_ref().is_some_and(|c| c.default)
        {
            ConversationProvider::Claude
        } else {
            settings.provider
        };
        let (target, rules) = crate::provider_policy::select(
            &self.store,
            policy,
            owner,
            conversation,
            &text,
            selected,
        )
        .await?;
        if rules.is_empty() {
            return Ok(PolicyRoute::Admit(input.clone()));
        }
        let proof = crate::provider_policy::proof(policy, input.input_message_id.clone(), rules)?;
        self.store
            .remember_provider_policy_authenticated(browser, owner, conversation, &proof)
            .await
            .map_err(|_| "provider policy scope recording refused")?;
        if target == selected {
            return Ok(PolicyRoute::Admit(input.clone()));
        }
        let Some(mut window) = self
            .store
            .execution_window_status_authenticated(browser, conversation)
            .await
            .map_err(|_| "provider policy predecessor unavailable")?
        else {
            return Ok(PolicyRoute::Admit(input.clone()));
        };
        if !policy.allow_native_handoff {
            return Err("provider routing requires an explicit provider handoff");
        }
        if target == ConversationProvider::Claude && self.config.claude.is_none() {
            return Err("provider routing target is not configured");
        }
        if proof.source_commit == "unknown" {
            return Err("provider policy handoff requires qualified source");
        }
        // Persist original caller semantics BEFORE any potentially slow native
        // retirement. A cancelled HTTP wait cannot lose the current intent.
        // Dispatcher input may have a rebuilt window tuple: compare its exact
        // immutable source with the already preserved row, never rewrite it.
        let rows = self
            .store
            .execution_window_queue_authenticated(browser, Some(conversation))
            .await
            .map_err(|_| "provider policy intent lookup refused")?;
        if let Some(row) = rows.iter().find(|row| row.request_key == input.request_key) {
            if row.input_message_id != input.input_message_id
                || row.input_event_id != input.input_event_id
                || row.input_request_key != input.input_request_key
            {
                return Err("provider policy preserved source changed");
            }
        } else {
            self.store
                .enqueue_execution_window_authenticated(browser, conversation, input)
                .await
                .map_err(|_| "provider policy original intent preservation refused")?;
            // A new durable intent wakes the dispatcher. A dispatcher pass
            // re-evaluating its own row never wakes itself (ORK-837): a
            // waiting or refused switch would otherwise spin without pause.
            self.remember_authenticated(browser).await;
            self.queue.wake();
        }
        // Reuse ordinary idle retirement, including all original native reap
        // witnesses. The new triggering message has not joined the old window.
        if window.state != ExecutionWindowState::Closed {
            if let Some(entry) = self.existing(conversation) {
                if entry.retire_if_idle(browser).await.unwrap_or(false) {
                    window = self
                        .store
                        .execution_window_status_authenticated(browser, conversation)
                        .await
                        .map_err(|_| "provider policy predecessor unavailable")?
                        .ok_or("provider policy predecessor missing")?;
                }
            }
        }
        if self.live_owner(conversation).await
            || window.state != ExecutionWindowState::Closed
            || self.native_attach_held(conversation)
        {
            return Ok(PolicyRoute::Waiting);
        }
        let custody = self
            .store
            .execution_window_handoff_custody_authenticated(browser, conversation, window.window_id)
            .await
            .map_err(|_| "provider policy predecessor unavailable")?;
        if !self.manager_released(&custody, true).await {
            return Ok(PolicyRoute::Waiting);
        }
        // A result handed back to a Deep turn of the current provider can
        // never be this switch's source (Core refuses it), and the policy no
        // longer lets that provider run. At the head of the queue it held
        // every input behind it, every pass. It is settled exactly like the
        // superseded results the switch withdraws behind its source, and the
        // next input in line makes the switch.
        if let Some(event) = self
            .store
            .withdraw_policy_superseded_result_authenticated(
                browser,
                conversation,
                &input.request_key,
            )
            .await
            .map_err(|_| "provider policy superseded result refused")?
        {
            eprintln!("ALERT orkestr-v2-server window_queue_withdrawn conversation={conversation} event={event} cause=provider_policy_superseded");
            self.remember_authenticated(browser).await;
            self.queue.wake();
            return Ok(PolicyRoute::Changed);
        }
        let summary = self
            .store
            .provider_policy_history(owner, conversation, &input.input_message_id)
            .await
            .map_err(|_| "provider policy history unavailable")?;
        let request = ProviderHandoffRequest {
            request_key: format!(
                "policy:{}:{}",
                &proof.policy_sha256[..16],
                input.input_message_id
            ),
            window_id: window.window_id,
            generation: window.generation,
            expected_settings_revision: settings.revision,
            target_provider: target,
            model: None,
            reasoning_effort: None,
            acknowledge_new_native_session: true,
            history_summary: summary,
        };
        if self.native_attach_held(conversation) {
            return Ok(PolicyRoute::Waiting);
        }
        let (_, superseded) = self
            .store
            .handoff_provider_for_operator_policy(browser, conversation, &request, &proof)
            .await
            .map_err(|error| match error {
                // Work ahead of or in flight with the source (ORK-837). The
                // source stays queued; dispatch retries after that work.
                RuntimeStoreError::Fenced => POLICY_HANDOFF_BLOCKED,
                _ => "provider policy handoff refused",
            })?;
        // Withdrawn and retired with the switch: results for a turn of the
        // previous provider generation, which no new session ever issued.
        for event in superseded {
            eprintln!("ALERT orkestr-v2-server window_queue_withdrawn conversation={conversation} event={event} cause=provider_policy_handoff");
        }
        self.forget(conversation)?;
        self.remember_authenticated(browser).await;
        self.queue.wake();
        Ok(PolicyRoute::Changed)
    }
}

impl Controller {
    pub(crate) async fn queue_policy_steering(
        &self,
        browser: &str,
        owner: &OwnerId,
        receipt: &orkestr_v2_contracts::ExecutionSteeringReceipt,
    ) -> Result<(), &'static str> {
        let request = self
            .store
            .policy_steering_window_request(browser, owner, receipt)
            .await
            .map_err(|_| "provider policy steering input unavailable")?;
        self.enqueue(browser, &receipt.conversation_id, &request)
            .await?;
        Ok(())
    }
}

impl Controller {
    pub(in crate::window_runtime) async fn recover_policy_steering(
        &self,
        browser: &str,
    ) -> Result<(), orkestr_v2_application::runtime::RuntimeStoreError> {
        let Some(policy) = &self.config.provider_routing else {
            return Ok(());
        };
        if !policy.allow_native_handoff {
            return Ok(());
        }
        let owner = &self.config.owner_id;
        for receipt in self
            .store
            .pending_policy_steering_authenticated(browser, owner)
            .await?
        {
            let conversation = &receipt.conversation_id;
            let text = self
                .store
                .conversation_routing_input(browser, owner, conversation, &receipt.message_id)
                .await?;
            let settings = self
                .store
                .conversation_settings(browser, owner, conversation)
                .await
                .map_err(|_| orkestr_v2_application::runtime::RuntimeStoreError::Unavailable)?;
            let (target, rules) = crate::provider_policy::select(
                &self.store,
                policy,
                owner,
                conversation,
                &text,
                settings.provider,
            )
            .await
            .map_err(|_| orkestr_v2_application::runtime::RuntimeStoreError::Unavailable)?;
            if target == settings.provider || rules.is_empty() {
                continue;
            }
            let proof = crate::provider_policy::proof(policy, receipt.message_id.clone(), rules)
                .map_err(|_| orkestr_v2_application::runtime::RuntimeStoreError::Unavailable)?;
            self.store
                .remember_provider_policy_authenticated(browser, owner, conversation, &proof)
                .await?;
            // Admission still repeats current input, held/consumed, settings,
            // window generation and original steering receipt predicates.
            let _ = self.queue_policy_steering(browser, owner, &receipt).await;
        }
        Ok(())
    }
}
