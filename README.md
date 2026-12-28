English | [한국어](https://github.com/DarkPyonix/darkpyonix-ember/blob/develop/docs/locales/README_ko.md)

# darkpyonix-ember

**One AI, many computers.** Ember is a development environment and remote IDE for coding agents.
Claude Code, Codex, Antigravity and OMP run on one main server that keeps every conversation.
Their tools act on whichever of your computers the work needs. A conversation can move to another
computer halfway through.

Ember is the client and the agent environment. DarkPyonix, underneath, is the Python kernel and
notebook runtime ([darkpyonix-core](https://github.com/DarkPyonix/darkpyonix)).

**User guide** (English and Korean): <https://darkpyonix.dev/darkpyonix-ember/>

---

## 🎯 Why

Three problems come up every day in agentic development.

- **A conversation is stuck on the computer that started it.** A CLI agent writes its transcript
  to local disk. Moving the work to another computer means leaving the conversation behind. Ember
  keeps every conversation on one main server, such as a Mac mini or a Raspberry Pi, so a
  conversation no longer belongs to one computer.
- **Agents from different vendors cannot talk.** Claude and Codex coordinate only through a shared
  file. Two Claude sessions on different computers or accounts cannot talk at all. Ember gives
  sessions a direct channel, across vendors, computers and accounts.
- **A remote computer's view of the network is hard to borrow.** Ember opens a browser whose
  traffic leaves from the chosen computer, with that computer's IP. Cookies and logins stay on the
  main server, so you keep one browser identity across many vantage points.

---

## 🧭 How it works

1. The main screen lists your **projects**. Each project shows its **sessions** with a status:
   running, waiting for approval, finished or failed. Your **computers** are listed below, with
   whether each is online. The menu switches between **홈** (general chat, usage, harnesses), **프로젝트** (this screen), **세션**, **채널** (per-project rooms with agents and people; the server has no channel data yet, `INTENT.md` D22 and D26), **루틴**, **버전 관리**, **에이전트** and **파일**.
2. You open a conversation to steer an agent. The agent runs on the main server, and its tools act
   on the session's current computer. You send messages, answer approvals, interrupt a turn, or
   move the session to another computer.
3. To read code, **Open IDE** opens VS Code or JetBrains Gateway on that project and computer.
4. You close the client, and the sessions keep running on the main server. A client opened later,
   on the same computer or another one, finds the conversation where you left it.

The client follows JetBrains Gateway: a light front door, with heavier windows opened on demand.
The reason is that agentic work is mostly watching and steering agents, not typing into an editor.

---

## 🏗 Architecture

Ember is three programs.

| Program | Runs on | Holds |
| ------- | ------- | ----- |
| `ember-server` | The main server | Every agent process, transcript, account, A2A queue, schedule and browser profile |
| `ember-node` | Every other computer | Project files, and the processes that tools start: builds, tests, servers, terminals |
| `ember-app` | Wherever you sit | A cache of what the main server last sent, so it starts instantly |

The client talks to `ember-server` over HTTP. `ember-server` reaches each computer over HTTP or
over a peer-to-peer transport built on [letify-link](https://crates.io/crates/letify-link) (Noise
sessions over TCP, with hole punching and the main server as relay). The darkpyonix.dev hub is not open yet; once it is,
a computer joins your GitHub account with a one-time code, so you do not type addresses or open ports.

---

## 🚦 Status

Ember has [early releases](https://github.com/DarkPyonix/darkpyonix-ember/releases/latest); the
[install guide](https://darkpyonix.dev/darkpyonix-ember/en/install.html) shows how to install and
update them. The table follows the
[guide's overview](https://darkpyonix.dev/darkpyonix-ember/en/index.html).

| Area | Status | Notes |
| ---- | ------ | ----- |
| Sessions, transcripts, push, search, export | implemented | Forking a session is not built for any agent yet. |
| Claude Code and Codex | implemented | Driven through each CLI's own headless protocol. |
| Antigravity | partial | Gated by Ember's approval hook on agy 1.2.16. Shell writes fail under `--sandbox` ([#65](https://github.com/DarkPyonix/darkpyonix-ember/issues/65)). |
| OMP and other ACP agents | partial | Tested against a fake ACP agent; a real OMP run is pending ([#53](https://github.com/DarkPyonix/darkpyonix-ember/issues/53)). |
| Computers and switching | partial | Verified with a second node on the same Mac, not yet between two separate computers ([#6](https://github.com/DarkPyonix/darkpyonix-ember/issues/6)). |
| Project mount | partial | Written; not yet run on a real Mac mini or Raspberry Pi ([#6](https://github.com/DarkPyonix/darkpyonix-ember/issues/6)). |
| Peer-to-peer transport | partial | Tested on an in-memory network; the real-network measurement is pending ([#10](https://github.com/DarkPyonix/darkpyonix-ember/issues/10)). |
| darkpyonix.dev hub | not open yet | Ember's side is written and tested against a fake hub. The hub itself is not deployed, so linking to it fails. |
| Native client | partial | Runs against `ember-server` over HTTP. Checked on macOS; Windows, Linux and Android need more checks, and there is no iOS client ([#9](https://github.com/DarkPyonix/darkpyonix-ember/issues/9)). |
| Open IDE | partial | VS Code and JetBrains Gateway open from a conversation. Ember's own editor is planned ([#32](https://github.com/DarkPyonix/darkpyonix-ember/issues/32)). |
| Persistent terminals | partial | [#26](https://github.com/DarkPyonix/darkpyonix-ember/issues/26) |
| Remote browser | partial | [#12](https://github.com/DarkPyonix/darkpyonix-ember/issues/12) |
| Gmail, Slack and Discord | partial | Tested against stand-in servers, not yet with real accounts ([guide](https://darkpyonix.dev/darkpyonix-ember/en/integrations.html)). |
| Releases and installers | partial | Server and node for macOS and Linux; the app for macOS, Windows, Linux and Android. No official signature on macOS and Windows. |

---

## 🚀 Build and run from source

Each crate under `ember-units/` and `drivers/` is its own cargo project with its own `Cargo.lock`, so you build inside
the crate's folder. Work lands on `develop`.

```bash
git clone https://github.com/DarkPyonix/darkpyonix-ember
cd darkpyonix-ember
git checkout develop

# main server
cd ember-units/ember-server
cargo build --release --locked
./target/release/ember-server

# client, in another terminal
cd ember-units/ember-client
EMBER_SERVER_URL=http://127.0.0.1:8740 cargo run --release --locked
```

The HTTP listener has no login, so keep it on loopback (the default) or a network you trust.
[Install](https://darkpyonix.dev/darkpyonix-ember/en/install.html) covers `ember-node`, the
settings and what each program stores.

---

## ⚖️ Non-negotiables

| ID | Rule | Why |
| -- | ---- | --- |
| **E1** | The launcher and conversation screens never contain a webview. | The client is built natively on `compose-rust`, with only the IDE screens on `dioxus-compose`; the IDE window is the one place a webview may exist. |
| **E2** | A wrapped agent keeps its native behaviour. Ember adds around it and never patches it. | Your agent settings, models and session IDs keep working as they do natively. |
| **E3** | Conversations, agent processes and account credentials live on the main server. | A computer is where tools run, so a conversation is never tied to one computer. |
| **E4** | VS Code is wrapped, never modified, and its Extension Host is never reimplemented. | Extensions then behave exactly as they do in VS Code. |
| **E5** | Inside the IDE window, a webview is scoped to the smallest region that needs it. | This applies once Ember's own editor lands; until then the IDE window as a whole is the exception. |
| **E6** | A Compose-native editor core never diverges from VS Code's behaviour. | Where the two disagree, VS Code is correct by definition. |

---

## 📦 Components

| Component | What it is |
| --------- | ---------- |
| **ember** | This repository: `ember-server`, `ember-node`, the client, and the IDE window. The IDE window opens VS Code Web (OSE) through the server's relay. |
| **vscode-darkpyonix** | VS Code extension that renders DarkPyonix notebooks and carries Ember's persistent terminals. Tested against a fake manager, not yet the real one. Installed by default in Ember's VS Code runtime. |
| **vscode-darkpyonix-theme** | VS Code theme in the DarkPyonix (phoenix) design language. In progress. |
| **intellij-darkpyonix** | IntelliJ and PyCharm plugin with the same notebook features. In progress, built and tested in CI. |

---

## 🔗 Related repositories

- **[dioxus-compose](https://github.com/DarkPyonix/dioxus-compose)**: the native GUI stack the
  client is built on. Its rules apply unchanged to Ember's client.
- **[darkpyonix-core](https://github.com/DarkPyonix/darkpyonix)**: the DarkPyonix kernel, manager
  and hub, with their API contracts. Ember links to these rather than redefining them.

---

## 🗂 Project layout

```
darkpyonix-ember/
├─ ember-units/          the units (INTENT D58); a unit never references another unit.
│  │                     A unit folder is its crate root
│  ├─ ember-client/      the interface, one crate (ember-client). Modules under src/:
│  │                     core (connection, sync and state below the UI), app (the agent
│  │                     console on compose-rust, and the editor host), editor (the Ember
│  │                     editor's core session layer), editor_conn (Rust client for a
│  │                     Code-OSS server), gateway (loopback gateway to the server's OSE
│  │                     relay), bridge (IDE window messages), ide_webview (the standalone
│  │                     IDE window host, feature ide-webview). Binaries: ember-app (the
│  │                     GUI endpoint) and ember-ide-webview
│  ├─ ember-server/      ember-server: runs every agent CLI, stores sessions, pushes
│  │                     updates. vectors/ holds recorded transcript and bridge test vectors
│  └─ ember-node/        ember-node: carries out work on each computer
├─ drivers/              drivers each unit takes (INTENT D58). A driver folder is its crate root
│  ├─ ember-network/     one crate (ember-network). Modules under src/: transport
│  │                     (letify-link and an in-memory fake), hub (darkpyonix.dev hub
│  │                     client, feature hub), transfer (device-to-device files, feature
│  │                     transfer)
│  └─ ember-platform/    one crate (ember-platform): the OS abstraction. PTY and its
│                        keeper, exec, env description, fs kind, file hashes, ports
├─ .github/scripts/ose/  the OSE build pipeline: DarkPyonix's build of Code-OSS, the default IDE-window runtime
├─ docs/
│  └─ guide/             the user guide, served at darkpyonix.dev/darkpyonix-ember
├─ extensions/           vscode-darkpyonix, vscode-darkpyonix-theme, intellij-darkpyonix
└─ LICENSE
```

---

## 📄 License

[Apache License 2.0](https://github.com/DarkPyonix/darkpyonix-ember/blob/develop/LICENSE).
