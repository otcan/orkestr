# Goal completion recovery

This extends the existing goal completion pilot. A completed prerequisite can
advance one existing, owner-created task that the owner linked to the same goal.
It does not invent a next task, change a goal, or grant permission for an action.

## Production path

The trusted timer configuration can select one reviewed conversation with
`goal_completion_pilot_conversation: "<conversation UUID>"`. The existing
protected timer bootstrap reads this private configuration and accepts only a
canonical, non-nil UUID. The optional selector defaults to off; an invalid
selector keeps the pilot off while ordinary timers may continue. Ambient
environment variables do not select a pilot. This selection does not enroll the
conversation or enable Goals. Both opt-ins and the owner's continuation limits
still apply. The authenticated timer supervisor inherits the selected scope.

The normal completion command and recovery use the same successor predicate.
The timer supervisor additionally reads a bounded page of canonical completion
events before its normal continuation admission pass. A durable cursor advances
over eight events per pass and wraps at the end. Consequently an old blocked
item does not hide later eligible work, and changed conditions are reconsidered.

Recovery records a system-authored dependency fact and uses the existing
continuation scheduling helper. A stored source run is causal metadata, not a
claim that an agent is currently running. A completed task must retain evidence;
recovery never manufactures completion evidence from a successful provider run.
An agent completion is eligible for catch-up only after its original primary
Deep run has succeeded, and only while its authenticated source, task linkage,
goal revision and pre-existing grant remain current. A failed sweep rolls back
its transaction and leaves ordinary continuation admission available.
The dependency update, continuation, evidence event and scan cursor commit in
one transaction. A lost acknowledgement or restart cannot schedule another copy.

## Fences

Recovery requires exactly one eligible successor. It does not choose between
multiple ready tasks. The goal and target task must remain active, appropriately
linked and free of other waits or blocking requests. A pending continuation
already carrying the target is left alone. Per-run and conversation limits
remain in effect. Admission rechecks revisions, goal settings, pauses, waits,
grants, drain state, capacity and the owner's Stop boundary.

When otherwise current completion evidence has no single successor, the same
selection records an explanation for goal cards, thread details and native work
context. Temporarily disabled, paused, blocked or planned work is deferred instead
of being recorded as missing work. Deferral does not consume the completion and
the bounded recovery pass can reconsider it after the condition changes. These
explanations grant no scheduling authority; only a ready, authorized existing
successor can enter the continuation path.

A recorded end-of-turn disposition does not invalidate its own completion.
Recovery recognizes its audit event only through an applied, recorded
`turn.disposition` receipt for the same successful run and original input, with
the exact current task revision included in that record. An event name alone is
not enough. Later task edits, different runs, missing receipts and unresolved
dispositions still prevent recovery. The disposition itself grants no admission.

A Stop after completion still applies when the pilot is enabled later. Every
new task completion atomically stores the canonical runtime Stop watermark.
Recovery uses that watermark with the ordinary Stop predicate, including its
recognized platform-cut exceptions. It never uses wall-clock ordering. For a
historical completion lacking this fence, the authentic source run input supplies
a conservative earlier watermark. A historical owner completion with neither
a fence nor a run is left for reconciliation. The unrelated ledger-event and
runtime sequence numbers are never compared. The current owner controls and an
explicitly authorized new work turn remain the way to resume stopped work.

Only the existing authenticated timer supervisor can run the sweep. The public
browser, adapter, ordinary agent and an unbound Store cannot invoke admission
by selecting a conversation identifier.

## Migration and rollback

Migration `0125_goal_completion_recovery.sql` creates only the owner/conversation
scan cursor and completion Stop fences. SHA-384:

`4cb51f9ebb773596fe909ece4aaf0b72844b033c65341d91053f9ba36d6634393d19c5b6e66eef1c6c2ccfeacd2d8a2d`

The operator must verify the pinned migration checksum and schema, then run
`ROLLBACK_0125_CHECK` and `ROLLBACK_0125_DDL` in one `BEGIN IMMEDIATE` transaction.
The DDL-only inverse is refused while either new table contains data. Production
activation, qualification and rollback remain owned by the existing release
train; a feature branch or a configured test fixture is not deployment evidence.

## Acceptance

Focused tests cover completion before pilot selection, one recovered admission,
restart replay, owner Stop before enrollment, another unresolved wait, disabled
Goals, refused unbound callers, and atomic rollback when scheduling fails.
Additional fixtures cover clock rollback, historical run fences, owner completion,
a blocked page followed by eligible work, cursor restart, and revisiting an
earlier item after its blocker is removed.
Disposition regressions cover successful recovery after a valid audit, exact
once-only admission, later real task edits and unauthenticated lookalike events.
The existing pilot tests continue to cover live completion and revision fences.
Production acceptance must still observe the exact released Core and UI source,
the selected conversation's actual input and runtime receipt, and rollback
readiness. Neither these fixtures nor the configuration option alone establish
that the pilot has been activated in an installation.
