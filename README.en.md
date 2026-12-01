<img src="docs/app-icon.svg" alt="" width="96">

# Agent Session Index

[简体中文](README.md) | English

Search, view and resume your Claude Code, Codex, OpenCode, Grok Build, Gemini CLI, ZCode and Antigravity CLI sessions in a local web page.

A single program with the web UI built in. The service only listens on `127.0.0.1` and never sends your data over the network. macOS only.

![The Sessions page: sessions from all agents on the left, the full conversation of the selected session on the right](docs/screenshots/sessions-en.png)

## Features

- **Import**: reads the sessions each agent keeps on your Mac and builds its own index. Importing and syncing never change the agents' original data.
- **Search**: search titles and conversations by keyword, including Chinese; separate keywords with spaces. Filter by agent, working directory and recent days. Results are sorted by relevance: matches in titles and your own prompts come first, and recently updated sessions move up a little. You can also sort by last update.
- **View**: the full conversation, or only user messages, assistant replies or tool calls. Keywords are highlighted and you can jump between matches. You can give a session an alias; it is stored only in this tool and counts as the title in search.
- **Resume**: resume a session in Terminal, iTerm2, Ghostty or cmux, or just copy the resume command. The Settings page only lets you choose installed terminals, and the first run picks an installed one automatically.
- **Fork**: start a new session from an existing one and leave the original unchanged. Claude Code, Codex and Grok Build use their own fork commands; OpenCode opens the fork in its minimal `mini` interface; Gemini CLI has no fork command, so the session file is imported and only text messages are kept; ZCode and Antigravity can’t fork from the command line, so resume the session and type `/fork` in it.
- **Hand off**: pass a session to another agent to continue. A handoff to ZCode opens the original working directory in the ZCode desktop app and copies the handoff prompt to the clipboard; start a new task there, then paste and send it.
- **Export**: Markdown or JSON.
- **Bulk actions**: tick search results, Shift-click for a range or select all matching sessions (up to 1000), then move them to the trash, export them as a zip or copy their session IDs. In the trash, search titles, conversations and session IDs, filter by agent and status, and restore, permanently delete or export the ticked sessions.
- **Cleanup and trash**: move sessions to the trash in bulk by conditions, then restore them or delete them permanently. Deletion has two levels: first delete the original session from the agent while this tool keeps the conversation text for search and viewing; when you no longer need it, delete the kept record too. Deleting OpenCode, ZCode and Antigravity sessions is not supported yet.
- **Sync**: syncs when the service starts and on a schedule (every 10 minutes by default); change it on the Settings page. Syncing only reads local files: it calls no AI and uses no tokens.
- **Interface**: Chinese and English UI, light and dark appearance. Both are chosen on the Settings page and follow your system by default.
- **Integrations**: Raycast, Alfred and scripts can search and resume sessions through the local API. The API page in the web UI documents it with copyable examples.

## Install

### Prebuilt package

1. Download `agent-session-index-<version>-macos.zip` from [Releases](https://github.com/Jason213/agent-session-index/releases) and unzip it. It runs on both Intel and Apple silicon and needs macOS 11 or later.
2. The program is not notarized by Apple. Before the first run, remove the quarantine flag in Terminal, or double-click it and then click “Open Anyway” at the bottom of System Settings > Privacy & Security:

   ```sh
   xattr -d com.apple.quarantine <unzipped folder>/agent-session-index
   ```

3. Double-click `agent-session-index`. A Terminal window opens, and <http://127.0.0.1:7788/> opens in your browser. Close that window to stop the service; double-clicking again while it runs only reopens the page.

### Build from source

Requires stable Rust (the project uses edition 2024 and was verified with rustc 1.100.0).

```sh
cargo build --release
./target/release/agent-session-index              # start the service and open the page
./target/release/agent-session-index serve --port 7799 --no-open
```

You can also run it in the background with `script/start.sh`, stop it with `script/stop.sh` and restart it with `script/restart.sh`.

## Usage

1. Import the agents you want to manage on the Sources page.
2. Search on the Sessions page, select a session to read the conversation, and click “Resume” to continue in a terminal.
3. The first time you resume a session, macOS asks whether to allow controlling the terminal; choose “Allow”.

By default the interface follows the preferred language of macOS: Chinese when it is Chinese, English otherwise. Change it under Settings > Language.

About Gemini CLI: Gemini CLI cleans up old sessions by its retention period every time it starts. To avoid deleting history when resuming, this tool starts Gemini to resume a session only after you set `general.sessionRetention.enabled` to `false` in Gemini's settings; it never changes agent settings for you.

About ZCode and Antigravity:
- The ZCode desktop app and its command line share the same sessions, and this tool imports both. The ZCode desktop app has no terminal interface, so resuming a session opens its working directory in the ZCode desktop app instead of a terminal; the desktop app can't jump to a specific session, so pick it in the task list on the left.
- For Antigravity, only Antigravity CLI (`agy`) sessions are imported. This tool reads the conversation text agy keeps for itself, so it shows only your prompts and the AI's replies, without tool calls, and marks the session as preview only; sessions without conversation text yet don't appear.

### Background service and upgrades

When you double-click the app, the service runs in a terminal window and stops when you close it. Install it as a background service to start it at login without any window. When running from the folder that holds the program, write the command as `./agent-session-index`:

```sh
agent-session-index service install     # install and start now; run again after changing PATH
agent-session-index service status      # check whether it is running
agent-session-index service restart     # restart
agent-session-index service uninstall   # uninstall; settings and index are kept
agent-session-index upgrade             # download the latest version from GitHub; restarts the background service
```

- Installing copies the program to `~/.local/share/agent-session-index/bin/` and records your terminal's PATH so the service can find commands such as claude and codex. The log is `~/.local/share/agent-session-index/service.log`.
- Only `upgrade` contacts GitHub; nothing else goes online. `upgrade --force` reinstalls the current version.
- If your default terminal is cmux, the background service can usually resume sessions in cmux directly. If it reports that cmux refused the connection, set the socket control mode to password in cmux Settings > Automation, or use another terminal.

## Raycast extension

The `raycast/` folder holds the companion Raycast extension: search sessions in Raycast, press Return to resume one in the terminal, ⌘⇧F to fork it, ⌘O to open it in the web page, ⌘E to give it an alias, or ⌘R to refresh the sources right away. Its language follows the service's language setting.

Run the service first and install [Node.js](https://nodejs.org/), then:

```sh
cd raycast
npm install
npm run dev
```

Once you see `built extension successfully`, press Ctrl+C; the extension stays in Raycast as “Search Agent Sessions”. If the service is not at the default `http://127.0.0.1:7788`, change Service URL in the extension preferences.

## Data and security

- Config file: `~/.config/agent-session-index/config.toml`. Index and trash: `~/.local/share/agent-session-index/`. When the `AGENT_SESSION_INDEX_HOME` environment variable is set, both live under that directory.
- Apart from moving sessions to the trash, restoring them and deleting them permanently, this tool never writes to any agent's original data, and it opens agent SQLite databases read-only.
- Every request has its `Host` checked. Requests that change data need the token generated at each start and have their `Origin` checked, so other web pages cannot act on your behalf.

## Development

```sh
cargo test                                   # unit and API tests
cargo clippy --all-targets -- -D warnings
node --check web/app.js                      # the frontend has no build step
node script/check-i18n.mjs                   # check that all interface text has English
script/package.sh                            # package the universal macOS build into target/dist/
```

- During development, use `AGENT_SESSION_INDEX_HOME` to keep config and index in a temporary directory instead of the default locations.
- Files under `web/` are built into the program at compile time, so rebuild after changing them.
- Interface text: the web UI writes the Chinese text as `t('…')` in `web/app.js` with the English in `web/i18n.js`; the backend uses `tr("中文", "English")` or `t!(…)`. `node script/check-i18n.mjs` reports text without English.
- Packaging needs both compile targets (`rustup target add aarch64-apple-darwin x86_64-apple-darwin`) and [cargo-about](https://github.com/EmbarkStudios/cargo-about) (`cargo install --locked cargo-about`), which generates the third-party license list.

## License

This project is open source under the [MIT License](LICENSE).

All third-party components use permissive licenses (MIT, Apache-2.0, BSD-3-Clause, Zlib, Unlicense, BSL-1.0, Unicode-3.0). The list and license texts ship with the prebuilt package as `第三方组件许可.txt` (third-party licenses), and you can generate them with:

```sh
cargo about generate --offline --locked -c script/about.toml -o third-party-licenses.txt script/about.hbs
```

SQLite, compiled in through rusqlite, is in the public domain. The agent icons in the web UI come from [SVG Logos](https://github.com/gilbarbara/logos) under CC0-1.0; see `web/icons/credits.json` for sources.

## Trademarks

Claude Code, Codex, OpenCode, Grok Build, Gemini CLI, ZCode and Antigravity, and their icons, are trademarks of their respective owners. This is an independent project, not affiliated with or endorsed by their developers; the names and icons only identify the corresponding agents.
