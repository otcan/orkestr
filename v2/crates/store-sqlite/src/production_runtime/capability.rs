//! This capability is issued by the SQLite adapter, not by caller-supplied IDs.
//! Kept in the issuing crate so no public application constructor can forge it.
use super::*;
use orkestr_v2_contracts::MessageId;

/// Non-Clone, nonserializable, no public constructor and no transcript Debug.
/// Executor must consume this by value. Getters expose context, not another grant.
/// DeliveryUnknown has already committed when this object becomes observable.
pub struct ConsumedProviderDispatch {
    pub(super) provider: ProviderAdmission,
    pub(super) parent_run: Option<orkestr_v2_contracts::RunId>,
    pub(super) message_id: MessageId,
    pub(super) source_event_id: orkestr_v2_contracts::EventId,
    pub(super) text: String,
    pub(super) namespace: String,
    pub(super) incarnation: String,
    /// Conversation settings for Deep/Worker turns; None for Fast turns.
    pub(super) launch: Option<orkestr_v2_contracts::TurnLaunch>,
    /// Work deadline of the active window a Deep turn runs in, and Core's clock
    /// at dispatch (both Unix ms); None outside a window and for other roles.
    /// Context only, never authority.
    pub(super) work_deadline_ms: Option<(i64, i64)>,
    /// Set by the window's writer: see `set_extension_ceiling_ms`.
    pub(super) extension_ceiling_ms: Option<i64>,
    /// A Deep turn of a conversation enrolled in the task ledger, read in the
    /// dispatch transaction (false on any lookup error and for other roles).
    /// Context only: it decides whether the turn learns the ledger tool.
    pub(super) ledger_enrolled: bool,
    pub(super) goals_enabled: bool,
    pub(super) goal_notice: bool,
    /// Immutable, conversation-scoped observation captured in this dispatch.
    pub(super) work_context: orkestr_v2_contracts::ledger::AgentWorkContext,
    pub(super) current_work: Option<serde_json::Value>,
}
impl ConsumedProviderDispatch {
    pub fn provider(&self) -> &ProviderAdmission {
        &self.provider
    }
    pub fn message_id(&self) -> &MessageId {
        &self.message_id
    }
    pub fn source_event_id(&self) -> &orkestr_v2_contracts::EventId {
        &self.source_event_id
    }
    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn namespace(&self) -> &str {
        &self.namespace
    }
    pub fn incarnation_id(&self) -> &str {
        &self.incarnation
    }
    /// Owner settings applied from this turn (model, effort, provider).
    pub fn launch(&self) -> Option<&orkestr_v2_contracts::TurnLaunch> {
        self.launch.as_ref()
    }
    /// `(work deadline, dispatched at)` in Unix ms for a Deep turn in a window,
    /// so the turn can be told when the window stops it (ORK-860). One fixed
    /// pair per dispatch: every rendering of the turn input is identical.
    pub fn work_deadline_ms(&self) -> Option<(i64, i64)> {
        self.work_deadline_ms
    }
    /// The latest work deadline the window's writer can extend to while this
    /// turn works, when later than the current deadline (Unix ms).
    pub fn extension_ceiling_ms(&self) -> Option<i64> {
        self.extension_ceiling_ms
    }
    /// Whether this Deep turn's conversation was enrolled in the task ledger
    /// when it was dispatched (ORK-887). Fail closed: false on any doubt.
    pub fn ledger_enrolled(&self) -> bool {
        self.ledger_enrolled
    }
    /// Whether this enrolled Deep turn opted into the goal reporting note.
    pub fn goals_enabled(&self) -> bool {
        self.goals_enabled
    }
    /// Current-conversation facts read under the dispatch transaction.
    pub fn current_work(&self) -> Option<&serde_json::Value> {
        self.current_work.as_ref()
    }
    /// An owner goal change was claimed for this Deep turn.
    pub fn goal_notice(&self) -> bool {
        self.goal_notice
    }
    pub fn work_context(&self) -> &orkestr_v2_contracts::ledger::AgentWorkContext {
        &self.work_context
    }
    /// Record the ceiling the window's Deep writer extends the work deadline
    /// to while this turn works (only the server knows it). The current
    /// deadline alone can be seconds away for an input that joins an idle
    /// window (2026-12-03). Set before the first rendering; context only, and
    /// ignored outside a window or when not later than the current deadline.
    pub fn set_extension_ceiling_ms(&mut self, ceiling_ms: i64) {
        if let Some((deadline, _)) = self.work_deadline_ms {
            self.extension_ceiling_ms = (ceiling_ms > deadline).then_some(ceiling_ms);
        }
    }
    /// Put one line of internal context before this turn's provider input
    /// only; the owner's stored message is unchanged. `false`, with the input
    /// unchanged, for anything but one plain line, or when the turn would no
    /// longer fit the providers' 32 KiB input bound.
    pub fn prepend_internal_note(&mut self, note: &str) -> bool {
        if note.is_empty()
            || note.chars().any(char::is_control)
            || note.len() + 2 + self.text.len() > PROVIDER_INPUT_MAX
        {
            return false;
        }
        self.text = format!("{note}\n\n{}", self.text);
        true
    }
}

/// Largest turn input both provider brokers accept (bytes).
pub(super) const PROVIDER_INPUT_MAX: usize = 32_768;
pub enum ExecutionConsumption {
    Dispatch(Box<ConsumedProviderDispatch>),
    ReconciliationRequired,
}
