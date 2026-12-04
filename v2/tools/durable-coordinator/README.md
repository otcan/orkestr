# Durable Codex coordinator

The worker reads an Orkestr Core conversation and keeps a local SQLite inbox and outbox. It runs one saved Codex session, accepts only the completed main-session final for each input, and reconciles each reply against Core using a stable request key. It uses no third-party Python packages.

An operator entry point supplies `Settings`, a reply sender and a `verify_route` callback. The settings identify the workspace, attachment, Codex session store and read-only Core input. The operator owns binding, startup and provider configuration. Use a single running worker for each state directory. Keep the queue database and its corresponding session rollout together for recovery.

Run the local tests from the repository root.

```sh
python3 -I -S -B -m unittest discover -s v2/tools/durable-coordinator
```
