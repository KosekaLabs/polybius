# Contribution Guide

This file says how the project is laid out, built and tested. Polybius takes no pull requests (the README's "No pull requests" says why): bugs and requests come in as issues, and the team's agents make the changes on the team's own server. This project follows [Phased Versioning](https://labs.koseka.net/phased-versioning) for its versioning, branching, and release rules, and [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/) for its commit messages. So, make sure to read both first before contributing to the project in any way.

## Project Structure

Here are the main directories and files in the project:

```plaintext
.
├── crates/
│   ├── protocol/          # The types the server and its clients exchange (shared at compile time).
│   ├── server/            # The server: an axum HTTP and WebSocket API, and the binary `polybius`.
│   └── web/               # The interface: a Sycamore app compiled to WebAssembly, built by Trunk, installable as a PWA.
│       ├── public/        # Static files copied as they are: the PWA manifest and service worker, icons, fonts.
│       ├── src/           # The app's Rust source.
│       ├── index.html     # The page Trunk builds from (sets the theme before the first paint).
│       └── themes.css     # The colour themes, each in a light and a dark mode.
├── Cargo.toml             # The Cargo workspace.
└── rustfmt.toml           # The code's format, for whoever formats a file.
```

The server and the interface share their types through `crates/protocol`, so both sides agree on them when they are compiled. The features being built, and the decisions behind them, are described in the project's design notes.

## Setting Up the Development Environment

First, ensure that you have the latest version of **Rust** installed on your machine, with the WebAssembly target (`rustup target add wasm32-unknown-unknown`), and the [**Trunk**](https://trunkrs.dev) WASM bundler (`cargo install trunk`). You can install **Rust** by following the instructions on the official [Rust website](https://www.rust-lang.org/tools/install).

Next, clone the `polybius` repository:

```sh
git clone https://github.com/KosekaLabs/polybius.git        # Clones the repository.
cd polybius                                                 # Moves into the project directory.
```

If you have followed all the steps correctly, you should now have a working development environment for the project. If you encounter any issues, feel free to open an issue on the project's [GitHub repository](https://github.com/KosekaLabs/polybius/issues).

## Checking the Code

No format is enforced: the code is written, mostly by agents, to be read, and a formatter run over it all would only make one huge change. What catches real problems is kept:

```sh
cargo clippy --workspace --exclude polybius-web --all-targets                  # The server's and the protocol's lints.
(cd crates/web && cargo clippy --target wasm32-unknown-unknown)                # The interface's.
cargo audit                                                                     # Known vulnerabilities in the dependencies (`cargo install cargo-audit`).
```

`cargo audit` reads `.cargo/audit.toml`, which lists the advisories accepted on purpose, each with its reason. To format a file you changed, use `rustfmt --edition 2024 path/to/file.rs` (it reads `rustfmt.toml`); never `cargo fmt`, which would rewrap every file.

## Testing and Building the Project

The tests sit next to the code they test (`#[cfg(test)]` modules) and can be run using the following commands:

```sh
cargo test --workspace                                      # Runs all the tests in the project.
cargo test --workspace -- --nocapture                       # Runs all the tests and displays their output.
cargo test -p polybius-server                               # Runs the server's tests only.
```

The interface's JavaScript (the message box, the keyboard, the voice player) has its own tests, on a fake page, under `crates/web/tests/` (`node crates/web/tests/prompt/box.test.mjs`, and the others beside it). The whole app is tried in a real browser by `crates/web/tests/e2e/app.test.mjs`: it starts a server of its own on a free port, with a data folder of its own, opens the built interface in a headless Chrome, makes the first account with a virtual passkey, and writes, sends and records as a person would, failing on any crash of the app. Build the server and the interface first; it downloads Chrome for Testing's headless shell once into `target/e2e-browser`, unless `POLYBIUS_BROWSER` names a browser.

```sh
cargo build -p polybius-server && (cd crates/web && trunk build) && node crates/web/tests/e2e/app.test.mjs
```

You can build the project using the following commands:

```sh
cargo build -p polybius-server                              # Builds the server in debug mode.
cargo build --release -p polybius-server                    # Builds the server in release mode.
cd crates/web && trunk build --release                      # Builds the interface into crates/web/dist/.
```

While working on the interface, run the server (`cargo run -p polybius-server`) and `trunk serve` in `crates/web` side by side: Trunk serves the interface on <http://127.0.0.1:8080>, reloads it on every change, and forwards `/api` to the server on port 3500.

## Building the Documentation

You can build the documentation using the following commands:

```sh
cargo doc --workspace --no-deps                             # Builds the documentation at `target/doc/`.
cargo doc --workspace --no-deps --open                      # Builds the documentation and opens it in the browser.
```

## License

Copyright 2026 Koseka.

This project is licensed under the [Apache License (Version 2.0)](LICENSE).
