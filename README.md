# Lumeter

Lumeter shows where your coding agents' tokens, money and time go. It is a small, native, read-only Mac app for **Claude Code**, **Codex CLI** and **Antigravity**.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://github.com/pbtkhoa/lumeter/raw/master/assets/screenshots/live-dark.png">
  <img alt="The Live page: four live Sessions with their Cost, tokens and time" src="https://github.com/pbtkhoa/lumeter/raw/master/assets/screenshots/live-light.png">
</picture>

- **No setup.** Lumeter finds the logs your agents already write and opens straight into the dashboard. No proxy, hook or login.
- **In the menu bar.** Today's Cost is always visible. A click shows each agent's Quota and the live Sessions.
- **History that outlives the logs.** Claude Code deletes its logs after 30 days. Lumeter keeps the numbers until you delete them.
- **Down to the Turn.** Rank Projects, Sessions or single Turns by Cost, Usage or Duration, and open any row for details.

Lumeter runs on **macOS 14 or later, on Apple silicon only**. There is no Intel, Linux or Windows version.

## Screenshots

All data in these screenshots is made up.

**History**: Cost, Usage or Active Duration per day, compared with the period before.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://github.com/pbtkhoa/lumeter/raw/master/assets/screenshots/history-dark.png">
  <img alt="The History page: a bar chart of Cost per day over 30 days, split by agent" src="https://github.com/pbtkhoa/lumeter/raw/master/assets/screenshots/history-light.png">
</picture>

**Heavy**: what cost the most, with one Session open.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://github.com/pbtkhoa/lumeter/raw/master/assets/screenshots/heavy-dark.png">
  <img alt="The Heavy page: Sessions ranked by Cost, with token types and Turns of one Session" src="https://github.com/pbtkhoa/lumeter/raw/master/assets/screenshots/heavy-light.png">
</picture>

## Install

Pick one.

**Homebrew**

```sh
brew install pbtkhoa/tap/lumeter
```

**Script**: puts `lumeter` in `~/.local/bin` and `Lumeter.app` in `~/Applications`, so Spotlight finds it.

```sh
curl -fsSL https://raw.githubusercontent.com/pbtkhoa/lumeter/master/install.sh | sh
```

**Cargo**: builds from source and needs Rust 1.100 or later.

```sh
cargo install lumeter
```

Then open Lumeter from Spotlight if you used the script, or run `lumeter` in a terminal and leave that terminal open. From your next login Lumeter starts by itself. You can turn that off on the Sources page.

To update, run `brew upgrade lumeter`, or quit Lumeter and run the script or `cargo install lumeter` again. Lumeter doesn't check for new versions.

## Privacy and network

**Lumeter makes no network request of its own.** It has no telemetry, no account and no update check.

Two things you can click lead online:

- **Refresh** next to the Codex Quota starts Codex's own `codex app-server`, which asks OpenAI for your current Quota. Lumeter runs it only when you click.
- **Report**, shown when an agent's log format seems to have changed, opens a new GitHub issue in your browser. The link itself carries the agent, its version, a few counts, and your Lumeter and macOS versions, so GitHub sees those as soon as the page opens. It holds no prompts, names or paths.

**It only reads.** Lumeter never blocks, changes or drives an agent. The one exception is the OTEL option below, which is off until you turn it on.

| Lumeter reads | For |
|---|---|
| `~/.claude`, `~/.codex`, `~/.gemini` | Session logs and which Sessions are live |
| Other data folders: `~/.claude*`, `~/.codex*`, `~/.config/claude`, the ones in `CLAUDE_CONFIG_DIR` and `CODEX_HOME`, and any you add | The same. The Sources page lists every folder and can turn each one off |
| `.claude.json`, in your home or data folder | The Quota that Claude Code last saved there. Nothing else in the file is kept |
| `.git` in your project folders | Which Project a Session belongs to |
| `~/.npmrc` | The `prefix` line, to find `codex`. Nothing else in the file is kept |
| Claude Code's managed settings in `/Library/Application Support/ClaudeCode`, and `settings.json` if you use OTEL | Whether OTEL can be turned on |

It doesn't open `auth.json`, the Keychain or any other place where agents keep their logins. It also stays out of projects in Desktop, Documents, Downloads and iCloud Drive unless you allow it on the Sources page.

**What it keeps** stays in `~/Library/Application Support/Lumeter`, readable by your user only: token counts, times, model names, Session ids, project and log paths, and the first line of each prompt (up to 200 characters). Replies and code are not copied from the logs. If you turn on OTEL, a copy of your Claude Code `settings.json` is kept there too.

To share your screen, turn on **Hide**: it replaces prompts with a placeholder and project names with labels such as Project A.

### OTEL for Claude Code (optional)

Some of Claude Code's own calls, such as naming a Session, never reach its logs. Turning on OTEL on the Sources page lets Lumeter count them:

- Lumeter shows the exact lines first, saves a copy of that folder's `settings.json` in its own folder, then adds only those lines. The copy stays until you delete your history and settings during uninstall.
- Claude Code then sends its events to Lumeter on `127.0.0.1:24318`, which only your Mac can reach. Lumeter keeps the token counts, model, time and the Session, prompt and request ids. It drops the rest, including your email and account ids.
- If your settings already send OTEL somewhere else, Lumeter leaves them alone.
- Turning it off removes exactly the lines it added.

## About the numbers

Cost is an estimate: your token counts multiplied by list prices that ship inside the app. On a subscription it shows what the same work would cost at API prices, not what you pay. A model newer than your Lumeter version has no Cost until you update.

## Uninstall

Run this first, however you installed Lumeter:

```sh
lumeter uninstall
```

If your terminal can't find the command after a script install, run `~/.local/bin/lumeter uninstall`.

It quits Lumeter and removes the login item, `Lumeter.app` and any OTEL lines it added to Claude Code. It then asks whether to delete your history and settings too, and keeps them unless you say yes.

If you used the script, the binary is now gone as well. Otherwise finish with `brew uninstall lumeter` or `cargo uninstall lumeter`.

**By hand.** If you already removed the binary, quit Lumeter and delete what is left:

| Path | What it is |
|---|---|
| `~/Library/LaunchAgents/io.github.pbtkhoa.lumeter.plist` | Login item |
| `~/Applications/Lumeter.app` | The app, if you used the script |
| `~/.local/bin/lumeter` | The command, if you used the script |
| `~/Library/Application Support/Lumeter` | History and settings. This can't be undone |

If you had OTEL turned on, also remove these from `env` in the `settings.json` of each Claude Code data folder you turned it on for, usually `~/.claude/settings.json`: `OTEL_LOGS_EXPORTER`, `OTEL_EXPORTER_OTLP_LOGS_PROTOCOL`, `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT`, and `CLAUDE_CODE_ENABLE_TELEMETRY` if you didn't set it yourself.

## Contributing

See [CONTRIBUTING.md](https://github.com/pbtkhoa/lumeter/blob/master/CONTRIBUTING.md).

## License

[MIT](https://github.com/pbtkhoa/lumeter/blob/master/LICENSE). The bundled font is a modified Inter, under the [SIL Open Font License](https://github.com/pbtkhoa/lumeter/blob/master/assets/fonts/OFL.txt).
