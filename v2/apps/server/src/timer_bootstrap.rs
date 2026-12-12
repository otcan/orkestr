//! Trusted local scheduler configuration, never an HTTP/browser selector.
use orkestr_v2_application::runtime::RuntimeStoreError;
use orkestr_v2_contracts::ConversationId;
use orkestr_v2_store_sqlite::Store;
use serde::Deserialize;
use std::{
    future::{pending, Future},
    path::{Path, PathBuf},
};
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    schema_version: u32,
    machine_token_file: PathBuf,
    goal_completion_pilot_conversation: Option<serde_json::Value>,
}
#[cfg(unix)]
fn private_file(path: &Path, home: &Path, cap: u64) -> Result<Vec<u8>, &'static str> {
    use std::os::unix::fs::MetadataExt;
    if !path.is_absolute() || path.canonicalize().ok().as_deref() != Some(path) {
        return Err("timer configuration requires canonical absolute paths");
    }
    let meta = std::fs::symlink_metadata(path).map_err(|_| "timer private file unavailable")?;
    let owner = std::fs::metadata(home)
        .map_err(|_| "timer home unavailable")?
        .uid();
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.uid() != owner
        || meta.mode() & 0o777 != 0o600
        || meta.len() > cap
    {
        return Err("timer file must be private and owned by data-home owner");
    }
    use std::io::Read;
    let file = std::fs::File::open(path).map_err(|_| "timer private file unavailable")?;
    let opened = file
        .metadata()
        .map_err(|_| "timer private file unavailable")?;
    if opened.dev() != meta.dev()
        || opened.ino() != meta.ino()
        || opened.uid() != owner
        || opened.mode() & 0o777 != 0o600
        || opened.nlink() != 1
    {
        return Err("timer private file changed during open");
    }
    let mut bytes = Vec::new();
    file.take(cap + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "timer private file unavailable")?;
    if bytes.len() as u64 > cap {
        return Err("timer private file exceeds limit");
    }
    Ok(bytes)
}
#[cfg(not(unix))]
fn private_file(_: &Path, _: &Path, _: u64) -> Result<Vec<u8>, &'static str> {
    Err("timer bootstrap requires Unix ownership checks")
}
/// Trusted local inputs to the initial acquisition and every later acquisition.
pub struct TimerSupervisorBootstrap {
    store: Store,
    home: PathBuf,
    config_path: PathBuf,
}

impl TimerSupervisorBootstrap {
    pub fn new(store: Store, home: PathBuf, config_path: PathBuf) -> Self {
        Self {
            store,
            home,
            config_path,
        }
    }

    /// Pin the optional pilot to the checked timer configuration at startup.
    /// An invalid optional selector leaves the pilot off while timers can run.
    pub fn goal_completion_pilot(
        home: &Path,
        path: &Path,
    ) -> Result<Option<ConversationId>, &'static str> {
        let Some(value) = Self::read_config(home, path)?.goal_completion_pilot_conversation else {
            return Ok(None);
        };
        let conversation = value.as_str().and_then(|value| {
            let id = uuid::Uuid::parse_str(value).ok()?;
            (!id.is_nil() && id.to_string() == value).then_some(ConversationId(id))
        });
        if conversation.is_none() {
            eprintln!("timer goal_completion_pilot_conversation requires one canonical non-nil UUID; pilot off");
        }
        Ok(conversation)
    }

    /// Core supplies a fresh bound scheduler identity. Read the private files
    /// again so an operator can replace a revoked credential without a restart.
    /// A valid credential with a live predecessor starts with timers disarmed.
    pub async fn acquire(&self) -> Result<Option<Store>, &'static str> {
        self.acquire_until(pending()).await
    }

    pub(crate) async fn acquire_until(
        &self,
        stop: impl Future<Output = ()>,
    ) -> Result<Option<Store>, &'static str> {
        tokio::pin!(stop);
        let home = self.home.clone();
        let path = self.config_path.clone();
        let token = tokio::select! {
            biased;
            _ = &mut stop => return Ok(None),
            result = tokio::task::spawn_blocking(move || Self::read_token(&home, &path)) => {
                result.map_err(|_| "timer credential reader failed")??
            }
        };
        match self
            .store
            .authorize_timer_supervisor_until(token.trim(), stop)
            .await
        {
            Ok(supervisor) => Ok(supervisor),
            Err(RuntimeStoreError::Busy) => Ok(None),
            Err(_) => Err("timer supervisor bootstrap refused"),
        }
    }

    fn read_config(home: &Path, path: &Path) -> Result<Config, &'static str> {
        let config: Config = serde_json::from_slice(&private_file(path, home, 4096)?)
            .map_err(|_| "invalid timer configuration")?;
        if config.schema_version != 1 {
            return Err("unsupported timer configuration");
        }
        Ok(config)
    }

    fn read_token(home: &Path, path: &Path) -> Result<String, &'static str> {
        let config = Self::read_config(home, path)?;
        let bytes = private_file(&config.machine_token_file, home, 128)?;
        String::from_utf8(bytes).map_err(|_| "invalid timer machine credential")
    }
}

#[cfg(all(test, unix))]
#[path = "timer_bootstrap_tests.rs"]
mod tests;
