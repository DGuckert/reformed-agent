# 0003: Web dashboard rendered on the server in Rust

## Decision

`reformed dashboard` serves a web dashboard written in Rust. axum handlers render minijinja templates on the server; the templates and the stylesheet are compiled into the `reformed` binary, and nothing is served from the filesystem. The dashboard has its own loopback listener (port 9119 by default) and lives in [`hermes-desktop-gateway`](../../crates/hermes-desktop-gateway/src/dashboard/mod.rs) beside the Webapp, whose one-use launch tickets, launch page and loopback `Host` and `Origin` checks it reuses.

The first pages are read-only. Chat is left to the Webapp and the desktop app.

## Why not a JavaScript single-page app

- Its behaviour would live outside `cargo test`, so the 100% patch coverage target ([`codecov.yml`](../../codecov.yml)) and in-diff mutation testing ([`mutants.yml`](../../.github/workflows/mutants.yml)) would not reach it.
- Its sources and build files fail the Rust-only gate ([`rust_only_gate.rs`](../../crates/hermes-parity-tools/src/rust_only_gate.rs)). An allow-list entry would run against that list's direction: every entry in [`.github/rust-only-allow`](../../.github/rust-only-allow) awaits a keep-or-port decision.
- It needs a Node.js build, and its package tree would enter the supply chain and the release. The release SBOM covers Cargo crates only.
- Upstream has deprecated its own web dashboard in favour of the Webapp and its desktop app. Matching that dashboard's pages would mean tracking a surface upstream is retiring.

## How it fits decision 0002 and the gates

- [0002](0002-rust-runtime-no-python.md): the runtime is Rust and needs no Python or Node.js. The dashboard is Rust handlers; its templates are data compiled into the binary.
- Rust-only gate: `.html` and `.css` are not on the gate's list, so the dashboard needs no allow-list entry. Its only script is the launch page's few lines, kept in a Rust string as the Webapp's launch script is. Application JavaScript is not to be hidden in Rust strings to pass the gate.
- Crate layers ([`.github/crate-layers`](../../.github/crate-layers)): `hermes-desktop-gateway` is in the front-ends layer and the dashboard depends only on lower layers, so no exception is needed.
- No new crate: axum and minijinja were already workspace dependencies.

## Read-only first

Pages show and never change state until writes have per-action authorisation, session rotation and a confirmation step for sensitive changes. The planned order is Status, Sessions, Cron, Logs and Config (secrets masked), then the first writes.

## Security

- The listener binds loopback only (`127.0.0.1`, `::1` or `localhost`). Other hosts are refused until the dashboard has a password sign-in.
- Every request needs a `Host` naming loopback and the bound port. Every method but `GET` and `HEAD` needs exactly the listener's own `Origin`.
- Sign-in spends a one-use launch ticket for an `HttpOnly; SameSite=Strict` session cookie. The session is held in memory only.
- Responses carry a strict Content-Security-Policy and no CORS headers. Bodies are capped at 16 KiB, and failed sign-ins are limited to 10 a minute.

Threat model: browsers do not keep cookies apart by port, so any other listener on this machine's loopback receives the session cookie. A hostile local process is out of scope, as it is for the Webapp. The session is short-lived (30 minutes idle, 8 hours at most) and ends with the process. If the dashboard ever serves HTTPS on loopback, a host-only `__Host-` cookie should be reconsidered.

## Consequences

- `reformed dashboard` no longer writes `platforms.api_server` into `config.yaml` or runs the gateway. The API server is turned on by its own setting.
- Upstream's pages are rebuilt by hand, one at a time, with plain styling.
- The dashboard ships inside the `reformed` archives, so it is checksummed, signed and attested with them. No separate asset or download exists.
