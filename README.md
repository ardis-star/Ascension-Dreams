# Ascension Dreams

Native Rust desktop application for local AI development and operations. It opens a standalone `eframe` window; there is no browser, local HTTP server, or frontend build step.

## Build and launch

On Linux/EndeavourOS with Rust and the standard graphics/windowing build dependencies:

```sh
cargo run --release
```

The app opens directly as a desktop window. It creates or reopens `ascension_dreams.db` in the current working directory. Set `ASCENSION_DB_PATH` to use an existing database elsewhere. SQLite uses WAL mode, `synchronous=NORMAL`, and parameterized statements. On Unix, the database, WAL, and SHM files are restricted to mode `0600` where supported.

## State

SQLite is the source of truth for agents, prompts, API keys, provider/model cooldown and quota state, tasks and write-path ownership, chat, run history, agent memory, findings, POV logs, and observed telemetry. A fresh database starts with no agents, tasks, findings, usage, logs, or history; add each agent through the Agents view. No demo tasks, sample alerts, synthetic metrics, or mock provider replies are seeded.

The Agents view has a `+` flow with Name, Role, and API (provider, model, key). Saving the form writes the agent and key in one transaction. Removing an idle agent removes its record, memory notes, and unshared key. Removal is blocked while that agent owns an active task; historical runs and findings remain available.

## Execution boundaries

- Run requires a saved, existing project directory and starts the persistent SQLite queue worker. Tasks run only when assigned to an agent with an enabled API key.
- A task can read/write only the project-relative paths listed in its write-path allowlist. The worker validates paths, rejects traversal, symlinks, secret files, and protected build directories, acquires SQLite file locks, and atomically replaces each allowed file. It does not execute shell commands.
- Red-role tasks may send a single read-only `HEAD` request to the configured target URL only when it resolves to `localhost` or a loopback IP. Redirects are disabled. No payloads, brute force, or non-loopback probes are issued.
- Model replies are not fabricated. Ops chat and task execution require a configured key. API tests make a real provider request and record its usage.
- Provider `429` responses persist a cooldown per `(provider, model)`. Each agent uses only the API key attached to that agent; there is no automatic cross-agent key rotation. Quota fields are stored only when the provider returns corresponding headers.
- API keys are stored directly in SQLite and masked in the UI; they are not encrypted at rest. Keep the database private.

Provider defaults are included for Gemini, Groq, Z.ai, OpenRouter, NVIDIA NIM, and SambaNova. Cloudflare and Freebuff CLI require `ASCENSION_CLOUDFLARE_BASE_URL` or `ASCENSION_FREEBUFF_BASE_URL` respectively at app runtime. Model defaults are editable in the Agents view.
