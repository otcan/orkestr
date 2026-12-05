use orkestr_v2_contracts::{ExecutionControlRequest, RunId};
use serde::Deserialize;

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum StopOrigin {
    #[default]
    Owner,
    ReleaseTrain,
}

/// Deep Stop alone accepts a release-train origin. The exact-run control
/// fields and both owner authentication and CSRF checks still apply.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeepStopRequest {
    run_id: RunId,
    expected_revision: i64,
    expected_control_revision: Option<i64>,
    request_key: String,
    #[serde(default)]
    stop_origin: StopOrigin,
}

impl DeepStopRequest {
    pub(super) fn into_control(self) -> (ExecutionControlRequest, StopOrigin) {
        let control = ExecutionControlRequest {
            run_id: self.run_id,
            expected_revision: self.expected_revision,
            expected_control_revision: self.expected_control_revision,
            request_key: self.request_key,
        };
        (control, self.stop_origin)
    }
}
