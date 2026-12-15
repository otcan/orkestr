//! Deep-linkable locations. Every workspace view has a URL fragment, so
//! reload keeps the view and back/forward move between views:
//!
//! - `#conversation/<id>` (chat) or `#conversation/<id>/<tab>`
//! - `#conversation/<id>?question=<event>&at=<sequence>` (accepted question)
//! - `#conversation/<id>/history?input=<message>&at=<sequence>` (owner input)
//! - `#v1/<thread>`: a linked V1 chat
//! - `#host` (overview) and `#host/details?range=15m|1h|24h|7d`
//! - `/virtual-desks`: owner-wide desks (old `#conversation/<id>/virtual-desks`
//!   links open it too)
//! - `#settings`: Orkestr settings, owned by the account and this server
//!   (password, credentials, provider sign-in, installation). A conversation's
//!   own settings stay at `#conversation/<id>/settings` (ORK-789).
//! - `#credentials`: the owner's passwords, tokens and API keys (ORK-826),
//!   opened from Orkestr settings.
//! - `#sites`: the sites and apps the owner's chats published (ORK-834),
//!   opened from Orkestr settings, a chat's Site link or the Apps page.
//! - Task Center starts at `#ledger`, a compact thread catch-up. Legacy
//!   overview/all/threads/goals/coverage links remain readable there; a
//!   conversation-filtered task link opens Current work. `#ledger/alerts`
//!   remains an on-demand system inspector.
//! - `#apps`: the owner's tools and apps the host lists (for example the
//!   credential store's own UI) and his live sites, opened from the header.
//!
//! Navigation groups (ORK-786): a conversation shows [`Tab::PRIMARY`] and
//! keeps the rest under "More" ([`Tab::MORE`]); [`Tab::GLOBAL`] views belong
//! to the app header and never take a conversation's scope.
use crate::task_center::TaskFilters;
use orkestr_v2_contracts::{ledger::QuestionAnchor, EventId, HostMetricsRange};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Chat,
    CurrentWork,
    Work,
    Files,
    History,
    Projects,
    Timers,
    Tracker,
    Memory,
    LiveMap,
    VirtualDesks,
    Host,
    Settings,
    OrkestrSettings,
    Credentials,
    Sites,
    Apps,
    Ledger,
}

impl Tab {
    pub const ALL: [Tab; 18] = [
        Tab::Chat,
        Tab::CurrentWork,
        Tab::Work,
        Tab::Files,
        Tab::History,
        Tab::Projects,
        Tab::Timers,
        Tab::Tracker,
        Tab::Memory,
        Tab::LiveMap,
        Tab::VirtualDesks,
        Tab::Host,
        Tab::Settings,
        Tab::OrkestrSettings,
        Tab::Credentials,
        Tab::Sites,
        Tab::Apps,
        Tab::Ledger,
    ];
    /// Always visible in a conversation's heading.
    pub const PRIMARY: [Tab; 2] = [Tab::Chat, Tab::Files];
    /// A conversation's other destinations, listed under "More".
    pub const MORE: [Tab; 9] = [
        Tab::CurrentWork,
        Tab::Timers,
        Tab::Work,
        Tab::History,
        Tab::Projects,
        Tab::Tracker,
        Tab::Memory,
        Tab::LiveMap,
        Tab::Settings,
    ];
    /// Owner-wide views, opened from the app header (Credentials and Sites
    /// from Orkestr settings; Sites also from Apps).
    pub const GLOBAL: [Tab; 7] = [
        Tab::Ledger,
        Tab::VirtualDesks,
        Tab::Host,
        Tab::OrkestrSettings,
        Tab::Credentials,
        Tab::Sites,
        Tab::Apps,
    ];

    /// Shows the chat: Chat itself, and Files, whose panel opens beside or
    /// over the same chat so a connected folder keeps working (ORK-809).
    pub fn shows_chat(self) -> bool {
        matches!(self, Tab::Chat | Tab::Files)
    }
    /// An owner-wide view: its route carries no conversation.
    pub fn is_global(self) -> bool {
        Tab::GLOBAL.contains(&self)
    }
    pub fn in_more(self) -> bool {
        Tab::MORE.contains(&self)
    }
    pub fn label(self) -> &'static str {
        match self {
            Tab::Chat => "Chat",
            Tab::CurrentWork => "Current work",
            Tab::Work => "Execution details",
            Tab::Files => "Files",
            Tab::History => "History",
            Tab::Projects => "Projects",
            Tab::Timers => "Schedules",
            Tab::Tracker => "Job tracker",
            Tab::Memory => "Memory",
            Tab::LiveMap => "Live map",
            Tab::VirtualDesks => "Virtual desks",
            Tab::Host => "Host resources",
            Tab::Settings => "Chat settings",
            Tab::OrkestrSettings => "Orkestr settings",
            Tab::Credentials => "Credentials",
            Tab::Sites => "Sites",
            Tab::Apps => "Apps",
            Tab::Ledger => "Task Center",
        }
    }
    pub fn slug(self) -> &'static str {
        match self {
            Tab::Chat => "chat",
            Tab::CurrentWork => "current-work",
            Tab::Work => "work",
            Tab::Files => "files",
            Tab::History => "history",
            Tab::Projects => "projects",
            Tab::Timers => "timers",
            Tab::Tracker => "tracker",
            Tab::Memory => "memory",
            Tab::LiveMap => "live-map",
            Tab::VirtualDesks => "virtual-desks",
            Tab::Host => "host",
            Tab::Settings => "settings",
            Tab::OrkestrSettings => "orkestr-settings",
            Tab::Credentials => "credentials",
            Tab::Sites => "sites",
            Tab::Apps => "apps",
            Tab::Ledger => "ledger",
        }
    }
    pub fn from_label(label: &str) -> Option<Tab> {
        Tab::ALL.into_iter().find(|t| t.label() == label)
    }
    fn from_slug(slug: &str) -> Option<Tab> {
        Tab::ALL
            .into_iter()
            .find(|t| t.slug() == slug && !t.is_global())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    VirtualDesks,
    OrkestrSettings,
    Credentials,
    Sites,
    Apps,
    Ledger,
    LedgerAll(TaskFilters),
    LedgerThreads,
    LedgerAlerts,
    LedgerGoals,
    LedgerOverview,
    LedgerCoverage,
    Conversation {
        id: String,
        tab: Tab,
    },
    ConversationRequest {
        id: String,
        request: String,
    },
    ConversationQuestion {
        id: String,
        anchor: QuestionAnchor,
    },
    ConversationInput {
        id: String,
        anchor: InputBookmark,
    },
    V1Thread {
        thread: String,
    },
    Host {
        charts: bool,
        range: HostMetricsRange,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputBookmark {
    pub message: uuid::Uuid,
    pub sequence: i64,
}

fn input_bookmark(query: &str) -> Option<InputBookmark> {
    let (id, raw_sequence) = query.strip_prefix("input=")?.split_once("&at=")?;
    let sequence: i64 = raw_sequence.parse().ok()?;
    if sequence <= 0 || raw_sequence != sequence.to_string() {
        return None;
    }
    Some(InputBookmark {
        message: uuid(id)?.parse().ok()?,
        sequence,
    })
}

#[cfg(test)]
#[test]
fn unassigned_input_bookmark_round_trips_only_exact_history_pointers() {
    let conversation = "10000000-0000-4000-8000-000000000001";
    let input = "10000000-0000-4000-8000-000000000002";
    let original = format!("#conversation/{conversation}/history?input={input}&at=15");
    let Some(route @ Route::ConversationInput { .. }) = Route::parse(&original) else {
        panic!("missing source route");
    };
    assert_eq!(route.hash(), original);
    for query in [
        format!("input={input}&at=0"),
        format!("input={input}&at=01"),
        format!("input={input}&at=15&extra=1"),
    ] {
        assert!(Route::parse(&format!("#conversation/{conversation}/history?{query}")).is_none());
    }
}

fn uuid(value: &str) -> Option<String> {
    let ok = value.len() == 36
        && value.char_indices().all(|(i, c)| {
            if [8, 13, 18, 23].contains(&i) {
                c == '-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
        && value != "00000000-0000-0000-0000-000000000000";
    ok.then(|| value.to_ascii_lowercase())
}

fn thread(value: &str) -> Option<String> {
    ((1..=200).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
        && value != "."
        && value != "..")
        .then(|| value.to_owned())
}

fn question_anchor(query: &str) -> Option<QuestionAnchor> {
    let (id, sequence) = query.strip_prefix("question=")?.split_once("&at=")?;
    let acceptance_sequence: i64 = sequence.parse().ok()?;
    if acceptance_sequence <= 0 || sequence != acceptance_sequence.to_string() {
        return None;
    }
    Some(QuestionAnchor {
        completion_event_id: EventId(uuid(id)?.parse().ok()?),
        acceptance_sequence,
    })
}

impl Route {
    pub fn is_task_center(&self) -> bool {
        matches!(
            self,
            Self::Ledger
                | Self::LedgerAll(_)
                | Self::LedgerThreads
                | Self::LedgerAlerts
                | Self::LedgerOverview
                | Self::LedgerGoals
                | Self::LedgerCoverage
        )
    }

    pub fn parse(hash: &str) -> Option<Route> {
        let rest = hash.strip_prefix('#').unwrap_or(hash);
        let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
        let parts: Vec<&str> = path.split('/').collect();
        match parts.as_slice() {
            ["conversation", id, "request", request] if path == rest => {
                Some(Route::ConversationRequest {
                    id: uuid(id)?,
                    request: uuid(request)?,
                })
            }
            ["conversation", id] => {
                let id = uuid(id)?;
                Some(match question_anchor(query) {
                    Some(anchor) => Route::ConversationQuestion { id, anchor },
                    None => Route::Conversation { id, tab: Tab::Chat },
                })
            }
            ["conversation", id, "virtual-desks"] => {
                uuid(id)?;
                Some(Route::VirtualDesks)
            }
            ["conversation", id, "history"] if !query.is_empty() => {
                Some(Route::ConversationInput {
                    id: uuid(id)?,
                    anchor: input_bookmark(query)?,
                })
            }
            ["virtual-desks"] | ["", "virtual-desks"] | ["", "virtual-desks", ""] => {
                Some(Route::VirtualDesks)
            }
            ["settings"] => Some(Route::OrkestrSettings),
            ["credentials"] => Some(Route::Credentials),
            ["sites"] => Some(Route::Sites),
            ["apps"] => Some(Route::Apps),
            ["ledger"] => Some(Route::Ledger),
            ["ledger", "all"] => Some(Route::LedgerAll(TaskFilters::from_query(query))),
            ["ledger", "threads"] => Some(Route::LedgerThreads),
            ["ledger", "alerts"] => Some(Route::LedgerAlerts),
            ["ledger", "overview"] => Some(Route::LedgerOverview),
            ["ledger", "goals"] => Some(Route::LedgerGoals),
            ["ledger", "coverage"] => Some(Route::LedgerCoverage),
            ["conversation", id, slug] => Some(Route::Conversation {
                id: uuid(id)?,
                tab: Tab::from_slug(slug)?,
            }),
            ["v1", id] => Some(Route::V1Thread {
                thread: thread(id)?,
            }),
            ["host"] | ["host", "details"] => {
                let range = query
                    .split('&')
                    .find_map(|p| p.strip_prefix("range="))
                    .map(HostMetricsRange::parse);
                Some(Route::Host {
                    charts: parts.len() == 2,
                    range: match range {
                        None => HostMetricsRange::Hour1,
                        Some(found) => found?,
                    },
                })
            }
            _ => None,
        }
    }

    pub fn hash(&self) -> String {
        match self {
            Route::VirtualDesks => "/virtual-desks".into(),
            Route::OrkestrSettings => "#settings".into(),
            Route::Credentials => "#credentials".into(),
            Route::Sites => "#sites".into(),
            Route::Apps => "#apps".into(),
            Route::Ledger => "#ledger".into(),
            Route::LedgerAll(filters) => {
                let query = filters.query();
                if query.is_empty() {
                    "#ledger/all".into()
                } else {
                    format!("#ledger/all?{query}")
                }
            }
            Route::LedgerThreads => "#ledger/threads".into(),
            Route::LedgerAlerts => "#ledger/alerts".into(),
            Route::LedgerOverview => "#ledger/overview".into(),
            Route::LedgerGoals => "#ledger/goals".into(),
            Route::LedgerCoverage => "#ledger/coverage".into(),
            Route::Conversation { id, tab: Tab::Chat } => format!("#conversation/{id}"),
            Route::Conversation { id, tab } => format!("#conversation/{id}/{}", tab.slug()),
            Route::ConversationRequest { id, request } => {
                format!("#conversation/{id}/request/{request}")
            }
            Route::ConversationQuestion { id, anchor } => format!(
                "#conversation/{id}?question={}&at={}",
                anchor.completion_event_id, anchor.acceptance_sequence
            ),
            Route::ConversationInput { id, anchor } => format!(
                "#conversation/{id}/history?input={}&at={}",
                anchor.message, anchor.sequence
            ),
            Route::V1Thread { thread } => format!("#v1/{thread}"),
            Route::Host { charts: false, .. } => "#host".into(),
            Route::Host {
                charts: true,
                range,
            } => format!("#host/details?range={}", range.label()),
        }
    }
}
