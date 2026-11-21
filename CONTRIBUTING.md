# Contribution Guide

This file is primarily intended for developers who wish to fork the project and potentially contribute to it. This project follows [Phased Versioning](https://labs.koseka.net/phased-versioning) for its versioning, branching, and release rules, and [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/) for its commit messages. So, make sure to read both first before contributing to the project in any way.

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
└── package.json
```

The server and the interface share their types through `crates/protocol`, so both sides agree on them when they are compiled. The features being built, and the decisions behind them, are described in the project's design notes.

Additionally, the `package.json` file configures the [Node](https://nodejs.org) environment required to run the [Trunk CLI](https://docs.trunk.io/code-quality/overview) metalinter. Its name is close to the [Trunk WASM bundler](https://trunkrs.dev)'s, which builds the interface, but the two are unrelated tools.

## Setting Up the Development Environment

First, ensure that you have the latest version of **Rust** installed on your machine, with the WebAssembly target (`rustup target add wasm32-unknown-unknown`), and the [**Trunk**](https://trunkrs.dev) WASM bundler (`cargo install trunk`). You can install **Rust** by following the instructions on the official [Rust website](https://www.rust-lang.org/tools/install).

Second, this project uses the [**Trunk Code Quality CLI**](https://docs.trunk.io/code-quality/overview) as an npm package for formatting and linting the code, and **npm** as a package manager. So, make sure you have **node.js** and **npm** installed on your machine. You can install both of them from the official [node.js](https://nodejs.org) website.

Next, clone the `polybius` repository to your local machine and install the development dependencies:

```sh
git clone https://github.com/KosekaLabs/polybius.git        # Clones the repository.
cd polybius                                                 # Moves into the project directory.
npm install                                                 # Installs the development dependencies.
```

Since the **Trunk CLI** is used for formatting the code, it's best if you disable the _format on save_ option in your editor to avoid potential conflicts with the project's formatting configurations.

If you are using [**Zed**](https://zed.dev), you can locally disable the _format on save_ option of your editor for this project by adding the following line to the `.zed/settings.json` file at the root of the project directory:

```json
{
	"format_on_save": "off"
}
```

If you are using [**VSCode**](https://code.visualstudio.com), you can locally disable the _format on save_ option of your editor for this project by adding the following line to the `.vscode/settings.json` file at the root of the project directory:

```json
{
	"editor.formatOnSave": false
}
```

As for the linting, the project comes with its own linters and configurations, so if you have your own linters installed with custom configurations, you should make sure they don't conflict with the project's linters. You can check the list of linters (and formatters) along with their configurations in the `.trunk/trunk.yaml` file and the `.trunk/configs/` directory.

If you have followed all the steps correctly, you should now have a working development environment for the project. If you encounter any issues, feel free to open an issue on the project's [GitHub repository](https://github.com/KosekaLabs/polybius/issues).

## Linting and Formatting the Code

The linters and formatters work through git hooks, so they will run automatically when you commit changes. However, it's best to also run them manually before committing changes to avoid failing the commit hook.

To make sure the **Trunk CLI** is managing the git hooks, you can run the following command:

```sh
npm run trunk git-hooks sync
```

You can manually run the linters and formatters using the following commands:

```sh
npm run check                                       		# Runs linters and formatters on all the changed files.
npm run check --all                                 		# Runs linters and formatters on all the files in the repository.
```

You can manually format the code using the following commands:

```sh
npm run fmt                                         		# Formats all the changed files.
npm run fmt --all                                   		# Formats all the files in the repository.
```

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
