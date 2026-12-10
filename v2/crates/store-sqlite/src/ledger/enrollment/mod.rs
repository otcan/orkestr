//! Owner-managed Task Center participation, separate from legacy enrollment.
use super::*;
use orkestr_v2_contracts::task_center::*;

mod batch;
mod plan;
mod policy;
#[cfg(test)]
mod tests;
mod token;

pub use plan::{EnrollmentClassification, EnrollmentRules};

pub(crate) use policy::PARTICIPATING;
pub(super) use policy::{enrollment_time, footer_enabled};
