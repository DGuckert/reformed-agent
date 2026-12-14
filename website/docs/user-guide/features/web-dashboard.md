---
sidebar_position: 15
title: "Web Dashboard"
description: "A read-only dashboard in your browser, served on this machine by reformed dashboard"
---

# Web Dashboard

`reformed dashboard` serves a read-only dashboard to a browser on this machine. The `reformed` binary renders every page itself: nothing is downloaded, built or installed, and it works offline.

## Quick Start

```bash
reformed dashboard
```

The dashboard serves on `http://127.0.0.1:9119` until you press Ctrl+C. Your browser signs in with a one-use link:

- On Linux, the command opens the link in your browser.
- Elsewhere, with `--no-open`, or when no browser opens, the command prints the link. Open it within 60 seconds. It works once and signs that browser in as you, so keep it private.

`reformed serve` is the same command.

### Options

| Flag | Default | Description |
|------|---------|-------------|
| `--port` | `9119` | Port to serve on |
| `--host` | `127.0.0.1` | Loopback address to bind: `127.0.0.1`, `::1` or `localhost`. Any other host is refused. |
| `--no-open` | off | Print the sign-in link instead of opening a browser |
| `--insecure` | off | No effect yet: other hosts are refused until the dashboard has a password sign-in |

```bash
# Custom port
reformed dashboard --port 8080

# Print the link instead of opening a browser
reformed dashboard --no-open
```

## Pages

### Status

- Agent version and home folder
- Whether the gateway is running, and its PID
- The model and the enabled platforms, as `config.yaml` sets them

Pages for sessions, scheduled jobs, logs and configuration (with secrets hidden) are planned. Every page is read-only: the dashboard changes nothing. To chat in a browser, use the Webapp (`reformed webapp`) or the desktop app.

The themes, plugin tabs and REST API in [Extending the Dashboard](./extending-the-dashboard) describe upstream's dashboard. This dashboard has none of them.

## Signing In and Security

- The dashboard binds loopback only, so only this machine can reach it.
- The sign-in link spends a one-use ticket. The browser then holds a session cookie (`HttpOnly`, `SameSite=Strict`) that ends after 30 minutes without use, 8 hours after sign-in, or when the dashboard stops. **Sign out** in the page header ends it at once.
- To sign in again, stop `reformed dashboard` and run it again for a new link.
- Every request must name loopback and the dashboard's port in its `Host` header, and every form must come from the dashboard's own address. Responses carry a strict Content-Security-Policy and no CORS headers.
- No page shows an API key, token or `.env` value.

Browsers do not keep cookies apart by port, so another program listening on this machine's loopback receives the session cookie. The dashboard does not defend against a hostile program already running on this machine; that is outside its threat model, as it is for the Webapp.

## The API Server

`reformed dashboard` writes nothing to `config.yaml` and does not start the gateway or the API server. Earlier versions turned the API server on in `config.yaml` and ran the gateway. To use the API server, turn it on in `config.yaml` and run the gateway:

```yaml
platforms:
  api_server:
    enabled: true
```

```bash
reformed gateway run
```

See [API Server](./api-server) for its settings.

## Docker

With `--no-open`, the sign-in link appears in the container's output. See [Docker](../docker.md) for the command.
