//! Optional installation-local coordinator pin and heartbeat.
use crate::{ConversationId, Store, Uuid};
use serde::Deserialize;
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Deserialize)]
struct Pin {
    conversation_id: ConversationId,
    session: Uuid,
    display: String,
}

#[derive(Deserialize)]
pub(crate) struct Heartbeat {
    session: Uuid,
    refreshed_at: u64,
    live_until: u64,
}

impl Heartbeat {
    pub(crate) fn is_live(&self) -> bool {
        const MAX_LEASE_SECS: u64 = 600;
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .is_ok_and(|now| {
                let now = now.as_secs();
                self.refreshed_at <= now
                    && self.live_until > now
                    && self.live_until <= now.saturating_add(MAX_LEASE_SECS)
                    && self.live_until <= self.refreshed_at.saturating_add(MAX_LEASE_SECS)
            })
    }
}

impl Store {
    pub fn with_coordinator_config(mut self, path: Option<PathBuf>) -> Self {
        self.coordinator_config = path;
        self
    }

    pub async fn coordinator_label(&self, conversation: &ConversationId) -> Option<String> {
        self.coordinator_attachment(conversation)
            .await
            .map(|(_, label)| label)
    }

    pub(crate) async fn coordinator_attachment(
        &self,
        conversation: &ConversationId,
    ) -> Option<(Heartbeat, String)> {
        let config = self.coordinator_config.clone()?;
        let conversation = conversation.clone();
        // Never hold Core's writer while waiting for installation-local files.
        tokio::time::timeout(
            Duration::from_millis(100),
            tokio::task::spawn_blocking(move || read_attachment(&config, &conversation)),
        )
        .await
        .ok()
        .and_then(std::result::Result::ok)
        .flatten()
    }
}

fn read_attachment(config: &Path, conversation: &ConversationId) -> Option<(Heartbeat, String)> {
    let pin: Pin = read_json(config)?;
    if &pin.conversation_id != conversation
        || pin.session.is_nil()
        || pin.display.trim().is_empty()
        || pin.display.chars().any(char::is_control)
    {
        return None;
    }
    let heartbeat: Heartbeat = read_json(&config.with_file_name("coordinator-attached.json"))?;
    if heartbeat.session != pin.session || !heartbeat.is_live() {
        return None;
    }
    Some((heartbeat, pin.display))
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    const MAX_BYTES: u64 = 4096;
    if !fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}
