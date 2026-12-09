# Orchestra CLI

Orchestra CLI is He-ro's terminal coding agent, derived from [OpenAI Codex CLI](https://github.com/openai/codex). It runs in your project directory, where you can ask it to read and edit files, run commands, and review changes.

## npm preview

The first npm preview targets Linux x86-64, including x86-64 WSL2, with Node.js 24.22.1 or later. Once the preview is published, install it on the `next` channel.

```sh
npm install -g he-ro-orchestra-cli@next
orchestra --version
```

## Quick start

From your project directory, run `orchestra` to start an interactive session. Use `orchestra login` for browser sign-in or `orchestra login --help` for other authentication options.

```sh
orchestra "Explain how this project is organized"
orchestra exec "Summarize the changes in this repository"
orchestra review --help
```

Use `orchestra --help` to see the available commands. The CLI inherits the Codex runtime and its `~/.codex` configuration directory. Set `CODEX_HOME` to use a separate directory for Orchestra.

## Division

The [Division crate](https://github.com/tapiocaTakeshi/orchestra-cli/tree/main/codex-rs/division) defines seven roles and validates the `.division/workflow.json` format. Running Division workflows from the CLI is still in development.

## Build from source

```sh
git clone https://github.com/tapiocaTakeshi/orchestra-cli.git
cd orchestra-cli/codex-rs
cargo build --locked --bin codex
cargo run --locked --bin codex -- --help
```

The repository pins its Rust toolchain in [`codex-rs/rust-toolchain.toml`](https://github.com/tapiocaTakeshi/orchestra-cli/blob/main/codex-rs/rust-toolchain.toml).

## License

Orchestra CLI is distributed under the [Apache License 2.0](https://github.com/tapiocaTakeshi/orchestra-cli/blob/main/LICENSE). See [NOTICE](https://github.com/tapiocaTakeshi/orchestra-cli/blob/main/NOTICE) for upstream attribution.
