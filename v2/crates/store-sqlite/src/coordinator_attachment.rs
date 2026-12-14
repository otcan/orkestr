//! Optional installation-local coordinator pin and heartbeat.
#[cfg(unix)]
use crate::Uuid;
use crate::{ConversationId, Store};
use serde::Deserialize;
#[cfg(unix)]
use std::{fs, io::Read, os::unix::fs::MetadataExt};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub(crate) struct CoordinatorConfig {
    path: PathBuf,
    pin_uid: u32,
}

#[cfg(unix)]
#[derive(Deserialize)]
struct Pin {
    conversation_id: ConversationId,
    session: Uuid,
    display: String,
    heartbeat_uid: u32,
}

#[derive(Deserialize)]
pub(crate) struct Heartbeat {
    #[cfg(unix)]
    session: Uuid,
    refreshed_at: u64,
    live_until: u64,
    // Optional observation only. A malformed hint must never invalidate a lease.
    #[serde(default)]
    working: serde_json::Value,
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
        self.coordinator_config = path.map(|path| Arc::new(CoordinatorConfig { path, pin_uid: 0 }));
        self
    }

    /// Configure a synthetic attachment fixture for an unprivileged test.
    #[cfg(all(unix, any(test, feature = "coordinator-test-fixtures")))]
    pub fn with_coordinator_fixture(mut self, path: PathBuf, pin_uid: u32) -> Self {
        self.coordinator_config = Some(Arc::new(CoordinatorConfig { path, pin_uid }));
        self
    }

    pub async fn coordinator_label(&self, conversation: &ConversationId) -> Option<String> {
        self.coordinator_attachment(conversation)
            .await
            .map(|(_, label)| label)
    }

    /// One pinned coordinator per installation. The caller intersects this
    /// observation with its existing authenticated sidebar result.
    pub async fn working_coordinator(&self) -> Option<ConversationId> {
        let config = self.coordinator_config.clone()?;
        tokio::time::timeout(
            Duration::from_millis(100),
            tokio::task::spawn_blocking(move || {
                let (id, heartbeat, _) = read_pinned(&config.path, config.pin_uid)?;
                let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
                // The producer renews every 30 seconds. Activity expires before
                // the attachment, even if a provider exits without cleanup.
                (heartbeat.working.as_bool() == Some(true)
                    && now.saturating_sub(heartbeat.refreshed_at) < 60)
                    .then_some(id)
            }),
        )
        .await
        .ok()?
        .ok()?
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
            tokio::task::spawn_blocking(move || {
                read_attachment(&config.path, &conversation, config.pin_uid)
            }),
        )
        .await
        .ok()
        .and_then(std::result::Result::ok)
        .flatten()
    }
}

fn read_attachment(
    config: &Path,
    conversation: &ConversationId,
    pin_uid: u32,
) -> Option<(Heartbeat, String)> {
    let (id, heartbeat, label) = read_pinned(config, pin_uid)?;
    (&id == conversation).then_some((heartbeat, label))
}

#[cfg(unix)]
fn read_pinned(config: &Path, pin_uid: u32) -> Option<(ConversationId, Heartbeat, String)> {
    let pin_file = open_regular(config, pin_uid)?;
    let Some(pin) = read_json::<Pin>(pin_file) else {
        crate::store_diagnostics::coordinator_pin_invalid();
        return None;
    };
    if pin.session.is_nil()
        || pin.display.trim().is_empty()
        || pin.display.chars().any(char::is_control)
    {
        return None;
    }
    let pin_dir = config.parent()?;
    let heartbeat_dir = if pin_dir.file_name().is_some_and(|name| name == "pin") {
        pin_dir.parent()?
    } else {
        pin_dir
    };
    let heartbeat_file = open_regular(
        &heartbeat_dir.join("coordinator-attached.json"),
        pin.heartbeat_uid,
    )?;
    let heartbeat: Heartbeat = read_json(heartbeat_file)?;
    if heartbeat.session != pin.session || !heartbeat.is_live() {
        return None;
    }
    Some((pin.conversation_id, heartbeat, pin.display))
}

#[cfg(not(unix))]
fn read_pinned(_: &Path, _: u32) -> Option<(ConversationId, Heartbeat, String)> {
    None
}

#[cfg(unix)]
fn open_regular(path: &Path, uid: u32) -> Option<fs::File> {
    use rustix::fs::{open, Mode, OFlags};

    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = fs::File::from(open(path, flags, Mode::empty()).ok()?);
    let metadata = file.metadata().ok()?;
    (metadata.is_file() && metadata.uid() == uid && metadata.mode() & 0o022 == 0).then_some(file)
}

#[cfg(unix)]
fn read_json<T: serde::de::DeserializeOwned>(file: fs::File) -> Option<T> {
    const MAX_BYTES: u64 = 4096;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

#[cfg(all(test, unix))]
mod tests;
