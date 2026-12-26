# GitMenorah

**A Git worktrees UI, a central control room for your coding agents, and an Inference Router that sends each Claude Code task to the right model.**

GitMenorah is a desktop app for developers who run Claude Code and Codex every day. It does three jobs in one window:

1. **Git worktrees, made visual.** Create, inspect, merge and clean up worktrees from a UI instead of the command line, so every task gets its own branch and folder.
2. **Every agent, managed in one place.** Each Claude Code, Codex or shell session is a live node on a canvas. See which agent is running, which is waiting for you and which is done, across all your projects.
3. **New: the right model for every task.** The [Inference Router](#inference-router) sorts each Claude Code sub-agent task (bug fix, tests, architecture, docs…) and runs it on the Claude model you picked for that kind of work: Opus where quality matters, Haiku where speed and cost matter. AI Hub › Statistics shows where every token and dollar went.

Put them together: give each agent its own worktree, let agents share context, route their work to the right model, then review and merge it from the same window.

**[⬇ Download GitMenorah](https://github.com/diepnghitinh/git-menorah/releases)** for macOS (Apple Silicon and Intel) or Windows x64.

https://github.com/user-attachments/assets/3b82def1-d6b9-46e9-866a-03fd1e46cdd1

---

## Why GitMenorah

Coding agents are fast. Juggling them is not. Five terminal tabs, three half-finished branches, one agent that quietly ate 14 GB of RAM, and no idea which session is waiting for you. GitMenorah is built for that.

| | |
|---|---|
| **One task, one worktree** | Spin up a branch in its own `.worktrees/<name>` folder in two clicks. Agents never step on each other's files, and your main checkout stays put. |
| **All agents, one view** | Claude Code, Codex and shells live side by side on a canvas and in a single Agents list, instead of being scattered across terminal tabs. |
| **Know who needs you** | Running, waiting and finished states show on every node, in the Agents list and at the MacBook notch. A finished turn never sits unnoticed. |
| **Agents that share context** | Draw a wire between two nodes and each agent can read the other's notes, transcript or terminal with one command. |
| **Git you can trust** | Every Git action shows the exact commands before it runs. Nothing happens behind your back. |
| **Resource guard rails** | Cap CPU and RAM for everything your agents spawn, so a runaway test suite cannot freeze your machine. |
| **Pay for the model the task needs** | The Inference Router runs tests and docs on Haiku and design work on Opus, per project, and shows the cost of every turn. |

---

## Inference Router

> **New in 1.0.7.** Works with **Claude Code only**. Codex sessions and shells are never routed.

Claude Code hands a lot of its work to sub-agents: "fix this failing test", "write the docs for this module", "design the data model". By default every one of them runs on the same model as the main session. That means paying Opus prices for a README, or getting Haiku-level thinking on an architecture decision.

The Inference Router fixes that. Open **AI Hub** in the left rail and follow **Get started** on its Overview page: turn the router on, then give a project a router under **Projects**:

- **Software Engineering:** bug fixing, code generation, testing, performance, architecture, UX and UI components, code review and security, DevOps, documentation.
- **AI Engineer:** training and fine-tuning, data pipelines, AI-generated data, LLM apps and agents, prompt engineering, model evaluation, data analysis, AI system design, MLOps.

Each task has its own Claude model, with sensible defaults (Opus for architecture, UI and prompts; Sonnet for code; Haiku for tests and docs) that you can change.

### How it works

1. Claude Code sessions opened from a project with a router talk to a small proxy on `127.0.0.1` instead of the API directly.
2. When a sub-agent starts, a small, cheap judge model (Claude Haiku 4.5 by default, or a model from **AI Hub › Providers**) reads the task once and picks one of the router's tasks.
3. The proxy sends that turn to the model set for the task, then forwards it to your real endpoint: `ANTHROPIC_BASE_URL` from `~/.claude/settings.json`, the environment, or `api.anthropic.com`.
4. Explore agents and side requests pass through untouched. So do the main conversation and safety checks, unless you choose otherwise in **AI Hub › Main loop & safety** (**Main loop** below, and **Let the router judge safety checks**). A subagent you named in **AI Hub › Sub agents**, Explore included, skips the judge and runs on the model you gave it (**Sub agents** below). If Anthropic refuses the routed model, the original request is sent again, so a turn never fails because of routing.

### Main loop and advise mode

The **Main loop** card (**AI Hub › Main loop & safety**) picks what the conversation you type into runs on, in projects with a router:

- **Claude Code's model** (default): turns pass through unchanged. Only sub-agents are routed.
- **Judge each message**: each message you send is judged once, like a sub-agent task, and the turns after it run on the model set for that task.
- **Advise**: one agent plans and coordinates, sub-agents do the work. The main loop runs on the **advisor model** (Opus 5.5 by default) with one extra instruction: plan the work, split it along the router's tasks, hand each task to a sub-agent and check what comes back. Each sub-agent is then judged as usual and runs on the model set for its task, so a strong model plans while cheaper ones write the tests and docs. Questions that need no work are answered directly. Sessions without the Agent tool pass through unchanged, and if Anthropic refuses the advisor model the turn is resent as Claude Code sent it.

### Sub agents

The judge picks a model from the task text. When you already know which model a subagent should run on, name it in **AI Hub › Sub agents**, per project, or for Claude Code outside GitMenorah once it points at the proxy (**Claude Code outside GitMenorah** below):

- **Add sub agent** suggests names from the project's `.claude/agents`, your `~/.claude/agents`, the subagents seen in that project in the last 30 days and Claude Code's built-in ones (`general-purpose`, `Explore`, `Plan`…). You can also type your own.
- When Claude Code starts a subagent with that name (case does not matter), its turns run on the Claude model you picked and the judge is not asked. This works for Explore too, and in projects with no router.
- **Keep the model Claude Code picks** leaves the model alone and only records the subagent by name. **AI Hub › Statistics** shows these turns under **Sub agents**.

Sub agents apply while the Inference Router is on. If Anthropic refuses the model, the turn is sent again as Claude Code sent it.

### Benefits

| | |
|---|---|
| **Lower cost** | Routine work (tests, docs, data analysis) runs on cheaper, faster models. You only pay for Opus where it changes the result. |
| **Better results where it counts** | Architecture, UI and prompt work get the strongest model even when your main session runs on something lighter. |
| **Faster turns** | Small models answer simple sub-agent tasks quicker, so the whole session moves faster. |
| **Per-project control** | A backend repo can use Software Engineering, an ML repo AI Engineer, and a side project no router at all. |
| **See where the money goes** | **AI Hub › Statistics** draws a flow diagram of Claude Code → router → task → model, sized by turns, tokens or estimated cost, for today, 7 or 30 days, per project. The Overview page shows the last 7 days at a glance. |
| **Private by design** | Usage is stored in a local SQLite database in the app's data folder: task, model, tokens, cost and time, never prompt text. One click deletes it. |
| **Zero lock-in** | Turn the router off and sessions go straight to the API again from the next turn. |

### Claude Code outside GitMenorah

The router also works for Claude Code in your own terminal or IDE. In **AI Hub › Projects**, under **Claude Code outside Git Menorah**, pick a router and press **Install into settings.json**. GitMenorah points `ANTHROPIC_BASE_URL` in `~/.claude/settings.json` at its proxy and keeps a backup of the original file next to it.

**Restore original** puts the file back exactly as it was. If you edited the file after the install, only the old `ANTHROPIC_BASE_URL` is restored and your other changes stay. While installed, Claude Code needs GitMenorah to be running; the proxy keeps the same address across restarts.

### Providers

Providers are optional: by default the judge and every task run on Claude through Claude Code's own sign-in. **AI Hub › Providers** lists AI providers: OpenRouter, OpenAI, Google Gemini, DeepSeek, Ollama, any OpenAI-compatible server (vLLM, LM Studio, LiteLLM…) and TypeSafe (judge only). **Add provider** checks the connection before saving. API keys are encrypted with the OS keychain and never shown again.

Today a provider can act as the **judge**; in that case the sub-agent's task text is sent to that provider to be sorted. A task can also be given a provider model as its **target**: the choice is saved, but the turn still runs on Claude until protocol translation for other providers ships.

---

## Git worktrees UI

GitMenorah treats worktrees as the default way to work, not an advanced trick.

- **New worktree in two clicks.** Press **+** next to *Worktrees* in the sidebar, or right-click any worktree and choose **New worktree from …**. The branch defaults to whatever the main worktree is on.
- **Consistent names.** Branches follow `feat/<yyyy-mm-dd-hh-mm>_<name>` or `hotfix/…`. Worktrees live in `.worktrees/<name>`, and that folder is kept out of Git automatically.
- **Every worktree at a glance.** The sidebar lists all worktrees with their branch and pending changes, sorted by newest or A–Z.
- **A terminal in any worktree.** Open a shell in any worktree or folder from the bottom tray, or drop a terminal or agent node on the canvas.
- **Commit & merge into develop.** Ship a feature branch from its worktree to `develop` in one reviewed step.
- **Clean up safely.** Removing a worktree is refused while it has uncommitted files or processes still running inside it, and you see which ignored files (`.env.local`, `dist/` …) would go with it. Shared branches such as `develop` and `main` are never deleted.

### The rest of the Git client

- **Commit graph** with branch and tag lanes, commit details and changed files as a path list or tree.
- **Files view** with a file tree, per-file history and a built-in terminal. Markdown files open with a **Preview | Code** switch.
- **AI review** in an agent's Review tab and in the IDE's Review tab. Claude reads the diffs you are looking at and suggests design patterns and refactorings (Strategy, Extract Function, a seam for tests…) that make the code easier to maintain and extend, each with why, how and a code sketch. **Ask agent** hands a suggestion to the agent in the chat panel; nothing is changed until you send it.
- **Stage, unstage or discard** any file or folder in the working tree. Discard always shows the exact `git restore` / `git clean` commands first and never deletes untracked secret files such as `.env.local`.
- **Branches, remotes and stashes** in one sidebar, with fetch, pull, push, stash and pop.
- **Review before run.** Every action opens a dialog with the exact `git` commands and any warnings. **Command history** in the bottom tray records what ran and what it printed.
- **Project groups.** Add every repository of a multi-repo product once, then fetch all of them in one click. Take a repository out of its project with **✕** on the Projects page or in the repository menu (hover a row), where each project also folds; nothing on disk is deleted, rescans leave it out, and the project menu adds it back.
- **Clone from URL.** Paste an HTTPS or SSH URL, or pick from the repositories of a signed-in account (`⇧⌘C`).
- **Gitflow guard.** In repositories that have a `develop` branch, `main`, `master`, `staging` and `prod` only take changes through pull requests, and merging `develop` into them is refused. Repositories without `develop` are left alone.

---

## Central agent management

- **Agents view** (`⌘1`), the home of the app. Every agent sits under Needs you, Working, Idle or Done with one plain state: Setting up, Working, Needs input, Needs review, Ready to merge, Merged, Stopped or Failed. The worktrees an agent creates in other sub projects, and its sub agents, are listed under it with their progress.
- **New agent** (`⌘T`, `⇧⌘T` for Codex). Describe the task, pick the repository and the base branch. Each agent works in its own worktree and branch, so several can run in one repository without touching your checkout.
- **Review before merge.** A checkpoint is saved after every turn. The Review tab shows what the agent changed against its base branch or in one turn; comment on lines, then Send back or Approve & merge. HTML files have a **Code | Web** switch that shows the page itself, and **Full size** opens it over the whole window with zoom.
- **Plan usage and context.** The bottom of the Agents sidebar shows how much of your Claude plan is used in the current 5 hours and this week, and when each resets. Every Claude session shows its model, thinking on or off and context used and left. The numbers come from Claude Code's status line feed: no login token is read, no API is called, and a status line of your own is kept.
- **Discard with Restore.** Discarding an agent removes its worktree and branch after showing the git commands; for 7 days Restore brings back the branch, the worktree and the uncommitted changes. **Clean** on an agent under Done removes its worktree and checkpoints and deletes it from the list for good.
- **Claude Code, Codex and plain terminals** as canvas nodes too (`⌥⌘T` for a shell).
- **Notch indicator (macOS).** Running and waiting agents appear around the MacBook notch. Click one to jump straight to it.
- **Chat panel.** Read an agent's conversation as clean messages, including tool calls such as `Bash · npm test`, and reply from a normal text box.
- **Sub-agent strip.** Follow the sub-agents a session spawns, with their steps and when they finish.
- **Resume after restart.** Stopped Claude Code and Codex sessions reopen from the canvas with their history.
- **Screenshots in one drag.** Your recent screenshots sit in the toolbar. Drag one into a terminal to hand it to the agent.

### Shared context between agents

Connect two nodes with a wire and each agent gets the `menorah-context` command in its terminal:

```sh
menorah-context list                       # nodes wired to this one
menorah-context summary --node "API" -n 15 # last messages of a linked agent
menorah-context transcript --node "API"    # its full conversation
menorah-context terminal --node "Build"    # what a linked terminal printed
```

GitMenorah also installs a matching skill, so agents learn to use the command on their own. The command only listens on `127.0.0.1` and requires a per-session token.

### Dark mode

Choose **System**, **Light** or **Dark** in **View → Appearance**, in **Settings… → Appearance**, or with the button in the Git toolbar. It applies to every window at once. Agent terminals are dark in both.

### Resource limits

Open **GitMenorah → Settings… → Terminal limits** (`⌘,`) and set:

- **Max CPU (cores):** processes started from your terminals are throttled once they exceed the limit.
- **Max RAM (GB):** when the limit is hit, the process using the most memory is stopped and you get a notification.

Your shell and the agent itself are never throttled or killed, only the processes they spawn. On Windows, usage is measured but not enforced yet.

### Remote access from your phone

Open **GitMenorah → Remote Access…** (or **Settings… → Remote access**; **File → Remote Access…** on Windows), click **Turn on** and scan the QR code with your phone's camera. Your agents open in the phone's web browser, with nothing to install:

- **Agent list** grouped by project, with each agent's status (running, waiting, stopped) and its last message.
- **Chat** shows the conversation as in the Chat panel. Reply from the message box.
- **Terminal** streams the live session, with a key bar (Esc, Tab, ⇧Tab, ^C, arrows, Enter) and a box to type commands.

On another computer, use **Copy link** and open the link in any browser. The device must be on the same Wi-Fi or office network as your Mac or PC (Tailscale addresses work too).

Typing into an agent's terminal means running commands on your machine, so access is kept tight:

- Remote access is off by default, and off again every time GitMenorah starts.
- The link carries a 128-bit secret key after the `#`, so it stays out of request URLs and server logs, and the page removes it from the address bar. **New link** replaces the key and disconnects every device that used the old one. Settings lists the devices connected.
- Only private network addresses are let in, and an address that gets the key wrong 8 times in a minute is locked out for a minute.
- The page reads and types into sessions that are already running. It can't start or resume agents.
- The connection is plain HTTP, not encrypted: someone watching the network could read it, key included. Use it on networks you trust, not public Wi-Fi.

---

## Canvas

- **Infinite, zoomable workspace** with a minimap. `⌘0` fits everything on screen.
- **Tabs per project.** The top bar reads like a breadcrumb: **project ▾ / tab 1 · tab 2**. Click the project to switch to another one or open a new folder. Each tab is its own canvas, and the **+** opens a tab on a folder, on a repository you already have, or on a fresh clone.
- **Select several nodes.** `⇧` + drag on the background, or `⇧` + click title bars. Drag one to move them all, or press `Delete` to close them after a single confirmation.
- **Notes** sit next to the agents they describe and can be shared with them through wires.
- **Images, Figma style.** Paste (`⌘V`) or drop an image onto the canvas, drag it around, resize it from any corner with its aspect ratio kept (`⇧` for free), and drop it onto a terminal to hand it to the agent.
- **Layouts persist.** Close the app and your canvas, wires and sessions are where you left them.
- **Multiple windows.** `⌘N` opens another window, for example Git on one screen and the canvas on another.

---

## Accounts

Open **GitMenorah → Accounts…** (or **Settings… → Accounts**) to sign in to GitHub, GitHub Enterprise, GitLab, Bitbucket Cloud or any other git host with a personal access token, as in Sourcetree. GitMenorah checks the token with the provider, then hands it to git's credential helper (macOS Keychain or Git Credential Manager). Fetch, pull, push and clone then work without password prompts. GitMenorah stores no copy of the token.

In the app, the account is used for every repository on its host, including SSH remotes such as `git@github.com:owner/repo.git`: that one command goes over HTTPS and the repository's own config is not changed. If the account has no access, the next account on that host is tried, then your SSH key. Remotes that already name a user (`https://user@host/…`) and hosts that are aliases in `~/.ssh/config` are left alone. In your own terminals, HTTPS remotes use the token and SSH remotes use your SSH key.

- **GitHub:** a classic token with `repo` and `read:org` (add `workflow` to push Actions files), or a fine-grained token with Contents read and write.
- **GitLab:** `read_api`, `read_repository`, `write_repository`.
- **Bitbucket Cloud:** an Atlassian API token with Bitbucket scopes `read:user`, `read:workspace`, `read:repository`, `write:repository`, plus your Atlassian email.

---

## Under the hood

- **One native process, written in Rust** (GitMenorah 2.0). A [Tauri](https://tauri.app) shell hosts the window, canvas and Git UI; the rest are crates in `tools/git-desktop/rust/crates/`:
  - `menorah-git`: the Git server behind the Git and Review pages, on `127.0.0.1` only.
  - `menorah-agentd`: runs every terminal (PTY on macOS, ConPTY on Windows), reads agent transcripts, receives the Claude Code hooks that drive agent states, enforces resource limits and serves `menorah-context`.
  - `menorah-hub`: the Inference Router proxy, on `127.0.0.1` with a per-install token. Usage statistics live in a local SQLite database; provider API keys live in the system keychain.
  - `menorah-remote`: remote access from your phone.
- The 1.x sources (Electron shell `tools/git-desktop/main.cjs`, Node Git server `tools/git-server.mjs`, Go sidecar `tools/git-desktop/agentd/`) are still in the repository.
- **Local first.** No GitMenorah cloud and no GitMenorah account. Everything runs on your machine against your own repositories and your own Claude Code / Codex installs. Requests only go to the endpoints you already use and to providers you add yourself.

---

## Get started

### Download

Grab the latest `.dmg` (macOS) or `.zip` (Windows) from the [Releases page](https://github.com/diepnghitinh/git-menorah/releases). You still need [Claude Code](https://docs.anthropic.com/en/docs/claude-code) and/or [Codex](https://github.com/openai/codex) installed to run agent nodes.

### Requirements (build from source)

- macOS (Apple Silicon or Intel). The Windows x64 build of 2.0 is written (ConPTY, Credential Manager) but has not been compiled or tested yet.
- A recent stable Rust toolchain (`cargo`)
- Node.js 20+ and npm (only to fetch the terminal and editor scripts the UI loads)
- [Claude Code](https://docs.anthropic.com/en/docs/claude-code) and/or [Codex](https://github.com/openai/codex) installed for agent nodes

### Run from source

```sh
cd tools/git-desktop
npm ci                                              # xterm + Monaco for the UI
cargo run --manifest-path rust/desktop/Cargo.toml   # builds and opens the app
```

Quit GitMenorah 1.x first: both versions use the same data folder. To try a build without touching your data, point it somewhere else with `MENORAH_USER_DATA=<folder>` and `GITMENORAH_CONF=<file>`.

The 1.x Electron app still starts with `npm start` (needs Go 1.22+ for `menorah-agentd`).

### Git page in a browser

The Git page also runs without the desktop app (no canvas, no agents):

```sh
node tools/git-server.mjs --open        # http://127.0.0.1:4990, --port=<n> to change
```

Repositories and project groups are saved in `~/.config/gitmenorah/git.json`, shared by the app and the browser page. Set `GITMENORAH_CONF=<file>` to use another file. Add `"linkNodeModules": true` there to give new worktrees symlinks to the main worktree's `node_modules`.

### Build installers

```sh
tools/build-rust.sh --platform=macosx     # GitMenorah.app, .zip and .dmg for this Mac's CPU
tools/build-rust.sh --platform=windows    # folder with GitMenorah.exe (run it on Windows; untested)
```

Output goes to `tools/git-desktop/dist/`. `tools/build-git.sh` still builds the 1.x Electron installers.

---

## Keyboard shortcuts

| Action | macOS | Windows |
|---|---|---|
| Agents | `⌘1` | `Ctrl+1` |
| Git | `⌘2` | `Ctrl+2` |
| Canvas | `⌘3` | `Ctrl+3` |
| New agent | `⌘T` | `Ctrl+T` |
| New Codex agent | `⇧⌘T` | `Ctrl+Shift+T` |
| Toggle sidebar | `⌘B` | `Ctrl+B` |
| Toggle chat | `⌘J` | `Ctrl+J` |
| New terminal | `⌥⌘T` | `Ctrl+Alt+T` |
| Fit canvas | `⌘0` | `Ctrl+0` |
| Select nodes on the canvas | `⇧` + drag / click | `Shift` + drag / click |
| Close selected nodes | `Delete` | `Delete` |
| New window | `⌘N` | `Ctrl+N` |
| Add repository | `⌘O` | `Ctrl+O` |
| Add project folder | `⇧⌘O` | `Ctrl+Shift+O` |
| Clone repository | `⇧⌘C` | `Ctrl+Alt+C` |
| Terminal tray (Git tab) | `` ⌃` `` | `` Ctrl+` `` |
| Settings | `⌘,` | `Ctrl+,` |

---

## What's new

See [changelogs.txt](tools/git-desktop/changelogs.txt).

---

## License

GitMenorah is open source under the [MIT License](LICENSE). Use it, change it and ship it, at work or in your own products.

---

Made by [InChurch.app](https://inchurch.app).
