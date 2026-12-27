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

From your project directory, run `orchestra`. When you are signed in to Division, it opens the Orchestra TUI, which runs your requests as a Division Project or with a single model (see [Orchestra TUI](#orchestra-tui)). Run `orchestra chat` for an interactive session with a single agent; `orchestra "<prompt>"` also starts one.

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
orchestra division models                 # list the models that can run on their own
orchestra division run -m grok-4.7 "Fix the typo in README.md"
```

- The CLI sends a file list and up to 400 text files (180,000 bytes total) to Division. It skips `node_modules`, `.git`, build folders, `.codex`, `division_auth.json` and environment files such as `.env.local` and `prod.env`. Other files may contain secrets. Check the folder before running.
- Each role receives previous results and a workspace snapshot. After a coder edits files, the CLI refreshes the snapshot and gives changed files priority within the limits.
- The CLI applies code from complete ` ```lang:path ` blocks and SEARCH/REPLACE edits. Use `--no-apply` to preview code and commands. Preview still calls Division, but never writes proposed files or runs commands. It cannot be combined with `--run-commands`.
- Commands the roles write are run in the folder only after you confirm each one. Use `--run-commands` to run them without asking, or `--no-commands` to never run them. Without a terminal, commands are not run unless you pass `--run-commands`.
- `-m` runs the request with one model instead of a project: a single answer, without the leader, the roles or the final review. Files and commands are handled the same way.
- `-p` picks a project for one run, and `-C` runs in another folder. The request can also come from stdin.

The CLI runs steps sequentially. If a step fails, the CLI skips dependent steps and queued commands. Independent steps and the final review can still run. Changes already applied remain on disk. A failed step, unapplied edit or failed command makes `orchestra division run` exit with status 1.

### Orchestra TUI

`orchestra` (or `orchestra orchestra`) opens a full-screen TUI for the same runs, with a dark look modeled on Grok Build. Plain `orchestra` opens it only when you are signed in to Division; otherwise it starts the chat session. Type a request and press Enter: the agents' output, file changes and commands appear above the request box, with a project's plan and each step's status on the left. The bottom border of the request box shows the project or model that runs the request. You can send one request after another in the same session.

| Key | Action |
| --- | --- |
| Enter | Run the request |
| Ctrl+O | Choose a single model (type to filter; `/model grok` does the same) |
| Ctrl+P | Choose the Division project (or `/project`) |
| Ctrl+A | Before a run, switch between applying changes and previewing without running commands |
| Ctrl+R | Turn remote control on, or show its QR code again while it is on |
| PgUp / PgDn | Scroll the output |
| Ctrl+L | Clear the output and the single model's conversation |
| y / n | Run or skip a command the agents want to run |
| Ctrl+C | Quit |

`-p`, `-m` and `-C` work as with `orchestra division run`.

With a single model, each request is sent with the earlier requests and answers of the session, so you can follow up on them. The choice of model is saved in `$CODEX_HOME/division_model.json` and used the next time the TUI opens; choosing a project switches back. `orchestra division run` uses a single model only with `-m`.

#### Remote control

Press Ctrl+R in the TUI (or start it with `orchestra orchestra --remote-control`) to control it from a phone or another PC. Orchestra shows a QR code and copies the URL to the clipboard; scan the code with your phone's camera, or open the URL in any browser, to see the plan and output as they happen, send requests, and allow or refuse the commands the agents want to run. Requests sent from the page run on this PC, in this folder, exactly as if you had typed them.

The connection goes through the Division API (`/api/remote-control`), so it works from anywhere without opening a port. Anyone with the URL can run requests in the folder, so do not share it. Press Ctrl+R and then x, or quit Orchestra, to turn remote control off; the URL then stops working.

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
