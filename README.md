# Orchestra CLI

Orchestra CLI is He-ro's terminal coding agent, derived from [OpenAI Codex CLI](https://github.com/openai/codex). It runs in your project directory, where you can ask it to read and edit files, run commands, and review changes.

## npm preview

The npm preview targets Linux x86-64, including x86-64 WSL2, with Node.js 24.22.1 or later. Install it from the `next` channel.

```sh
npm install -g he-ro-orchestra-cli@next
orchestra --version
```

### Publishing a new preview

The [`Orchestra npm preview`](.github/workflows/orchestra-npm.yml) workflow builds the Linux x86-64 tarball, tests it, and publishes it to npm with the `next` tag. To release a new version, raise `version` in [`orchestra-npm/package.json`](orchestra-npm/package.json) and merge to `main`, or run the workflow by hand from the Actions tab. A version that is already on npm is skipped.

The workflow publishes with npm trusted publishing when it is set up for `tapiocaTakeshi/orchestra-cli` and `orchestra-npm.yml` in the package's npm settings. Otherwise it uses an npm automation token stored as the `NPM_TOKEN` repository secret.

## Quick start

From your project directory, run `orchestra` to start an interactive session.

## Sign in with Division

Orchestra CLI signs in with your [Division](https://division.he-ro.io) account. ChatGPT sign-in is not available.

```sh
orchestra login               # opens the Division website, which redirects back to the CLI
orchestra login --device-auth # on a remote or headless machine: enter a one-time code in any browser
orchestra login status
orchestra logout
```

`orchestra login` starts a temporary server on `127.0.0.1`, opens `https://division.he-ro.io/orchestra/login` in your browser, and waits for the website to redirect back after you approve. The credentials are stored in `$CODEX_HOME/division_auth.json`, readable only by you.

Once you are signed in, model requests go through the Division API (`https://api.division.he-ro.io/v1/responses`) and use your Division credits. This requires Orchestra Plus or a higher plan. Division supports OpenAI models that have Division pricing. To use your own OpenAI API key instead, pipe it to `orchestra login --with-api-key` and set `model_provider = "openai"` in `config.toml`.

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
