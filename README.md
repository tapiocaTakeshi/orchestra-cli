# Orchestra CLI

Orchestra CLI is He-ro's terminal coding agent, derived from [OpenAI Codex CLI](https://github.com/openai/codex). It runs in your project directory, where you can ask it to read and edit files, run commands, and review changes.

## Install with npm

The npm package supports macOS (Apple silicon and Intel), Windows x86-64, and Linux x86-64 and arm64 (including WSL2), with Node.js 18 or later. npm downloads only the binaries for your machine.

```sh
npm install -g he-ro-orchestra-cli
orchestra --version
```

### Publishing a new version

The [`Orchestra npm release`](.github/workflows/orchestra-npm.yml) workflow builds the native binaries on macOS, Windows and Linux, tests each one, and publishes them to npm. Each platform's binaries are published as `he-ro-orchestra-cli@<version>-<platform>` (for example `0.3.0-darwin-arm64`), and the package users install is then published with the `latest` tag. To release a new version, raise `version` in [`orchestra-npm/package.json`](orchestra-npm/package.json) and merge to `main`, or run the workflow by hand from the Actions tab. A version that is already on npm is skipped.

The workflow publishes with npm trusted publishing, so it needs no npm token. In the package's npm settings, the trusted publisher must be GitHub Actions with the repository `tapiocaTakeshi/orchestra-cli` and the workflow `orchestra-npm.yml`, and no environment.

## Quick start

From your project directory, run `orchestra`. When you are signed in to Division, it opens the Orchestra TUI, which runs your requests as a Division Project (see [Orchestra TUI](#orchestra-tui)). Run `orchestra chat` for an interactive session with a single agent; `orchestra "<prompt>"` also starts one.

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

`orchestra division` runs a request as a Division Project, as Orchestra does when you pick Division Project as the model. The project's leader splits the request into tasks, each task runs on the Division API with the model the project assigns to its role, and a reviewer checks the result. You need to be signed in with `orchestra login`.

```sh
orchestra division projects               # list your Division projects
orchestra division use "main project"     # choose the project to run as (name or ID)
orchestra division run "Add a login page" # run in the current folder
```

- The CLI sends the text of the folder's files to the Division API, so the roles can see the code. It skips `node_modules`, `.git`, build folders and `.env` files, and stops at 400 files or 180,000 characters.
- Code that coder roles write as ` ```lang:path ` blocks or SEARCH/REPLACE edits is applied to the folder. Use `--no-apply` to only show it.
- Commands the roles write are run in the folder only after you confirm each one. Use `--run-commands` to run them without asking, or `--no-commands` to never run them. Without a terminal, commands are not run unless you pass `--run-commands`.
- `-p` picks a project for one run, and `-C` runs in another folder. The request can also come from stdin.

Unlike Orchestra, the CLI runs every step in order: it does not stop for approval, repeat loops or run steps in parallel.

### Orchestra TUI

`orchestra` (or `orchestra orchestra`) opens a full-screen TUI for the same runs. Plain `orchestra` opens it only when you are signed in to Division; otherwise it starts the chat session. Type a request and press Enter: the plan and each step's status appear on the left, and the agents' output, file changes and commands on the right. You can send one request after another in the same session.

| Key | Action |
| --- | --- |
| Enter | Run the request |
| Ctrl+P | Choose the Division project |
| Ctrl+A | Switch between applying file changes and only showing them |
| PgUp / PgDn | Scroll the output |
| Ctrl+L | Clear the output |
| y / n | Run or skip a command the agents want to run |
| Ctrl+C | Quit |

`-p` and `-C` work as with `orchestra division run`.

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
