# Thread work and a lighter Task Center

Threads own the conversation and its work. The ledger records durable goals,
tasks, requests and evidence internally. Normal conversation does not require
the owner to maintain those records through a separate dashboard.

## Navigation

Chat and Files are the primary thread destinations. More contains Current
work, Schedules, Execution details and the existing secondary destinations.
The normal chat has no permanent goal panel, task editor or task count. Actual
execution, unread messages, current questions and Stop remain available.

Task Center is an optional catch-up page grouped by thread. It shows recorded
developments, planned next steps and links to questions in their original
conversation. It does not duplicate answer forms. Current work is an on-demand
read of the existing scoped projection. Schedules retain the existing timer
controls, and Execution details retain the existing run and worker controls.
Automatic-follow-up settings and limits remain under Chat settings.

The web UI is read-only for creating, editing, reordering and undoing goals and
tasks. Agents use the [ledger helper](../../v2/tools/ledger.py) for scoped commands.
Authorized integrations can use `POST /api/v2/ledger/commands` for supported owner
commands and `GET /api/v2/ledger/tasks` to read tasks. The “Not a task” undo still
works through the agent helper’s `task-not-a-task` command for an eligible owner
input.

Required, open, unexpired questions earn attention indicators. Optional
suggestions, expired questions and answers already being checked do not. Scoped
pending decisions remain reachable even when the global request preview is
incomplete. Partial pages and unavailable summaries are identified explicitly.
A planned next step or review date is not presented as an admitted execution or
a confirmed timer.

Legacy Task Center bookmarks remain readable. Conversation-filtered task links
open Current work. Exact request and original-input links retain their source
identity. System alerts are an optional inspector whose polling runs only while
it is open. The catch-up revision watch also runs only while that page is open.

## Agent and message behavior

The shared [operating policy](agent-work-context.md) keeps routine bookkeeping
internal and asks for useful progress, specific blockers, evidence and a real
next disposition. It uses existing authority and ledger commands. Fast, Worker,
read-only parallel Deep and unenrolled turns keep their existing role boundaries.

Routine WhatsApp task and goal summaries are off by default. Explicit opt-in is
preserved. Necessary questions, exact references and committed delivery receipts
remain available. See [WhatsApp task and goal behavior](../whatsapp-goals-tasks.md).

## Implementation boundary

This change simplifies presentation and shared instructions. It does not add a
new work command facade, original-source authorization model, conversational
approval binding, attention-memory store, continuation policy, schedule
reconciliation or thread migration. Those require separate domain changes and
acceptance evidence. Existing execution, approval, revision, pause and Stop
checks remain authoritative.

The UI browser scenarios cover exact request/source navigation, revision-safe
answers, optional versus required questions, incomplete previews and the lack
of background planning reads from closed surfaces. Runtime renderer tests cover
shared provider behavior, role boundaries and input preservation at the frame
limit. Compatibility tests cover quiet summaries without losing question text
or delivery identity.
