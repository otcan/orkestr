use super::{input, Case, ProviderAdmission, ProviderEvent};
use orkestr_v2_application::runtime::RuntimeStore;
use orkestr_v2_contracts::ExecutionControlRequest;

pub(super) enum SourceStop {
    Owner,
    ReleaseTrain,
    Platform,
}

pub(super) async fn stop_source(
    f: &Case,
    source: &ProviderAdmission,
    key: &str,
    origin: SourceStop,
) {
    f.handle
        .append_provider_event(&f.owner, source, &input(source, 1, ProviderEvent::Started))
        .await
        .unwrap();
    let status = f
        .store
        .execution_status(&f.owner, &f.conversation)
        .await
        .unwrap()
        .unwrap();
    let request = ExecutionControlRequest {
        run_id: source.run.run_id.clone(),
        expected_revision: status.revision,
        expected_control_revision: status.control_revision,
        request_key: key.into(),
    };
    let cancel = match origin {
        SourceStop::Owner => {
            f.handle
                .stop_execution_control_authenticated(&f.token, &f.conversation, &request)
                .await
                .unwrap()
                .1
        }
        SourceStop::ReleaseTrain => {
            let browser = format!("browser:{}", "cd".repeat(32));
            f.store.save_session(&browser, &f.owner).await.unwrap();
            f.handle
                .stop_execution_for_release_train_authenticated(&browser, &f.conversation, &request)
                .await
                .unwrap()
                .1
        }
        SourceStop::Platform => f
            .handle
            .request_platform_cancel(&f.owner, &source.run.run_id, key)
            .await
            .unwrap(),
    };
    let mut control = source.clone();
    control.run = cancel.new_fenced_admission;
    f.handle
        .append_provider_event(
            &f.owner,
            &control,
            &input(&control, 2, ProviderEvent::Stopped),
        )
        .await
        .unwrap();
}
