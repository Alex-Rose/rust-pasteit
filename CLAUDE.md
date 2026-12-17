# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Overview

Paste.it is a small paste service. It's a single Rust binary: a hyper 1 HTTP/1 server on a **single-threaded** tokio runtime, with every static file embedded. The main goal is **minimal memory and CPU use**. Keep dependencies few. Don't add a framework, serde, chrono or a multi-threaded runtime unless there's a real need, and prefer fixed-size structures to ones that grow.

## Commands

```
cargo build --release
cargo test                        # unit tests live in each module's #[cfg(test)] block
cargo test store::                # one module (or pass a test name)
cargo clippy --all-targets
cargo run                         # local run on http://127.0.0.1:4000, log to stdout only
```
To build for production (Linux x86-64), run `cargo build-linux` (an alias in `.cargo/config.toml`). It needs `rustup target add x86_64-unknown-linux-musl` once, and produces a fully static binary at `target/x86_64-unknown-linux-musl/release/pasteit`. The binary is linked with the bundled `rust-lld`, so this works from Windows without Docker or WSL as long as every dependency is pure Rust. A crate that compiles C code would break it.

On this Windows machine cargo lives in `%USERPROFILE%\.cargo\bin`, which may not be on the Git Bash PATH.

## Configuration (environment variables)

| Var | Default | Meaning |
|---|---|---|
| `PASTE_PORT` | `4000` | listen port |
| `PASTE_BIND` | `0.0.0.0` | listen address |
| `PASTE_PUBLIC_URL` | *(empty)* | base for returned links; empty means `http://$PASTE_HOST:$PASTE_PORT` |
| `PASTE_HOST` | `127.0.0.1` | only used when building links without a public URL |
| `PASTE_LOG` | *(empty)* | access log file (appended to); empty means none. Lines always go to stdout too |

Deployment is through the systemd unit template in `deploy/pasteit.service`, documented in `README.md`. Keep the README's config table, build steps and the unit's `Environment=` lines in sync with `Config::from_env`.

The server only speaks plain HTTP. TLS is expected to be handled by the reverse proxy, which also sets `X-Real-IP` for the logs.

## Architecture

- **`src/main.rs`**: config, the accept loop, and routing by hand in `route()`. Paths are split into percent-decoded segments, route literals match case-insensitively and one trailing slash is ignored. CORS (`*`) is added to every response, and `OPTIONS` gets a preflight reply.
  - Page routes `/`, `/e`, `/e/:uid`, `/u/:uid` and `/v/:id` all serve `app.html`. The client picks its mode from `location.pathname`.
  - `POST /paste`, `/secure`, `/u/:uid/paste` and `/u/:uid/secure` take the raw body (100 KiB max, otherwise 413) and return `{success, message, link}`. The link is `/p/ID`, or `/v/ID` for secure pastes.
  - `GET /p/:id` returns the raw text and `GET /u/:uid/recent` returns `{success, links}`.
- **`src/store.rs`**: all data, **in memory only** (lost on restart), behind one `Mutex`. Each uid (`public` for anonymous pastes) has a fixed 10-slot ring, and adding an 11th paste evicts and frees the oldest. Ids are 4 chars `[A-Z0-9]` stored as a `u32`. They are **never reused**: a 36⁴-bit bitset (about 205 KiB, fixed) records every id ever issued, and once all are used, POST returns 503. Paste bodies are copied into exactly sized `Bytes` so they don't keep hyper's read buffers alive.
- **`src/assets.rs`**: `static/` files embedded with `include_bytes!` and served at the root with ETags. **A new static file must be added to the `ASSETS` table**, and any change to `static/` needs a rebuild.
- **`src/log.rs`**: access log lines (Common Log Format date, plus `X-Real-IP`), with a hand-rolled date formatter.
- **UI**: `static/app.html` is styled with a vendored copy of [Pico CSS](https://picocss.com) v2 (`static/pico.min.css`, MIT). Pico follows the system light/dark setting. Page-specific CSS lives inline in `app.html`; prefer Pico's semantic elements and variables over new classes. The page script toggles `invisible`, `d-none`, `d-flex` and `disabled` classes, which are defined there as well. The fonts are the bundled Roboto Mono files.
- **Encryption is entirely client-side.** In `/e` mode, `static/app.html` loads `passphrase.js` (BIP-39 passphrase and PBKDF2) and `aes.js` (vendored aes-js), encrypts with AES-CTR and posts the ciphertext. `/v/:id` fetches `/p/:id` and decrypts in the browser. The two vendored files are third-party code, so don't reformat them.

## Git hooks

`.githooks/pre-commit` blocks commits that add likely secrets: credentials inside URLs, private keys, AWS/GitHub/Slack/`sk-` tokens, and new `.env`, `*.pem`, `*.key` or `local.env.js` files. Each clone has to enable it with `git config core.hooksPath .githooks`. To mark a real false positive, put `allow-secret` on that line. Don't use `--no-verify` to get around the hook; put secrets in env vars instead.
