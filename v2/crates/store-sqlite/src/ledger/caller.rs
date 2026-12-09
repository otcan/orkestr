use super::*;

/// The authenticated actor of one command; never built from request fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Caller {
    /// A verified owner session. `source_message`: the owner's own message
    /// this command comes from (it carries any continuation).
    Owner {
        owner: OwnerId,
        channel: LedgerChannel,
        source_message: Option<Uuid>,
        binding: Option<MessageBinding>,
    },
    /// The conversation's agent grant with its running Deep run and the
    /// input message that run was admitted for.
    Agent {
        owner: OwnerId,
        conversation: ConversationId,
        run_id: Uuid,
        input: Uuid,
    },
    Coordinator {
        owner: OwnerId,
        conversation: ConversationId,
    },
}
impl Caller {
    pub(crate) fn owner(&self) -> &OwnerId {
        match self {
            Self::Owner { owner, .. }
            | Self::Agent { owner, .. }
            | Self::Coordinator { owner, .. } => owner,
        }
    }
    pub(super) fn actor(&self) -> LedgerActor {
        match self {
            Self::Owner { .. } => LedgerActor::Owner,
            Self::Agent { .. } => LedgerActor::Agent,
            Self::Coordinator { .. } => LedgerActor::Coordinator,
        }
    }
    pub(super) fn channel(&self) -> LedgerChannel {
        match self {
            Self::Owner { channel, .. } => *channel,
            Self::Agent { .. } => LedgerChannel::Agent,
            Self::Coordinator { .. } => LedgerChannel::Coordinator,
        }
    }
    pub(super) fn scope(&self) -> String {
        match self {
            Self::Owner {
                source_message: Some(message),
                ..
            } => format!("message:{message}"),
            Self::Owner { .. } => "owner".into(),
            Self::Agent { conversation, .. } => format!("agent:{conversation}"),
            Self::Coordinator { conversation, .. } => format!("coordinator:{conversation}"),
        }
    }
    pub(super) fn run(&self) -> Option<Uuid> {
        match self {
            Self::Agent { run_id, .. } => Some(*run_id),
            Self::Owner { .. } | Self::Coordinator { .. } => None,
        }
    }
    pub(super) fn is_owner(&self) -> bool {
        matches!(self, Self::Owner { .. })
    }
}
