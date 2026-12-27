The changelog can be found on the [releases page](https://github.com/openai/codex/releases).

## Unreleased

- Orchestra TUI: new look modeled on Grok Build, with a start card, a rounded request box that names the folder and what runs the request, and a lighter layout.
- Orchestra TUI and `orchestra division run`: run a request with a single model instead of a Division Project. Press Ctrl+O, type `/model`, or pass `-m`; `orchestra division models` lists the models.
- Orchestra TUI: remote control shows its URL as a QR code and copies it to the clipboard, so a phone can connect without copying the URL out of the terminal.
- Orchestra TUI: remote control through Division. Ctrl+R (or `--remote-control`) shows a URL that mirrors the plan and output and lets a phone or another PC send requests and answer command approvals.
- Fix missing command lifecycle events when unified exec cannot create a process, preserving approval rejection and sandbox retry behavior. Thanks @Marvinthebored ([#44557](https://github.com/openai/codex/issues/44557)).
