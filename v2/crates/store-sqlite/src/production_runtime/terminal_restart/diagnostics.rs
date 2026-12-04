//! Closed, non-authorizing restart observations. Emit only after SQL locks drop.
use super::*;
use std::{io::Write, time::Instant};

#[derive(Clone, Copy, Debug)]
pub(super) enum Phase {
    Request,
    WorkspacePreflight,
    BeginWriter,
    AuthenticateOwner,
    Supervisor,
    GracefulPredecessor,
    RetiredWindowPredecessor,
    Descendants,
    TerminalBinding,
    TakeoverRows,
    PhysicalHandoff,
    RebindWindow,
    RebindWorkspace,
    ReserveMetadata,
}

pub(super) struct Diagnostics {
    phase: Phase,
    started: Instant,
    elapsed: Vec<(Phase, u128)>,
    /// The check behind the latest `Fenced` refusal (fence_reason.rs): a
    /// closed code such as `workspace_handoff_expired`, never a value.
    reason: Option<&'static str>,
}
impl Diagnostics {
    pub(super) fn new() -> Self {
        // A code left by an earlier, unrelated operation is never this one's.
        let _ = super::super::fence_reason::take();
        Self {
            phase: Phase::Request,
            started: Instant::now(),
            elapsed: Vec::with_capacity(14),
            reason: None,
        }
    }
    /// A new attempt: an earlier attempt's code never describes this one.
    pub(super) fn start_attempt(&mut self) {
        let _ = super::super::fence_reason::take();
        self.reason = None;
    }
    /// Take the recorded fence code right where an attempt was refused, before
    /// any await can move this task to another thread. Codes are thread-local,
    /// so this is a best-effort observation, never authority.
    pub(super) fn note_fence(&mut self) {
        if let Some(reason) = super::super::fence_reason::take() {
            self.reason = Some(reason);
        }
    }
    pub(super) fn enter(&mut self, phase: Phase) {
        self.elapsed
            .push((self.phase, self.started.elapsed().as_micros()));
        self.phase = phase;
        self.started = Instant::now();
    }
    pub(super) fn emit<T>(&self, result: &Result<T>) {
        self.emit_to(result, &mut std::io::stderr().lock());
    }
    fn emit_to<T>(&self, result: &Result<T>, sink: &mut impl Write) {
        let Err(error) = result else { return };
        // RuntimeStoreError is a closed, payload-free enum. Never log SQL,
        // credentials, project paths, native IDs or request bodies here.
        let reason = match error {
            RuntimeStoreError::Fenced => self.reason.unwrap_or("unrecorded"),
            _ => "none",
        };
        let _ = writeln!(
            sink,
            "terminal_reattachment phase={:?} class={error:?} elapsed_us={} reason={reason}",
            self.phase,
            self.started.elapsed().as_micros()
        );
        for (phase, elapsed) in &self.elapsed {
            let _ = writeln!(
                sink,
                "terminal_reattachment completed_phase={phase:?} elapsed_us={elapsed}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Broken;
    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
    }
    fn emitted(diagnostics: &Diagnostics, result: &Result<()>) -> String {
        let mut output = Vec::new();
        diagnostics.emit_to(result, &mut output);
        String::from_utf8(output).unwrap()
    }

    #[test]
    fn a_fenced_reattachment_names_the_check_that_refused_it() {
        let _ = crate::production_runtime::fence_reason::take();
        let mut diagnostics = Diagnostics::new();
        diagnostics.enter(Phase::PhysicalHandoff);
        let _ = crate::production_runtime::fence_reason::fenced("workspace_handoff_expired");
        diagnostics.note_fence();
        let line = emitted(&diagnostics, &Err(RuntimeStoreError::Fenced));
        assert!(line.starts_with("terminal_reattachment phase=PhysicalHandoff class=Fenced "));
        assert!(line
            .lines()
            .next()
            .unwrap()
            .ends_with(" reason=workspace_handoff_expired"));
        // The code was taken: a later, unrelated refusal cannot reuse it.
        assert_eq!(crate::production_runtime::fence_reason::take(), None);
    }

    #[test]
    fn a_later_attempt_never_reports_an_earlier_attempts_code() {
        let mut diagnostics = Diagnostics::new();
        let _ = crate::production_runtime::fence_reason::fenced("workspace_handoff_expired");
        diagnostics.note_fence();
        diagnostics.start_attempt();
        let line = emitted(&diagnostics, &Err(RuntimeStoreError::Fenced));
        assert!(line.lines().next().unwrap().ends_with(" reason=unrecorded"));
    }

    #[test]
    fn a_stale_code_or_another_error_class_is_never_reported_as_the_reason() {
        let _ = crate::production_runtime::fence_reason::fenced("workspace_scope");
        let mut diagnostics = Diagnostics::new();
        diagnostics.note_fence();
        let line = emitted(&diagnostics, &Err(RuntimeStoreError::Fenced));
        assert!(line.lines().next().unwrap().ends_with(" reason=unrecorded"));
        let line = emitted(&diagnostics, &Err(RuntimeStoreError::Unavailable));
        assert!(line.lines().next().unwrap().ends_with(" reason=none"));
    }

    #[test]
    fn failed_diagnostic_sink_preserves_original_result() {
        let mut diagnostics = Diagnostics::new();
        diagnostics.enter(Phase::PhysicalHandoff);
        let result: Result<()> = Err(RuntimeStoreError::Fenced);
        diagnostics.emit_to(&result, &mut Broken);
        assert!(matches!(result, Err(RuntimeStoreError::Fenced)));
        let successful = Ok(17);
        let mut output = Vec::new();
        diagnostics.emit_to(&successful, &mut output);
        assert_eq!(successful, Ok(17));
        assert!(output.is_empty());
    }
}
