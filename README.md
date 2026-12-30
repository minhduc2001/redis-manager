<div align="center">

<img src="app_icon.png" alt="Redis Manager logo" width="96" height="96" />

# Redis Manager

**A fast, lightweight Redis GUI for Windows, macOS and Linux.**
Native-feeling desktop client built with Rust and Tauri: a ~5 MB app that opens instantly,
browses millions of keys without lag, and keeps your production Redis safe.

[![Latest release](https://img.shields.io/github/v/release/minhduc2001/redis-manager?label=download&color=4c8dff)](https://github.com/minhduc2001/redis-manager/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/minhduc2001/redis-manager/total?color=4c8dff)](https://github.com/minhduc2001/redis-manager/releases)
![Platforms](https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-555)
![Built with Rust + Tauri](https://img.shields.io/badge/built%20with-Rust%20%2B%20Tauri%202-555)
[![License: MIT](https://img.shields.io/badge/license-MIT-555)](#license)

[Download](#download) · [Features](#features) · [Comparison](#why-redis-manager) · [Shortcuts](#keyboard-shortcuts) · [FAQ](#faq) · [Build from source](#build-from-source)

</div>

---

Redis Manager is a free and open-source **Redis desktop manager** and **Redis client GUI** for developers and ops teams.
It connects to standalone Redis, **Redis Cluster** and **Redis Sentinel**, over **TLS** or an **SSH tunnel**,
and works with Redis-compatible servers such as **Valkey**, **KeyDB**, **AWS ElastiCache**, **Azure Cache for Redis** and **Upstash**.

It is a lightweight alternative to RedisInsight, Another Redis Desktop Manager and other Electron-based Redis GUIs:
there is no bundled Chromium, so the installer is a few megabytes and the app uses a fraction of the memory.

## Download

| OS | Package |
|---|---|
| **Windows 10/11** (x64) | `.msi` or `.exe` installer |
| **macOS** (Apple Silicon and Intel) | `.dmg` |
| **Linux** (x64) | `.AppImage`, `.deb`, `.rpm` |

**[Download the latest version](https://github.com/minhduc2001/redis-manager/releases/latest)**. The app updates itself when a new version is released.

> **No Chrome required.** Redis Manager uses the web view that ships with the operating system
> (WebView2 on Windows, WKWebView on macOS, WebKitGTK on Linux). On the rare Windows machine without WebView2,
> the installer adds it automatically.

<details>
<summary>macOS: "app is damaged / can't be opened"</summary>

The macOS build is not notarized yet. After moving the app to Applications, run once:

```bash
xattr -cr "/Applications/Redis Manager.app"
```
</details>

## Features

### Connections
- **Standalone, Cluster and Sentinel**: enter one host and cluster mode is detected automatically; all masters are scanned.
- **TLS / SSL** (`rediss://`), custom CA, client certificates (mTLS) for managed cloud Redis.
- **SSH tunnel** with password or private key (ed25519, RSA, ECDSA, passphrase-protected), host-key verification (trust on first use). Works with standalone and Sentinel.
- **Redis ACL** username + password, default database per connection and a one-click DB switcher with key counts per DB.
- **Passwords in the OS keychain** (Windows Credential Manager, macOS Keychain, Linux Secret Service), never stored in plain text and never sent back to the UI.
- **Read-only safe mode** for production: every write is refused by the backend, not just hidden in the UI.
- Colour tags per environment (prod / staging / dev), many connections open at once, drag to reorder, paste a `redis://` URI to fill the form.

### Key browser
- **Handles millions of keys**: virtualised tree view grouped by prefix (`:`, `.`, `/`, `|`, …) or flat list.
- **Safe search on production**: SCAN runs in small, time-boxed steps so Redis is never blocked; search keeps going until it finds matches; exact-key lookups are instant.
- Filter by type, multi-select with Shift/Ctrl, select whole folders, bulk delete (UNLINK), copy key names.
- Keyboard-first: arrow keys, Space, Delete, Enter, F2, Ctrl+K, Ctrl+N.

### Value editor
- **String, Hash, List, Set, Sorted Set, Stream** with inline editing, add and delete. Streams show entries newest first with paging, consumer groups, pending counts and lag.
- **JSON viewer** with syntax highlighting, format / minify, search with match count.
- Live TTL countdown, set or remove expiry, rename with overwrite protection (`RENAMENX`).
- Big values are loaded partially so the app stays responsive; binary data is shown safely escaped.
- **Export to Excel (.xlsx) or CSV**: the whole key, laid out by type (hash → field / value, zset → rank / member / score, stream → one column per field, JSON arrays → real tables). Read in small batches, cancellable, Excel-safe (text stays text, no formula injection).

### Tools
- **Memory analyzer**: scan the whole keyspace (cluster included) and see memory by key prefix, the biggest keys and keys without TTL. IDs in key names are grouped automatically (`user:*:cart`). Around 230,000 keys/s on a single node and 500,000 keys/s on a 3-node cluster in our tests, plus a gentle mode for busy production servers.
- **BullMQ dashboard**: discover queues automatically, job counts per state with live refresh, inspect jobs (data, options, return value, stack traces, logs), retry failed jobs, promote delayed jobs, remove jobs, pause / resume and clean queues. Actions use BullMQ's own Lua scripts (BullMQ 5); older Bull / BullMQ queues are shown read-only.
- **Built-in Redis CLI** with history, quoted arguments, timing and confirmation for dangerous commands (`FLUSHALL`, `KEYS`, `CONFIG SET`, …).
- **Server status bar**: version, role, keys, memory, ops/sec, clients, uptime.

## Why Redis Manager

| | Redis Manager | Typical Electron Redis GUI |
|---|---|---|
| App size | **~5 MB** binary | 100 MB+ |
| Runtime | Rust + system web view | Bundled Chromium + Node.js |
| Production safety | Read-only mode enforced in backend, time-boxed SCAN | Often `KEYS *` or long scans |
| Secrets | OS keychain | Often plain-text config file |
| Price | Free, MIT | Free to paid |

## Keyboard shortcuts

| Shortcut | Action |
|---|---|
| `Ctrl/Cmd + K` | Focus key search |
| `Ctrl/Cmd + N` | New key |
| `F5` / `Ctrl/Cmd + R` | Reload keys |
| `` Ctrl/Cmd + ` `` | Toggle CLI |
| `↑ ↓ ← →`, `Enter`, `Space` | Navigate, open, select in the key list |
| `Delete` | Delete selected keys |
| `F2` | Rename key |
| `Ctrl/Cmd + F` | Filter inside a value |
| `Ctrl/Cmd + S` | Save the edited value / connection |
| `Esc` | Stop a running search, then clear it |

## FAQ

**Is it safe to use on a production Redis?**
Yes, that is a design goal. Turn on *read-only mode* for production connections and every write
(including from the CLI) is refused. Key scans use small SCAN steps with a time budget instead of `KEYS *`, and the memory analyzer has a gentle mode.

**Does it work with Redis Cluster on AWS ElastiCache / Azure / GCP Memorystore?**
Yes. Enter any node (or the configuration endpoint) and enable TLS if your cluster requires it.

**Does it work with Valkey, KeyDB or Dragonfly?**
They speak the Redis protocol, so browsing, editing and the CLI work. Some server-specific features may vary.

**Can I connect to a Redis Cluster through an SSH tunnel?**
Not yet: SSH tunnels work for standalone Redis and Sentinel. For clusters behind a bastion, use a VPN or a tunnel per node for now.

**Where are my passwords stored?**
In your operating system's credential store. The connection list itself (names, hosts) is stored locally by the app without secrets.

**Do I need Chrome or Node.js installed?**
No. See [Download](#download).

## Build from source

Requirements: [Rust](https://rustup.rs/) (stable), [Node.js](https://nodejs.org/) 20+, and the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/) for your OS.

```bash
git clone https://github.com/minhduc2001/redis-manager.git
cd redis-manager
npm install
npm run tauri dev     # run in development
npm run tauri build   # build installers into src-tauri/target/release/bundle
```

Tests:

```bash
npm run check                    # Svelte / TypeScript
cd src-tauri && cargo test       # Rust unit tests
```

Integration tests need a disposable Redis (they flush it):

```bash
docker run -d --rm --name rm-test -p 127.0.0.1:6390:6379 redis:7-alpine
REDIS_TEST_URL=127.0.0.1:6390 cargo test
```

## Tech stack

Rust · [Tauri 2](https://tauri.app) · [redis-rs](https://github.com/redis-rs/redis-rs) · Tokio · Svelte 5 · TypeScript · Vite

## Contributing

Issues and pull requests are welcome. Please run `npm run check` and `cargo test` before opening a PR.

## License

MIT © Ngô Minh Đức

<sub>Keywords: Redis GUI, Redis desktop client, Redis manager, Redis viewer, Redis browser, Redis cluster GUI, Redis Sentinel client, Redis SSH tunnel, Redis TLS client, RedisInsight alternative, Another Redis Desktop Manager alternative, Redis memory analyzer, big keys, export Redis to Excel, Redis to CSV, BullMQ dashboard, BullMQ UI, Valkey GUI, Tauri app, Rust desktop app.</sub>
