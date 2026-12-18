The changelog can be found on the [releases page](https://github.com/openai/codex/releases).

## Unreleased

- Orchestra TUI: remote control through Division. Ctrl+R (or `--remote-control`) shows a URL that mirrors the plan and output and lets a phone or another PC send requests and answer command approvals.
- Fix missing command lifecycle events when unified exec cannot create a process, preserving approval rejection and sandbox retry behavior. Thanks @Marvinthebored ([#44557](https://github.com/openai/codex/issues/44557)).
