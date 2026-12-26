# Contributing to Lumeter

Bug reports and pull requests are welcome. For a new feature or a visible change, open an issue first, so nobody builds something that doesn't fit.

**Never paste real agent logs, prompts or tokens** into an issue, a test or a commit. The Sources page has the counts a format bug needs, and its Report link fills in the issue for you.

## What every change must keep

- **Read-only.** Lumeter never blocks, changes or drives an agent, and never writes into an agent's folder. The only exception is the OTEL option the user turns on.
- **No network.** The app makes no request of its own. Prices ship in `src/price/prices.json`.
- **Light.** Nothing is drawn while a window is hidden, and nothing is animated. `cargo xtask measure auto` checks the performance budget.

## Set up

You need a Mac with Apple silicon, macOS 14 or later, the Xcode command line tools and [rustup](https://rustup.rs). `rust-toolchain.toml` pins the Rust version, and rustup installs it on the first build.

```sh
git clone https://github.com/pbtkhoa/lumeter.git
cd lumeter
cargo xtask check
cargo xtask dev-sandbox
```

`dev-sandbox` opens Lumeter on a few made-up Sessions in a temporary folder and deletes the folder when you quit. Add `--empty` to start with no agent data.

## `LUMETER_HOME`

Set `LUMETER_HOME` to a folder and Lumeter uses it in place of your home folder:

- It looks for agents in `<dir>/.claude`, `<dir>/.codex` and `<dir>/.gemini`.
- It keeps its index, settings, lock and socket in `<dir>` itself.
- It never turns on start at login.

Your real data is not touched, and the copy runs next to your installed Lumeter. The tests work the same way: they write small agent logs into a temporary folder and check what the screens would show.

To try it with more data, generate a fake home and point Lumeter at it:

```sh
cargo run --release -p fakelog -- --size 50 --out target/fake-home
LUMETER_HOME="$PWD/target/fake-home" cargo run --release
```

Keep the path short. macOS limits a socket path to 103 characters, and `<dir>/app.sock` has to fit, or Lumeter exits at startup.

To see live Sessions, run this in a second terminal while Lumeter is open:

```sh
cargo run --release -p replay -- --home target/fake-home
```

## xtask commands

Run them as `cargo xtask <command>`.

| Command | What it does |
|---|---|
| `check` | Formatting, tests and clippy, with and without the GUI. Must pass before a pull request |
| `dev-sandbox` | Opens Lumeter on made-up Sessions in a temporary folder |
| `check-real-logs` | Reads your own logs into a throwaway index and compares the totals. Run it when you change how a log is read. It prints no prompts, but it does print folder paths and can print Session ids, so check the output before you share it |
| `query-timing` | Times every screen's queries on a one-year fake index |
| `measure auto` | Checks the performance budget on generated logs. Takes long, and writes about 9 GB. Add `--size ci` for a smaller run |
| `measure-live` | Times how fast a new log line reaches the index |
| `bundle` | Builds `target/release/Lumeter.app` |
| `package <tag>` | Builds the release tarball and Homebrew formula. Needs `dist` |
| `clean-data` | **Deletes Lumeter's app folder**, history included. With `LUMETER_HOME` set, it deletes that whole folder instead, logs included |

## Tests and style

- Test behaviour from the outside: agent logs in, screen numbers out. `tests/` has examples for every agent.
- Build test logs in code with made-up prompts and paths. Don't add log files to the repo.
- Write no comments and leave no debug output. Clear names do that job.

By contributing you agree that your work is released under the [MIT license](LICENSE).
