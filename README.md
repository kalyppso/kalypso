<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/logo-dark.svg">
    <img src="docs/images/logo-light.svg" width="200" alt="KALYPSO logo: Kalypso drawn in fine wireframe lines, with coral in her hair">
  </picture>
</p>

<h1 align="center">KALYPSO</h1>

<p align="center"><b>Run AI agents safely, on your own machine.</b><br>
Each agent works in its own sandbox. KALYPSO checks every tool call against your rules,<br>keeps your real keys out of reach and caps what it spends.</p>

<p align="center">
  <a href="https://github.com/kalyppso/kalypso/actions/workflows/ci.yml"><img src="https://github.com/kalyppso/kalypso/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/kalyppso/kalypso/releases/latest"><img src="https://img.shields.io/github/v/release/kalyppso/kalypso?include_prereleases&style=flat&color=55565c&label=release" alt="Latest release"></a>
  <a href="https://github.com/kalyppso/kalypso/stargazers"><img src="https://img.shields.io/github/stars/kalyppso/kalypso?style=flat&label=stars&color=55565c" alt="GitHub stars"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-55565c?style=flat" alt="MIT License"></a><br>
  <a href="https://kalyppso.github.io/website/">Website</a> ·
  <a href="https://kalyppso.github.io/website/#live">Live demo</a> ·
  <a href="https://kalyppso.github.io/website/docs/">Docs</a> ·
  <a href="https://github.com/kalyppso/kalypso/releases">Download</a> ·
  <a href="https://github.com/kalyppso/kalypso/issues/41">Roadmap</a> ·
  <a href="https://kalyppso.github.io/website/security.html">Security</a>
</p>

<picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/images/overview-light.png">
  <img src="docs/images/overview-dark.png" alt="KALYPSO Today: what needs you, your agents and sandboxes, and spend at a glance">
</picture>

## Demo

A walk through the latest version, on sample data. Or [click around the real app in your browser](https://kalyppso.github.io/website/#live), no install needed.

<img src="docs/media/demo.gif" alt="A walk through KALYPSO: Today, Ask, the crew, the Board, Rules, Vault, Spend, Links, Servers and the Inbox">

## What it does

Every call an agent makes goes through four layers before it reaches a model or a tool.

| Layer | What it does |
|---|---|
| **Sandbox** | One Docker or Podman container per agent: read-only root, every Linux capability dropped, `no-new-privileges`, an unprivileged user, limits on processes and memory, and its own network (none, the workspace's, or the internet through an egress proxy that checks each host). |
| **Rules** | Policies in plain words, such as "never force-push to main", checked before every tool call. Each one blocks, asks you, or warns. A call that asks waits in the Inbox, and can be answered from Slack or Discord. |
| **Vault** | Secrets are encrypted per workspace, the master key in your OS keychain. Agents get a stand-in key; the real one is added outside the sandbox. When an agent needs a secret and you approve, only that one command gets it. |
| **Gateway** | Every model call is metered per agent and per model and stops at your budget. Prompt caching, effort per agent, tool output cleanup and loop guards keep it cheap. Works with Claude, any OpenAI-compatible API and local models. |

And around them:

- **kalypso.** Tell it what you need in plain words; it plans the work, starts the right agents and reports back.
- **Crew.** Agents on the Claude Agent SDK, Claude Code itself, or any OpenAI-compatible model, supervised and restarted if they crash.
- **Workspaces.** Separate networks, keys, budgets and rules for personal, work or a client. Nothing crosses between them.
- **Links.** Which agent may message which, one way or both. Build your own workflow from them (see below).
- **Board.** Work as tasks, with time, cost and the pull request each one opened.
- **Servers.** Your machines, with SSH keys kept in the vault, pinned host keys and health checks. Running agents on them is next.
- **Toolkit.** MCP servers and skills for any agent, checked by the same rules.
- **Inbox.** Everything that needs you in one place, also sent to Slack, Discord, Teams or ntfy.
- **Tools.** Split terminals into sandboxes, a browser and a phone preview, and a Git view that tells agent commits from yours.

## Example: your own workflow

Links decide who may message whom. Here kalypso hands a bug to a coder, the coder and a reviewer go back and forth, and only the coder can ask the releaser to ship. Each agent keeps its own rules.

```
kalypso ──kx agent send──▶ coder ◀──two-way link──▶ reviewer
                             │
                             └──one-way link──▶ releaser
```

| Agent | Its rule |
|---|---|
| coder | Ask before unknown hosts |
| reviewer | No pushes (read-only) |
| releaser | Ask me before a deploy |

What happens, as the agents run it:

```bash
# kalypso
kx agent send coder "Fix the flaky login test"
# coder, when the fix is on its branch: waits up to 10 minutes for the answer
kx link send reviewer "Review fix/flaky-login" --wait 600
# reviewer answers: "Two notes: retry the clock mock, drop the sleep."
# coder, after fixing both
kx link send releaser "Ship fix/flaky-login"
# releaser runs the deploy; its rule holds it in your Inbox until you approve
./deploy.sh production
# the reviewer can't skip the coder: it has no link to the releaser
kx link send releaser "Ship it"      # refused: no link
```

Set it up on the Agents and Links pages, or ask kalypso to do it. Every message goes through KALYPSO, so it is in the audit log like any other call.

## Playbooks: your own way of working

A playbook is a Markdown file that KALYPSO runs the same way every time: roles (which agent does what), phases in order, and a gate each phase must pass. Six are built in (`feature`, `bugfix`, `refactor`, `pr-review`, `research`, `debug`). Write your own in a repository as `.kalypso/playbooks/NAME.md`, or paste one into chat and ask kalypso to save it.

```markdown
---
name: hotfix
description: Reproduce, fix, prove
roles:
  coder: { agent: coder }
phases:
  - id: reproduce
    role: coder
    instructions: Reproduce the bug as repro.sh, a script that fails while the bug is there.
  - id: fix
    role: coder
    instructions: Fix it with the smallest change.
    gate: { run: "sh repro.sh" }      # must exit 0; also { decide: "..." } or { approval: human }
    max_attempts: 3
  - id: ship
    role: coder
    action: open_pr
---
Rules every agent in the run gets.
```

Run one from the Playbooks page, with `kx playbook run NAME "request"`, or by asking kalypso. A playbook makes the agents its roles name if they don't exist. The full format is in the [playbooks guide](https://kalyppso.github.io/website/docs/guides/playbooks).

**Debugger mode.** Ask kalypso to "apply the debugger preset": one agent in a debug sandbox with tracing, eBPF, packet capture, debuggers and compilers. You are always asked first, with the capabilities named. Then run the `debug` playbook: reproduce, investigate, root cause, fix, prove.

## Start without paying for a model

Some providers have free tiers that work as they are. Groq, OpenRouter and Google AI Studio are built in (pick one and paste a key); Cloudflare Workers AI and OVH AI Endpoints connect as "Other (OpenAI-compatible)"; Ollama runs models on your machine. Limits change often: see [the guide](https://kalyppso.github.io/website/docs/guides/free-model-providers/) and [Awesome Free AI APIs](https://github.com/RitOnchain/awesome-free-ai-apis) by @RitOnchain for current ones.

## Screenshots

<table>
  <tr>
    <td width="50%"><img src="docs/images/agent.png" alt="An agent's page: its model, sandbox, rules, skills, MCP servers and secrets"></td>
    <td width="50%"><img src="docs/images/policies.png" alt="Rules: block, ask me and warn rules in plain words"></td>
  </tr>
  <tr>
    <td><b>Crew.</b> What each one runs, where, and what it may touch.</td>
    <td><b>Rules.</b> Block it, ask you first, or just flag it.</td>
  </tr>
  <tr>
    <td><img src="docs/images/secrets.png" alt="Vault: encrypted values with their scope and the agents that use them"></td>
    <td><img src="docs/images/budget.png" alt="Spend: spend this month, per agent, budget rules and cache savings"></td>
  </tr>
  <tr>
    <td><b>Vault.</b> Encrypted, scoped, never shown to an agent.</td>
    <td><b>Spend.</b> Per agent and model, with caps and what caching saved.</td>
  </tr>
  <tr>
    <td><img src="docs/images/links.png" alt="Links between agents, one way or both, with their status"></td>
    <td><img src="docs/images/servers.png" alt="Servers: address, status and latency, operating system and container engine"></td>
  </tr>
  <tr>
    <td><b>Links.</b> Who may message whom.</td>
    <td><b>Servers.</b> Reachable, how fast, and what runs there.</td>
  </tr>
  <tr>
    <td><img src="docs/images/inbox.png" alt="Inbox: approvals, failures and budget alerts, and the channels they also go to"></td>
    <td><img src="docs/images/tracker.png" alt="Board with queued, running, in review, done and failed tasks"></td>
  </tr>
  <tr>
    <td><b>Inbox.</b> What needs you, also on Slack or Discord.</td>
    <td><b>Board.</b> Who is doing what, at what cost.</td>
  </tr>
</table>

The screenshots show the browser preview on sample data, in the default Stone style. The desktop app starts empty and shows only your own agents, sandboxes and secrets.

## Status

Beta. The latest release is on the [Releases](https://github.com/kalyppso/kalypso/releases) page. Working today: workspaces, the vault and secret gateway, sandboxes on Docker or Podman, the crew on three runtimes, rules with approvals, the model gateway with budgets, the Board, Links, the Inbox, the server inventory and server mode. On `main` for the next release: unprivileged sandboxes, cache keep-alive while agents wait, and approvals from Slack and Discord. Next: running agents on your servers and stronger sandbox isolation ([#209](https://github.com/kalyppso/kalypso/issues/209)). Everything is in the [Roadmap](https://github.com/kalyppso/kalypso/issues/41).

## Download

Installers for Windows (`.exe`, `.msi`), macOS (`.dmg`) and Linux (`.deb`, `.rpm`, `.AppImage`) are on the [Releases](https://github.com/kalyppso/kalypso/releases) page and at [kalyppso.github.io/website](https://kalyppso.github.io/website/). You need Docker or Podman for the sandboxes. Builds aren't code-signed yet, so Windows SmartScreen and macOS Gatekeeper ask you to confirm the first launch.

## Run it on a server

`kalypso-server` is the same core and UI without a window, for your browser. `compose.yml` runs it next to a Docker engine of its own, so agents never touch the host's containers. KALYPSO runs as a non-root user, and the engine only sees a folder of sockets.

```bash
docker compose up -d --build
docker compose logs kalypso | grep login    # open the sign-in link it prints
```

It listens on `127.0.0.1:8420`. Sign in with the token from the link; the session is a cookie scripts can't read. Put it behind HTTPS before you open it to a network. More in the [server mode guide](https://kalyppso.github.io/website/docs/guides/server-mode/).

## In a terminal

`kalypso-tui` is KALYPSO in a terminal: the same core, with no window, so it works over SSH too. Chat with kalypso, answer its questions and approvals, and watch the crew, the Board, playbooks, proofs, models, sandboxes and spend.
Install it on Linux or macOS (Windows: inside WSL):

```bash
curl -fsSL https://raw.githubusercontent.com/kalyppso/kalypso/main/install.sh | sh
```

On Fedora, RHEL or openSUSE, each release also has a `kalypso-tui-*.rpm`: `sudo dnf install ./kalypso-tui-*.rpm`. From the source:


```bash
cd src-tauri
cargo tui        # or: cargo run --release --features tui --bin kalypso-tui
```

- Pages sit in a sidebar: `1` to `9`, `H`/`L`, or a click. The foot of the sidebar shows the model, today's spend and tokens, and the month against your budget.
- Vim keys: `i` to write to kalypso, `esc` back, `j`/`k`, `gg`/`G`.
- `:` (or `/` in Chat) runs a command, with a menu that filters as you type (`ctrl-j`/`ctrl-k` to move, `enter` to run). `:theme`, `:model`, `:ns` and `:run` open a picker.
- `ctrl-t` opens a terminal box in the same window: type commands straight in.
- When an agent asks you something (`kx-ask`), it shows as a form: pick an answer for each question, or write your own.
- Proofs: what agents showed works. Task checks, and commands an agent asked KALYPSO to run as proof (`kx-proof`), with the exit code and output KALYPSO saw.
- `,` opens settings. Leaving (`ctrl-c`, `ctrl-d`, `:q`) asks first.
- Plugins: any executable in `~/.local/share/kalypso-tui/plugins/` becomes a `:` command.

It keeps its data in `~/.local/share/kalypso-tui` (`KALYPSO_DATA_DIR` to change it), so it doesn't share a database with the desktop app. `ANTHROPIC_API_KEY` connects Anthropic on first start, or connect any provider on the Models page.

## Run it from source

You need Node 20+, Rust stable and the [Tauri prerequisites](https://tauri.app/start/prerequisites/) for your OS. For sandboxes you also need Docker, or Podman with its API socket (`systemctl --user enable --now podman.socket`).

```bash
npm install
npm run tauri dev     # desktop app, backed by the Rust core
npm run dev           # UI only in a browser, on sample data
```

On WSL, if the window is blank, start it with `WEBKIT_DISABLE_DMABUF_RENDERER=1`.

## Develop

```bash
cd src-tauri
cargo test                          # unit and IPC tests
KALYPSO_TEST_RUNTIME=1 cargo test   # also real container tests (needs Docker or Podman)
cargo clippy --all-targets -- -D warnings
npm run check:contrast              # WCAG contrast of the built-in themes
```

TypeScript types for the IPC layer are generated from the Rust structs into `src/bindings/` when the tests run. CI fails if they drift. The design is in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Contributing

Commits and pull request titles follow [Conventional Commits](https://www.conventionalcommits.org): `type(scope): subject`.

```
feat(tracker): import tickets from Jira
fix(sandbox): detect Podman on Windows
docs(readme): add screenshots
```

Types: `feat`, `fix`, `docs`, `style`, `refactor`, `perf`, `test`, `build`, `ci`, `chore`, `revert`. Pull requests are squash-merged, so the PR title becomes the commit on `main`, and CI checks it. Found a security problem? Please [report it privately](https://github.com/kalyppso/kalypso/security/advisories/new).

### Contributors

Thanks to everyone who has helped build KALYPSO.

<a href="https://github.com/kalyppso/kalypso/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=kalyppso/kalypso" alt="Avatars of KALYPSO's contributors">
</a>

## Layout

```
src/            React UI (views, components, store, generated bindings)
src-tauri/src/  Rust core: store, ns, vault, sandbox, agent, policy, gateway, budget, inbox, servers, ssh, events, ipc, server
src-tauri/src/bin/kalypso-tui/  The terminal app (ratatui)
runner/         The agent runner image (Claude Agent SDK, Claude Code, OpenAI-compatible) and its kx tools
docs/           Architecture and images
Dockerfile, compose.yml   kalypso-server in a container
```

## License

KALYPSO is open source under the [MIT License](LICENSE).
