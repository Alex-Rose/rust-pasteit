# Paste.it

A small paste service. You paste text and get a short link back. Optionally, you can encrypt the text in your browser before it's sent.

Everything runs from a single Rust binary that has the web page built into it. Pastes are kept in memory only, so restarting the service clears them. Each user keeps their last 10 pastes; anonymous pastes share one list of 10.

## Build

You need Rust (via [rustup](https://rustup.rs)).

```sh
cargo build --release      # for this machine: target/release/pasteit
cargo test                 # unit tests
```

### Build for Linux (x86-64)

You can build the Linux binary from any OS, Windows included, without needing Docker or WSL:

```sh
rustup target add x86_64-unknown-linux-musl   # once
cargo build-linux
```

This produces a fully static binary at `target/x86_64-unknown-linux-musl/release/pasteit` that runs on any x86-64 Linux distro. On a Linux machine you can also just run `cargo build --release`.

## Run locally

```sh
cargo run --release
```

Then open http://127.0.0.1:4000. With no configuration, links point at the local server and the access log goes to the terminal only.

## Configuration

All settings are environment variables:

| Variable | Default | Meaning |
|---|---|---|
| `PASTE_PORT` | `4000` | Port to listen on |
| `PASTE_BIND` | `0.0.0.0` | Address to listen on; use `127.0.0.1` behind a reverse proxy |
| `PASTE_PUBLIC_URL` | *(empty)* | Base of the links returned to users, e.g. `https://paste.example.com`; empty means `http://$PASTE_HOST:$PASTE_PORT` |
| `PASTE_HOST` | `127.0.0.1` | Host used in links when `PASTE_PUBLIC_URL` is empty |
| `PASTE_LOG` | *(empty)* | Access log file to append to; empty means no file. Log lines always go to stdout as well |

The server speaks plain HTTP only. For HTTPS, put it behind a reverse proxy; if you do, have the proxy set the `X-Real-IP` header so the access log shows client addresses.

## Run as a systemd service

[`deploy/pasteit.service`](deploy/pasteit.service) is a ready-to-use unit. It runs the binary as an unprivileged throwaway user, listens on `127.0.0.1:4000` and writes the access log to `/var/log/pasteit/access.log`.

1. Install the binary and the unit:
   ```sh
   sudo install -m 755 target/x86_64-unknown-linux-musl/release/pasteit /usr/local/bin/pasteit
   sudo install -m 644 deploy/pasteit.service /etc/systemd/system/pasteit.service
   ```
2. Edit the `Environment=` lines in `/etc/systemd/system/pasteit.service`: set `PASTE_PUBLIC_URL` to the address users reach the service at; adjust the port, listen address and log path if needed. Set `PASTE_BIND=0.0.0.0` if clients connect directly rather than through a proxy on the same machine.
3. Start it, and enable it at boot:
   ```sh
   sudo systemctl daemon-reload
   sudo systemctl enable --now pasteit
   systemctl status pasteit
   journalctl -u pasteit -f      # live access log
   ```

To update, install the new binary the same way and run `sudo systemctl restart pasteit`. A restart clears all pastes.

## Development

- Enable the secret-scanning pre-commit hook once per clone: `git config core.hooksPath .githooks`
- See [CLAUDE.md](CLAUDE.md) for an overview of how the code is organised.

## License

[MIT](LICENSE). Third-party files in `static/` keep their own licences, noted in each file's header: `passphrase.js` (MPL-2.0), `aes.js` and `pico.min.css` (MIT), and the Roboto Mono fonts (Apache-2.0).
