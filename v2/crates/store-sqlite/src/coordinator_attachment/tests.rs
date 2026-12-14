use super::{read_attachment, ConversationId, Path, Uuid};
use crate::production_runtime::ledger_fixture::LedgerCase;
use serde_json::{json, Value};
use std::{
    fs,
    os::unix::fs::{symlink, MetadataExt, PermissionsExt},
    time::{SystemTime, UNIX_EPOCH},
};

fn write_pin(config: &Path, conversation: &ConversationId, session: Uuid, uid: Option<Value>) {
    let mut pin = json!({
        "conversation_id": conversation, "session": session, "display": "Coordinator · Example"
    });
    if let Some(uid) = uid {
        pin["heartbeat_uid"] = uid;
    }
    fs::write(config, pin.to_string()).unwrap();
    fs::set_permissions(config, fs::Permissions::from_mode(0o640)).unwrap();
}

#[tokio::test]
async fn coordinator_validates_heartbeat_file_next_to_a_custom_pin() {
    let case = LedgerCase::new().await;
    let config_dir = case.database().with_file_name("operator-config");
    fs::create_dir(&config_dir).unwrap();
    let config = config_dir.join("custom.json");
    let heartbeat = config_dir.join("coordinator-attached.json");
    let session = Uuid::new_v4();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    fs::write(
        &heartbeat,
        json!({"session": session, "refreshed_at": now, "live_until": now + 120}).to_string(),
    )
    .unwrap();
    fs::set_permissions(&heartbeat, fs::Permissions::from_mode(0o644)).unwrap();
    let uid = fs::metadata(&heartbeat).unwrap().uid();
    write_pin(&config, case.home(), session, None);
    let pin_uid = fs::metadata(&config).unwrap().uid();
    let attachment = || read_attachment(&config, case.home(), pin_uid);

    assert!(attachment().is_none(), "missing heartbeat_uid");
    for invalid_uid in [json!(null), json!("123"), json!(-1), json!(1.5)] {
        write_pin(&config, case.home(), session, Some(invalid_uid));
        assert!(attachment().is_none(), "invalid heartbeat_uid");
    }
    write_pin(&config, case.home(), session, Some(json!(uid)));
    assert!(attachment().is_some(), "valid pin and heartbeat");
    assert!(read_attachment(&config, case.home(), pin_uid ^ 1).is_none());
    let store = case
        .store()
        .clone()
        .with_coordinator_config(Some(config.clone()));
    assert_eq!(
        store.coordinator_label(case.home()).await.is_some(),
        pin_uid == 0,
        "normal configuration requires a root-owned pin"
    );
    let observed = case
        .store()
        .clone()
        .with_coordinator_fixture(config.clone(), pin_uid);
    assert_eq!(observed.working_coordinator().await, None);
    for (hint, age, bound, expected) in [
        (json!(true), 0u64, true, true),
        (json!(false), 0, true, false),
        (json!("true"), 0, true, false),
        (json!(true), 65, true, false),
        (json!(true), 0, false, false),
    ] {
        let sid = if bound { session } else { Uuid::new_v4() };
        fs::write(
            &heartbeat,
            json!({"session":sid,"refreshed_at":now-age,"live_until":now+120,"working":hint})
                .to_string(),
        )
        .unwrap();
        assert_eq!(
            observed.working_coordinator().await,
            expected.then(|| case.home().clone())
        );
        assert_eq!(attachment().is_some(), bound);
    }
    fs::write(
        &heartbeat,
        json!({"session":session,"refreshed_at":now,"live_until":now+120}).to_string(),
    )
    .unwrap();
    for mode in [0o660, 0o642] {
        fs::set_permissions(&config, fs::Permissions::from_mode(mode)).unwrap();
        assert!(attachment().is_none(), "unsafe pin mode {mode:o}");
    }
    fs::set_permissions(&config, fs::Permissions::from_mode(0o640)).unwrap();
    for mode in [0o664, 0o646] {
        fs::set_permissions(&heartbeat, fs::Permissions::from_mode(mode)).unwrap();
        assert!(attachment().is_none(), "unsafe heartbeat mode {mode:o}");
    }
    fs::set_permissions(&heartbeat, fs::Permissions::from_mode(0o600)).unwrap();
    write_pin(&config, case.home(), session, Some(json!(uid ^ 1)));
    assert!(attachment().is_none(), "owner mismatch");
    write_pin(&config, case.home(), session, Some(json!(uid)));
    assert!(attachment().is_some(), "matching owner and stricter mode");

    let original = config_dir.join("original.json");
    fs::rename(&heartbeat, &original).unwrap();
    symlink(&original, &heartbeat).unwrap();
    assert!(attachment().is_none(), "symlink to a valid heartbeat");
    fs::remove_file(&heartbeat).unwrap();
    fs::create_dir(&heartbeat).unwrap();
    assert!(attachment().is_none(), "directory at the heartbeat path");
    case.finish().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn coordinator_heartbeat_fifo_is_rejected_without_blocking() {
    use rustix::fs::{mkfifoat, Mode, CWD};
    use std::{sync::mpsc, thread, time::Duration};

    let case = LedgerCase::new().await;
    let config = case.database().with_file_name("coordinator-pin.json");
    let heartbeat = config.with_file_name("coordinator-attached.json");
    let conversation = case.home().clone();
    let uid = fs::metadata(config.parent().unwrap()).unwrap().uid();
    write_pin(&config, &conversation, Uuid::new_v4(), Some(json!(uid)));
    mkfifoat(CWD, &heartbeat, Mode::RUSR | Mode::WUSR).unwrap();

    // Test the synchronous read so the public async timeout cannot hide a blocked open.
    let (result, completed) = mpsc::channel();
    let reader = thread::spawn(move || {
        let _ = result.send(read_attachment(&config, &conversation, uid));
    });
    assert!(completed
        .recv_timeout(Duration::from_secs(2))
        .expect("reading a FIFO with no writer must return")
        .is_none());
    reader.join().unwrap();
    case.finish().await;
}
