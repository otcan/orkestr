# Orkestr Task Ledger: Product Plan and Architecture

**Prepared for:** Can  
**Date:** 8 December 2026  
**Status:** Implementation proposal, with repository evidence and an ordered delivery backlog  
**Repository baseline inspected:** `otcan/orkestr`, integration commit `f16ad10291760f86b052e337755181d347bc5cbb`

## 1. Decision and product contract

Build a persistent task ledger into Orkestr V2. Make the web app, WhatsApp and agent tools use the same task and request commands. Preserve existing WhatsApp conversations and normal progress updates. Add a global view that lets Can return after several hours and immediately understand what needs action, what finished, what is waiting and what stopped unexpectedly.

The feature succeeds when Can can answer a request through either WhatsApp or the web app and the appropriate authorized work continues without an additional instruction to keep going. The system must distinguish recording an answer, validating it, queueing work and observing that execution actually started.

### Recommended decisions

| Decision | Recommendation |
| --- | --- |
| Authoritative work state | Persistent tasks, requests, dependencies and event history in the existing V2 store |
| WhatsApp | Full two-way interface, including ordinary conversation, task steering, answers and progress |
| Existing notification preferences | Preserve them during migration; offer optional verbosity and digest controls |
| Main web view | Needs you, with a catch-up section and access to all work |
| Unit of work | A concrete outcome that can span multiple agent runs; several tasks may belong to one thread |
| Continuation | Durable intent linked to the existing execution queue and checked again at dispatch |
| Completion | Acceptance criteria plus evidence appropriate to the task |
| Initial infrastructure | Current Rust application, SQLx/SQLite, Dioxus UI and existing WhatsApp connector |
| First release | One complete request, response and continuation path through both interfaces |
| Cross-agent expansion | Reuse current thread asks; introduce broader task-scoped coordination only through an explicit policy design |

### Product invariants

1. Reading, delivering or dismissing a message never resolves a task or request.
2. A completed agent turn never automatically means the user's task is complete.
3. WhatsApp outages do not lose task state or stop otherwise eligible work.
4. An answer must be committed before the system acknowledges that it was recorded.
5. A repeated answer or delivery cannot create a second logical command or continuation.
6. User pause, cancellation and authorization boundaries remain effective at execution time.
7. Agent prose is an interpretation or report; runtime and domain receipts establish authoritative state.
8. A future possible approval does not appear as an actionable request before the proposed action is ready.
9. Ordinary conversation remains available without requiring commands or task IDs.
10. Every unresolved blocker has a responsible actor, a resolution condition, or an explicit unknown that needs reconciliation.

## 2. What the current implementation already provides

These are findings from the pinned repository revision, not a verification of the currently deployed server configuration.

| Existing component | Evidence | Consequence for this feature |
| --- | --- | --- |
| Rust V2 workspace with contracts, application, SQLite store, server and UI | [S1], [S2] | Add the ledger at these existing boundaries |
| SQLite adapter with synchronous durability, transactions and a change feed | [S3] | Store task transitions, events and outbound intents in the same transaction |
| Application storage port that does not wait for provider execution during admission | [S4] | Return a persistence receipt before waiting for a model |
| Durable execution-window queue | [S5] | Link continuation to this queue; retain its admission checks |
| Source continuation that commits input and intent together and rechecks source identity | [S6] | Reuse this pattern for responses and resumptions |
| Cross-thread asks with grants, source identity, correlation and fixed outcomes | [S7], [S8] | Link dependencies to existing asks and preserve their policy |
| WhatsApp groups bound through the existing relay to Rust conversations | [S9] | Extend the adapter while keeping existing chat bindings |
| Connector gateway with durable routing and one WhatsApp browser owner | [S10] | Have one delivery owner per destination and prevent duplicate mirrors |

Two existing names must not mislead the implementation. `worker_tasks` are tied to a parent execution and short-lived dispatch claims; they are not user tasks that persist across many runs [S11]. `conversation_trackers` implement a job-application tracker with company, role and application states; they offer useful storage patterns but not the generic ledger schema [S12].

There is a specific integration question around automatic continuation. The window dispatcher documents an in-memory authenticated credential, while the durable timer controller obtains a supervisor issuer for restart-safe admission [S13], [S14]. These components must be traced through the actual deployment before promising browser-independent continuation. The required implementation gate is an end-to-end test after browser closure, session expiry and server restart. Reuse an appropriate supervisor capability or introduce a narrow ledger-continuation capability. A persisted queue row alone is not authority to execute.

## 3. User experience

### 3.1 Global ledger

The default page has three layers:

1. **Needs you:** unresolved, currently actionable requests addressed to Can, ordered by explicit urgency and impact.
2. **Since your last review:** completed outcomes, material changes, new blockers and recovered or failed runs.
3. **All work:** tasks grouped by thread, with filters for working, queued, external waiting, paused, recovery and completed work.

Counts should state their units. “Four requests across three tasks” is clearer than “four blocked threads.” A thread can have Task A waiting for Can while Task B continues. Filter counts can overlap; the interface must not imply that they are a partition of all work.

Each task row shows title, thread, current stage, next action, responsible actor, waiting age, deadline where present and last verified update. Expanding it reveals its requests, dependency conditions, artifacts, recent events and execution state. The original conversation remains available for context.

Sort Needs you using visible inputs: deadline, user priority, waiting age and work unlocked. Show the explanation for urgency. Agent suggestions can assist prioritization but cannot quietly change the user's priorities.

### 3.2 Actionable request card

An actionable request contains:

- The desired outcome and a concise progress checkpoint.
- The exact missing information, decision, access or approval.
- Why existing information and authority do not settle it.
- A recommended answer or option where useful.
- The minimum response needed from the user.
- What the agent will do next, and any remaining blockers.
- Relevant documents, evidence and links to the originating conversation.
- Request revision and current validity, stored internally.

Illustrative request, not a live status report:

> **Academic research: choose the next experiment**  
> The current benchmark report is ready.  
> **Recommendation:** Run the higher-dimensional comparison next.  
> **Need from you:** Choose that experiment or the robustness study.  
> **After your answer:** The selected work will enter the authorized execution queue.  
> **Still waiting on anything else?** No.

An approval request should already include the material being approved. A request to submit a proposal needs the specific document version, recipient or destination, scope and material terms. Preparatory work should be completed before the user is asked.

### 3.3 Waiting versus needing the user

Use explicit waiting reasons: another task, another agent, an external reply, a scheduled check, missing execution capacity, expired access or recovery after a failure.

For example, a tender task awaiting a buyer clarification should show that dependency and the next check. A possible later submission approval belongs in its plan. The approval becomes actionable after the clarification has been assessed and the exact submission is ready.

Every timed wait has a stored next-check time, timezone and trigger policy. Prefer an actual event when available. Timed checks use the existing durable scheduler. Repeated checks that find no change do not create a fresh request each time.

### 3.4 Catch-up

“What did I miss?” combines current unresolved state with changes since an explicit review cursor. It should answer:

- What needs my response now, including older unanswered items?
- What completed, and where are the results?
- What changed enough to affect a previous decision?
- What is waiting, for whom and until when?
- What stopped unexpectedly?

The database supplies counts, states and event references. An LLM can phrase a concise summary, but it does not invent the queue. Store the snapshot event sequence used for a summary. An explicit catch-up review advances its cursor only through a fully presented contiguous event interval. Opening a task detail or a filtered page does not advance the global cursor, and pagination cannot skip unseen events. WhatsApp delivery and read receipts never advance it. Unresolved requests remain visible after review.

### 3.5 When an agent needs its next task

Each active thread needs a standing objective, authorization bounds, a backlog and a next-work policy. After a run ends, the planner should:

1. Reconcile what was completed and what remains.
2. Continue an eligible existing task within the objective.
3. Propose a bounded next task when the objective supports it.
4. Ask for direction only when the authorized queue is exhausted or a genuine decision is needed.

“Needs direction” is a thread-scoped action request with concrete options. It must not be inferred simply because a thread is idle. A paused or intentionally finished thread should stay quiet. Planning has a bounded work budget and stops on a valid wait condition rather than generating endless new tasks.

## 4. WhatsApp as a full interface

### 4.1 Default behavior

Keep the current thread chats and groups. Preserve normal conversation and the current frequency of updates during migration. The ledger adds structured persistence underneath that experience.

WhatsApp supports these core operations:

| User message or action | Result |
| --- | --- |
| “What needs me across everything?” | Owner-only global action queue, routed to an appropriate private surface |
| “What happened since this morning?” | Catch-up from a specified time or saved review cursor |
| “What is this task waiting for?” | Current dependencies, responsible actors and next checks |
| A reply with missing information | Record and validate the answer against the linked request |
| “Use option B” | Resolve the named or unambiguously referenced decision |
| “Approve the version you just showed me” | Approve the exact current proposal when identity and context establish it |
| “Hold this until Friday” | Pause the specified work until an explicit, acknowledged date and timezone |
| “Drop this task and prioritize the benchmark” | Cancel and reprioritize the identified tasks, reporting each result |
| A voice note or document | Preserve the original, normalize it and link the accepted input to the task |
| “Keep normal updates coming” | Adjust communication preferences without changing task authority |

Optional notification controls are separate: progress frequency, milestone updates, decision alerts, quiet hours and additional digests. Conversation stays available in every mode. A muted digest or quiet period never pauses execution.

Cross-thread catch-up is restricted to an owner-appropriate audience. A client group can discuss its own tasks but should not receive private status from unrelated threads. An optional private central Orkestr chat is useful; adopting the feature should not require moving existing conversations.

### 4.2 Actionable messages and reply binding

An actionable WhatsApp message carries a short reference and an understandable question:

> **Proposal preparation · R-42 · Information needed**  
> I need the legal address to finish the cover page.  
> Reply with the address, or tell me which saved company profile to use.  
> After validation I will finish the document. Submission still requires a separate approval.

Store the canonical message ID, adapter/account/chat identity, provider message ID, task ID, request ID, request revision and action-scope digest. A quote or reply binds to that exact request revision.

Resolve the target in this order:

1. A verified interactive response bound to a specific request, where supported.
2. The provider's reply-to message relationship.
3. An explicit task or request reference in the message.
4. A unique match within the authorized conversation context.
5. A short clarification if the target or intended action is ambiguous.

An unambiguous owner reply to a fully specified request should apply immediately within the existing policy. A vague “yes” with multiple plausible requests must not pick the latest one arbitrarily.

Chat reply binding requires a verified owner message admitted through the WhatsApp adapter with its machine-issued service credential (`service_browser`). Core derives and records that provenance from authentication at admission. This applies to explicit references, quotes, numbered footer answers, WhatsApp edits and agent relays. Earlier inputs with missing provenance are skipped. The web app records answers through the dedicated request cards.

Version the request and proposed action independently from ordinary task progress. Unrelated progress does not invalidate an unchanged approval. Changes to price, recipient, material scope or document content invalidate approval for the changed action.

For old replies: acknowledge an already-applied answer without executing again; explain a superseded request and provide the current one; preserve cancellation; require a current decision when the previous authorization expired. The task reference is an identifier, not a permission grant.

### 4.3 Conversation intake, voice and files

The incoming path first stores the original message and trusted sender envelope. It deduplicates by adapter, account and provider identity, then normalizes text, voice or files. Interpretation proposes one of: ordinary discussion, status query, task instruction, request response or evidence attachment. Shared command handlers validate any mutation.

Ordinary discussion continues through the existing conversation route. The ledger should record explicit work commitments and user instructions at a useful outcome level; it should not convert every sentence or model thought into a task.

Voice handling retains the original recording and links its transcript to any resulting command. Clarify material transcription uncertainty such as an unclear amount or task name. Do not require confirmation of every voice instruction. One message that addresses several tasks produces separately tracked results and clear unresolved ambiguities.

Files needed for continuation require durable artifact references, provenance and content hashes where relevant. Temporary provider URLs are insufficient as the only evidence. Reuse the current staged-attachment and resource-access mechanisms. Credential entry and interactive login can hand off to the existing secure browser flow while the request and result remain visible in WhatsApp.

### 4.4 Transport capabilities

The first implementation should use text, existing reply relationships and short references as the baseline. Buttons are optional. Preserve supported groups, voice and files through the actual deployed adapter and explicitly test them.

The inspected repository uses a scoped WhatsApp relay and connector worker [S9], [S10]. Do not assume the deployed path is Meta Cloud API. If a Meta adapter is used, apply its rules within that adapter: service-window/template requirements, delivery receipts and group limitations [S15], [S16]. Meta's current Groups API does not support interactive messages [S16]. The ledger's core workflow must therefore work without buttons.

### 4.5 One communication owner

An actionable assistant message and a ledger notification should be one canonical communication, with one delivery intent per destination. They must not be independently mirrored by two services.

Distinguish queued, accepted by provider, delivered, read, failed and uncertain delivery. Recheck a queued request before sending so an obsolete question is not presented as current. Preserve ordering where the adapter can, and make each actionable message self-contained because networks can reorder delivery. Rate limits defer sending with backoff; they do not erase a task or pause independent work.

Do not blindly resend uncertain messages. Reconcile through the existing transport journal. The current connector explicitly avoids automatic resend of unconfirmed WhatsApp delivery [S10]. An outgoing echo is not new user input and must not start another agent turn.

## 5. Domain model

### 5.1 Core objects

| Object | Purpose | Important data |
| --- | --- | --- |
| Task | A durable outcome | Owner, thread, title, outcome, acceptance criteria, lifecycle, control state, priority, deadline, checkpoint, revision |
| Run link | Connect work to existing execution attempts | Task ID, existing run ID, assigned step, attempt result and evidence |
| Action request | An input or decision needed from a person or agent | Scope, kind, addressee, exact question, response shape, blocking role, readiness conditions, state, revision |
| Dependency | A condition required for a task or request | Prerequisite reference, satisfaction rule, evidence, optional next check |
| Response | A submitted answer before or after validation | Request revision, authenticated actor, source message, content or artifact references, validation outcome |
| Event | A durable account of a transition | Entity, version, actor, event type, causation, source/evidence references, time and sequence |
| Continuation link | Explain and deduplicate scheduled follow-up | Trigger event, task step/epoch, existing queue identity, checkpoint and authority reference |
| Channel link/delivery | Correlate messages with domain records | Provider identity, canonical message, request revision, delivery intent and result |
| Review cursor | Personal catch-up progress | Owner, scope, last reviewed event sequence |

Tasks can have parent tasks, but a separate general-purpose Goal hierarchy is unnecessary initially. Thread objectives provide the higher-level context. Independent work in one thread should have separate tasks or steps, so one blocked outcome does not freeze all useful work.

Action requests may be scoped directly to a thread for next-direction questions. Information requests can serve several tasks through explicit dependency links. For instance, one validated company address may satisfy several document tasks. Sharing an answer does not imply sharing its content with every thread; access and relevance are checked individually. Approvals remain bound to their specific material actions and are not generalized by an information-sharing rule.

Cancelling Task A disables A's dependency and continuation eligibility, but does not cancel a shared request still needed by Task B. An answer can still satisfy B while A remains cancelled. A paused consumer must not prevent validation for another active, authorized consumer. Shared validation requires valid request-level or active-consumer authority; it cannot borrow a revoked grant from the cancelled task. If no eligible consumer remains, keep the information record without scheduling dependent work.

### 5.2 State semantics

Persist a small task lifecycle: `planned`, `active`, `completed`, `cancelled`. Persist control separately: enabled, paused, and optional resume-after condition. Reopening a completed task is an explicit revision with an event; an old message cannot do it implicitly.

Derive user-facing operational state from the underlying records:

| Display | Meaning |
| --- | --- |
| Needs you | A current, actionable request addressed to the user is unresolved |
| Working | A valid runtime observation identifies active work on the task |
| Queued | Eligible work is waiting for the existing runtime or capacity |
| Waiting | A prerequisite is unsatisfied; show who or what can resolve it |
| Paused | An explicit user or applicable policy control prevents continuation |
| Needs recovery | Execution failed, lost its lease or needs reconciliation |
| Completed | The recorded acceptance condition has been met with evidence |
| Unverified | Imported or stale information lacks a current authoritative assessment |

Operational properties can coexist. A nonblocking decision request can be open while the agent works elsewhere. A thread rollup must preserve that distinction.

A request moves from `open` to `response_received` to `satisfied`. If validation finds missing or invalid information, retain the response and return the request to `open` with the precise remaining question. Other terminal outcomes are `declined`, `cancelled`, `superseded` and `expired`. Readiness is a separate predicate: a request template or plan step is not actionable until its prerequisites hold. A declined approval is a valid response but does not enable the rejected action. It triggers cancellation or replanning according to the answer.

Use the existing runtime's execution states. A successful run can advance, block or finish a task. Link the run result explicitly; do not map success directly to task completion.

### 5.3 Request types

Use a constrained initial set: information, choice, approval, review, access and direction. External waits and runtime capacity are dependency conditions, not fake human requests. Agents should first use already authorized information and tools before escalating an answerable question.

Each request has a stable logical key, such as task plus requirement key, so another run updates the same outstanding need. Text similarity can suggest merges but cannot be the primary deduplication rule. Reopening a genuinely changed requirement creates a new revision or superseding request and retains its history.

### 5.4 Completion and checkpoints

Acceptance criteria must be concrete enough to evaluate. Evidence can be a tested artifact, a submission receipt, a verified configuration change or an accepted decision, depending on the task. Record artifact identity and validation method. An agent assertion alone should not establish a receipt from an external service.

A continuation checkpoint includes objective, accepted progress, artifacts, remaining steps, newly supplied information, applicable constraints and expected next action. It contains operational context, not private reasoning traces. If the original provider session is unavailable or superseded, rehydration into a different session is an explicit, policy-checked recovery path, never a silent substitution.

## 6. Application architecture

Implement the ledger as modules inside the existing V2 application. Keep the current connector process boundary. The following diagram shows task commands and ledger-related delivery; ordinary conversational messages keep their existing execution route.

```mermaid
flowchart TB
    WA["WhatsApp"] --> AD["Existing channel adapter"]
    WEB["Web ledger"] --> CMD["Shared task commands"]
    MCP["Agents and MCP"] --> CMD
    AD --> CMD
    CMD --> DB[("V2 SQLite state and events")]
    DB --> READ["Ledger and catch-up queries"]
    READ --> WEB
    DB --> QUEUE["Existing durable execution queue"]
    QUEUE --> RUN["Existing agent runtime"]
    RUN --> CMD
    DB --> OUT["Committed delivery intents"]
    OUT --> AD
    AD --> WA
```

### 6.1 Proposed code placement

These are proposed module locations, not claims that the files already exist.

| Location | Responsibility |
| --- | --- |
| `v2/crates/contracts/src/ledger/` | Shared task, request, response, event, command and receipt types |
| `v2/crates/application/` | Ledger application/storage ports and command invariants |
| `v2/crates/store-sqlite/src/ledger/` | Transactions, queries, reconciliation, deduplication and migration logic |
| `v2/crates/store-sqlite/migrations/` | Additive schema changes and indexes |
| `v2/apps/server/src/ledger_http/` | Authenticated API, agent tools and ledger queries |
| `v2/apps/server/src/window_runtime/` | Continuation admission, queue linkage and run observations |
| `v2/apps/ui/src/ledger/` | Global ledger, thread task view and request forms |
| Existing `packages/connectors/` WhatsApp path | Correlation, command intake and delivery integration |
| Existing connected-assistant MCP facade | Scoped ledger reads and writes with preserved actor identity |

Use the existing relational database with current rows and an append-only event history. Full event sourcing, a new broker and a second execution scheduler are unnecessary for this feature. A process-local change notification can improve responsiveness, but restart recovery always reads durable state.

SQLite is a reasonable starting point for the existing single-host architecture. Keep transactions short, index owner/status and owner/thread queries, and paginate the event log. WAL supports concurrent readers with its documented single-host constraints; it is not a shared database file for multi-host deployment [S17]. A future deployment that needs independent writers across hosts should reassess the persistence adapter based on measured needs.

### 6.2 Logical persistence additions

Physical table names are tentative until the source audit checks reusable existing tables.

| Logical table | Main constraints |
| --- | --- |
| `ledger_tasks` | Owner and conversation foreign keys; positive revision; explicit lifecycle and control state |
| `ledger_requests` | Owner-scoped request ID; stable logical key; independent request revision; addressee and material action digest |
| `ledger_responses` | Source command identity; targeted request revision; original actor; validation status and evidence |
| `ledger_dependencies` | Owner-scoped edges; satisfaction conditions; evidence; no task/dependency cycles |
| `ledger_task_runs` | Links to existing runtime IDs; task step and attempt context |
| `ledger_events` | Monotonic sequence; entity/version; actor and causation; append-only |
| `ledger_command_receipts` | Unique actor/scope/request key; semantic digest; durable result for replay |
| `ledger_continuations` | Explicit purpose and scope; stable deduplication identity; link to existing queue/message/event; observed disposition |
| `ledger_outbox` | Unique event/destination/purpose; payload reference; delivery lifecycle |
| `ledger_message_links` | Adapter/account/provider ID uniqueness; canonical message; task/request revision correlation |
| `ledger_review_cursors` | Owner and review scope; monotonic reviewed sequence |

Use compound foreign keys or equivalent validation to prevent references crossing owners. The server validates all transitions; tools do not write tables directly. Retain request and command identities for as long as their replay or historical reply is relevant. Deleting a chat message must not silently erase the task or the minimal receipt needed to prevent replay.

`ledger_continuations` is a correlation and deduplication table, not a second executable queue. Supported purposes include `validate_response`, `continue_task_step` and `replan_thread`. Validation identity includes request revision and response ID; task continuation uses the step's eligibility epoch; thread replanning uses the triggering direction request or work-policy event. Each points to the existing execution queue, whose scheduler remains the sole launch owner.

Start dependency evaluation with explicit, typed conditions: a specified request satisfied, a task acceptance criterion met, an external fact verified, an authorized action approved or a scheduled time reached. All required conditions must hold unless the plan explicitly defines an alternative. Do not execute arbitrary model-authored expressions as eligibility rules. Bind satisfaction to the relevant evidence or prerequisite version, so a changed upstream fact triggers reassessment instead of leaving a stale green check.

### 6.3 Command and receipt contract

Every mutation has a stable client command key, a semantic digest and expected relevant revision. Authentication supplies the actor and permissions; they are not trusted from a model-supplied JSON field. Repeating the same key and payload returns the original receipt. Reusing the key with a different payload returns a conflict.

Illustrative request:

```json
{
  "command_id": "client-generated-stable-id",
  "kind": "request.respond",
  "request_id": "R-42",
  "expected_request_revision": 3,
  "response": {"kind": "choice", "value": "option_b"},
  "source": {"canonical_message_id": "message-reference"}
}
```

The source reference is resolved and checked against the authenticated intake record. It is not proof of identity by itself. A browser request uses the existing owner session and CSRF conventions. Connector and agent calls use the existing scoped capability model.

The owner may use `request.link_task` to repair an unlinked, open request using the current request and destination task revisions, the exact action digest for an approval, and the verified original question for a request delivered in a reply. The command advances the request revision and leaves its identity, question, action and original source intact. The receipt returns the revised request. A later response must target that revision because it now continues the linked task. Linking alone records no answer and schedules no continuation.

Illustrative committed receipt:

```json
{
  "command_id": "client-generated-stable-id",
  "applied": true,
  "duplicate": false,
  "event_sequence": 18421,
  "request_state": "satisfied",
  "continuation": {"state": "queued", "reference": "queue-reference"},
  "remaining_blockers": []
}
```

Use a distinct `response_received` receipt if further validation is necessary. A receipt can also say that the answer was accepted but another prerequisite still prevents progress. Starting work is confirmed later by the runtime.

### 6.4 Initial API and tool surface

Proposed HTTP endpoints:

| Route | Purpose |
| --- | --- |
| `GET /api/v2/ledger` | Owner-scoped overview with task/request counts and freshness |
| `GET /api/v2/ledger/tasks` | Paginated tasks filtered by thread, lifecycle and attention |
| `GET /api/v2/ledger/tasks/{id}` | Task, requests, dependencies, artifacts and current runtime observations |
| `POST /api/v2/ledger/commands` | Shared typed mutation entry point |
| `GET /api/v2/ledger/events?after=...` | Authorized, cursor-based event changes |
| `GET /api/v2/ledger/catch-up?after=...` | Current unresolved items plus material changes at a snapshot sequence |
| `POST /api/v2/ledger/reviews` | Advance an explicit reviewed cursor |

Recommended agent/MCP commands are `task_create`, `task_update`, `task_checkpoint`, `request_open`, `request_respond`, `dependency_record`, `task_complete`, `task_control`, `task_list` and `ledger_catch_up`. The tool surface can consolidate names if existing conventions favor fewer tools. All of them call the same application handlers.

Avoid a generic `task_resolve` that conflates supplying data, approving an action, fulfilling a dependency and completing work. Those actions have different semantics and authority.

## 7. Reliable automatic continuation

### 7.1 Transactional response handling

For a response that can be validated synchronously, one short database transaction:

1. Verifies actor, owner, conversation and target request.
2. Checks idempotency, current request revision and relevant controls.
3. Records the response and its provenance.
4. Applies the validated request transition and dependency satisfaction.
5. Evaluates whether a useful task step is now eligible.
6. Inserts its continuation record and existing execution-queue intent, or records why it cannot be queued.
7. Appends the event and acknowledgement/delivery intent.
8. Commits and returns the receipt.

The original inbound message can already be committed in the intake journal. The domain mutation and any intended scheduling/message effects must commit together. This avoids a response being stored while its continuation is lost between two writes. The transactional outbox pattern addresses this database/message dual-write problem; its consumers still need idempotency [S18].

Expensive validation, such as reading an uploaded document, runs outside the transaction. The first transaction records `response_received` and durably queues validation. Validation is exempt only from the specific unmet prerequisite it is evaluating; it still obeys applicable pause/cancel controls, request validity and current grants. For shared requests, use the active-consumer rules in section 5.1. A second transaction commits the result against the expected request revision and response ID, so a stale validator cannot accept a superseded answer. Valid evidence enables the task when appropriate. Invalid evidence records the rejection and returns the request to `open` with a precise remaining question. For simple typed information or a valid exact-scope approval, validation can complete in the first transaction.

### 7.2 Execution admission

The existing scheduler remains responsible for launching work. The ledger contributes attributed inputs and eligibility information. It must not launch its own parallel provider processes.

At dispatch, recheck task lifecycle, user pause/cancellation, dependency state, source identity, provider/session generation, relevant grants, budget and execution capacity. Retain existing runtime isolation and workspace rules. If a conversation already has a suitable running turn, deliver or queue the new attributed input through its supported follow-up mechanism. Otherwise use the existing queue.

Treat notification preferences and execution controls independently. Turning off updates does not disable continuation. Conversely, an owner stop cannot be overridden merely because a dependency later becomes satisfied. Distinguish an intentional owner stop from a recoverable interruption using existing runtime semantics.

Deduplicate by logical eligibility epoch or task step, not by arbitrary retries. Multiple satisfied requirements may enable one continuation. A new input arriving during a run must still be recorded and consumed, but must not accidentally create another competing run against the same session or worktree.

### 7.3 Durable authority

Use the existing supervisor/controller authority where it can express the intended scope. If it cannot, implement a narrowly scoped continuation capability containing owner, conversation, task or task step, originating authorization, allowed operation, applicable resource grants, generation and revocation conditions.

Authorization is checked when the response is accepted and again when work starts. A controller performs the dispatch as a controller; it never relabels an automation as a fresh owner instruction. A capability to continue preparation does not imply permission to submit, spend or contact someone.

Check authorization again at the externally consequential action boundary. The action must carry its current approval/capability reference, material action digest and revocation generation. The tool or connector admission path validates them immediately before admitting the external effect. This covers a pause, revocation or proposal change after the run started. Once an action has already been issued to an external service, cancellation prevents subsequent work but cannot promise to retract that issued request; record and reconcile its outcome.

A browser session must not be required for a previously authorized background continuation. If the actual deployment cannot establish valid authority after restart, show a specific hold and preserve the request/queue state. Do not silently downgrade that state to idle or completed. Test this path rather than assuming it from a durable timer admission [S13], [S14].

### 7.4 Acknowledgements

Use accurate phrases throughout web and WhatsApp:

| Observed fact | Appropriate acknowledgement |
| --- | --- |
| Input persisted, validation pending | “Received. I am checking the document.” |
| Validated and queued | “Recorded. The next step is queued.” |
| Another prerequisite remains | “Recorded. This still waits for the buyer's reply.” |
| Runtime actually starts | “Work has resumed on the document.” |
| Runtime cannot start | “The answer is saved. Execution is waiting for access/capacity/recovery.” |
| Task acceptance met | “Completed,” with the result or evidence |

Where queueing and execution occur close together, combine delivery into one accurate update. The system should not generate unnecessary status chatter just to expose every internal transition.

### 7.5 Conflicts, corrections and failures

| Situation | Required behavior |
| --- | --- |
| Duplicate WhatsApp input | Return the prior command outcome; no second domain mutation |
| Same answer through web and WhatsApp | Treat the second compatible response as already applied |
| Different simultaneous answers | Revision conflict; preserve the new message and explain the current answer |
| Correction to earlier information | Create a superseding response, invalidate affected preparation and reassess eligibility |
| Material proposal change after approval | Invalidate authorization for the changed action |
| Old reply after cancellation | Retain cancellation and explain the task state |
| Crash after answer commit | Reconcile durable intent and continue once eligible |
| Crash before commit | No acknowledgement of successful persistence; retry safely |
| WhatsApp delivery fails | Keep request and work state; surface the delivery issue separately |
| Agent heartbeat disappears | Reconcile runtime before marking recovery or retrying |
| Provider/session changes | Revalidate source fences; explicit recovery if original continuation is no longer valid |
| External action times out | Record unknown outcome and inspect the external receipt before retry |

Exactly-once internal command application is achievable through transactions and deduplication. Exactly-once external side effects cannot be promised merely because the ledger has an outbox. Use provider idempotency or external receipts where available, and keep uncertain outcomes visible. A correction cannot undo an action that already happened; report that boundary and plan any remediation separately.

### 7.6 Connector handoff

The V2 store and the existing connector journal may live in separate processes and stores. Do not pretend there is one transaction spanning them. Commit a delivery intent in V2, then hand it to the connector using a stable operation reference. The connector owns transport delivery and returns a durable receipt. Retrying that handoff reuses the same reference. Reconcile uncertain acknowledgement rather than sending a new logical message.

## 8. Agent behavior and cross-thread work

At the start of a run, the agent receives a compact snapshot of its tasks, applicable requests, newly satisfied dependencies and relevant checkpoint. Before ending the run, it records a meaningful disposition: progress with a next step, completed outcome with evidence, an explicit dependency, a valid pause, or a request for direction.

The runtime checks whether that disposition is present. If an agent exits without one, surface reconciliation needed; do not fabricate completion. Older agents can use a compatibility extraction step, but inferred states are marked unverified until the owning agent or a trusted validator reconciles them.

Ordinary chat and provider outcomes carry no trusted classification of mutation intent. A primary agent can explicitly declare unresolved task association with `work.unassigned` for its original verified owner input. Core binds one immutable command receipt to that input and the authenticated run. The scoped current-work snapshot shows unresolved declarations. The owner's Task Center By thread card shows the latest declaration, its reconciliation action and a bookmark to the original input in the thread's History tab. An exact task association, verified owner undo or source revision removes the declaration from current readback. The receipt is informational and confers no execution authority.

Agents can supply information and evidence for another task within existing permissions. They cannot convert their own messages into Can's approval. Preserve owner, group participant, connected assistant, worker and automation identities through every relay.

Current cross-thread asks already have grants, request correlation, audit, cycle controls and one-hop constraints. They also require a running Deep turn serving verified owner-authored input [S7], [S8]. The first release should link to those existing asks without weakening that rule.

Later, task-scoped coordination can authorize a bounded dependency request across specified threads, with permitted data, allowed outcomes, time/budget limits and hop/cycle controls. That is a deliberate new capability. An agent's desire to resolve a blocker is not itself authority to request arbitrary work or share unrelated data.

Use a shared dependency when one fact genuinely unblocks several tasks. Validate its relevance and version per task. Keep task dependencies acyclic; detect cycles before inserting edges. A third-party answer can satisfy an information condition if the verification rule permits it, but never a personal approval condition by attribution alone.

## 9. Migration and adoption

Start with selected low-risk threads behind feature flags. Preserve current chat/group bindings, notification settings and owner controls.

### Stage A: Compatibility and source reconciliation

Confirm the deployed V2 revision, current connector path, attachment capabilities, scheduler authority and task-related implementations. Pin the development baseline and record any difference from this audit. Classify live threads by runtime so legacy conversations can be represented accurately without claiming native ledger integration.

Select three to five pilot threads with different patterns: sustained research, a document awaiting input, an external scheduled wait, independent parallel tasks and a thread that regularly needs a next objective. Begin with internal preparation work before using consequential external actions.

### Stage B: Shadow records

Existing conversations can suggest candidate tasks and blockers. Import only relevant active commitments and retain source references. Ask the owning agent to reconcile current state. Keep uncertain candidates marked unverified, and do not send a burst of old notifications or resume old work merely because it was extracted.

Historical statements of approval are context to reconcile against existing authorization records. They are not freshly granted execution authority. Match duplicates by explicit task/request identity where available; use assisted matching only as a review aid.

### Stage C: Canonical pilot

Enable task writes, requests and continuation for the selected threads. Once a conversation is enrolled, structured ledger state is authoritative for its tasks. Link relevant narrative messages to that state. Legacy extraction should not race a native agent update or independently rewrite it.

Preserve one notification owner. The enrollment change must ensure a ledger request and an existing conversation mirror cannot both send the same update. Ordinary conversational replies continue to work throughout.

### Stage D: Expansion

After the pilot passes the acceptance gate, expand by groups of threads. Show integration coverage so a global dashboard distinguishes observed ledger tasks from conversations still awaiting reconciliation. “No action needed” must not hide an unconnected or stale thread.

Rollback disables new ledger automation and retains all recorded state. First identify pending continuations and uncertain external actions. Keep an authorized read/response or operator reconciliation path for outstanding requests. Do not lose accepted answers or replay completed effects when toggling a feature flag. Prefer feature rollback on the migration-aware binary. Use an earlier release only after separately testing that it opens and correctly handles the migrated database. An additive migration alone does not establish binary compatibility. Database restoration and external-effect reconciliation are a distinct recovery procedure.

## 10. Delivery backlog

The sequence below is a proposed engineering backlog, not a set of already-created tickets or assigned external work.

| Work item | Deliverable | Dependencies | Exit criterion |
| --- | --- | --- | --- |
| L0: Integration contract | Deployed baseline, actor model, queue authority and connector ownership map | None | One reviewed end-to-end sequence and explicit unknowns |
| L1: Domain and persistence | Task/request/dependency schemas, revisions, command receipts and event history | L0 | Multi-task state and concurrent command tests pass |
| L2: Continuation integration | Atomic response/queue linkage, validation jobs, source fences and run links | L1 | Restart and pause/cancel tests prove correct continuation |
| L3: Agent tools | Typed tools, checkpoints, request creation and completion evidence | L1; L2 for resumption | An agent can manage one task through its full lifecycle |
| L4: WhatsApp integration | Reply correlation, command intake, canonical delivery and preserved chat | L1; L2 for resumption | A reply in an existing chat resolves the same request as web |
| L5: Minimal web ledger | Needs you, task details, response forms and live updates | L1 | User can answer and inspect current work without reading transcript |
| L6: First integrated pilot | L2 through L5 on selected threads | L2, L3, L4, L5 | Full request/answer/resume/result loop passes in both directions |
| L7: Multi-task catch-up | Global and per-thread filters, review cursor, evidence-linked summaries | L6 | Four-hour absence scenario is understandable and complete |
| L8: Planning and dependencies | Next-task policy, multiple blockers, scheduled/external waits | L6 | One blocker resolves without accidentally clearing another |
| L9: Controlled cross-thread resolution | Existing ask links, shared dependency resolution; separately scoped expansion if needed | L8 | Information can unblock work without granting unauthorized approval |
| L10: Operational hardening | Recovery, metrics, retention, backups, compatibility and rollout controls | L6; exercised during L7-L9 | Pilot gates pass under restart, duplication and channel outage |

### Parallel workstreams

After L0 and contract agreement, use one integrator for the core/store/runtime path, one engineer or agent for WhatsApp, one for UI/catch-up, and an independent reviewer for failure scenarios. UI and adapter work can proceed against fixed command contracts and fixtures while the core is implemented. Schema and continuation semantics have one integration owner to prevent incompatible versions.

The first milestone must include WhatsApp response handling and actual continuation. A dashboard-only milestone does not demonstrate the user's central requirement.

### Planning estimate

As a planning estimate, allow roughly one to two weeks for a credible end-to-end pilot and another one to two weeks for broader behavior and operational qualification, assuming the existing runtime and connector can be extended cleanly. These are engineering estimates, not measured delivery dates. The largest uncertainty is the deployed continuation-authority path and its interaction with existing execution controls. Re-estimate after L0. Parallel agents can accelerate isolated implementation; they do not remove integration and observation time.

## 11. Acceptance criteria

### 11.1 First vertical slice

One agent registers a durable task and a concrete request. The request appears in the web ledger and the thread's current WhatsApp chat. Can replies in either interface. The answer persists, validation succeeds, one logical continuation is scheduled, the runtime reports its start, the task produces a verifiable result, and both interfaces show consistent state.

Repeat the slice with the browser closed and a server restart between answer commit and execution. If current policy prevents execution, the interface must report the precise hold; the feature's automatic-continuation gate remains unpassed until the approved background path works.

### 11.2 Required failure and interaction tests

| Test | Expected outcome |
| --- | --- |
| Same inbound WhatsApp message delivered repeatedly | One logical command and one eligible continuation |
| Same request answered through both interfaces | Compatible duplicate acknowledged; no double execution |
| Conflicting simultaneous answers | Revision conflict and a preserved second input |
| Two requests in one thread and an ambiguous “yes” | A short clarification; no guessed approval |
| Voice instruction with clear task/action | Normal processing without routine reconfirmation |
| Material voice ambiguity | Clarification limited to the unclear detail |
| Uploaded file requires validation | Validation runs while the main task remains gated |
| Corrected response or request revision while validation is running | Stale validation cannot satisfy the revised request |
| Two blocking dependencies, one answered | The other remains visible and effective |
| One of two tasks sharing an information request is cancelled | Only the active authorized task can proceed when the answer arrives |
| Request becomes obsolete before delayed notification | Send current context or suppress the stale request |
| Old approval after artifact or price changes | Changed action remains unauthorized |
| Approval revoked after run starts but before external action admission | The external action is refused under the current grant and action digest |
| Old reply after task cancellation | Task remains cancelled |
| Owner pause races continuation dispatch | Existing control check prevents or handles execution according to runtime semantics |
| Crash immediately after accepted answer | Durable intent survives; no lost response |
| Browser logout and server restart | Authorized continuation starts without relying on the old browser credential |
| Runtime provider/session generation changes | Explicit fencing or validated recovery, no silent reassignment |
| One-hour WhatsApp outage | Ledger and eligible execution continue; delivery state is visible |
| Outgoing message returns through a relay | No new owner instruction or execution loop |
| Model turn succeeds but outcome is unfinished | Task stays active with an accurate disposition |
| Stale heartbeat or missing runtime observation | Recovery/unknown state, not an indefinite Working badge |
| External effect times out | Reconciliation before retry; uncertain result remains visible |
| Connected assistant says “Can approved” | Statement cannot create owner approval |
| Shared group asks for a global overview | Scope-appropriate result or private handoff |
| Existing free conversation and status questions | Continue to function after ledger activation |
| Task A finishes while Task B remains active | Correct independent task states and thread rollup |
| Next-work policy finds authorized queued work | Continue without asking Can to repeat “keep going” |
| Four-hour catch-up after heavy message traffic | All unresolved requests plus material outcomes are visible |
| Recent task detail opened before older catch-up pages | Global cursor does not skip the older unseen activity |
| Task import or feature rollback | No retroactive authority, duplicate notification flood or lost answer |

Use domain transition and concurrency tests, integration tests against the actual dispatcher/connector boundaries, and a small set of user journey checks. Prioritize crash points, provenance and race conditions over tests that simply repeat field assignments.

### 11.3 Proposed service targets

These are initial engineering targets to measure on the actual deployment, not claims about current performance:

- Commit a normal typed response and return its server receipt within 500 ms at p95 under the pilot load, excluding media processing and model interpretation.
- Reflect committed state in an open web ledger within two seconds at p95 when connected.
- Hand an eligible continuation to the existing runtime queue promptly; investigate a queue handoff older than 30 seconds when there is no recorded hold.
- Never silently leave an accepted answer without a validation, continuation or visible remaining-blocker disposition.
- Use heartbeat freshness from the runtime's actual lease policy rather than an arbitrary universal timeout.
- Let Can understand a representative several-hour absence within about two minutes in a usability exercise.

Validate behavior with representative synthetic volume, such as 100 threads and 1,000 open tasks, before expanding. These are test fixtures, not a claim about Can's current task count. Measure SQLite contention and query plans before considering infrastructure changes.

## 12. Operations and ongoing reliability

Expose counters and age distributions for open requests, received-but-unvalidated responses, eligible-but-unqueued work, queue-to-run delay, failed/uncertain deliveries, duplicate commands, stale execution observations and rejected transitions. Separate infrastructure symptoms from tasks that are legitimately waiting.

Use a bounded reconciler for mismatches: active task without a disposition, response without validation/continuation, queued work with no matching runtime receipt, expired lease or obsolete notification. Reconciliation may queue a safe retry under existing policy, or record a specific recovery hold. It never grants itself wider authority.

Back up the ledger with the existing V2 database and associated artifacts, using a SQLite-consistent backup method. Retain the connector journal and its correlation identifiers according to its own backup process. Test restoration of an open request, a queued continuation and an uncertain delivery. Database restoration alone does not justify replaying external actions.

Store instants in UTC and retain source IANA timezone and original date interpretation for deadlines and scheduled actions. Display them in the user's selected timezone, with source timezone when relevant. A phrase such as “Friday evening” should be converted into a visible scheduled time before it controls execution.

Respect existing owner and resource boundaries for queries, attachments and notifications. Keep private artifacts referenced through authorized access. Redact secrets from routine event payloads and metrics. Domain history should preserve the minimum provenance needed to explain actions; content retention and deletion follow the application's existing policies. Read cursors are per user, so a future second authorized user does not mark Can's queue as reviewed.

## 13. Decisions that remain for implementation discovery

The product direction is settled enough to build. These remaining items are technical checks for L0:

1. Which V2 commit and execution composition are actually deployed for each pilot thread?
2. Which existing supervisor/controller path can authorize ledger continuation after logout and restart?
3. Which reply-to, attachment and voice capabilities does the active WhatsApp adapter expose reliably?
4. Which current message/outbox and command-receipt tables should be reused rather than duplicated?
5. How should the current connected-assistant MCP facade express task write scopes while preserving actor identity?
6. Which selected threads are suitable for shadow reconciliation and the first low-risk pilot?

The later cross-thread policy expansion is a separate design decision. Existing one-hop owner-commanded asks provide an initial boundary. Wider autonomous coordination needs an explicit task-scoped grant model before enabling it.

## 14. Definition of ready

The feature is ready for general use when Can can return after hours away, inspect one current action queue, answer through WhatsApp or the web, and see the expected authorized work continue with evidence. Routine WhatsApp conversation remains intact. Failures, waiting conditions and uncertain external outcomes are visible rather than hidden behind optimistic status text.

This proposal specifies implementation and validation. It does not report that the feature has been built, deployed, assigned to live Orkestr agents or added to an external issue tracker.

## 15. Implementation notes (L0 reconciliation, 8 December 2026)

These notes record what the implementation found on integration `dd7a9cd1c` and how the first milestone uses it. They supersede the tentative statements above where they differ.

### 15.1 What exists and what the ledger reuses

| Concern | Existing mechanism | Ledger use |
| --- | --- | --- |
| Owner-wide "needs you" | None. Per-conversation attention badges and per-conversation restricted approvals only | The ledger overview is the first owner-wide action queue |
| Restricted approvals | Approvals of broker actions in restricted threads (pending, approved, denied, expired) | Unchanged. A ledger approval request never decides a restricted approval |
| Runs | `production_runs` with the execution-window queue | `ledger_task_runs` links tasks to runs. A successful run never completes a task |
| Agent tools | Per-conversation agent grant, valid only while a Deep run is starting or running. Reply attachments already reuse the agent-timer grant | Ledger agent commands reuse the same grant: own conversation only, Deep run required |
| WhatsApp intake | Group message, then scoped transport journal, V1 relay, compat adapter, then `POST /api/v2/conversations/{id}/messages`. The verified author is in `message_authors` | Only `author = owner` messages can answer a request. Member, relayed-agent and connected-assistant messages never do |
| Reply-to | `message_reply_to` keeps the quoted provider message and its text. The relay fills in the text of a quoted own reply. There is no map from provider id to V2 message | M1 binds through the `R-n` reference in the quoted text or the message itself. A provider-id link is L4b |
| Outbound delivery | The V1 relay and transport journal own sending: `sending`, `sent`, `uncertain`, no automatic resend. V2 observes receipts read-only | One communication owner. The request card is part of the agent's own reply. The ledger never mirrors it |

### 15.2 Continuation authority as deployed

The window dispatcher holds one owner credential, in memory only. Any authenticated window call refreshes it. In production, the WhatsApp compat adapter's machine credential refreshes it on every intake and every timer-input watch. There is deliberately no boot path that works without a credential. Durable timers admit their input and window intent under the timer supervisor, which survives restarts. Their dispatch depends on that same remembered credential.

Core already supports an owner input and a trusted window intent in one transaction: an owner message with `continuation_source_run_id`. This creates a Core-owned `source-continuation:<event>` intent that is never withdrawn. Its source fence (run, native session, provider, binding generation) is checked again at dispatch.

**M1 therefore adds no new authority.** Every M1 continuation is carried by an input the owner wrote:

1. **WhatsApp reply.** The owner's own message is the continuation, through the existing adapter path. The ledger binds it to the request and never enqueues a second turn.
2. **Web answer.** Three things commit in one SQLite transaction with the owner's live credential: the ledger response, an owner-authored input and a source-continuation intent fenced to the run that opened the request. If the source binding was superseded, nothing is queued. The continuation is held as `source_superseded` and stays visible.

A restart between commit and dispatch keeps the intent. Dispatch resumes after the next authenticated window call. In production that is the adapter's machine credential, so no browser is involved. Claiming that resume works requires the L6 pilot: browser logged out, then a server restart.

### 15.3 Bounded system continuation (owner decision, 8 December 2026)

Can approved continuation without a fresh owner message on 8 December 2026 at 13:47Z: "Yes to that agent work question". This covers work unblocked by another agent and work resumed after a scheduled wait. It is tracked as ORK-896 and is a separate milestone after M1. The authority is bounded:

- **Standing authority.** A system-originated continuation runs with the same standing authority the conversation's own durable timers have today. The conversation's rules apply. It is admitted as a system input labelled as such, never as an owner message, and it never satisfies an owner-commanded check such as thread asks.
- **No owner approval.** It never counts as owner approval for anything reserved to the owner: outreach or sends to third parties, money, production changes, credentials and deletions. Those stay approval requests bound to the exact action digest.
- **Visible.** Every system continuation records who unblocked what and why: the triggering event, the actor (agent and conversation, or timer), the satisfied condition, and the queue and run it produced. The record appears in the task's event history and in catch-up.
- **Rate- and loop-limited.** There is at most one open system continuation per task eligibility epoch. Per conversation, hourly and daily caps apply, the same shape as agent-timer caps. A continuation chain carries a hop count, and the store refuses a dependency edge that would let two tasks keep unblocking each other. Next-task selection has a fixed budget per run and stops on a valid wait condition.
- **Admission and dispatch.** Admission uses the timer supervisor pattern: input and Core-owned window intent are written in one transaction, and the conversation's stop cut, pause, enrollment and archive state are checked again. Dispatch keeps using the existing scheduler. The ledger does not seed the dispatcher with a new service session, because that would make every queued row dispatchable.

### 15.4 Physical schema (migration 0109)

Migration 0109 adds `ledger_enrollments`, `ledger_tasks`, `ledger_requests`, `ledger_responses`, `ledger_task_runs`, `ledger_continuations`, `ledger_events`, `ledger_command_receipts`, `ledger_message_links` and `ledger_binding_cursors` (the reply binder's per-conversation read position). It is additive only. The DDL-only down-step `ROLLBACK_0109_DDL` drops exactly these tables. Task lifecycle, task control, request state, request delivery, run links and continuation state live in separate columns or tables. Responses, events and command receipts are immutable.

### 15.5 M1 as built (pull requests #763, #772, #769, #764 and #765)

- **Who can write.**
  - Owner writes need the owner's own browser session; reads also accept an owner bearer.
  - Agent writes need the conversation's agent grant while a Deep turn runs, and only in enrolled conversations.
  - An agent can never answer or approve for the owner.
  - An agent can relay or bind only an owner-authored message that its current turn is serving. The recorded answer is then the owner's own words.
- **WhatsApp answers.** An owner reply binds when it names the request (`R-n`), either in its text or through a quote of the card.
  - An approval needs the explicit form `R-n approve` or `R-n decline` in the owner's own words. The digest is always taken from the request.
  - Edited or deleted messages never bind, and an ambiguous reply is recorded as ambiguous.
  - The owner's message is itself the continuation (`carried`).
- **Web answers.** The owner-authored input and a Core-owned source-continuation intent commit with the answer.
  - The input is fenced to the current Deep run of the same provider session.
  - A real handoff, a restricted chat or a full queue holds it visibly. The owner's Resume retries any hold.
  - A system Stop (the release train's drain, a platform deadline or shutdown, an operator Stop) of the turn the input was fenced to does not strand it. Core's dispatch fence also accepts the ledger's own queued answer while that turn's session is still live on the same provider and native session, so the next turn on that session takes the same input once. An answer given or resumed after the cut, before any later turn, is admitted on the same terms. These answers never take or end the release train's one resume of the cut turn (ORK-792): both run, once each, in queue order. An answer the dispatcher had already withdrawn goes back in line once under its own intent (`continuation.rebound`, the cause is the recorded Stop key). If it can never run, it is retired visibly with a receipt (`continuation.input_retired`) and the continuation stays held for the owner's Resume. The owner's own Stop and a real handoff still hold it, as before.
- **Pause, cancel and completion by the owner** retire an unstarted ledger input. An observer follows inputs to their runs. A finished run never completes a task.
- **Stranded web answers.** In an enrolled conversation, an admitted web answer held as `source_superseded` for ten minutes gets a non-blocking Needs you notice (`answer-held:<continuation>:<input>`). A release-cut hold defers it for up to six hours from the cut.
  An open notice of either kind covers the continuation. Either notice covers its input permanently, and a newly admitted input can get its own notice if stranded.
  Resume or a newer answer closes the notice, as does a successful rebind or cut release.
  The notice leaves the input untouched. Without a task, the owner is asked only to answer again.
- **Interfaces.** The global header opens "Needs you" at `#ledger`, where unresolved requests are grouped by conversation. The header, chat list and chat strip share an owner-scoped snapshot from `GET /api/v2/ledger/needs-you`. The snapshot contains up to 200 oldest unresolved cards and exact counts by conversation. The ledger reports how many cards it omitted. The browser refreshes on live watch changes, with a fallback of at least one minute while visible. The agent tool is `v2/tools/ledger.py`, opted in through `agent_timers.ledger_tool`. That setting alone reaches no conversation. Only a Deep turn of a conversation that Core finds enrolled at dispatch gets the ledger note, with or without chat rules. A new chat's generated rules never carry it, and unenrolling removes it from the next turn.
- **Known limits.**
  - `task.control` relays treat the served owner message as the instruction; the agent interprets it.
  - Provider-id message links and request-card delivery state are L4b.
  - Unattended dispatch after a restart relies on the next authenticated window call, which in production is the WhatsApp adapter's machine credential. It is proven only by the L6 pilot.

### 15.6 Bounded system continuation as built (M2, ORK-896)

- **Owner decision on the limits (8 December 2026, 19:17Z, Core seq 13690, the owner: "agreed").** By default a conversation admits at most 6 system continuations per hour and 24 per day, and after 3 consecutive automatic continuations the owner is asked for direction. Only the owner overrides these per conversation (`GET|PUT /api/v2/conversations/{id}/ledger/system-limits`, the owner's browser session only; at most 12 per hour, 48 per day and 5 in a row; 0 turns system continuations off there). M2 ships only after M1 is live and its canary pilot has passed.
- **Cause.** Migration 0110 adds `ledger_dependencies` (typed `scheduled_time`, `task_outcome` and `fact` conditions, with who satisfied them, the run, the system continuation it served or that reached it, the upstream version, evidence and the reason), `ledger_system_continuations` (cause, dependency, parent, hop, owner Stop cut, due time, deferral and admission) and `ledger_system_limits` (the owner's override). It is additive, with the DDL-only down-step `ROLLBACK_0110_DDL`. Agents use `task.wait` (a next check at most 90 days ahead), `dependency.record` (own conversation, acyclic) and `dependency.satisfy` (with evidence of at most 16 KiB and a reason). A task has at most one scheduled continuation per cause, so a wait and a satisfied dependency never replace each other; a newer wait replaces the older wait together with its continuation.
- **Admission.** The durable timer pass admits due continuations under the timer supervisor lease. One transaction per continuation rechecks the task, the owner Stop cut, the limits, pause, enrollment, restriction or archive, the conversation's timer pause and live agent grant, an open direction request, the chain, another pending or queued continuation of the task, the caps and the window queue. It then admits an unattributed `ledger-system:` input (origin `ledger`) with a Core-owned `ledger-window:` intent. A deferred continuation stays scheduled with a retry time, and an item-local refusal is retried after a minute. A `ledger-window:` intent released unrun by a closed window is queued again once as `…:retry1`, like a timer's; the provider broker's manager accepts that retry key (`provider-broker/codex_service/ledger.py`, `RETRIED_KEY_KINDS`). A system input held by the release train's cut (ORK-902) is released like a timer occurrence: after the cut turn's resume, once and in queue order, and a `ledger-window:` intent the dispatcher withdrew goes back in line under its own key. Its continuation stays `queued` meanwhile. An owner or operator Stop keeps holding it, also one made after the cut.
- **Around a release cut (follow-up of 9 December 2026).** While a release cut that this process accepted still holds a person's, timer or system input of the conversation, a due continuation there is deferred (`conversation_unavailable`, with the event `continuation.system_deferred_by_release_cut`; nothing of the caps is spent). Admitted at once after the drain, its turn would run ahead of the held inputs and count as the cut turn's resume. The cuts are the server's accepted ones (`CutReleases::accepted_cuts`), checked with the release classification Core already uses, so a cut no process accepted never defers anything. A ledger input that such a cut passes over (`cut-pass:`) never runs, and the cut pass asks the owner once (a failure is logged and never undoes the pass):
  - **System continuation.** The observer cancels it. One blocking `direction` request for the task appears in Needs you: "An automatic continuation of T-n could not be put back in line during an Orkestr update; … Should it continue, and how?". If the task already has an open direction request, that one is used instead. Nothing is scheduled again by itself. Because it never ran, it counts neither against the caps nor in the chain; migration 0110 has no closed reason for it, so its row stays `admitted`.
  - **Owner's web answer (M1).** The observer holds its continuation `source_superseded`, like a stranded answer, so the owner's Resume of the task admits it once more. One non-blocking notice says: "Your answer to R-n could not run during an Orkestr update; Resume it or answer again." Without a task, which Resume cannot reach, it says only "answer again". The notice closes once the answer moves on: when a Resume or a newer web answer admits it again, or when a newer answer in the owner's own message carries the work. A failed ask is logged as an ALERT and is not retried.
- **Loops.** The chain counts the system continuations admitted in the conversation since the owner's last own input or accepted answer; follow-up turns never reset it, and waits count too. At the limit, and while the task has an open blocking direction request, the continuation is closed as replaced (a visible event) and the owner is asked by one `direction` request. That is the task's open one if it has one, else the conversation's open chain-limit request, else a new one. His answer continues the work only through his own input (M1); whatever he answers, and if he cancels the request, nothing replaced runs as a system turn. With a limit of 0 the conversation has no automatic continuations: `task.wait` is refused plainly, a satisfied dependency is only recorded, and a continuation scheduled before stays held until the owner turns them on again. One run causes at most three continuations. Task-outcome dependencies cannot form a cycle. A system turn never creates a recurring agent timer (like a timer turn).
- **Delivery.** `GET …/timer-inputs?include=ledger` lists the admitted inputs with the timer occurrences; the compat WhatsApp adapter relays them exactly like timer inputs, so its window watch keeps the dispatcher credential current and the reply reaches the group. The adapter re-probes an older server every ten minutes. The adapter and the server ship together.
- **No owner authority.** The input has no verified author: it answers no request, relays no owner instruction and commands no thread ask. Its text says so, and so do the agent tool rules and the enrolled conversation's per-turn ledger note (never a new chat's generated rules).

#### Goal completion pilot

The pilot is off by default. After owner approval for one dedicated conversation, the release operator may set `goal_completion_pilot_conversation` to its canonical UUID in the private `ORKESTR_V2_TIMER_CONFIG` JSON. Core requires its normal native execution configuration, the authenticated durable timer supervisor, and the conversation's existing Tasks enrollment and Goals opt-in. An absent or invalid optional selector leaves the pilot off. Remove the field and restart through the normal release procedure to stop new scheduling and defer any unadmitted pilot continuation. Remove it before starting a server revision older than the pilot.

The ordinary completion command and timer sweep share one continuation decision. The sweep examines up to eight missed completion receipts per timer pass, from the last 24 hours and from succeeded canonical Deep runs. The receipt must prove an exact committed task completion in that conversation under the original run. A unique active, owner-created successor with an unchanged owner goal link and recorded dependency is required. Core rechecks waits, approval blockers and the owner Stop boundary, and admits via the usual continuation and rate-limit gates. The pilot neither creates successor tasks nor infers completion from successful provider execution.

## 16. Task Center P0 read projection

The Task Center exposes three read-only routes to the interactive owner browser
session. Each route reads one owner-scoped SQLite transaction using the durable
native sidebar visibility predicate. Hidden native conversations, linked V1
entries and their hidden descendants, and archived chat provisions are excluded.
The existing Task Ledger routes retain their contracts and behavior.

- `GET /api/v2/task-center/counters` returns exact counts for visible work. Needs
  you counts actionable open cards, including unlinked cards and reviews. The
  remaining counters and total count tasks. A card can coexist with a paused
  or completed task, and several cards can belong to one task. The
  `status=needs_you` page total counts only tasks in that derived state. An expiry equal to the read
  clock removes a card from the actionable set. Answers under validation remain
  available through the existing ledger reads.
- `GET /api/v2/task-center/tasks?status=&conversation=&cursor=&limit=` lists
  tasks by priority, earliest deadline, newest update, then descending task
  number. A conversation filter must identify a visible conversation. Fields
  without an existing ledger source are null. A task row carries up to 200
  actionable request IDs, with lazy detail on the existing ledger endpoint.
- `GET /api/v2/task-center/threads?cursor=&limit=` lists visible directory
  conversations in directory order, including conversations with no tasks or
  enrollment. Its summary includes the highest-ranked open outcome, up to four
  blockers, and the most recent recorded checkpoint or completion activity. Enrollment
  reflects existing ledger enrollment, labeled `legacy`.

Pages default to 50 rows, accept up to 200 and have a 3 MiB row budget. Totals
include all matching rows in each read. A cursor binds its ordering key to the
owner, filters, and ordering mode. Unrelated ledger events do not invalidate it.
Updates can move rows across the key while paging. A malformed or mismatched
cursor returns `409 task_center_cursor_stale`. Restart at page one after that
response. The live channel watches the exact counters path. Its
`snapshot_revision` includes the owner-wide ledger event sequence and can
change even when the displayed totals agree.
It uses the same commit signals, coalescing and 60-second periodic expiry check
as the Needs you watch.

The Coverage tab previews enrollment waves and Chat Settings exposes opt-out and
WhatsApp footer controls. Migration `0114_task_center_enrollment.sql` stores the
policy and batch receipts. The owner apply route is off by default.

Core assigns one Task Center state per task. Recorded completion with evidence
wins. Cancellation or an unverifiable completion is unknown. A pause is a
recorded wait. Ordinary actionable requests take precedence over a review with
a result in the request context or task checkpoint. Reviews without a result
remain actionable in Needs you. Blocking review and explicit ledger completion
use the existing owner response and task completion commands. A durable
continuation hold or unresolved run failure can indicate a stall. A concurrent
live run or queued recovery takes precedence over obsolete failure evidence.
Starting or running tasks are working. Queued work, dependencies, deferrals and
answer validation are known waits. Planned work and active tasks without
supporting evidence are unknown. Runtime success alone proves execution.

Progress timestamps use checkpoint and completion records. Historical
checkpoint events have timestamps but lack prior checkpoint text, so a repeated
checkpoint is indistinguishable from a new checkpoint. Responsibility is
exposed only when an actionable request identifies the owner as addressee.
P0.1 uses existing indexes and exposes owner-browser reads.

## 17. Conversation goals

Task Center's By thread view and the agent's ledger snapshot show the same
persisted goals, with up to 32 per conversation. A goal starts with an
explicit status and owner of `unknown` when the agent supplies neither.
The approved objective is unknown until the owner approves one. Evidence is
stored as message, run or pull request pointers. Message and run evidence must
belong to the goal's conversation, as must any linked tasks. Goal status and
recommendations do not create tasks.

Goals default off. An interactive owner can use
`PUT /api/v2/task-center/goals?conversation=<uuid>` with
`{"goals_enabled":true}` to opt in a visible and already enrolled thread.
Use `false` to stop agent writes and retain the history. Unenrolling removes
the opt-in and retains goals, proposals and audit events. An open decision card
remains answerable while goals are off. Re-enrolling leaves goals off until the
owner opts in again. The owner-only `GET` at the same path returns the complete bounded
list and its exact total. By thread includes the same goals and shows linked
task pauses. The Goals tab at `#ledger/goals` shows one card per visible thread and lists
each thread's goals in priority order. Goal 1 is its main goal. New goals
append, including goals created by the agent. Older goals keep their previous
stable order until a new position is recorded in the existing JSON state.
The tab supports title and thread-name search, and filters for threads with
goals, decisions, or no goals yet. The earlier bounded flat read at
`GET /api/v2/task-center/goals/all` remains available to owner browsers.

On enrolled threads an interactive owner can set, add or edit a goal while
agent goal updates are off. Create with
`POST /api/v2/task-center/goals?conversation=<uuid>` and edit with
`PUT /api/v2/task-center/goals/<goal_id>`. Send `command_id`, `title`,
`objective` (the done condition), `status` (active, paused or done), and
optionally `progress`, `next_step`, `position` and `tell_thread`. The
browser displays progress and next step as thread-maintained fields. Edits
require `expected_revision` and preserve progress and next step when omitted.
Browser sessions can also submit the same `goal.set` command to
`POST /api/v2/ledger/commands`. Agent, coordinator, WhatsApp and service
sessions cannot submit that command. Position 1 makes the selected goal
main and shifts its peers. Owner changes record `goal.set` and affected
peers record `goal.reordered` with a new revision and update attributed to
the owner. Lower-priority peers outside the move keep their current revision. Goal history is on the editor and available
at `GET /api/v2/task-center/goals/<goal_id>/history`.

An Owner-set badge reflects durable authorship. Subsequent agent observations
can update progress, blockers, next step and evidence. The owner retains
control of title, status, done condition and order. A proposal can change the
objective with owner approval. Editing the title or done condition cancels a
pending proposal based on the previous scope. **Tell the thread now** records
a marker on the saved revision. The next eligible Deep turn with goals enabled asks the agent to re-read its
ledger snapshot inside the goal note. The request stays pending while goals are
off. Clearing the delivery marker has no effect on goal history or revision. Saving the marker leaves run admission and
message delivery to their existing entry points.

During an opted-in Deep turn, maintain the big-picture goal for the outcome
the thread exists to achieve over the coming months. Use a title that
describes that outcome. Use the existing Goal 1, with its owner-set done
condition. A milestone or a fix belongs in next step.
Use progress for where things stand today and `goal-update --next-step` for
the current concrete milestone. Before the final reply, use `ledger.py snapshot`
to get goal IDs and the authenticated run ID, then record only changed facts
with `goal-update GOAL_ID`. A first update also needs a title. Explicit lists
replace their prior values. An unchanged update, including an as-of-only
refresh, returns a quiet receipt. Changed facts default to Core's clock and
can include an explicit observation time. Goal writes reuse the agent grant
and command receipt. Without `--command-id`, each `goal-update` is a fresh
command. Save the command ID for retries.

Use `goal-propose GOAL_ID --objective … --next-recommendation …` to request
a change of objective or to propose a new direction under the same objective.
The runtime note asks agents to reserve proposals for changes to the objective.
An open choice appears in Needs you, in the Goals row and in its By thread
detail panel. Only an interactive owner's revision-checked
`request.respond` can apply the objective. Approval and decline are
recorded in the existing request and response ledger without scheduling a
continuation. Approval of a goal is a scope record. Any external action
still requires its own existing approval. The goal choice is web-only.

Use `goal-event GOAL_ID --event-kind failed|completed --run-id … --reason-code …`
for a terminal run result that Core can verify in the conversation.
`--tool-ref` records an agent-reported tool outcome with a stable invocation
reference in the authenticated run. The first event with the same goal,
kind, source run and tool reference records the result. A failure records
a blocker and an advisory next move. A retry that fails with the same reason
for the same goal leaves the prior failure unchanged until it is resolved.
Completion records evidence of the
run or tool result without establishing that the goal is done. Goal and
linked task pauses survive observations and scope approvals.

Startup reconciles legacy goal JSON `linked_task_ids` with the Tasks link table.
An earlier `task.owner_edited` event makes a legacy-only link ambiguous.
The event records the same history for a title, due date, or status edit and an
unlink, so startup skips the candidate. Existing canonical links and the legacy
JSON are preserved. Version 2 of the internal `task_links_backfilled` marker
records each unresolved candidate's `task_id` and `ambiguous_owner_edit` reason.
Its status is `needs_reconciliation` when unresolved candidates are recorded;
`complete` means no ambiguous candidates were found. Canonical assignments and
explicit `task.goal_set` or `task.not_a_task` history take precedence and are
not unresolved candidates. The `migrated` count records inserted link rows,
separately from unresolved candidates. Startup upgrades older markers without
retrying their imports, preserves their recorded counts (null for an older
boolean marker with no count), and leaves version 2 markers unchanged on
restart. Ambiguity never authorizes an automatic relink.

### Scoped work commands

`ledger.py work-read` returns the current-work projection used by native
dispatch. Use `--task`, `--goal`, or `--request` with a scoped ID to bring
that record into the bounded view. The complete lists remain available in
the scoped snapshot.

`ledger.py work-commit --file payload.json` takes the `run_id` and
`work_revision` from the read as `source_run_id` and
`expected_work_revision`. Send up to eight typed changes and, optionally,
the existing turn disposition as `next`. The read's `input_message_id`
tracks the acknowledged steering scope; `run_input_message_id` retains
the original run input for `next.input_message_id`. Use the read's
`work_revision.run_disposition` as the disposition revision. Older
projections without the original input require the scoped snapshot;
never infer the original input from a steer. Task revisions describe state after the
commit's changes. Changes and disposition share a transaction. Keep the
printed command ID for retries. After a revision conflict, read again and
reconcile with the current work before submitting a new command.

Follow-on tasks use a stable task key, a same-thread goal, and a checked
owner instruction from the current input. The source reference records
provenance alongside the original task and goal-link authors. Existing
admission checks continue to govern execution. A newly organized task has
an advisory next step. A time wait returns the existing scheduler receipt
when the wait is scheduled.

If automatic continuations are disabled, a valid timed wait in a work
commit records `ledger_system_continuations_off` in its nested receipt
and the parent receipt. Other valid changes survive, no wait or continuation
is created, and retries replay that recorded hold even if policy changes.
Validation, scope, revision and Stop errors still roll back the whole batch.
The existing versioned helper guide includes these commands, so resumed
agents can detect an instruction change with `instructions --version`.

Migration `0115_ledger_goals.sql` is provisional. For a guarded down-step,
apply installed down-steps in descending migration order. The goal guard
requires 0129, 0121 and 0120 to be removed first. Verify the pinned migration
and schema, then run `ROLLBACK_0115_CHECK` and, only if it
returns zero, `ROLLBACK_0115_DDL` in the same
`BEGIN IMMEDIATE` transaction. Once goals have been used, use compatible
forward recovery or an authorized checkpoint.

### WhatsApp adapter goals API

`GET /api/v2/conversations/{id}/ledger/whatsapp/goals` reads an enrolled
conversation by explicit ID, including hidden and archived conversations.
It returns `goals` in dense, 1-based priority order, `goals_enabled`, and a
`footer` containing goal 1 or null, the number of additional goals, all open
unexpired request cards in the conversation with their `R-n` references,
and the conversation’s planned and active task count, including paused and
waiting tasks. The Tasks read uses the same lifecycle rule and goal numbers.
The `summary` alias exposes the same footer to the adapter. Goal directions
are ordinary request cards and count once, including web-only directions.
The main goal's progress and individual goal text fields can be unknown.

`POST /api/v2/conversations/{id}/ledger/whatsapp/goals/commands` accepts
`command_id`, the Core `source_message_id`, and a structured `command` of
kind `add`, `edit`, `pause`, `done`, `make_main` or `reorder`. The
adapter owns slash-command parsing and rendering. Both routes require an
active `service_browser` session exchanged from the adapter credential via
the existing service-session protocol. Owner browser sessions, machine
bearers, agent grants, coordinator credentials and alerts credentials have
no access. The write also verifies that intake attributed the source to the
owner in this conversation and recorded provenance for the same adapter
credential. The source is Core’s admitted message ID.

Owner mutations use the same goal authoring and history rules as Task Center.
Enrollment is required and `goals_enabled` can be false. A goal number is
resolved against the current order inside the write transaction. An exact goal
UUID can be used instead. `reorder` expects a complete permutation of current
numbers or IDs. `make_main` preserves the relative order of the other goals.
The adapter can send the flat `kind`, selectors and `fields` shape. Adding a
goal requires both title and done condition. A successful command records
its affected goal IDs, titles and resulting priority in the receipt. The
adapter can use top-level `n` for a single goal. Goal history records `channel: "whatsapp"`.

One successful command is recorded per source message. The owner-scoped
command ID and source message ID are checked before resolving priority
numbers. An identical retry returns the saved receipt with
`duplicate: true`, even after subsequent goal changes. Reusing the key or
source for a different mutation returns a conflict. Goal writes, their events,
and the receipt commit together. Turn admission stays with the existing
input flow.

Migration `0129_whatsapp_goal_commands.sql` stores the receipt keys and event
channel. Use `ROLLBACK_0129_CHECK` and `ROLLBACK_0129_DDL` in the same
`BEGIN IMMEDIATE` transaction only while the check returns zero.

## Read-only agent plan

`GET /api/v2/ledger/tasks/{task}` may include an owner-only `agent_plan` field.
Its shape is
`{"provider":"codex","items":[{"text":"Review sample","status":"in_progress"}],"updated_ms":1767225600000}`.
Provider values are `codex` and `claude`. Item statuses are `pending`,
`in_progress`, and `completed`. `updated_ms` is the snapshot's SQLite write
time in Unix milliseconds. An empty `items` list clears the provider's plan.
The field is omitted if the latest run linked to the task has no snapshot.
Links are ordered by link time, with insertion order breaking ties. The
owner-scoped task detail response sends `Cache-Control: no-store`.

Codex structured plan updates and Claude TodoWrite calls carry whole
snapshots after Runtime opts in. Runtime sends the `plan_snapshots` open
parameter only when the trusted launcher's package contains `plan_projection.py`.
Service packages keep it in `broker/` beside the launcher, and standalone
broker entries keep it beside the entry script. Older packages open with the
original fields and run without plan snapshots. A broker also supplies no plans
to a Runtime that omits the parameter.

Each snapshot carries up to 32 items, 256 UTF-8 bytes per label, and 8 KiB
for the compact UTF-8 JSON array. The broker strips control and directional
characters and the word joiner, and redacts recognized credential formats.
Runtime may coalesce updates and retry a failed write when the provider sends
a fresh snapshot. The latest stored snapshot describes the provider's stated
plan without changing run state, task state, reply delivery, or Task Center
counters. The task detail polls for plan changes while its newest linked run
is starting or running. Clients display labels as plain text in the owner's
task detail. Each new snapshot write prunes a bounded batch of that owner's
snapshots older than seven days.

For the provisional `0128_ledger_run_plans.sql` down-step, verify the pinned
migration checksum and schema. In one `BEGIN IMMEDIATE` transaction, count
the derived snapshots with `ROLLBACK_0128_CHECK` and apply
`ROLLBACK_0128_DDL`. The inverse discards those snapshots before dropping
their table. A rollback policy that requires an empty table needs an owner
decision record before it can permit this deletion.

## Source register

Repository sources are pinned to the inspected integration commit. External documentation was checked on 8 December 2026. Product examples, proposed APIs, module names, backlog items and service targets are design proposals.

- **S1:** [Rust V2 workspace](https://github.com/otcan/orkestr/blob/f16ad10291760f86b052e337755181d347bc5cbb/v2/Cargo.toml).
- **S2:** [Dioxus UI manifest](https://github.com/otcan/orkestr/blob/f16ad10291760f86b052e337755181d347bc5cbb/v2/apps/ui/Cargo.toml).
- **S3:** [Authoritative SQLite adapter](https://github.com/otcan/orkestr/blob/f16ad10291760f86b052e337755181d347bc5cbb/v2/crates/store-sqlite/src/lib.rs).
- **S4:** [Application storage port](https://github.com/otcan/orkestr/blob/f16ad10291760f86b052e337755181d347bc5cbb/v2/crates/application/src/lib.rs).
- **S5:** [Durable execution-window queue schema](https://github.com/otcan/orkestr/blob/f16ad10291760f86b052e337755181d347bc5cbb/v2/crates/store-sqlite/migrations/0047_execution_window_queue.sql).
- **S6:** [Atomic source continuation and dispatch validation](https://github.com/otcan/orkestr/blob/f16ad10291760f86b052e337755181d347bc5cbb/v2/crates/store-sqlite/src/source_continuation.rs).
- **S7:** [Cross-thread asks schema and author provenance](https://github.com/otcan/orkestr/blob/f16ad10291760f86b052e337755181d347bc5cbb/v2/crates/store-sqlite/migrations/0078_thread_asks.sql).
- **S8:** [Thread-ask API and admission rules](https://github.com/otcan/orkestr/blob/f16ad10291760f86b052e337755181d347bc5cbb/v2/apps/server/src/thread_asks_http.rs).
- **S9:** [Current WhatsApp chat provisioning and relay design](https://github.com/otcan/orkestr/blob/f16ad10291760f86b052e337755181d347bc5cbb/docs/v2/new-whatsapp-chat.md).
- **S10:** [Connector MCP gateway and durable delivery ownership](https://github.com/otcan/orkestr/blob/f16ad10291760f86b052e337755181d347bc5cbb/docs/connectors-mcp.md).
- **S11:** [Execution-scoped worker tasks](https://github.com/otcan/orkestr/blob/f16ad10291760f86b052e337755181d347bc5cbb/v2/crates/store-sqlite/migrations/0026_worker_tasks.sql).
- **S12:** [Job-application conversation tracker](https://github.com/otcan/orkestr/blob/f16ad10291760f86b052e337755181d347bc5cbb/v2/crates/store-sqlite/migrations/0074_conversation_trackers.sql).
- **S13:** [Execution-window dispatcher and credential handling](https://github.com/otcan/orkestr/blob/f16ad10291760f86b052e337755181d347bc5cbb/v2/apps/server/src/window_runtime/dispatch.rs).
- **S14:** [Durable timer controller and supervisor authorization](https://github.com/otcan/orkestr/blob/f16ad10291760f86b052e337755181d347bc5cbb/v2/apps/server/src/timer_http/durable.rs).
- **S15:** [Meta service-message types, customer-service windows and delivery semantics](https://developers.facebook.com/documentation/business-messaging/whatsapp/messages/send-messages/).
- **S16:** [Meta Groups API capabilities and restrictions](https://developers.facebook.com/documentation/business-messaging/whatsapp/groups/).
- **S17:** [SQLite WAL documentation](https://www.sqlite.org/wal.html).
- **S18:** [AWS explanation of the transactional outbox pattern](https://docs.aws.amazon.com/prescriptive-guidance/latest/cloud-design-patterns/transactional-outbox.html).
- **S19:** [Meta WhatsApp webhook retries and duplicate delivery](https://developers.facebook.com/documentation/business-messaging/whatsapp/webhooks/overview/). Meta documents that retries can produce duplicates; this is an additional reason for adapter-specific durable deduplication, not an assertion that the current relay uses Meta webhooks.



### 15.7 Needs you in WhatsApp

The compat adapter calls the read-only `POST /api/v2/conversations/{id}/ledger/whatsapp-footer` with its service session or a machine bearer, after the accepted turn reply passes the existing suppression rules. Core counts this enrolled conversation's open, unexpired requests. It looks for each request's R-n and the question's wording (ignoring case, punctuation and formatting) in the final text before listing up to three requests in number order. The count includes requests already mentioned in the final. When the final covers every open request, there is no footer. An opening turn still delivers the question and its R-n in the agent's own reply.

Approval, choice and information requests can show answer forms. Choice lines pair the reply keys with short labels. Direction, review and access requests, `web_only` delivery and the non-blocking `answer-held:` and `answer-cut:` notices lead to the web link. Resume is a web action. The link also appears when more than three requests are open.

The adapter journals the footer text and the offered request numbers and revisions with its existing final export. V1 keeps the footer on one text part of a multipart reply or on the chat preview of a document reply. The existing mirror acknowledgement records the provider IDs for that part. A resend uses the stored export and the relay's frozen payload. No ledger migration is required.

The adapter freezes the scoped delivery evidence when it accepts a verified owner input. An unquoted number uses the latest delivered final in the same chat and account when that final includes a confirmed footer. A pending or uncertain final makes that shorthand inconclusive. A quote can use an older footer when its own provider ID matches the footer's delivery receipt. A quote without a number needs exactly one offered request; closing other requests later cannot disambiguate it. Unconfirmed quotes and unmatched numbers still reach the agent in the original message. Core checks that the listed revision remains open and accepts only exact `yes` or `no` for approvals, one option key or label for choices, or non-blank text for information. The existing owner binder applies the answer, and a replay or repeat cannot record it again after the request closes. Explicit R-n answers remain available through the existing forms.

Before dispatching a turn with numbered WhatsApp input, Core finishes the ordered binding pass through those inputs in the dispatch transaction. An accepted answer adds a short R-n marker to the original input's turn text, including when it is a member of a grouped turn. The stored owner message stays intact. The M1 continuation is carried by that source message, and unbound inputs reach the agent with their ordinary text.

### 15.8 Coordinator cards

A coordinator service can open a thread-scoped choice or information card in
its enrolled conversation. It uses a password-verified service credential
issued with `purpose: "coordinator"` and one `conversation_scope` UUID through
`POST /api/v2/browser/service-credentials`. Choose the conversation in private
deployment configuration. This credential is a bearer for the scoped coordinator
routes. The server checks its purpose, conversation, expiration, revocation
and enrollment on each call. It cannot exchange into a service browser session.

- `POST /api/v2/conversations/{id}/ledger/coordinator-commands` accepts
  `command_id` and a typed `command`. Use `request.open` with a `coord:`
  request key, `request_kind`, `question`, `after_answer` and any `context`
  or choice options. A changed question or other card content creates a
  revision of the same R-n. `request.cancel` takes the card's `request_key`
  or `request_id`. Replays with the same command ID return the original
  receipt. Core accepts up to 20 fresh open commands per conversation
  in a rolling hour, including across credential rotations.
- `GET /api/v2/conversations/{id}/ledger/coordinator-answers?after=0&limit=100`
  returns `events` in sequence order. Each event contains `request_key`,
  `number`, `revision`, `event`, `response` and `sequence`. The response
  value is present for `request.responded` and null for `request.cancelled`.
  Resume with the last sequence consumed. Earlier responses remain available
  after the card is revised.
- The cards are non-blocking and appear in Needs you with coordinator
  attribution. A verified WhatsApp answer remains an ordinary owner message.
  A direct web answer is available in the event feed. Neither path queues a
  Ledger continuation. Adapter intake still derives provenance from its existing
  `service_browser` session.
- A coordinator post with `include_needs_you_footer: true` gets the standard
  footer in the adapter's pending export. Operator posts reject that flag.
  The original post text stays canonical for the timeline. The adapter stores
  the rendered footer and offered revisions with the final export and uses the
  existing delivery receipt and quote matching for numbered answers. Set the
  flag from the coordinator's answer-post wrapper for the enrolled chat.

The host CLI uses the root-owned, mode-0600
`/etc/orkestr-services/ledger-coordinator/credential.json` with the single
`service_token` field. The matching protected `client.json` specifies the
conversation and the same pinned runtime files, peer descriptor, loopback and
origin settings used by the post service. The coordinator bearer goes directly
to the proven Core peer. Run the installed CLI with `open` or `update`
using `--key coord:example --kind choice --question "Which draft?" --option a=Short
--option b=Detailed`. Use `close --key coord:example` or `answers --since 0`.
Retain the printed command ID to retry an ambiguous mutation with `--command-id`.

Migration 0112 adds nullable credential scope, coordinator request and event
markers, and the post flag. A reviewed reverse migration must check for zero
rows with these fields set and drop the coordinator rate index and columns in
the same immediate transaction. Use a migration-aware release to preserve any
recorded coordinator cards, credentials or opted-in posts.

### Delegated setup of a standing task

The host CLI uses the same protected client for
`POST /api/v2/conversations/{id}/ledger/iteration-setup`. The client fixes the
target conversation. An operator cannot supply a different conversation,
an owner identity or a custom limit. Keep the plan and responses private.

Issuance requires an authenticated owner session and password verification
through the existing service credential route. Supply the exact plan in the
optional `iteration_plan` field when creating a coordinator credential for
the target conversation. Core checks eligibility and records an immutable
`iteration.grant` receipt for that credential and plan in the same transaction.
The credential listing flags this grant with `iteration_setup`. Ordinary
coordinator credentials remain limited to cards. The server command runs
under the scoped service identity after provisioning. No browser session
is passed to the command. A Stop after issuance invalidates the plan.
Use a separate protected `client.json` and `credential.json` in
`/etc/orkestr-services/ledger-iteration-setup/` with the same custody and
peer checks as the card client. There is no fallback to the card credential.
Revoke the dedicated credential when finished.

1. Run `orkestr-ledger-coordinator iteration-setup dry-run` with a single
   JSON object on stdin. The four required strings are `goal`, `objective`,
   `task` and `done_when`. The target must be visible and enrolled with
   explicit zero continuation limits, Goals disabled, no prior goals and
   no unfinished tasks, outstanding requests or scheduled/admitted continuations.
   Core returns the exact instruction binding the plan, credential, conversation,
   enrollment time, limits timestamp and most recent Stop. Preview writes nothing.
2. Apply only if the owner gave that exact instruction directly in this
   conversation via the web composer or authenticated WhatsApp intake.
   Core requires the unchanged original within 15 minutes. A reply,
   retry, relay, generic confirmation, intervening owner message or Stop
   cannot authorize setup. The instruction is specific to one plan.
3. Run `orkestr-ledger-coordinator iteration-setup apply --owner-message UUID`
   with the same plan on stdin. Under the writer lock Core rechecks scope and
   authority, enables Goals, sets conversation limits of three per hour,
   three per day and three consecutive hops, creates one active goal and one
   linked active standing task with continuous work enabled.
   It records the owner source and separate coordinator event. A failed
   step rolls back the transaction. This command never starts a run.
4. Use `orkestr-ledger-coordinator iteration-setup read --owner-message UUID`
   after any ambiguous response. Compare the original receipt with current
   settings, task eligibility and current outcome. Repeating the same apply
   returns its receipt without restoring settings.
   A changed plan under the same message conflicts. Use normal owner controls
   for any subsequent changes. Verify actual execution separately.

### Optional Task Center fields

`work.fields.update`, `work.evidence.record` and `work.progress.record`
use the existing owner and agent ledger command routes. Each takes a
`subject` such as `{"kind":"task","id":"<task UUID>"}` and an
`expected_revision`. The receipt's `work` object gives the resulting
revision and, when applicable, the evidence ID. A fields patch omits keys to
keep them and uses `{"kind":"unknown"}` to clear them. Task-to-goal links
refer to existing goals in the same conversation with goals enabled.
Agents can name only their own conversation as the responsible party or
condition actor. Owners can name any existing conversation they own.
`work-fields --condition` replaces the entire condition list with the
supplied condition. An advisory date and its
IANA timezone have no effect on existing task waits or execution.

Evidence references carry a source identifier, source time, reason and
verification. Internal source references must belong to the subject's
conversation for both owner and agent submissions. Each subject can hold
up to 500 evidence rows. Repeating an evidence kind, source ID and
verification with `work.evidence.record` returns the existing evidence ID
and leaves the revision unchanged. Agent submissions are reported. The
owner browser may attest to verified evidence with an exact persisted
receipt from the subject's conversation. Use a `ledger_event` receipt
with the relevant ledger event sequence or a `goal_event` receipt with
the goal event sequence. Verified checkpoint marks require the subject's
latest checkpoint receipt. Verified deliverables use a completion receipt.
Verified request and dependency evidence requires the satisfaction event
for that exact blocker. If the command also created a continuation, use
the satisfaction event's own sequence. Pull request references are
external assertions recorded in the subject's scope. Core does not fetch
external references.
A thread-ask edge requires an exact owner-scoped ask ID or returned message
receipt and appears as inferred for review.

The owner browser can read a subject with
`GET /api/v2/task-center/work?task=<uuid>` or `?goal=<uuid>`. The work
detail includes bounded evidence and dependency lists. Dependency traversal
follows waiting task-outcome edges and reports a lower bound when the graph
exceeds its node budget. Thread summaries include direct dependencies,
the latest verified progress mark and the earliest open subject's recorded
advisory date. Explicit no-check and no-blocker assertions are projected
separately from unknowns.

Migration `0120_task_center_fields.sql` is provisional. For its reviewed
inverse, verify the pinned migration version and SQLx checksum, confirm the
expected schema, and run `ROLLBACK_0120_CHECK` inside the same
`BEGIN IMMEDIATE` transaction. Run `ROLLBACK_0120_DDL` and commit only
when the guard returns zero. The guard counts new rows and immutable command
receipts, including no-op receipts. Roll back 0120 before checking or running
the 0115 down-step. Use forward recovery or an authorized
checkpoint if the migration has been used.

### Task Center neglect signals

The owner browser can read `GET /api/v2/task-center/signals` with optional
`conversation`, `limit` and `cursor` query parameters. The default page
contains 50 signals, with a maximum of 200 and a 3 MiB row budget. The
total includes raised and suppressed signals in the same SQLite snapshot.
The cursor is scoped to the owner, conversation filter and signal
revision. Time-driven changes, including suppression expiring during
pagination, can return 409 even when no records were written. Restart
from the first page after a 409. A conversation filter returns 404
when that conversation is ineligible.

Task and thread summaries include an exact count and up to four raised
signals when applicable. Each page evaluates signal queries as a batch
over its eligible conversations. The existing Task Center watch
refreshes the summaries when raised signals change. Its counters read
can reuse the raised-signal digest for up to 10 seconds for the same
owner, accepted cuts and store change revision. Signal rows carry scope,
reason, rationale, typed evidence pointers and a suggested next action
in text.
The key combines owner, scope, signal kind and source generation. Repeated
reads produce the same key. Recovery removes the row from the live
projection. The projection creates no requests, messages, tasks or
continuations.

| Signal | Evidence used for the projection |
| --- | --- |
| `agent_finished_objective_open` | A Core-accepted linked Deep result with an open task or owner-approved goal and no accounted next step. |
| `owner_request_without_card` | An explicit owner condition with a verified P1.1 evidence reference and no exact matching request or recorded answer. |
| `waiting_on_agent` | An open M2 agent dependency or an exact thread ask without an outcome. A reply can add evidence to an M2 dependency while the required condition remains outstanding. |
| `external_response_overdue` | An external fact with an elapsed advisory date in its IANA zone, or an overdue M2 timed wait. Core checks timer pause and exact pending claims where the task and due time correlate. |
| `running_without_verified_progress` | A linked Deep run with a current lease, no recent verified progress mark and two separated lease observations beyond the workload threshold. Core checks accepted results and live workers. |
| `no_active_task_objective_open` | An owner-approved open goal without a task, live run, runnable input, active continuation or live timer occurrence. |
| `execution_failed` | A run failure or lapse, failed window opening, withdrawn intent or held continuation. Release-cut retry refusals have distinct evidence from recorded replacement intents and run failures. |
| `state_unverifiable` | A missing or conflicting receipt, unmatched run, unverified objective or older archive with a coverage gap. |

The scope must be enrolled, visible and unrestricted. Task and objective
pauses, a valid intentional wait, runnable input, active continuations and
release cuts suppress applicable signals. Intentional Stops, retired
inputs and superseded attempts are excluded from failure detection.
Unlinked Worker failures clear when a later Worker, their own parent,
or a newer Deep run in the conversation has an acceptance receipt
dated at or after the failure. They expire after 24 hours. An unreadable
signal candidate reports `state_unverifiable` for a valid scope or is
omitted when its scope or row cannot be decoded. Existing M1 and M2
notices retain their current lifecycle.

Thresholds are Core constants in `ledger/task_center/signals.rs`. Starting
runs get 30 minutes. Running Deep work gets 2 hours for Codex and 3 hours for
Claude. Two lease observations must be separated by at least 2 minutes
after the threshold. Renewals are evidence of repeated observation.
Verified progress comes from the existing P1.1 marks. A timed wait gets
15 minutes of grace after its due time. Finished results get the same
grace after acceptance, or after linking to the task if the link comes
later. Owner conditions get 15 minutes after the latest work fields
update or the recording of verified evidence, whichever is later.
Advisory dates are inclusive through the end of the recorded local day. Objective gaps wait 30 minutes after
enrollment and approval. The archive coverage check uses a 7-day age
threshold. Guarded release Stops use the runtime's existing 6-hour slack
and the server's accepted-cut state.

### Continuous goals

An owner enables continuous work by choosing one active, owner-linked standing
task. Task Center shows what that task is doing or waiting for.

- **Done.** Core has recorded goal completion under the usual evidence rules.
- **Needs owner.** The standing task has a blocking question in Needs you. The
  existing request path publishes the question and carries the owner's answer.
- **Waiting.** The standing task has a scheduled check or is waiting on a durable
  dependency. The existing timer supervisor resumes it when the trigger is met.
- **No progress.** Two consecutive passes without a verified outcome or action
  change exhaust the current path. Core queues the highest-ranked authorized
  alternate when one is available. If the alternate needs a real owner
  decision, Core opens one card naming the approval. If there are no eligible
  alternates, the task records that the chain stopped.

A primary Deep turn can record one iteration per goal. Checkpoint the concrete
result, including any new commit refs or check results, and record progress with
`work-progress task --progress-kind checkpoint --evidence-kind receipt` using the
applied `task-checkpoint` event sequence. The fingerprint of the checkpoint
identifies repeated evidence even when its receipt or summary changes. Use
`goal-iteration-result` with that evidence ID and the task, goal and policy
revisions. Label the pass `measurement`, `outcome_delta`, or `action_changed`
with `--kind`. A changed metric resets the streak when a fresh verified
deliverable or blocker resolution mark supports it. A different action performed
with a fresh scoped checkpoint also resets the streak. Reported outcomes,
repeated checks, and changes to `--priorities` alone leave the streak intact.
An omitted kind is unknown. Use
the result receipt's `work.evidence_id` for `goal-iteration-decide` when the
receipt leaves a decision pending.

Take the authorized action most likely to move the outcome. If it fails,
try a useful authorized alternative. Supply ranked concrete actions in
`--priorities` and the action actually tried in `--attempted-action`. Core fills in a
missing attempted action from the supervisor-admitted follow-up record.
`--action-authority` classifies each candidate as `in_scope`, `money`,
`new_outreach`, `credentials`, `irreversible`, or `policy`. Authority comes from
existing permissions. The classification gives Core the input to choose an
authorized candidate distinct from the attempted paths or ask for approval.
Sensitive alternates use the standard approval bound to the exact action
digest. A refusal or revised direction closes the proposal. Accepted approvals
are carried by the owner-answer path for that action. A general `continue`
reply can release the abnormal-rate fuse.

Task Center and the goal bar show the goal, the timestamp of the last verified
outcome, the next action and its trigger, and any decision the owner needs to
make. Detailed status and alternate paths remain available under Advanced.
**No goal** identifies a task with no goal link. Blocker notes
are optional. A genuine gate recorded with `work-fields --gates` needs a
`blocked_action` and the specific `failed_action` or `owner_policy`. It applies
to that action, so the goal can continue through another authorized path.
New scoped outcome evidence can supersede an earlier wait or failed action.
A gate can reference shipped work by `work_task_id`. Reasserting a failed-action
gate sets a new evidence boundary. Owner-policy gates stay in force until edited.

Task Center and the WhatsApp footer derive task labels from execution and
resume evidence. Working requires the latest linked run to be starting or
running. A dependency or continuation with a recorded resume trigger can
show Waiting, with the named condition or scheduled time. An idle task shows
its recorded next action. When there is no next action, Task Center projects
a direction card from the task's completion criteria and links to the thread
for the owner's decision. These labels and cards do not change task records.

A Continue decision saves the action and continuation together. Core can admit
one planning turn for an undecided result. For an eligible execution that ends
without a result, Core records an inconclusive attempt with the run as its
source. Planning never replays the underlying step. When that turn ends
without a decision, Core links an existing concrete blocking owner request
or records that planning is stuck. Core checks eligibility,
Stop, enrollment, grants, waits and action gates again before admitting a wake.

The owner's exact per-goal `max_wakes` remains a lifetime allowance, including
both admitted planning and execution continuations. Readback includes that
allowance and `wakes_used`. Policy edits, disabling and re-enabling, replacement
tasks, goal reordering, recovery and process restarts retain all consumed usage.
Exhaustion preserves the latest result without scheduling another wake or
opening an owner question. Only an explicit owner policy edit increases the
allowance; a missing numeric cap is not treated as an extension.

A standing task's safety fuse parks the next follow-up if it would exceed eight
execution follow-ups in an hour or 24 in a day. Core records one ledger alert
and waits for an authenticated owner to reply **continue** in the same thread.
An acknowledgement releases the parked follow-up and starts a fresh fuse
measurement, while retaining the goal's lifetime allowance and consumed usage.
All system continuations share the Chat settings limits. At an
hourly or daily conversation limit, the supervisor waits for a slot. At the
consecutive-run limit, continuous work stops visibly and can pick up in a new
task turn.

Migration `0127` has a guarded inverse for an unused installation. It refuses
when a policy, iteration or its command receipt exists. Once used, recovery
must preserve those records and any admitted work.

### Thread overview

The Task Center landing route is `#ledger/overview`. It groups visible
threads by attention, then opens the original conversation. The All threads
filter includes unmonitored rows and marks missing status as unavailable.
The chat summary and owner WhatsApp `/status` use the same read model.
The adapter GET `/api/v2/conversations/{id}/ledger/whatsapp-status`
requires the existing service session, visible conversation and enabled
enrollment. The adapter checks the current binding and originating owner.
Decision text and the post-answer action stay in the authenticated web UI.
This command never admits a model turn, answers a request or schedules work.

The summary prioritizes open blocking requests, excludes optional objective
proposals, and keeps reported activity separate from verified results. It
flags a past check in its recorded time zone. A week without verified
progress is a review signal only. An old next step on completed work can
trigger a check when no goal or task remains. It never authorizes replay.
Thread summaries do not replace per-goal work, role checks or action receipts.

Each thread shows up to five distinct task outcomes. Decisions come first,
then blockers, active runs, waits and verified completions. A blue dot
requires a task-linked running execution with a matching unexpired lease.
A green dot requires a completion with evidence and either owner confirmation
or a verified deliverable at the completion time. Other recent completions
say “Verification pending”. Both drop out two hours after completion,
regardless of later edits. The browser hides expired rows on its clock tick.
WhatsApp replies keep the snapshot at export time, including on retries.

The adapter receives the same work rows as display text. A coordinator
activity post can carry this text without requesting approval controls.
The existing footer setting and enrollment gates apply. Numbered questions
and their revision bindings remain separate. Only the original conversation
can supply the rows. Opening the overview or seeing a reply never changes
the task state.

### Background work updates in WhatsApp

A verified owner-only binding with heartbeats enabled reads its own
`GET /api/v2/conversations/{id}/ledger/whatsapp-activity` snapshot about
once a minute, including while idle. The endpoint requires adapter
credentials, ledger enrollment, footer permission and thread visibility.
Older servers omit the feature. An unreadable snapshot is never evidence
that work ended. No question text or answer authority travels with a status.

The task identity separates similarly named tasks. The observer uses the
same lease, dependency and completion checks as the thread overview. A
live task can produce a start and then an update every five minutes.
Only a new verified progress mark supplies a new result. A recorded wait,
blocker or completion produces a change notice. The first snapshot skips
historical waits and results. A disappeared lease cannot turn a task green.
The snapshot covers up to 32 priority rows and groups up to five changes
per message. A short job that starts and ends between reads can have only
its result observed. External processes without a linked execution or
explicit evidence remain outside this projection.

The binding commits its cursor and its status export together. A delayed or
uncertain acknowledgement cannot launch work or produce a second pending
status. Unsent stale entries are retired and late delivery reports retain
their original keys. To stop proactive updates use the existing heartbeat
or footer setting. No deployment needs a new timer or a new chat.

Work notices require the paired relay. Stage the scoped work-admission
handler and mirror metadata first, then the part-aware relay and adapter.
Keep ORKESTR_V2_WORK_RELAY_V1 unset until all three match and the
owner-only synthetic admission, withdrawal and receipt checks pass.
Set it to 1 only on that adapter after qualification. Disable the writer
first on rollback and settle or revoke pending notices before reverting
either consumer. Every unsent part checks the stored deadline, current
binding, footer policy, exact export and current scoped evidence. A failed
admission cannot send. An uncertain delivery fences its transition without
monopolizing the status slot beyond its lifetime. Only confirmed delivery
starts the five-minute reminder interval.

Coordinator background posts carry a time-bound operation key with the
reserved codex-coordinator-background- prefix, an epoch second and a
32-digit hexadecimal suffix. The adapter routes these updates through
the same work admission path even when no tasks exist. Enable the
publisher last. Stop it and drain pending notices before reverting the
adapter. Keep the delivery fence and its confirmation timestamps across
upgrades. A recorded transport send is reconciled before considering a
prepared part for suppression, including after the work deadline.
