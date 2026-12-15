//! Persisted ledger states. Each enum maps 1:1 to a CHECK-constrained column
//! (migration 0109). Display state is derived, never stored.
use serde::{Deserialize, Serialize};

macro_rules! str_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident = $text:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($(#[$vmeta])* $variant),+ }
        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text),+ }
            }
            pub fn parse(value: &str) -> Option<Self> {
                match value { $($text => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}

str_enum!(
    /// Persisted task lifecycle. Reopening is an explicit owner command.
    TaskLifecycle { Planned = "planned", Active = "active", Completed = "completed", Cancelled = "cancelled" }
);
impl TaskLifecycle {
    pub fn is_closed(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled)
    }
}

str_enum!(
    /// Persisted task control, separate from lifecycle.
    TaskControl { Enabled = "enabled", Paused = "paused" }
);

str_enum!(
    /// Owner operations on a task. An agent may pause its own task, and may
    /// relay an owner instruction only with a verified owner source message.
    TaskControlOp { Pause = "pause", Resume = "resume", Cancel = "cancel", Reopen = "reopen" }
);

str_enum!(
    /// Constrained request kinds. External waits and capacity are dependency
    /// conditions, never fake human requests.
    RequestKind {
        Information = "information", Choice = "choice", Approval = "approval",
        Review = "review", Access = "access", Direction = "direction"
    }
);

str_enum!(
    /// `open -> response_received -> satisfied`; terminal: satisfied,
    /// declined, cancelled, superseded, expired.
    RequestState {
        Open = "open", ResponseReceived = "response_received", Satisfied = "satisfied",
        Declined = "declined", Cancelled = "cancelled", Superseded = "superseded", Expired = "expired"
    }
);
impl RequestState {
    pub fn is_unresolved(self) -> bool {
        matches!(self, Self::Open | Self::ResponseReceived)
    }
}

str_enum!(
    /// How the request reached (or is meant to reach) the owner. Kept apart
    /// from the request state: delivery never resolves a request.
    /// `in_reply`: carried by the reply of the run that opened it (the
    /// existing transport is the only sender); `web_only`: opened outside a
    /// run, visible in the web ledger.
    RequestDelivery {
        InReply = "in_reply", WebOnly = "web_only", Sent = "sent",
        Failed = "failed", Uncertain = "uncertain"
    }
);

str_enum!(
    /// Validation outcome of one submitted response.
    ResponseValidation {
        /// Applied: the request moved to satisfied or declined.
        Accepted = "accepted",
        /// Compatible repeat of the answer already applied; nothing changed.
        Duplicate = "duplicate",
        /// A different answer was already applied; preserved, not applied.
        Conflict = "conflict",
        /// Targets an older revision, a changed action, or a closed request
        /// or task; preserved, not applied.
        Stale = "stale",
        /// Recorded, validation still running (expensive validation).
        Pending = "pending",
        /// Validation refused it; the request is open again.
        Rejected = "rejected"
    }
);

str_enum!(
    /// Who performed a command (from authentication, never from the body).
    LedgerActor { Owner = "owner", Agent = "agent", System = "system", Coordinator = "coordinator" }
);

str_enum!(
    /// Through which surface a command arrived.
    LedgerChannel { Web = "web", Whatsapp = "whatsapp", Agent = "agent", System = "system", Coordinator = "coordinator" }
);

str_enum!(
    /// What a continuation is for.
    ContinuationPurpose {
        ContinueTaskStep = "continue_task_step", ValidateResponse = "validate_response",
        ReplanThread = "replan_thread"
    }
);

str_enum!(
    /// A continuation is a correlation record, never an executable queue:
    /// the existing scheduler is the only launcher.
    /// `pending`: eligible, not yet handed to the scheduler;
    /// `queued`: an owner input plus a Core-owned window intent exist;
    /// `carried`: the owner's own message (e.g. a WhatsApp reply) carries it;
    /// `held`: a specific hold prevents it; `started`/`finished`: observed run;
    /// `cancelled`: task cancelled or input retired before it started.
    ContinuationState {
        Pending = "pending", Queued = "queued", Carried = "carried", Held = "held",
        Started = "started", Finished = "finished", Cancelled = "cancelled"
    }
);
impl ContinuationState {
    pub fn is_open(self) -> bool {
        matches!(self, Self::Pending | Self::Queued | Self::Held)
    }
}

str_enum!(
    /// Why a continuation cannot be handed to the scheduler now.
    /// `queue_full`: the owner's execution-window queue had no room; the
    /// answer is saved and an owner resume retries it.
    ContinuationHold {
        Paused = "paused", SourceSuperseded = "source_superseded", NoSourceRun = "no_source_run",
        ConversationUnavailable = "conversation_unavailable", NeedsOwnerSession = "needs_owner_session",
        QueueFull = "queue_full"
    }
);

str_enum!(
    /// Evidence kinds for completion. Agent-reported evidence is labelled as
    /// such; an agent assertion is not an external receipt.
    EvidenceKind {
        Artifact = "artifact", Receipt = "receipt", Test = "test",
        Config = "config", Decision = "decision", Link = "link"
    }
);

str_enum!(
    /// Derived, owner-facing operational state of a task.
    DisplayState {
        NeedsYou = "needs_you", Working = "working", Queued = "queued", Waiting = "waiting",
        Paused = "paused", NeedsRecovery = "needs_recovery", Planned = "planned", Idle = "idle",
        Completed = "completed", Cancelled = "cancelled", ReadyForReview = "ready_for_review", Unknown = "unknown"
    }
);

impl DisplayState {
    pub fn label(self) -> &'static str {
        match self {
            Self::NeedsYou => "Needs you",
            Self::Working => "Working",
            Self::Queued => "Queued",
            Self::Waiting => "Waiting",
            Self::Paused => "Paused",
            Self::NeedsRecovery => "Needs recovery",
            Self::Planned => "Planned",
            Self::Idle => "Idle",
            Self::Completed => "Completed",
            Self::Cancelled => "Cancelled",
            Self::ReadyForReview => "Ready for review",
            Self::Unknown => "Unknown",
        }
    }
}

str_enum!(
    /// How an owner message was bound to a request.
    MessageBinding {
        /// The quoted own reply carries the request reference.
        ReplyQuote = "reply_quote",
        /// The owner's message names the request reference.
        ExplicitRef = "explicit_ref",
        /// The conversation agent proposed it; the server verified the author.
        AgentProposed = "agent_proposed",
        /// Several open requests fit; nothing was bound.
        Ambiguous = "ambiguous",
        /// No open request applies; ordinary conversation.
        None = "none"
    }
);

str_enum!(
    /// A typed condition a task waits on (migration 0110, ORK-896).
    /// `scheduled_time` is a timed check (`task.wait`); the other kinds are
    /// satisfied with evidence (`dependency.satisfy`).
    DependencyKind {
        ScheduledTime = "scheduled_time", TaskOutcome = "task_outcome", Fact = "fact"
    }
);

str_enum!(
    /// A dependency is `waiting` until satisfied; a newer wait replaces an
    /// open one (`superseded`); a closed task cancels its open ones.
    DependencyState {
        Waiting = "waiting", Satisfied = "satisfied", Superseded = "superseded",
        Cancelled = "cancelled"
    }
);

str_enum!(
    /// Why a system continuation exists: a wait's time was reached, or a
    /// dependency was satisfied and nothing else blocks the task.
    SystemCause { WaitElapsed = "wait_elapsed", DependencySatisfied = "dependency_satisfied" }
);

str_enum!(
    /// `scheduled` until the supervisor admits it (`admitted`: an input and
    /// its window intent exist, followed as an ordinary continuation), or it
    /// closes unadmitted (`superseded` by a newer cause, `cancelled`).
    SystemContinuationState {
        Scheduled = "scheduled", Admitted = "admitted", Superseded = "superseded",
        Cancelled = "cancelled"
    }
);

str_enum!(
    /// Why a due system continuation is not admitted yet; it stays
    /// scheduled and is retried.
    SystemDeferral {
        Paused = "paused", NotEnrolled = "not_enrolled",
        ConversationUnavailable = "conversation_unavailable", TimersPaused = "timers_paused",
        HourlyLimit = "hourly_limit", DailyLimit = "daily_limit", QueueFull = "queue_full",
        /// The task waits for the owner's direction (chain limit reached).
        NeedsDirection = "needs_direction",
        /// Another continuation of the task is already pending or queued.
        Carried = "carried",
        /// The owner set a limit of 0 for this conversation.
        Disabled = "disabled"
    }
);

str_enum!(
    /// Why a system continuation closed without being admitted.
    SystemClosed { OwnerStop = "owner_stop", TaskClosed = "task_closed", Replaced = "replaced" }
);
