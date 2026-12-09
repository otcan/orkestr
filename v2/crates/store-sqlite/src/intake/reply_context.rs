//! Transport reply context stored in the existing message_reply_to JSON row.
use orkestr_v2_contracts::{ledger::WhatsappLedgerReply, ReplyTo};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum ReplyContext {
    Whatsapp {
        quote: Option<ReplyTo>,
        whatsapp: WhatsappLedgerReply,
    },
    Quote(ReplyTo),
}

impl ReplyContext {
    pub(crate) fn quote_ref(&self) -> Option<&ReplyTo> {
        match self {
            Self::Whatsapp { quote, .. } => quote.as_ref(),
            Self::Quote(quote) => Some(quote),
        }
    }

    pub(crate) fn quote(self) -> Option<ReplyTo> {
        match self {
            Self::Whatsapp { quote, .. } => quote,
            Self::Quote(quote) => Some(quote),
        }
    }
}
