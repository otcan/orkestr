//! FIFO dispatch and queue settlement under the controller admission lock.
use super::*;

impl Controller {
    /// Admit queued intents in FIFO order while live capacity allows. Only the
    /// earliest row of each conversation is eligible, preserving its order.
    /// Caller holds `opening`, so no other fresh window can race the count.
    pub(in crate::window_runtime) async fn drain_locked(
        &self,
        browser: &str,
    ) -> Option<PolicySleep> {
        for _ in 0..MAX_ROUNDS {
            match self.drain_round(browser).await {
                Ok((true, _)) => continue,
                Ok((false, sleep)) => return sleep,
                Err(RuntimeStoreError::Unauthorized) => {
                    self.queue.forget(browser);
                    return None;
                }
                Err(error) => {
                    self.queue.store_retry.lock().unwrap().scan_deferred(error);
                    return None;
                }
            }
        }
        None
    }

    async fn drain_round(
        &self,
        browser: &str,
    ) -> Result<(bool, Option<PolicySleep>), RuntimeStoreError> {
        self.recover_policy_steering(browser).await?;
        // Consume the wake before taking the snapshot. A producer racing an
        // empty read then leaves its newer wake armed.
        let was_pending = self.queue.begin_scan();
        let snapshot = self
            .store
            .execution_window_dispatch_queue_authenticated(browser)
            .await;
        self.queue.keep_scanning(
            was_pending,
            !matches!(&snapshot, Ok((rows, _)) if rows.is_empty()),
        );
        let (rows, truncated) = snapshot?;
        self.queue
            .store_retry
            .lock()
            .unwrap()
            .retain(&rows, truncated);
        if let Some(sleep) = self
            .queue
            .policy_backoff
            .lock()
            .unwrap()
            .schedule(&rows, truncated)
        {
            return Ok((false, Some(sleep)));
        }
        if rows.is_empty() {
            return Ok((false, None));
        }
        let mut live = self
            .store
            .live_execution_windows_authenticated(browser)
            .await?;
        let queued: HashSet<_> = rows.iter().map(|row| row.conversation_id.clone()).collect();
        // Held by the owner's terminal: neither open nor join (`native_attach_gate`).
        let held = self.native_attach_held_rows(&rows);
        let mut seen = HashSet::new();
        let mut progressed = false;
        for row in &rows {
            // ORK-902: a release cut's hold kept for the cut turn's resume.
            // Its intent waits, neither admitted nor withdrawn, and the
            // conversation's next row (that resume, or a newer input) may run.
            if self.cut_releases.is_parked(&row.input_event_id.to_string()) {
                continue;
            }
            if !seen.insert(row.conversation_id.clone()) {
                continue;
            }
            let conversation = &row.conversation_id;
            // Skip status and source reads while this FIFO head is deferred.
            let retry_key = row.input_event_id.to_string();
            if self
                .queue
                .policy_backoff
                .lock()
                .unwrap()
                .is_waiting(&retry_key)
                || self.queue.store_retry.lock().unwrap().is_waiting(row)
                || held.contains(conversation)
            {
                continue;
            }
            let exhausted = self.queue.store_retry.lock().unwrap().needs_settlement(row);
            if exhausted {
                progressed |= self.settle_exhausted_retry(browser, row).await?;
                continue;
            }
            let status = match self
                .store
                .execution_window_status_authenticated(browser, conversation)
                .await
            {
                Ok(status) => status,
                Err(error) => {
                    progressed |= self.defer_store_error(browser, row, error).await?;
                    continue;
                }
            };
            let lifetime = self.config.window_max_lifetime_ms_for(conversation);
            let request = match plan(row, status.as_ref(), now_ms(), lifetime) {
                Plan::Wait => {
                    self.queue
                        .store_retry
                        .lock()
                        .unwrap()
                        .clear(&row.input_event_id);
                    continue;
                }
                Plan::Withdraw(reason) => {
                    match self.withdraw(browser, row, reason).await {
                        Ok(withdrawn) => progressed |= withdrawn,
                        Err(error) => {
                            progressed |= self.defer_store_error(browser, row, error).await?
                        }
                    }
                    continue;
                }
                Plan::Admit(request) => request,
            };
            let fresh = request.window_id.is_none();
            if fresh && live >= self.capacity {
                if !self.reclaim_idle(browser, &queued).await {
                    continue;
                }
                live = live.saturating_sub(1);
            }
            // Source still eligible (not held, consumed or admitted elsewhere)?
            match self
                .store
                .inspect_execution_window_request_authenticated(browser, conversation, &request)
                .await
            {
                Ok(_) => self
                    .queue
                    .store_retry
                    .lock()
                    .unwrap()
                    .clear(&row.input_event_id),
                Err(RuntimeStoreError::Fenced | RuntimeStoreError::Conflict) => {
                    // Status and inspection used separate read snapshots. A stale
                    // window tuple cannot prove the underlying input is gone.
                    match self
                        .store
                        .withdraw_ineligible_queued_execution_window_authenticated(
                            browser,
                            conversation,
                            &row.request_key,
                        )
                        .await
                    {
                        Ok(withdrawn) => {
                            self.queue
                                .store_retry
                                .lock()
                                .unwrap()
                                .clear(&row.input_event_id);
                            if withdrawn {
                                self.queue.settled(&retry_key);
                                log_withdrawal(row, "input_unavailable");
                                progressed = true;
                            }
                        }
                        Err(error) => {
                            progressed |= self.defer_store_error(browser, row, error).await?
                        }
                    }
                    continue;
                }
                Err(error) => {
                    progressed |= self.defer_store_error(browser, row, error).await?;
                    continue;
                }
            }
            // Event identity is owner-wide; request keys may repeat across conversations.
            if !self.queue.retry_due(&retry_key) {
                continue;
            }
            let changes = self
                .config
                .provider_routing
                .as_ref()
                .map(|_| self.queue.changes.subscribe_inbox(conversation));
            let route = self
                .route_operator_policy(browser, &self.config.owner_id, conversation, &request)
                .await;
            let request = match route {
                Ok(PolicyRoute::Admit(request)) => {
                    self.queue.policy_backoff.lock().unwrap().clear(&retry_key);
                    request
                }
                Ok(PolicyRoute::Changed) => {
                    self.queue.policy_backoff.lock().unwrap().clear(&retry_key);
                    continue;
                }
                Ok(PolicyRoute::Waiting) | Err(_) => {
                    let reason = route.err();
                    let alert = self.queue.policy_backoff.lock().unwrap().defer(
                        retry_key,
                        changes.expect("policy routes without configuration admit"),
                        reason.is_some(),
                    );
                    if let Some(reason) = reason {
                        eprintln!("window dispatch deferred: {reason}");
                        if alert {
                            eprintln!("{}", deferred_alert(row, "provider_policy_refused"));
                        }
                    }
                    continue;
                }
            };
            let Some(entry) = self.entry_unless_held(conversation) else {
                continue;
            };
            let owner = self.config.owner_id.clone();
            let result = entry.process(browser, &owner, conversation, &request).await;
            if let Err(reason) = &result {
                // Static local diagnostics only; never provider text or tokens.
                eprintln!("window dispatch refused: {reason}");
                self.close_refused_admission(browser, conversation, &entry)
                    .await;
            }
            match result {
                Ok(_) => {
                    self.queue.settled(&retry_key);
                    live += u32::from(fresh);
                    progressed = true;
                }
                Err(_) if self.queue.failed(&retry_key) == 3 => {
                    // The occurrence already advanced its timer. Withdrawing it
                    // here silently loses the only durable execution intent.
                    eprintln!("{}", deferred_alert(row, "admission_refused"));
                }
                Err(_) => {}
            }
        }
        Ok((
            progressed,
            self.queue
                .policy_backoff
                .lock()
                .unwrap()
                .schedule(&rows, truncated),
        ))
    }

    async fn defer_store_error(
        &self,
        browser: &str,
        row: &ExecutionWindowQueued,
        error: RuntimeStoreError,
    ) -> Result<bool, RuntimeStoreError> {
        // SQLite BUSY/LOCKED and failed pool acquisitions surface as Unavailable,
        // like other database failures. Only a store failure uses this budget.
        if error != RuntimeStoreError::Unavailable {
            return Err(error);
        }
        if !self.queue.store_retry.lock().unwrap().failed(row) {
            return Ok(false);
        }
        self.settle_exhausted_retry(browser, row).await
    }

    async fn settle_exhausted_retry(
        &self,
        browser: &str,
        row: &ExecutionWindowQueued,
    ) -> Result<bool, RuntimeStoreError> {
        match self
            .withdraw(browser, row, QueuedWindowWithdrawal::AdmissionRefused)
            .await
        {
            Err(error @ RuntimeStoreError::Unavailable) => {
                let mut retry = self.queue.store_retry.lock().unwrap();
                retry.settlement_failed(&row.input_event_id);
                retry.scan_deferred(error);
                Ok(false)
            }
            result => result,
        }
    }

    async fn withdraw(
        &self,
        browser: &str,
        row: &ExecutionWindowQueued,
        reason: QueuedWindowWithdrawal,
    ) -> Result<bool, RuntimeStoreError> {
        use orkestr_v2_contracts::QueuedWindowState;

        let result = self
            .store
            .withdraw_queued_execution_window_authenticated(
                browser,
                &row.conversation_id,
                &row.request_key,
                reason,
            )
            .await?;
        if result.state == QueuedWindowState::Queued {
            return Ok(false);
        }
        self.queue.settled(&row.input_event_id.to_string());
        let mut retry = self.queue.store_retry.lock().unwrap();
        retry.clear(&row.input_event_id);
        if result.withdrawal == Some(reason) {
            match reason {
                QueuedWindowWithdrawal::ReconciliationRequired => {
                    log_withdrawal(row, "reconciliation_required");
                }
                QueuedWindowWithdrawal::AdmissionRefused if retry.exhausted() => {
                    log_withdrawal(row, "store_unavailable_retry_exhausted");
                }
                _ => {}
            }
        }
        Ok(true)
    }
}

fn log_withdrawal(row: &ExecutionWindowQueued, cause: &str) {
    eprintln!(
        "ALERT orkestr-v2-server window_queue_withdrawn conversation={} event={} cause={cause}",
        row.conversation_id, row.input_event_id
    );
}
