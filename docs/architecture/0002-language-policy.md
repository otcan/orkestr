# ADR 0002 — Language policy

## Status

Accepted 2026-12-17

## Context

The current V2 workspace includes a Rust server, SQLite store, contracts crate
and WebAssembly UI. The Python provider broker and V1 compatibility adapter
live alongside it. Product footers exist in both the V1 connector and the V2
compatibility code. This split makes text and policy changes require edits in
multiple runtimes.

## Decision

Rust owns persistent product state, business decisions and Orkestr-authored
user-visible text. This includes conversation and delivery state, routing,
footers, ledger, identity, authorization, quota, timers, alerts and desk leases.
Only Core opens its databases for application access. The web app uses Rust
and WebAssembly as its single UI stack. Rust composes app labels, alerts, chat
status text and CLI messages. Other components forward provider output,
telemetry and diagnostic codes, and display product text supplied by Rust.

Python drives provider processes, capabilities, packaging and release steps,
and thin command-line clients. Use Python 3.12 and prefer the standard library.
Clients and capabilities use the versioned Core API. They may keep their own
declared working data and emit raw results. Authority over product records
and user-facing behavior stays in Core.

TypeScript is restricted to the WhatsApp Web connection and browser-desk
engine, where it drives the browser libraries. These leaves manage library
sessions, send and receive data and report structured outcomes. Core decides
who can act, what to send, when to retry and how to record the result. WhatsApp
delivery moves to the Core API and the Python compatibility adapter retires.

### Placement

| Files | Target directories |
|---|---|
| Rust | `core/`, `ui/`, including their Rust tests |
| Python | `broker/`, `capabilities/`, `cli/`, `release/`. In `distribution/` and `tests/`, Python supports release, CLI or cross-component test work |
| TypeScript | `transports/whatsapp-web/` and the browser-desk engine under `capabilities/desk/`, including their tests |
| JavaScript modules | Cross-component test harnesses for new files. Existing browser and build glue stays limited to interop during migration |
| Shell | Glue of at most 50 lines for new scripts. Substantial tooling belongs in the relevant Python or Rust area |

### Protocol

The Rust contracts crate defines the versioned service protocol. Generate JSON
Schema from Rust into `core/contracts/schema/`. Generate Python and TypeScript
bindings or validators from that schema. Change the Rust contract first and
test all consumers against the same examples. Version incompatible changes and
keep the earlier contract during the cutover of its consumers.

## Alternatives considered

- Keep business logic in each adapter. This permits small local fixes but
  duplicates delivery, formatting and authorization across languages.
- Port both JavaScript-library leaves to Rust. This removes TypeScript but
  requires replacing working browser-library integrations.
- Keep Angular as a second UI. This duplicates views, API bindings and
  user-visible wording that the Rust UI already owns.

## Consequences

The transport and broker can change their library or provider integration while
Core keeps control of grants, routing and text. Port responsibility one area
at a time and verify behavior at the API boundary before retiring an old path.
The small browser interop surface still needs end-to-end coverage.

## How we check it

- Fail CI on new source outside its placement rule. Keep any existing
  exceptions explicit and shrink them as code moves.
- Regenerate the schema and bindings in CI and fail on a diff. Run contract
  fixtures through Rust, Python and TypeScript.
- Reject direct Core database access from clients and duplicated product
  footer templates in adapters. Golden tests verify that transports deliver
  Rust-rendered text verbatim.
