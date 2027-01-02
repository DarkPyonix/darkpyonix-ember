# INTENT.md: DarkPyonix Ember

> **Revised 2026-10-03.** The 2026-09-22 version of this document framed Ember as "a native
> launcher plus wrapped VS Code Web windows." The user's 2026-10-03 brief moved the centre of the
> product to **agent conversations that live on one main server and move between computers**.
> VS Code is still here, but as the optional coding window you open *from* a conversation, not as
> the thing the product is organised around. The earlier VS Code analysis is kept; see
> `IMPLEMENTATION.md` and `BACKGROUND.md`.
>
> **Marking convention.** Every decision below is tagged with where it came from:
> - **[user]**: stated by the user; quoted where the wording matters.
> - **[provisional]**: a team proposal the user has not confirmed. Treat it as a working
>   assumption that may be overturned, not as settled.
> - **[leader 승인 <date>]**: a proposal the darkpyonix leader approved after it was compared with
>   the code and its tests. The user can still overturn it.

## Motivation

Three frictions, each from the user's own day-to-day work, define what Ember is for.

**1. Conversations are stuck on the machine that started them.** A coding CLI such as Claude Code
writes its transcript to the local disk of whatever computer it ran on. Moving a piece of work from
one computer to another means moving files around by hand, and in practice the conversation is
abandoned and restarted. [user] Ember keeps **every conversation on one main server** (a personal
Raspberry Pi or Mac mini), so that a conversation is no longer a property of a computer.

**2. Agents from different vendors cannot talk to each other.** Two Claude sessions can coordinate,
but only on the same machine and the same account; across machines that means pasting through the
Claude web app, and across accounts it is impossible. Claude and Codex cannot talk directly at all;
today the workaround is a shared file both agents poll. [user] Ember gives agents **a direct
channel to each other (A2A)** across models, machines and accounts.

**3. A remote machine's view of the network is hard to borrow.** When developing on a remote
server, you sometimes need to open a web page *as that server sees it*. Today that means SSH
port forwarding used like a VPN. [user] Ember opens **a browser session that egresses from the
chosen computer**, with its IP, while the browser's own data (cookies, logins, history) stays on
the main server, so moving between computers feels like using one computer.

There is a fourth, older motivation that the main-server model also addresses: running many CLI
agents locally makes a laptop slow. Moving the agent runtimes and transcripts to the main server
leaves the local machine with only a thin execution daemon (**ember node**) plus whatever the tools themselves
(builds, tests) cost. [provisional: the split between memory pressure and build CPU has not been
measured.]

The concept, in the user's words: **"한 인공지능이 작업 컴퓨터를 이동해가면서 작업하는 형태"**:
one AI that moves between work computers as it works.

## The shape of the product

- **A project is a company; computers are its branch offices.** [user] A project has computers
  assigned to it, and work for that project can happen at any of them. This is what separates
  Ember from agent multiplexers that treat a project as a folder on one machine.
- **Conversation first, code second.** [user] The main screen lists projects; each project shows
  its running conversation sessions and whether each has finished; the computer list sits at the
  bottom. Opening a conversation is the primary action. A coding window is opened only when needed,
  from an **"Open IDE"** button at the top right of the conversation view.
- **Ember launches other IDEs too.** [user] "Open IDE" can launch Ember's own IDE window, VS Code,
  or JetBrains Gateway.
- **The overall UX follows JetBrains Gateway**: a light front door, heavier per-project sessions
  opened on demand. [user]

## Components

The `darkpyonix-ember` repository covers these deliverables. [user]

| Component | What it is |
| --------- | ---------- |
| **ember** | The multiplatform client: everything described in this document. Its IDE window reaches files mainly through VS Code's own `serve-web`. Phones and tablets are computers agents work on, like desktops, with Mobile-use in place of Computer-use; the agent CLI processes run on ember-server (2026-11-27, see "Agents work on phones too"). Hosted for outside access through a dedicated manager. |
| **vscode-darkpyonix** | VS Code extension rendering DarkPyonix notebook files (`.py`, `.pynb`). Installed by default. |
| **vscode-darkpyonix-theme** | VS Code theme extension in the DarkPyonix Ember (phoenix) design language. Installed by default. |
| **intellij-darkpyonix** | IntelliJ / PyCharm plugin rendering DarkPyonix notebook files (`.py`, `.pynb`). Installed by default. |

The kernel, manager and hub APIs belong to `darkpyonix-core` and are linked from there, not
redefined here: `darkpyonix-core/docs/ARCHITECTURE.md`, `docs/api/manager.openapi.yaml`,
`docs/api/hub.openapi.yaml`, `docs/PROTOCOL.md`, `docs/FORMAT.md`. Ember's own documents define
the main server's **conversation, account, computer, shell-wrapping and A2A** APIs. [provisional
boundary, agreed with the darkpyonix leader]

## Non-negotiables

| ID | Constraint | Source |
| -- | ---------- | ------ |
| **E1** | The client's launcher and conversation screens never contain a webview, under any circumstance. They are built on `compose-rust` directly; only the IDE screens use `dioxus-compose` (D9). The IDE window is the one place a webview may exist. | [user, 2026-10-03; toolkit split: user, 2026-10-26] |
| **E2** | A wrapped agent CLI (Claude Code, Codex, Antigravity, OMP (oh-my-pi), …) keeps its native behaviour. Ember adds around it (A2A, computer switching, browser) and never patches or reimplements the agent itself. | [user]: "본연의 동작을 보존해주면서 에이전트간 소통 기능만 추가" |
| **E3** | All conversations, all agent processes and all account credentials live on the main server. A computer is a place where tools run; it is never the system of record for a conversation. | [user] |
| **E4** | VS Code is wrapped, never modified: Ember does not patch VS Code's source and never reimplements the Extension Host. Which extension marketplace applies follows the chosen VS Code runtime (Open VSX for OSE, the Microsoft Marketplace for the official build). | [leader 승인 2026-12-28, narrowed from the 09-22 "official marketplace required"; see D10] |
| **E5** | Inside the IDE window, a webview is scoped to the smallest region that needs it once the editor-core work of `IMPLEMENTATION.md` lands. Until then the IDE window as a whole is the acknowledged exception. | [kept from 09-22] |
| **E6** | A Compose-native editor core, if ever built, must not diverge from VS Code's behaviour; VS Code is correct by definition where the two disagree. | [kept from 09-22] |

## Decisions

### D1: A conversation session is the top-level object; its computer is a changeable attribute

**Decision.** A conversation session belongs to a project, not to a computer. Which computer it is
currently executing on is an attribute of the session that can change during the session's life.
The 09-22 model (one project, one assigned server) is the special case of a session that never
changes computer.

**Source.** That a session is not bound to a computer and must be able to move between computers
is [user]. Making the session top-level and "current computer" an attribute is [leader 승인 2026-12-28]; it
was chosen because it survives every open answer to Q1–Q3 without restructuring.

**Rejected alternative.** Binding each session permanently to one computer. Simpler (no stale
observations to manage), but it contradicts the core concept.

### D2: Conversation first; the IDE is something a conversation opens

**Decision.** [user] The main screen is projects → conversations (with completion status) →
computers. The IDE is launched from the conversation view's "Open IDE" button and can be Ember's
own IDE window, VS Code, or JetBrains Gateway.

**Why.** An agentic workflow spends most of its time watching and steering agents, not editing.
Putting the editor at the centre, as the 09-22 design did, made the heavy surface the default one.

### D3: One main server owns conversations, shells and accounts

**Decision.** [user] A single main server (a personal Raspberry Pi or Mac mini) runs every agent
CLI, stores every transcript, and manages every account. Computers connect to it; it does not
connect to a computer for a conversation's history.

**Implementation language.** [user, 2026-10-03] ember server is written in Rust ("ember server는
rust로 하면 된단다"). The Python transcript parsers in `ember/proxy/dpx/agents/` stay where they are; the
Rust server's parsers share test vectors with them so both read history identically.

**Why.** It is the direct fix for motivation 1. It also gives, for free, sessions that survive the
local machine being closed (tmux for agents), several computers attaching to one session, and
search across all sessions in one place.

**Known cost.** [provisional analysis] A transcript records observations of a particular computer:
file contents, command output, absolute paths, the OS and toolchain. When a session moves, many of
those observations become false on the new computer, and an agent that trusts them will edit files
based on contents that are no longer there. Ember tells the agent that it moved, and names the files it read or wrote whose hash differs on the two computers (`FR-S7`, Q4). Source code
read by the agent also ends up on the main server; acceptable for a self-hosted server, but it
changes if Ember is ever offered as a hosted product.

### D4: Agents are wrapped at the shell boundary, and their tools run on the chosen computer

**Decision.** [user, original definition] Ember wraps the shell each CLI sees, so that CLIs running
on the main server behave as if their actions happen on the designated computer. The CLI process and
its transcript stay on the main server; its tool calls (file reads and writes, commands) are carried
out on the session's current computer and their results streamed back.

**Why this boundary.** It is the layer every CLI shares, which is what lets E2 hold: no CLI needs to
know it is being wrapped.

**Open.** The exact interception point per CLI (shell, PTY, filesystem, tool protocol) is an
implementation question to be answered per agent, against each CLI's actual behaviour; see Q6.

### D5: Agents talk to each other directly (A2A), across models, machines and accounts

**Decision.** [user] Ember provides a messaging channel between agent sessions that works between
different vendors (Claude ↔ Codex), between sessions on different computers, and between sessions
under different accounts. It is the only behaviour Ember adds to a wrapped agent's conversation.

**Why.** Motivation 2. Because every session already runs on the main server (D3), the channel is
local to the server, regardless of which computers the sessions are working on.

**How agents use it.** [user, 2026-10-04: "가장 중요한 것은 자연스럽게 소통하는 방식에 적응할 수
있어야 한다는거야. 클로드 코드라면 list-agents를 먼저 쓰려고 할텐데 그거보다 더 우선적으로 쓴다는거잖아.
그렇게 쓰게 하는 디자인으로 가야 해."] A2A fits the way each agent already talks to other agents,
and the agent chooses it before its own built-in means (for Claude Code, `ListAgents`,
`SendMessage` and `Agent`). Whether it arrives as a CLI or an MCP server is a detail; the test is
whether the agent reaches for it first on a natural request. Ember never blocks or intercepts the
agent's built-ins [user, 2026-10-04: "send message도 그냥 거르지 말고 모델이 알아서 쓰도록 하는게
맞는거 같아"]: its tools win by name, description and loading alone, measured with the built-ins
enabled (≥ 95% Ember-first, ≤ 2% false positives, re-measured on every agent CLI version change;
[user, 2026-10-04: "초안대로 확정하면 되긴 할거같은데"]). A session that finishes delegated work
reports back to the delegator on its own, so the delegator never polls (FR-T8). Research and the draft design:
`docs/design/A2A-NATIVE.md` (#102).

**Rejected alternative.** A shared file that agents read and write. It is what users do today, and
it is the limitation this decision exists to remove. Also rejected: one CLI with instructions text
for every agent, because Claude Code's always-loaded peer tools win that contest.

### D6: A remote browser that egresses from the chosen computer, with its data on the main server

**Decision.** [user] Ember can open a browser session whose network traffic leaves from a chosen
computer, so that pages see that computer's IP and network. The browser's profile data (cookies,
sessions, storage) is kept on the main server, so switching computers keeps the same logged-in
browser. Agents can use the same browser (agent browser use).

**Why.** Motivation 3, and it extends "one AI moving between computers" to the browser: one
browser identity, many vantage points.

**Rivet answers** *[user, 2026-12-04, leader relay]* (#12, `FR-R6`, design PR #980 Q-R15 to
Q-R20). The owner, on Q-R15: "메인 서버에 두기 유지". D6 stands: browser data, logins included,
lives on the main server. Ember syncs the Rivet profile to and from the main server and asks
Rivet for a server-backed profile mode (`docs/design/RIVET-ASKS.md` (a)). Rejected: the design's
recommendation (a), "logins belong to the browser and the OS, Ember keeps only settings", because
it would end one browser identity across computers.

- Q-R16 and Q-R18: where Rivet is missing, a person's link opens in the system browser; an agent
  gets no browser there, and the reason is shown. Rejected: no browser for people too (it takes
  a working menu away on macOS and Linux), and a frozen server Chrome for agents (Ember never
  streams a server Chrome).
- Q-R19: Rivet is found only at its fixed install location, with no path setting. Rejected: a
  settings key for the launcher path (a stray program could be run).
- Q-R20: Ember asks Rivet for `session start --proxy socks5://127.0.0.1:<port>`
  (`docs/design/RIVET-ASKS.md` (b)). Until it exists, a remote node's loopback port fails with
  the reason shown. Rejected: opening it over this device's own network (a silent direct
  connection that reaches the wrong machine).

### D7: Many accounts per agent, with usage routing

**Decision.** [user] The main server holds several accounts each for Claude Code, Codex and
Antigravity. It can route usage between accounts by policy or by configuration, and a new
conversation can be started under a chosen account. Signing in with OpenAI is supported, with a
page that lets ChatGPT usage be consumed as well as Codex token usage.

### D8: Computers connect peer to peer, with darkpyonix.dev relaying the hole punch

**Decision.** [user] The main server connects to each computer peer to peer, through either a
tunnel implemented in Rust or an existing mesh product (the brief named "tailcat"; after review the user
allowed **iroh** conditionally; see Q7 and SPEC `NFR-N1`). The DarkPyonix central server, `darkpyonix.dev`, relays NAT hole punching
so that, as with Paseo, users do not have to think about connectivity.

**Update (2026-10-30).** The relay part of this decision is superseded by D36: the main server is the relay and the transport moves to letify-link once it ships. `darkpyonix.dev` keeps the address directory and sign-in.

**Consequence.** This also settles the HTTPS problem of phones and tablets: they reach the main server over the letify-link transport with their device key (`FR-N9`) [provisional].

### D9: The client is native (compose-rust, the IDE on dioxus-compose); the IDE window is wrapped VS Code Web

**Decision.** [user, 2026-10-03] The client has no webview (E1). The IDE window is a webview
running VS Code Web through Ember's wrapping layer, whose current implementation is
`ember/proxy/` (merged in #1).

[user, 2026-10-26: "dioxus-compose를 쓰고 있는데 왜 위젯을 쓰고 있어? 그럴거면 compose-rust로 기본
UI 구현하고 IDE 부분만 dioxus-compose로 해야지"] The base UI (launcher, shell, 홈, 프로젝트, 세션,
conversation, 채널, 루틴, 버전 관리, 에이전트, 파일, the computer monitor, characters, settings and
search) is built on `compose-rust` directly. Only the IDE part is built on `dioxus-compose`: the
Ember 에디터 screen and the workbench chrome drawn with Code-OSS CSS (D9a, D23). Both run in one
app, with no webview.

**Previous wording.** Until 2026-10-26 this decision read "The launcher and the conversation
screens are built on `dioxus-compose`", and the client was written that way: about 21k lines of
`ember/app/src/ui/` use dioxus-compose's typed Compose widgets (`Column`, `Row`, `Button`,
`Card`, ...) with Dioxus hooks and signals, and almost no HTML or CSS.

**Why it changed.** dioxus-compose exists for the editor core (D9a): it lays out HTML and CSS so
that the Code-OSS workbench can be drawn with Code-OSS's own CSS. A screen that only places
Compose widgets does not need that layer; it adds a second runtime (a Dioxus `VirtualDom`) and a
second copy of every widget change (a feature reaches the base UI only after compose-rust and then
dioxus-compose ship it). The owner's point is that a widget screen should be written against the
toolkit that owns the widgets.

**Status.** Not migrated. The plan (API mapping, gaps, how the two coexist in one window, order)
is #220; until it lands the base UI stays on dioxus-compose's widget path.

**Tauri.** [user, 2026-10-03] The Tauri scaffold has been deleted ("Tauri 스캐폴드가 왜 필요해?
지워."). The Tauri parts of `docs/design/INTEGRATION.md` are marked obsolete; its VS Code runtime
choice (D10) and mobile WebView notes still apply to the IDE window.

### D9a: "Open IDE" has three different implementations; Ember's own is the editor core

**Decision.** [user, 2026-10-03: "vscode 옵션은 ide를 웹으로 띄우는거고, gateway는 컴퓨터에 깔려있는
jetbrains gateway에 명령을 내려서 띄우는거고, 엠버 자체는 에디터 코어로 구현해야지? … 그게 바로
dioxus-compose를 구현하고 있는 이유일텐데?"]
- **VS Code**: VS Code Web on the session's computer, wrapped by `ember/proxy/` (D11).
- **Gateway**: a command to the JetBrains Gateway installed on that computer.
- **Ember**: our editor core, drawn by `dioxus-compose`: no webview and no JavaScript engine.
  dioxus-compose rebuilds the Code-OSS workbench DOM in Rust and renders it with Code-OSS's CSS. A
  native code editor widget replaces Monaco. Ember owns the connection layer: the Code-OSS server's
  management and extension-host connections, the remote filesystem, and the per-category bridges
  (`docs/design/EDITOR-CONNECTION.md`).

**Amendment** [user, 2026-11-13, D44: "확장 프로그램은 웹뷰 사용하는건데? 몰랐어?"]. The Ember 에디터 window may host platform webviews for extension content only: extension webview panels and webview views, custom editors, and notebook outputs that need HTML, JavaScript or widgets, each contained to its own panel (`FR-E5`, `FR-E8`). The workbench itself stays drawn by dioxus-compose with no JavaScript engine of its own, and the native code editor still replaces Monaco. The launcher and the conversation UI still never allocate a webview (`NFR-L2`, AGENTS.md rule 5).

**Consequence.** M8 (the editor core) is in scope and dated (`PROJECT.md`). The official Node
Extension Host is still never reimplemented (E4): the editor core speaks Code-OSS's own
renderer ↔ extension-host protocol to it. That protocol is internal, so each OSE build pins one
Code-OSS commit, and the actor table is generated from that commit.

### D10: Two VS Code runtimes: OSE by default, the official build as an option

**Decision.** [user, 2026-10-03: "이거 기본값은 OSE 빌드본으로 하고, 유저가 세팅에서 바꿀 수 있도록
하는거 아니었나?"; `docs/design/INTEGRATION.md`] The IDE window supports two VS Code runtimes:

| | OSE | VSC |
| - | --- | --- |
| Build | Compiled by DarkPyonix from the MIT source | The user's own installation of Microsoft's build |
| Marketplace | Open VSX | Microsoft Marketplace |
| Default | Yes | No |
| Licence | MIT | Microsoft's licence, the user's responsibility |

**Consequence for E4.** The 09-22 rule "the official marketplace must work" became "the marketplace
matching the chosen runtime works": the OSE default cannot reach the Microsoft Marketplace.

**Licence of Microsoft's VS Code Server.** [darkpyonix leader's reading, 2026-10-03, not legal
advice] Its licence (code.visualstudio.com/license/server) allows using it "with Microsoft Visual
Studio Code to develop and test your applications". It forbids hosting, sharing, publishing,
renting or leasing it, and forbids combining it "with any of your applications for others to use".
So:
- OSE is the default.
- VSC is offered only as the user's own `code serve-web` from their own Microsoft install, labelled
  as the user's responsibility.
- Ember never downloads, bundles or installs Microsoft's server.
- OSE uses Open VSX only; the Microsoft Marketplace's terms are for Microsoft products.

**Agents work on phones too.** *[user, 2026-11-27: "INTENT에도 안드로이드·iOS에서 Node 없이 IDE 창이 동작해야 한다 >> 이건 잘못된 기록이야. 안드로이드랑 iOS도 에이전트가 그 안에서 돌 수 있어야지. Computer-use와 Mobile-use로 구분될 뿐인거잖아."]* A phone or a tablet is a computer agents work on, the same as a desktop computer. The only difference is the kind of device use an agent has there: Computer-use on a desktop computer, Mobile-use on a phone or tablet. This is about where an agent's work happens. The agent CLI process runs on ember-server for every kind of computer *[user, 2026-11-27, relayed by the leader: "cli는 전부 ember-server에서 도는거지"]* (D58): the server sends the work, and the phone carries it out as a node, as a desktop does. A phone is not a view-only client. The earlier entry here, "On Android and iOS the IDE window must work without Node, through a `serve-web`-compatible Rust backend or by direct local access through web APIs", was a wrong record and is withdrawn. SPEC has what follows from it: `FR-A12` (agent CLIs on the server), `FR-X10` (Mobile Use work), `FR-X11` (no phone shell in 1.0) and `FR-W5` to `FR-W5j` (the IDE on a phone).

*[Note, 2026-11-22]* #80 is 1.0 work by the owner's decision of 2026-11-22 (relayed by the leader):
the mobile client without Node, plus the phone webview part of #10. iOS waits on the owner's answer
to Q-M9. The phone's IDE is D73.

### D11: The 09-22 VS Code decisions still hold, inside the IDE window

These were decided for the IDE window and are unchanged in substance. Their full reasoning is in the
09-22 version of this document (git history) and in `IMPLEMENTATION.md`:

- **Wrap, don't fork.** Behaviour changes to VS Code Web come from CSS/DOM injection and a bridge on
  top of an unmodified build. `ember/proxy/` is that layer.
- **Tab detach is emulated** by detecting the gesture in the webview and opening a new window with
  the file's state, not ported from Electron.
- **The webview ↔ native bridge** uses each platform's own message-handler API
  (`WKScriptMessageHandler`, WebView2 `postMessage`) behind one Rust trait.
- **No Monaco replacement before the product ships.** A Compose-native editor core is the long-term
  M-series ambition, gated behind a working product; it starts, if ever, with overlay-style
  extensions (diagnostics, CodeLens, hover, inline completions), never with webview panels.

### D12: DarkPyonix is a service Ember talks to, not a dependency it vendors

**Decision.** Unchanged from 09-22. The DarkPyonix kernel is its own process with its own contract,
now defined in `darkpyonix-core` (`docs/PROTOCOL.md`, `docs/api/*`). Ember depends on that
contract, not on the kernel's internals.

### D13: `ember/proxy/`'s hub and Python adapters are deleted; the main server reads the transcripts

**Decision.** [provisional] E3 replaces the model of `ember/proxy/`'s hub, where each computer reports the transcripts it holds locally (`~/.claude`, `~/.codex`): transcripts live on the main server, not on the computers. `ember/proxy/`, with its hub and its Python agent adapters, is deleted (#1184). The Rust importers in `ember-units/ember-server/src/history/` read Claude Code and Codex transcripts on the main server.

### D14: Antigravity runs without its own prompts; Ember's reinforced hook is the only gate

**Decision.** [user, 2026-10-03: the "reinforced hook" design, relayed by the darkpyonix leader]
agy's print mode cannot ask for a permission: it soft-denies every non-read-only tool, and a
`PreToolUse` hook answering `allow` does not lift that (agy 1.2.10, recorded). So Ember runs
`agy -p … --output-format stream-json --dangerously-skip-permissions` (AionUI does the same) and
makes its own `PreToolUse` hook (matcher `*`) the only gate:

1. The hook config sets an explicit `timeout`, and Ember answers `deny` before it expires. agy
   drops a hook that answers too late and **runs the tool** (AionCore measured ~30 s on 1.1.9 and
   denies at 20 s). If the timeout is ignored or capped, Ember denies at 20–25 s and offers a retry.
2. The hook process prints a valid `deny` and exits 0 on any error (missing environment, parse
   failure, non-2xx, unreachable server, unknown session).
3. The callback is authenticated by a fresh random token per session, re-issued when the session is
   recreated and revoked when it ends. Ending or cancelling a turn denies every pending approval.
4. Before every run `agy -p /hooks --output-format json` must list Ember's hook, else the run is
   refused (hooks.json has been silently dropped in the past).
5. `--sandbox` is used as well (reversed 2026-10-25, see #65 below), and the agy version is pinned. Another version is warned about and
   runs read-only until the tests below pass on it.
6. A global hook, if used, passes through when Ember's environment is absent, so the user's own agy
   sessions are unaffected.

Before merge, these must pass on the pinned version and be recorded in SPEC §A (run only in
`.scratch/` with harmless commands): the hook runs under skip-permissions; `deny` blocks; a long
`timeout` holds the tool; hook failure, crash, garbage and missing binary do not run the tool;
sub-agents, `call_mcp_tool` and browser tools are hooked; `deny` wins among several hooks; parallel
tool calls are each gated. If any fails, Antigravity sessions ship read-only.

**Outcome on agy 1.2.16** (2026-10-03, SPEC §A "Antigravity"): all pass, browser tools untestable
(none offered without a connected browser). Pinned to 1.2.16; other versions run read-only. Unlike
AionCore's 1.1.9 measurement, a hook past its timeout is killed and the tool is **not** run, and the
explicit `timeout` (3600 s) is honoured, so Ember waits for the user up to 3480 s instead of 20 s.
Two fail-open answers were found and are avoided by the hook itself: exit 0 with an empty stdout,
and `ask` (skip-permissions approves it). The hook stays in the per-session `--add-dir` folder, so no
global config is written and condition 6 does not arise.

Rejected: Antigravity sessions read-only until agy can ask headlessly (loses the agent); hooks in
the project's `.agents/` (writes into the user's repository).

**Status.** Implemented (#64, `ember/server/src/agents/antigravity.rs`). Open: shell writes fail
under `--sandbox` even inside the project (#65).

**Owner decision (E11, #65, [user, 2026-10-25: "K1/K2 -- 우리 웹 소켓으로 하나?, K5 -- 실제 구현까지 보류 | 외 전부 추천대로"]).** This reverses the 2026-10-03 decision to keep `--sandbox`. The default becomes `EMBER_AGY_SANDBOX=0` (no `--sandbox`) and Ember's hook is the gate, because the sandbox denies shell writes in the working directory. `EMBER_AGY_SANDBOX=1` turns it back on. The code change is tracked in #65.
### D15: REST paths carry no version

**Decision.** [user, 2026-10-03: "REST API의 버저닝은 죄악이야"; a principle for every REST API,
confirmed for Ember's own through the darkpyonix leader] Ember's REST API moves from
`/api/v1/...` to `/api/...`, in one change across server, client, app, proxy and docs after the
root regrouping (#60). The API changes only by addition. The push WebSocket's `v` field goes too
[user, 2026-10-03]: messages only ever gain fields, a receiver ignores fields it does not know,
and there is no version negotiation. The remote browser's stream protocol drops its `v` by the
same principle [user principle, applied 2026-10-04 through the darkpyonix leader]. The same holds
for Ember's other own protocols: the node daemon's `/v1` prefix and `protocol` number, the
transport service names (`ember-server/1` is now `ember-server`) and the IDE bridge's `version`
field. A file format keeps its version (the transcript export's `format`/`version`). The hub's
paths follow `darkpyonix-core`, whose `/v1` prefix is removed (core #42, merged).

Rejected: keeping `/api/v1` alongside `/api` (two names for one API).

**Status.** Implemented (#63, #85): routes, push messages, the browser stream, the node daemon
and the IDE bridge carry no version, with no alias for the old paths. The hub side waits for the
hub address decision (darkpyonix #41; #62, draft PR #75).

### D16: A fork uses the agent's own fork, and copies the conversation only as the fallback

**Decision.** [user, 2026-10-25: "에이전트의 자체 포크를 사용하고 fallback으로 대화 복사를 해"]
Forking a session (FR-S5, #78) asks the wrapped agent to fork its own native session when it can
(Codex at a chosen turn; Claude Code and ACP agents from the last turn). When it cannot, Ember
copies the stored conversation into a fresh agent session. The earlier Ember-level fork (#114,
#123) stays as that fallback. Evidence per agent: `docs/design/NATIVE-FORK.md`.

Rejected: copy only (loses the agent's own context: tool results, reasoning, caches); native
only (Antigravity has no fork, so the action would be missing for it).

**Status.** Written, not yet compiled.

### D17: Agents outlive the server: a shim per session holds the agent, the server reattaches

**Decision.** [user, 2026-10-25: "일단 ember가 그러면 죽지 않도록 데몬이 될 필요가 있을거 같은데?
에이전트들이 동작하다가 메모리 오버나는 일이 한둘이 아니라서 ember가 죽어버리면 다죽는 상황은 없어야
할거같아. 그리고 그러면 ember를 업데이트 하기 위해서 모든 세션을 다 꺼야 하는데 그게 맞아? herdr은
herdr 업데이트 해도 세션 이전이 가능하던데 그렇게 할 방법을 찾아봐."] Each session runs its agent under
a small shim process (the containerd-shim pattern) that holds the agent's stdio. The ember server
reattaches to the shims after a crash, a restart or an update. An update hands live sessions to the
new server without stopping them (herdr's `herdr update --handoff` is the model). If a shim dies
too, the session comes back through the agent's native resume. Each session has its own memory
limit, so one agent running out of memory ends only its own session.

**Why.** Agents run out of memory often. When the server owns them, one such failure ends every
session, and every update needs every session stopped.

Rejected: the current coupling, where the agent is a child of the server with `kill_on_drop`, so a
server exit kills every agent; stopping all sessions to update the server.

**Owner decision (E9, [user, 2026-10-25: "K1/K2 -- 우리 웹 소켓으로 하나?, K5 -- 실제 구현까지 보류 | 외 전부 추천대로"]).** The memory limit is a 1 s RSS poll by the shim, not `RLIMIT_AS` (V8 reserves a large address space and would die at the limit); the interval is configurable. After the agent exits the shim waits up to 1 hour for the final ack (E10 in the owner's list), configurable.

**Status.** Built in part (#128); see FR-S8.

### D18: A team member is a harness plus an account, or an account-switching pipeline

> **Partly superseded by D30 (2026-10-25).** The account, pipeline and proxy choice moves from
> the member to a profile bound to the harness. The harness choice per member and the owner
> decisions below on the proxy env still hold.

**Decision.** [user, 2026-10-25: "팀원 하나를 만들 때, 지정해야 할 것이 하네스가 뭔지, 어떤 계정으로
실행할건지 -- 혹은 계정 자동 전환 파이프라인으로 할건지 그 두가지를 지정해서 실행 가능하게 해야 해.
그리고 opencodex와 같이 프록시도 지원해서 클로드 코드에서 API 모델이나 codex 모델도 지원을 할 수
있어야겠지"] A team member is defined by two choices: the harness (Claude Code, Codex, ...) and either
one fixed account or an automatic account-switching pipeline (D7's usage routing). Optionally a model
proxy path sits on top, as opencodex does: for example Claude Code with `ANTHROPIC_BASE_URL` pointed
at a proxy, so it runs an API model or a Codex model.

**Why.** The harness and the model source vary independently. A member should be creatable with
exactly those choices.

Rejected: tying a harness to its vendor's models only; choosing the account only at session start
by hand.

**Owner decisions (E1, E2, [user, 2026-10-25: "K1/K2 -- 우리 웹 소켓으로 하나?, K5 -- 실제 구현까지 보류 | 외 전부 추천대로"]).** `team spawn` with neither an account nor a pipeline keeps defaulting to the pipeline (the account router); the strict exactly-one check stays in the member API. The proxy env is added to Codex and agy one harness at a time, each only after an integration test verifies the CLI's real proxy or base-URL setting; until then only Claude Code gets it.

**Status.** Member definition and the Claude Code proxy env are built (#129, awaiting CI). The proxy server is not part of Ember. Verification issues for Codex and agy are filed.

### D19: Agent API traffic exits through the current computer

**Decision.** [user, confirmed 2026-10-25 through the leader session; the owner's words: "실제로
네트워크 통신 마저도 각 컴퓨터로 보내는 것이기 때문에 클로드 서버에서는 각각의 컴퓨터에서 클로드
코드가 동작하도록 IP가 잡혀야 한다는거야."] Not only tool execution (D4) but the agent CLI's own API
traffic leaves through the session's current computer, so the model provider sees that computer's IP.
Candidate: the CLI gets `HTTPS_PROXY` pointing at a proxy that forwards through ember node.
The owner confirmed this reading (traffic, not only tools) on 2026-10-25.

**Owner decisions (E3, E4, [user, 2026-10-25: "K1/K2 -- 우리 웹 소켓으로 하나?, K5 -- 실제 구현까지 보류 | 외 전부 추천대로"]).** CONNECT only: no plain `http://` proxying (`HTTP_PROXY` is not served). A tunnel already open stays on its computer after a switch and the proxy stops only when the session ends (an idle release is not an end); a long stream can therefore keep leaving from the old IP until it closes.

**Why.** To the provider, Claude Code should look like it runs on that computer. D6 already does
this for the remote browser.

Rejected: letting API traffic leave from the main server's IP.

**Status.** Built, unverified against real CLIs and computers (#130): a per-session loopback CONNECT proxy tunnels over the node's existing `/egress`. A tunnel already open keeps its computer after a switch; new connections follow the new one.

### D20: A session knows its computer; a lost computer falls back to the main server

**Decision.** [user, 2026-10-25: "모델이 본인이 실행되는 컴퓨터가 뭔지를 알고 기본적으로는 메인
서버에서 실행되지만 available 한 컴퓨터 리스트가 있고, 그 중에서 유저가 일단 활동하라고 명시적으로
지정한 컴퓨터가 있는거고, 유저가 컴퓨터를 잠시 종료하거나 해서 갑자기 그 컴퓨터에 접근이 안되는
경우 자동으로 메인 서버에서 작업을 하다가 다시 그 컴퓨터가 감지되면 다시 복귀해서 작업할 수도 있어야
해. 컴퓨터 연결 상태 자체가 모델에게 알림으로 가야 한다는거지. 무효라고 알려주기보다는 명시적으로
컴퓨터를 자기가 이동해서 쓰고 있다고 인지시키는게 좋겠지?"] The default location is the main server.
There is a list of available computers, and the user designates one to work on. When the designated
computer becomes unreachable, the session falls back to the main server automatically, and returns
when the computer is detected again. Every connection state change is told to the agent as "now
working on X (moved)", never as "invalid".

**Why.** The agent should know where it is, and a lost computer should not stop work. Telling it
that it moved is clearer than telling it that its observations are invalid.

Rejected: failing tool actions while the computer is away; wording the notice as invalidation.

**Owner decisions (E5, E6, [user, 2026-10-25: "K1/K2 -- 우리 웹 소켓으로 하나?, K5 -- 실제 구현까지 보류 | 외 전부 추천대로"]).** E5: the session response exposes the designated computer and the current computer to clients as read-only fields (approved as recommended; the code is in another PR). E6: the loss detection default stays 2 probes x 10 s (about 10-20 s) and is configurable; it is revisited after the two-machine disconnect test.

This closes Q2 (who moves a session): the user designates, and the server moves it on a connection
change. An agent-triggered `switch_computer` is not part of this decision.

**Status.** Built, not verified on two physical computers (#82 V4). The designated computer, the probes (2 x 10 s, `EMBER_FALLBACK_PROBES` and `EMBER_FALLBACK_INTERVAL_SECS`), the fall back to the main server, the return, and the "now working on X (moved from Y)" notice are in `ember-units/ember-server/src/computers/mod.rs` (`fr_x3_disconnect_moves_to_main_server_with_a_moved_notice`, `fr_x3_reconnect_moves_back_with_a_notice`). The fall-back of a teammate is built: one spawned with `--computer` is designated as well, its leader is told once per move, and the team view names its designated and current computer (FR-T7, #82, `fr_t7_leader_is_told_once_when_a_teammate_falls_back`); the T0 team runner judges it as I7 (`fr_t7_gap_runner_judges_i7_fall_back_and_return`). This corrects the earlier "Not built" line, which had gone stale; the decision itself is unchanged.

### D21: A low-level terminal view of other sessions, apart from team messages

**Decision.** [user, 2026-10-25: "한 에이전트가 다른 에이전트의 터미널에서의 동작을 바로 보는게
안되는거같긴 하거든? 그러면 가끔 대답을 안하는 에이전트가 발생하는 경우 소통이 잘 안되는 문제가
있는거 같아. ... 니가 추가로 herdr로 지금 다른 세션이 뭐 하는지 볼 수가 있잖아. 그런 로우레벨 기능도
있으면 좋을거같아."] Apart from team messages (D5), an agent with permission can read another
session's live and past output and send it input or an interrupt, as A2A tools. The model is herdr's
`pane read`, `pane send-text` and `pane send-keys`.

**Why.** An agent that does not answer cannot be reached by messages. Reading its terminal shows
what it is doing.

Rejected: messages as the only channel between sessions.

**Owner decisions (E7, E8, [user, 2026-10-25: "K1/K2 -- 우리 웹 소켓으로 하나?, K5 -- 실제 구현까지 보류 | 외 전부 추천대로"]).** The implicit grant runs only from a team leader to its own teammates; a teammate acts on the leader's terminal only with an explicit user grant. The `ember-a2a` CLI subcommands and the agent instruction text are a separate follow-up issue, so #132 closes at the tools.

**Status.** Server tools built (#132, FR-T9); the CLI subcommands are not.

### D22: The client has navigation tabs: Home, Project, Channels

**Decision.** [user, 2026-10-25: "Ember IDE의 네비게이션 탭 구성을 홈(일반적인 채팅창+토큰 소모량+구독 사용량 남은거+하네스 목록), 프로젝트(기본 화면), 채널(프로젝트 내 에이전트들이 사용자에게 요청하거나 보고하는 내용의 종합+@로 에이전트 태깅해서 슬랙처럼 메시지 바로 보내기 가능+몇몇의 에이전트만 뽑아서 새로운 채널 생성 가능+외부 계정을 채널에 초대 가능, 에이전트 태깅 없이는 사람들사이 대화로 취급) 등으로 하려는데 이에 따라 스펙 추가해줄래?"] The client's top navigation is a set of tabs. "등으로" means the list may grow, so the tab set is open-ended.

- **Home**: a general chat window, token consumption, the remaining subscription usage, and the list of harnesses (agents).
- **Project**: the default screen, which is today's project and session view (`FR-L1`–`FR-L9`).
- **Channels**: per project. An aggregate feed of what the project's agents request from or report to the user. The user can mention an agent with `@` and message it directly, like Slack. A new channel can be created with a chosen subset of the project's agents. External accounts (other people) can be invited into a channel. A message without an agent mention is human-to-human conversation and is not delivered to any agent.

**How it relates to earlier decisions.**

- D9: the tabs are native `compose-rust` screens (dioxus-compose until #220 lands), with no webview (`NFR-L2`).
- D7: Home shows usage already recorded for accounts (`FR-U3`, `FR-U4`); it adds a view, not a new meter.
- D5: a channel mention reaches an agent through the same A2A delivery as a composer mention (`FR-T6`, `FR-T3`). The agents' requests and reports in the feed reuse the idle and completion reports (`FR-T8`). The new rule is the mention gate: no mention, no delivery to agents.
- Teams (`FR-T7`, D18): a channel's agent subset is a selection of sessions; it does not create a team, and the team messaging rule still applies to team members.

**Why.** Agentic work is mostly watching and steering. A project with several agents needs one place where their requests and reports arrive, and one place to talk to a person without waking an agent. The mention gate keeps people talking to people from costing tokens or steering an agent by accident.

**Owner's answers, 2026-10-25.**

- Tokens on Home: "토큰 사용량은 진짜로 token 사용량을 말하는거야. 해당 스펙이 usage가 아니라 진짜로 소모한 토큰 량이 맞으면 괜찮고 아니면 새로 스펙 추가해." `FR-U3` and `FR-U4` did not define consumed token counts, so `FR-U7` is new; Home shows both (`FR-L11`).
- Mentions by invited people: "그래 좋아. 근데 사람별로 앞으로 몇시간 동안 자동 허용 이런 기능이 필요할거 같아." The default stays (an invited person's mention reaches no agent unless the owner allows it, `FR-T15`); a per-person time-boxed auto-allow is added (`FR-T17`).
- Q10: "그 채널만 볼 수 있어. 디스코드나 슬랙 생각하는게 편할거야." (`FR-T14`)
- Q11: "분류되지 않은 프로젝트로 할당하도록 해. 나중에 프로젝트로 옮길 수도 있겠지." (`FR-L13`)
- Q12: "음 메인 서버에 사람 전용 대화 jsonl 파일이 필요하려나" (tentative wording; `FR-T16`)
- Q13: "탭은 기능으로 올라올 필요가 있으면 더 올라오면 되는거야. 채널 하나가 여러 프로젝트에 걸칠 수 없어. 한 채널은 한 프로젝트에 속한거야. 때문에 채널 페이지에 들어가면 프로젝트별로 분류된 섹션의 하위에 채널들이 하나씩 놓여있는 형태인거지. 한 프로젝트는 기본적으로 하나의 채널을 가지고, 추가 채널을 생성할 수 있는 형태인거야." (`FR-L10`, `FR-L12`, `FR-T10`)

**Channel details, 2026-11-06 [leader 승인 2026-12-28, relayed by the supervisor, not user-confirmed].**

- Mention syntax: in a channel a mention is `@<agent>`. The session composer keeps `@@` (`FR-T6`). Rejected: one syntax for both, because a channel is Slack style and a single `@` is what people type there (`FR-T12`).
- Agent reply: an agent replies into a channel through a dedicated tool named `channel_post` (`FR-T12`). Rejected: scraping the agent's transcript for its answer, because it ties the channel to each agent's session format (rule 4).
- Storage: SQLite stays the read index and the message store. Human messages are also appended to the per-channel JSONL file (`FR-T16`) in parallel. Rejected: JSONL as the only store (no index for `after=` and unread counts) and SQLite as the only store (`FR-T16` asks for the file).
- Allowance: whole hours, capped at 168 h (`FR-T17`). Rejected: free-form minutes and open-ended allowances, because an allowance spends the owner's tokens.
- Guest: an invited person sees the message log only and has no right to answer approvals (`FR-T14`). Rejected: guests answering an agent's approval request, because that steers the owner's session.
- Invite authentication: decided below ("Invite authentication, 2026-11-06 [user]"). It replaces the earlier note that the supervisor only recommended (a).
- Confirmation: the supervisor and the leader approved the five remaining decisions of this block (mention syntax, `channel_post`, storage, the 168 h cap, guest sees the log only). The supervisor message did not name them as owner-confirmed, so they stay [provisional] until the owner confirms them in their own words.

**Invite authentication, 2026-11-06 [user, relayed by the supervisor].** The owner chose option (a): "(a) 채널 한정 초대 링크" (a channel-scoped invite link). The supervisor relayed only this choice, not the owner's own sentence, so the quote is the option's label. This closes the remainder of Q10. The model (`FR-T14`, `FR-T15`, `FR-T17`):

1. The channel owner creates an invite. It is a single-use, channel-scoped link carrying a random token. The server stores only a hash of the token, never the token.
2. Accepting the link yields a per-person Bearer credential scoped to that one channel. The server stores only its hash.
3. Revoking the invite, or removing the person, makes the credential invalid at once (the next request gets 401).
4. A guest credential is refused on every route except that channel's message log: reading it and the guest's own posts there (a guest's mention is what `FR-T15` and `FR-T17` gate, so a guest can post). It can never answer approvals, see the feed or other channels, or reach projects, sessions, files or computers.
5. An allowance (`FR-T17`) is in whole hours, capped at 168. By default an invited person's mention reaches no agent unless the owner allows it (`FR-T15`).

**Rejected** (the supervisor's relayed choice gave no reasons; recorded as the alternatives the choice excluded, reasons not stated): other mechanisms than a channel-scoped invite link. The single-use, hash-only storage and the immediate revocation are the supervisor's description of (a); where this text adds a detail (posting by guests), it is [leader 승인 2026-12-28].

**Interaction with D37.** The server token middleware (`auth.rs`) must treat a guest credential as a different credential class: valid only on the channel guest routes, never accepted where the device key or the local token is. A guest credential must not pass as the server token on any route.


**Open items on invites (questions, not decided).**

- Q-a: How long does an unused invite live before it expires (a default and a maximum)?
- Q-b: Does a guest have a display name the owner sets at invite time, or one the guest types on acceptance? `FR-T15` attributes each message to the account that wrote it.
- Q-c: May a guest post at all? The text above assumes yes, because `FR-T15` speaks of an invited person's mention; the supervisor said only "log only". Confirm.
- Q-d: Does a guest credential expire by itself, or live until revoked?
- Q-e: Can a guest receive pushes (the `channel_message` WebSocket event) or only poll the log? Push needs the WebSocket route to know the credential class (D37 part 3, Origin and Host checks apply to guests too).
- Q-f: Reachability: a guest outside the owner's network cannot reach a loopback or LAN server. Does the invite link need a relay or the device layer (`FR-N`), and does a guest become a device?
- Q-g: Does the owner see a list of invites and guests (pending, used, revoked) in the channel?

**Later (2026-10-25).** D26 fills the open tab set with eight entries; D28 renames Unsorted to 기본 프로젝트.

**Status.** Specified only (`FR-L10`–`FR-L13`, `FR-T10`–`FR-T17`, `FR-U7`). Not built. Still open: the exact JSONL layout of `FR-T16` and the invite details listed under Open questions (invite lifetime, guest identity, reach beyond the v1 server).

## Open questions

| ID | Question | Status |
| -- | -------- | ------ |
| **Q1** | How do a project's computers relate: copies of the same workspace (the same repository checked out on a Mac and a Linux box), machines with different roles (iOS builds on the Mac, GPU work on Linux), or simply "whichever computer I am at"? | Open; decides how much of a session's observations survive a move |
| **Q2** | Who moves a session: the agent (a `switch_computer` tool plus a routing policy, e.g. "needs CUDA → GPU box"), the user, or both? | **Closed** [user, 2026-10-25]: the user designates the computer and the server falls back and returns on connection changes; see D20 |
| **Q3** | When a session moves, does an open IDE window follow it, or stay with its computer? | Open |
| **Q4** | How are a transcript's computer-specific observations invalidated on a move? Proposal: split the transcript into a computer-independent part (intent, decisions, plans, conclusions) and a computer-specific part (file contents, command output, paths, environment, background jobs); record each file observation as (path, content hash, computer, time) and re-hash on the new computer so only changed files are flagged; keep the environment description in one replaceable block instead of appending; scope "read before edit" to a computer. | [provisional] proposal. v0 (a system notice on a switch) is implemented (#34, SPEC `FR-S7`); at a switch the files named in the tool-call log are hashed on both computers (SPEC `FR-S7`, #79), and the environment description is one replaceable block (`FR-X3`). Not built: the split of the transcript, a recorded (path, hash, computer, time) table (the log already names the files) and a computer scope for "read before edit" |
| **Q5** | A job started on computer A when the session moves to B: kill it, keep it and notify on completion, or block the move? Proposal: keep it running and notify. | [leader 승인 2026-12-28]; built as proposed in ember node (`FR-X4`, `ember/node/src/jobs.rs`) |
| **Q6** | For each wrapped CLI, where exactly is the interception point (shell, PTY, filesystem or tool protocol) that keeps its native behaviour intact? Candidates per agent: the vendor's own headless protocol, or the Agent Client Protocol (ACP), which OMP exposes natively and Claude Code / Codex / Gemini reach through adapters. | **Decided per agent:** Antigravity [user] (D14, implemented #64); Claude Code and Codex [provisional], implemented (#14); OMP and other ACP agents [provisional], implemented (#61), real OMP not run (#53); Gemini CLI, ACP (D40), real CLI not run. Details: **Claude Code:** `--print` stream-json with `--permission-prompt-tool stdio` (#14). **Codex:** `codex app-server` directly (#14); the maintained ACP adapter (`agentclientprotocol/codex-acp`) is itself a translation layer over app-server, so it can only lose detail (approval choices, turn steering, thread ids, usage), and the older one compiles Codex internals pinned to an old release, breaking FR-A1. **Antigravity**, decided in D14 [user]: `agy -p … --output-format stream-json`, one process per turn, `--conversation=<id>` for native resume (agy 1.2.10, recorded in `ember/server/tests/fixtures/agy/`). Print mode cannot ask for a permission: it soft-denies the tool, and a `PreToolUse` hook answering `allow` (even with `permissionOverrides`) did not lift that (recorded). So Ember runs agy with `--dangerously-skip-permissions` and makes its own `PreToolUse` hook the only gate: the hook (`curl` to a local route holding a per-run secret) blocks until the user answers, `deny` hard-blocks, an unreachable server denies, and before every turn `agy -p /hooks --output-format json` must list the hook or the turn is refused (D14; tested on 1.2.16 in SPEC §A). The hook, a rules file (instructions) and `mcp_config.json` live in a per-session folder passed with `--add-dir`, agy's own customization root (`.agents/`); nothing in agy or in the user's `~/.gemini` or project is changed. Costs: the folder shows up to the model as an extra, first-listed workspace (the rules file tells it to stay out), the stream carried no tool output on 1.2.10 (1.2.16 has it), and agy has no config-dir variable, so Antigravity accounts (D7) are not possible yet. Rejected: hooks in `~/.gemini/config/hooks.json` (shared by every agy run and cannot hold per-session MCP servers), hooks in the project's `.agents/` (writes into the user's repository), `--input-format stream-json` (one process per session, but its input schema is undocumented). **OMP and other ACP agents** *[provisional]*: the agent's own ACP server over stdio, through one generic ACP client (#53, ACP protocol v1); OMP's is `omp acp` (oh-my-pi v18.5.0, read from source, not yet run). Ember is the ACP client, so file reads/writes and shell commands that the agent routes through `fs/*` and `terminal/*` are executed by Ember itself, which is the interception point: they run on the session's computer through its node, with no shim. Tools the agent does not route through ACP (search, LSP, …) still read the main server's filesystem, which the project mount covers. Rejected: OMP's own `--mode rpc` NDJSON protocol (OMP-specific; ACP serves every ACP agent with one adapter). Claude Code / Codex through ACP adapters stays rejected as above. **Gemini CLI**: the same generic ACP client, through its `gemini` preset (`gemini --acp`, D40). |
| **Q7** | Which transport: iroh, rustunnel, a tunnel written in Rust from scratch, or tailcat? | **Decided, conditionally** [user, 2026-10-03]: **iroh 1.0**, behind a replaceable interface (SPEC `FR-N5`); if it misses `NFR-N1`, our own implementation is evaluated. Implemented in `ember/transport` (#23); `NFR-N1` not yet measured on real networks (#10). tailcat was withdrawn after the user's objection (two apps on mobile). An own implementation is weeks rather than months for the basic path, since a failed hole punch falls back to the relay; it stays the replacement option. `rustunnel` is not a transport: it is a server-relayed tunnel with no hole punching, and AGPL-3.0, so it must not be linked into clients; it is only a reference for the hub's public HTTPS edge. Source: darkpyonix leader, core PROJECT Q1 (3ea7fb7). **Update [user, 2026-10-30]:** the move to letify-link with the main server as relay is D36 (`FR-N5`); iroh stays until it ships. |
| **Q8** | Is the Tauri scaffold kept long-term, and for what? | **Closed: deleted** [user, 2026-10-03] |
| **Q9** | `ember/proxy/`'s open items carry over: HTTPS for phones (likely resolved by D8), login being a thin shell, and the pre-distribution security holes in `ember/proxy/docs/BACKGROUND.md` §7-3. | Open; HTTPS over P2P is #10 |
| **Q10** | How does an external account (another person) authenticate to a channel, and what may it see: only that channel, or also the project's sessions, files and computers? | **Decided** [user, 2026-10-25]: "그 채널만 볼 수 있어. 디스코드나 슬랙 생각하는게 편할거야." An invited person sees only the channels they are invited to (`FR-T14`). **Remainder closed** [user, 2026-11-06, relayed by the supervisor: "(a) 채널 한정 초대 링크"]: a single-use, channel-scoped invite link, token hashed on the server, accepting it yields a per-person channel-scoped Bearer credential (D22). Open details: invite lifetime, guest identity, guest posting (listed after D22's block) |
| **Q11** | Is Home's general chat a session without a project (so it needs a computer, an account and a place for its transcript), or something else? | **Closed** [user, 2026-10-25]: "분류되지 않은 프로젝트로 할당하도록 해. 나중에 프로젝트로 옮길 수도 있겠지." Home chat sessions live in a built-in Unsorted project (`FR-L13`), renamed 기본 프로젝트 by D28 |
| **Q12** | Do channels persist across machines: stored on the main server and shared by every client and computer, or per client? Where do invited people's messages live when the main server is self-hosted? | **Closed** [user, 2026-10-25]: "음 메인 서버에 사람 전용 대화 jsonl 파일이 필요하려나" Per-channel append-only JSONL on the main server (`FR-T16`); the exact layout is [leader 승인 2026-12-28] |
| **Q13** | Which tabs follow Home, Project and Channels ("등으로")? And is a channel per project only, or can one span projects? | **Closed** [user, 2026-10-25]: "탭은 기능으로 올라올 필요가 있으면 더 올라오면 되는거야. 채널 하나가 여러 프로젝트에 걸칠 수 없어. ..." Full quote in D22. A channel belongs to one project; every project has a default channel (`FR-L12`, `FR-T10`) |

### D23: Ember vendors Code-OSS CSS by script and builds the workbench chrome rsx

**Decision.** [provisional, leader decision 2026-10-25, user confirmation pending] *(Scope, corrected 2026-11-06: this decides how the chrome is drawn, not how it looks; the design is D25 and the mockup, see D38.)* Ember carries the Code-OSS CSS the workbench chrome needs, in `ember-units/ember-client/assets/code-oss/`. `.github/scripts/ose/vendor-workbench-css.sh` fetches it from the Code-OSS commit the OSE build pins (`PINNED_COMMIT` in `ember-units/ember-client/src/editor_conn/mod.rs`, tag in `.github/scripts/ose/VERSION`) and records the commit hash and the MIT notice in every file. Ember's only edit is `workbench-has.patch`, which turns `:has()` rules into state classes (#142). Ember builds the workbench chrome rsx (tree rows, view filter, title bar command center, action widget) and sets those classes (#143). There is no HTML `.rendered-markdown` path, so `renderedMarkdown.css` is not vendored.

**Rejected.** Copying the CSS by hand (it drifts from the pinned Code-OSS and loses the commit record). A stylo patch for `:has()` (the replacement cost is small). Rendering markdown as HTML with `.rendered-markdown`.

**Why.** The renderer drops `:has()` rules, so they need classes either way. A script plus a patch keeps the copy reproducible, and CI checks it offline against a committed pristine copy.

### D24: Files move between all of a user's connected devices, like AirDrop

**Decision.** [user, 2026-10-25: "Ember 스펙에 파일 전송 기능도 추가하는걸로 하자. 파일 메뉴도 UI에 추가해줘. ... 이 기능을 통해 연결된 모든 사용자 장비에 대해서 파일 전송이 가능해지는거지. 모바일까지도. airdrop 처럼 쓸 수 있게 하는거야!"] Ember has a file transfer feature and a Files menu in the UI. Any file can go between any two of the user's connected devices, mobile included, with an AirDrop-like feel: pick a device, send, the other side accepts.

- **Transport** *[leader 승인 2026-12-28]*: files travel over the existing peer-to-peer tunnel and its relay fallback (D8, `FR-N1`, `FR-N5`), as another stream on the same transport. No new network path, no new account system.
- **Devices** *[user, 2026-10-25: "연결된 모든 사용자 장비"; leader 승인 2026-12-28]*: "the user's devices" are every device the user's server admits with full scope (`FR-N8`) and every computer registered on it, whether they came through the hub account or were added by hand. The server's device list says who is the user's, not the GitHub account: a device added without the hub is the user's too. A device with a narrower scope sends nothing. Another person's device is out of scope here.
- **Receiving** *[provisional]*: a transfer needs the receiver's consent. Received files land in a known folder and are listed with a transfer history in the Files menu.
- **Reliability** *[leader 승인 2026-12-28]*: large files stream in chunks and resume after a dropped connection.
- **Mobile** *[provisional]*: the phone and tablet clients take part through the OS share sheet.

**Rejected** *[leader 승인 2026-12-28]*. A separate cloud upload service (files would leave the user's own devices and need storage, quotas and a trust boundary of their own). Third-party sync tools (a second app on mobile, the objection that withdrew tailcat in D8). A new transport beside the iroh tunnel. Sending to other people's devices in this first version.

**Why.** The tunnel already connects every device of the user end to end. File transfer is the missing use of it, and it removes the habit of mailing files to oneself.

**Decisions of 2026-11-06** *[provisional, 2026-11-06 supervisor]*, issue #487:

- **Who may offer** *[leader 승인 2026-12-28]*: the user's own devices, as above: admitted by the server with full scope. Rejected: offering from guests, from devices with a narrower scope, or from devices the server has not admitted, because each needs a trust model this version does not have.
- **Size limit**: 4 GiB per transfer by default, configurable per device, applied to the sum of an offer and checked at the offer before any byte moves (`FR-F10`). Rejected: unlimited transfers, which let one device fill another's disk.
- **File names**: only the basename is accepted. Control characters, path separators (`/` and `\`) and a leading dot are removed or replaced; an empty result gets a generated name. A folder offer keeps relative paths, every component goes through the same cleaning, and `..` never escapes (`FR-F9`). Rejected: trusting the sender's path, which is the classic path traversal.
- **Storage**: `FR-F8` keeps the downloads folder as the target; the first version writes to a received-files folder under the device's data folder, and a user-chosen location is a follow-up. A clash never overwrites. Rejected: writing to downloads in the first version, since it needs per-OS pickers and permissions.
- **Execute bit**: removed on receive. Files are written 0644, with no setuid, setgid or sticky bit. Rejected: preserving the sender's mode, which turns a received file into something runnable.

**Architecture** *[provisional, session pZ proposal, needs supervisor confirmation]*. `FR-F6` allows file network code only inside the transport crate, and the transfer endpoints are devices (the app on a desktop or phone), not servers or computers. So the transfer service is a device-side library crate `ember/transfer` (a directory under `ember/`, no new repository root entry). It owns the offer, accept, decline and expire state machine, name cleaning, size limits, receive modes and the resume ledger, and talks to peers only through `ember-transport` streams. It is tested over the in-memory fake transport. The app's `TransferService` trait (`ember/app/src/ui/files.rs`) is implemented by it. The Ember server is not in the path and gets no `/api/transfers` route. Rejected: server-hosted transfer tables, because they put offer metadata, names and sizes on the server and contradict `FR-F6`.

**Update of 2026-11-13: the server relays to a computer** *[leader 승인 2026-12-28] (leader, 2026-11-13)*, issue #773. The architecture above no longer holds as written: #725 gave the server its own receiver (`/api/transfers`), and a send to a computer other than the server goes through the server too. The server forwards each chunk from the sender to the computer's `ember-node` over the node connection it already holds for that computer (the D42 boundary: one authenticated door, revocation at the server). A chunk is held in the server's memory only while it is forwarded and is never written on the server's disk. The node receives with the shared `ember-transfer` store (per-chunk and final SHA-256, `0644`, never overwriting) under `<state_dir>/received` by default, keeps a resume ledger that survives a node restart, and checks free space before it accepts. Only computers reached over the encrypted transport are targets: a computer registered by plain HTTP is refused, because the bytes would cross the network in clear. An offer is accepted on its own only when the owner account starts it to one of the owner's own enrolled computers; any other offer waits for an answer on the node, and answering for a node from another device is later work. Phones (`FR-F7`) are out of scope here. `FR-F6` is reworded to match, and `FR-F13` to `FR-F16` specify the parts.

Rejected: the node receiving directly from the sending device (option B in `.scratch/p1S/773-options.md`), because the node admits only its servers (D39, D42) and the stream protocol cannot yet carry a real chunk; a spool on the server, because the file would then exist on a third machine; plain HTTP node targets; letting the server alone decide auto-accept for every offer, because a non-owner offer must still be answered.

**Update of 2026-12-03: the relay sends work** *[leader 승인 2026-12-28, leader 2026-12-03, lane C, #1279]*. Under D58 the node serves no HTTP route, so the server carries out each relayed call as transfer work on the node's work wire (`FR-X9d`); a chunk crosses it on a bulk stream with its offset and no hash of its own, because letify-link authenticates every record. The chunk hash the sending client attaches covers the client's leg and is checked by the server; the node keeps the final whole-file check.

**Update of 2026-12-23: the direct device-to-device protocol is removed** *[leader 승인 2026-12-28]*. The first design had devices send to each other over a transfer stream of their own (`transfer::session`, service `ember-transfer/1`). No unit ever used it. Every send goes to the server, which receives it or forwards it as transfer work (`FR-F6`, `FR-F14`), and a node takes work only from its server (D58), so a phone that receives files will do so the same way. Its frames also could not carry a full chunk. Rejected: connecting it, because it would be a second path with its own checks beside the one in use.

**Status.** Built and tested on `develop` (`FR-F1`–`FR-F16` and `FR-L27`–`FR-L27.10`; issues #152, #487, #527, #773, #786): `ember/transfer`, server `/api/transfers` and computer relay, `ember-node` receiver, `ember-client` upload/resume, and the `compose-rust` Files screen (with native file dialog on macOS). Relaying to a phone or another non-computer device (`FR-F7`) is not built. Remaining human/owner checks (`darkpyonix#141`): two-computer send, macOS UI send via native panel, and `#786` stopped-server capture.

### D25: One client design on every OS, after the owner's reference images; Liquid Glass on iOS only

**Decision.** [user, 2026-10-25: "운영체제별 디자인 쓰지 말고 통일 디자인으로 해."] The client draws
the same screens with the same tokens and components on macOS, Windows, Linux, Android and iOS.
The look comes from the reference images the owner supplied during the mockup rounds (ref1 to
ref10: a light dashboard, an agent chat app, a warm usage card, Claude Code desktop, an agent
timeline, a system monitor, a model picker), recorded with their roles in `DESIGN.md` §1.
[user, 2026-10-25: "모바일 뷰에서 지금 하단 앱바가 안예쁜데 floating앱바 형태로 바꿔줘. iOS에서는
liquid glass 적용하도록 하고."] The one exception is iOS, where the floating bottom bar uses Liquid
Glass; every other platform draws the same bar opaque. Tokens, the Apple-style squircle (fixed
radius, smoothing 0.6: "애플의 스퀘어클과 맞지 않는 구현이야"), motion and every screen layout are in
`DESIGN.md`.

[user, 2026-11-08: "원칙으로 절대 ember UI 구현할 때 운영체제별로 UI를 일부러 다르게 구현하는 문제는 없어야 해", "유니파이드가 맞고 iOS에서 앱바만 리쿠이드 클라스야"] The app builds its toolkit theme with `Theme::unified`, never `Theme::adaptive`. An adaptive theme lets compose-rust pick the platform design system (Liquid Glass on macOS, Fluent on Windows, a Linux one elsewhere), and every toolkit-drawn part (dialog, menu, dropdown, sheet, their scrim and shape) then changes per OS; that is how Windows came to show different modals. Code may branch on the OS only for window chrome, safe areas, key labels and file-manager names, never for how a control looks or behaves. A difference between OSes is a toolkit bug and goes to compose-rust as an issue.

[user, 2026-10-25: "앱 기본 스타일에서 안쪽 코드 작성이랑 도구창이 오히려 jetbrains island라는 최신 디자인 컨셉에 더 맞아. 그래서 그쪽 디자인이 맞고, 다만 지금 좌우 메뉴바의 경우 jetbrains 느낌으로 하는게 맞을거 같아. 흰색 버튼 배경이 보기 싫네."] The editor and terminal use the app's own style: rounded island panels, tabs, tool windows and the code area, matching the JetBrains Islands concept. Only the left and right tool-window stripes take the JetBrains form: 40 px icon-only stripes, with no white background or shadow on the selected button, just a faint selection tint. Breadcrumbs stay under the tabs. [leader 승인 2026-12-28] The owner did not decide this, so it is a leader decision. Every other screen keeps the mockup design unchanged, including the session panels, the status view and version control.

[user, 2026-11-13: "엠버 디자인 추천대로 해"] *Note on placement.* Features beyond the mockup (Code-OSS
parity, D38) live in surfaces the mockup already has rather than new buttons: the 프로젝트 header keeps
its three actions plus one "+" menu, tree-row actions move to the context menu, file search to the
find pill, 출력 becomes a bottom tab, the stripes and the top bar are exactly the mockup's, and the
top bar's ⋯ items join the tab strip's ⋯ menu under a separator. The rule and its six parts are in
`DESIGN.md` §6.3 ("Where features beyond the mockup go"). Rejected: one button per feature in the
chrome (what the 2026-11-13 design review found), and dropping features to keep the mockup's chrome
(breaks D38).

**Why.** One product that a user moves between machines should look the same on all of them, and a
per-OS widget set multiplies the work of every screen.

**Rejected.** Per-OS designs. A full JetBrains New UI look with the cool grey IDE palette on every
screen, which issue #151 first asked for ("Jetbrains 제품 같은 느낌"). The owner's later rounds
steered the base by the reference images, so the base stays the warm mockup palette. The JetBrains
feel is added only on the editor and terminal screens, as the 2026-10-25 correction places it (see
the Decision). Liquid Glass on every
platform (asked for iOS only).

**Status.** Design approved in the mockup (`.scratch/design-mockup/`), not built (#154). Gaps in
dioxus-compose and compose-rust are listed in `DESIGN.md` §10.

### D26: The menu is 홈, 프로젝트, 세션, 채널, 루틴, 버전 관리, 에이전트, 파일

**Decision.** [user, 2026-10-25] The client's navigation has eight entries in this order. Each was
added by the owner's own words:
- 세션, removed earlier as a "list of member conversations" and re-added in a different form: "세션
  메뉴 탭 만드는거 허용했잖아. 단지 지금 보이는 형태가 아니라 내가 지시한 대로 하라니까?" (see D27);
- 루틴: "루틴 디자인은 기존의 참고 이미지들에서 컨셉을 가져오도록 해";
- 버전 관리: "버전 관리 메뉴를 추가해줘." (D34);
- 에이전트: "에이전트 메뉴를 하나 더 추가해서 거기에 하네스와 모델, 그리고 라우팅 등의 우리가 지원하는
  기능들을 설정할 수 있도록 세팅해주자. 홈에 있던 사용량 표시도 같이 넣어주고.";
- 파일: "파일 메뉴도 UI에 추가해줘." (file transfer, D24 in PR #153).

The sidebar carries no group label ("굳이 워크스페이스 라는 글자를 표기하고 있을 필요가 없을거 같아.").
On a phone the floating bar shows 홈, 프로젝트, 세션, 채널 and 더보기, which opens the other five
[provisional: the split is the mockup's, so the bar stays at five].

**How it relates to D22.** D22's open-ended tab set ("등으로") is filled by this list; D22's Home,
Project and Channels keep their meaning, with the Home changes in D28 and `FR-L11`.

**Why.** Each entry is a place the owner works in daily; settings for harnesses and accounts were
scattered across member forms before 에이전트 existed.

**Rejected.** The four-entry menu (홈, 프로젝트, 채널, 루틴) of the first mockups; a 세션 menu that
lists every member conversation; Home holding the detailed usage (it moves to 에이전트 → 사용량, and
Home keeps the graphs, `FR-L11`).

### D27: 세션 is being inside a project

**Decision.** [user, 2026-10-25: "세션 메뉴 탭 만드는거 허용했잖아. 단지 지금 보이는 형태가 아니라 내가
지시한 대로 하라니까?"; "세션 서브탭 안에 프로젝트에 대한 세션이 있는거니까 sesshead가 세션 탭 옆에서부터
시작하도록 수정해줘"] The 세션 tab is the state of being inside a project: it opens the last project
used, with its members in a multi, single or status view, and the header switches project. A
session side list (search, one section per project) runs the full height on the left in every
view. Further owner rules for this screen: user-arranged tabs of panes with drag and drop instead
of a pane count ("탭을 추가해서 여러 pane을 사용자가 배치할 수 있도록 해줘"); a Claude Code desktop
style right panel in the single view; no project breadcrumb or back button in the single view
("굳이 상단에 어느 프로젝트껀지를 표기할 필요가 없어보여"); IDE open and the IDE chooser at the right end;
an agent communication timeline in the status view; opening a web page on the member's computer
IP; version control as a sheet. Members are named as team members ("@@@구현, @@@리더 이렇게 팀원
형식으로 해줘야지"). Layout: `DESIGN.md` §6.3.

**Why.** A session belongs to a project (D1), so the session screen is a project's room, not a
global list.

**Rejected.** A global list of every conversation as the 세션 tab; a fixed pane count picker; the
project name above the single view.

### D28: 기본 프로젝트 replaces Unsorted, and has no leader

**Decision.** [user, 2026-10-25: "Unsorted가 아니라 기본 프로젝트가 맞지 않나. 그리고 기본 프로젝트는
팀 리더가 없어야지."] The built-in project of `FR-L13` (Q11) is named **기본 프로젝트**. It has no team
leader: no crown, no leader setting, no orchestrator lane. Home's composer has a project chip
whose default is 기본 프로젝트 ("채팅 시작할 때 프로젝트 선택 옵션이 있어야 해. 프로젝트가 뭐냐가
중요하거든."), so a Home chat can start in any project.

**Why.** "Unsorted" reads as a leftover; it is where a chat starts by default. A leader orchestrates
a team, and the default project is not a team.

**Rejected.** The name Unsorted (분류되지 않은); a leader in the default project; Home chats that can
only start in the built-in project (Q11's answer stands as the default, not as the only choice).

### D29: Team character styles, chosen per project

**Decision.** [user, 2026-10-25: "에이전트 캐릭터는 그냥 팀 셋업 할 때 고를 수 있도록 하자. 각각의
디자인의 이름은 니가 적당히 지어봐."] Members are animated characters ("사각 아바타 말고 Dots 처럼
아기자기하고 귀여운 에이전트 아이콘을 만들어두도록 해. 아이콘이라기 보다는 진짜 움직이는걸로 해줘."). A
project chooses one of six styles at setup or in its settings, and all its members use it. The
owner picked the six ("1. 지금 현재 기본 디자인 좀 더 색상하고 디자인 다양화 2. B 3. 역할 소품인데
에이전트 자체는 좀 다른 디자인으로 4. D 5. E 6. G"). The names 몽글, 말랑, 크루, 포켓, 크림, 키링, the
seeded shape and colour, and 몽글 as the default are [leader 승인 2026-12-28]. A leader shows a crown badge on
every style ("리더(오케스트레이터) 역할의 에이전트는 아이콘에 표기를 따로 해줘야지"). `DESIGN.md` §7.

**Why.** The owner wants members to read as teammates, and a team chooses its own look once rather
than per member.

**Rejected.** Square letter avatars; abstract directions (geometric morph, orbs, line glyphs,
monograms: "아니 다른걸로 바꾸라는게 아니고 캐릭터를 여러개 뽑아달라고."); one style for the whole app;
a style per member.

### D30: Profiles bind accounts and routing to a harness, replacing per-member routing

**Decision.** [user, 2026-10-25: "에이전트 세팅에서 지금은 팀원 별로 따로 따로 복잡하세 라우팅을 세팅해야
하는데 그러지 말고, 계정과 라우팅을 결합해서 프로필이라는걸 만들어서 프로필이 하네스에 할당되도록 해줘."]
A **profile** is a name, a target harness, an account bundle (one fixed account, or an ordered list
of accounts switched automatically), switching rules (usage threshold, failure handling, routing
policy) and an optional model proxy. Each harness has one default profile. A member follows the
profile of its harness; it has no account, pipeline or proxy of its own. A project may override the
profile per harness [leader 승인 2026-12-28: the leader's simplification, "예외가 꼭 필요할 때만"]; there is no
per-member override [provisional].

**Supersedes part of D18.** D18's "a team member is a harness plus an account, or an
account-switching pipeline", with an optional proxy per member, no longer holds as the user-facing
model. The harness choice per member stays; the account choice, the pipeline and the proxy move to
the profile. D18's owner decisions on the proxy env per harness (verified one at a time) still
apply, now to profiles. D7's many accounts and usage routing are unchanged; profiles are how they
are configured. `FR-U1`, `FR-U6` and `FR-A9` are marked accordingly; profiles are `FR-L17`.

**Why.** Setting accounts and routing for every member repeats the same choice many times; the
choice belongs to the harness.

**Rejected.** Per-member account, pipeline and proxy settings (the "팀원 구성" table); a per-member
profile override.

### D31: Permission modes are chosen per harness

**Decision.** [user, 2026-10-25: "모드도 필요해 바이패스 모드인지 자동인지 그런거. 새 채팅에는
없더라고."] Wherever a session is started (Home, the session composer, new member, routines,
project defaults), a permission-mode chip lists the modes the chosen harness supports: ask for
every command, auto-approve edits only, bypass (allow everything), plan mode. Bypass is shown in
the warning colour. Each harness has a default mode in 에이전트 → 모델. The four modes, their names
and which harness supports which are [provisional] until each CLI's real modes are checked by an
integration test (AGENTS.md rule 4); bypass is today's approve-all (`FR-A5`).

**Why.** The owner switches between careful and unattended runs often, and the choice belongs at
the start of a session, not in a menu afterwards.

**Rejected.** One global approval policy per project (the mockup's earlier "승인 정책"); a mode list
that ignores what the harness supports.

### D32: The IDE chooser offers exactly three IDEs

**Decision.** [user, 2026-10-25: "IDE 열기 기능에서 지금은 이상하게 Cursor, Zed가 추가되어 있는데
빼줘. 그리고 VS Code ssh로 연결되는거 아니야."] The session header's IDE chooser lists three entries,
as D9 and D9a already decided: **Ember 에디터** (Ember's editor core, a native window), **VS Code**
(the computer's `code serve-web` wrapped in Ember's IDE window, OSE runtime by default, D10), and
**JetBrains Gateway** (a command to the Gateway installed on that computer). This is a correction
of the mockup, not a new decision.

**Keymap.** [user, 2026-10-25: "단축키는 vscode로 할건지 jetbrains로 할건지 선택할 수 있게 해주면 될거같아."] The Ember editor's shortcuts follow a keymap the user chooses in settings, VS Code or JetBrains. The choice changes the shortcut hints shown and the keys the editor handles (`FR-L30`).

**Rejected.** Cursor and Zed; VS Code over Remote SSH.

### D33: A computer monitor opens from a project's computer

**Decision.** [user, 2026-10-25: "프로젝트에 있는 컴퓨터 누르면 컴퓨터의 CPU, GPU, RAM, 디스크 사용량을
작업 관리자 처럼 띄우는 기능을 추가하도록 하자."] Clicking a computer on the project screen opens a
task-manager sheet laid out after the owner's reference (ref7, Mole's Status screen): CPU, GPU,
memory, disk, network, temperatures, fans and a process table, with members' agent processes
highlighted. Network, temperature and fan cards and the process highlighting are [leader 승인 2026-12-28]
additions from the reference. ember node collects the values (`FR-X7`).

**Why.** Agents run out of memory and load computers; the owner wants to see why from the place
where computers are assigned.

**Rejected.** A separate monitoring app; showing only reachability (`FR-L3`).

### D34: Version control is in the app, at GitHub Desktop level

**Decision.** [user, 2026-10-25: "프로젝트별로 Git을 볼 수 있도록 지원하되, vscode처럼 부족한 UI 말고
Github Desktop을 대체할 수 있을 정도의 체계적인 UI가 필요해."; "프로젝트에서 바로 버전 관리로 이동할
수 있는 버튼 제공하면 좋을거 같고, 세션에서도 켜볼 일이 많을거 같아서 거기도 버튼 하나 두고 거기는
팝업으로 뜨게 하면 좋을거같아."] 버전 관리 is a menu entry with a per-project screen: changes with
line staging and commit, history graph, branches, pull requests with checks and reviews, stash,
conflict resolution, push/pull/fetch, and a team view of each member's branch and worktree. The
project screen links to it; the session header opens it as a sheet. The section list and the team
view are [leader 승인 2026-12-28] details. `DESIGN.md` §6.6.

**Why.** Agents work on many branches and worktrees at once; the owner reviews and merges their
work and should not need a second app for it.

**Rejected.** A VS Code style source control list; sending the user to GitHub Desktop.

### D35: The logo is a phoenix after DarkPyonix's temporary logo (pending final sign-off)

**Decision.** [user, 2026-10-25: "엠버의 로고 디자인은 DarkPyonix의 임시 로고를 참고하도록 해. ... 이거로
부터 영감을 받아서 벡터로 예쁘게 잘 구현해봐. 데스크탑의 작업 표시줄 아이콘은 vscode 처럼 배경 없이
구현하고, 모바일과 앱 내 아이콘은 배경 넣어서 구현해줘."] The Ember logo is a vector phoenix drawn
from DarkPyonix's temporary logo: no background on the desktop taskbar, a background on mobile and
in-app icons. The owner chose candidate B, "phoenix-fold" ("그래 뭐 주 후보인게 젤 좋긴 한거같다.")
and asked for a rounder tail, VS Code's size and more colour layers; those were made and passed an
independent review. Files: `.scratch/design-mockup/logo/phoenix-fold/`.

[user, 2026-10-25: "엠버 로고가 완전히 마음에 들진 않아. 내가 로고 좀 더 동그랗게 하라고 했는데 제대로 반영도 안하고. 일단 지금꺼라도 해서 작업 시작해봐"] **Phoenix-fold B (round 9, the pink band left at 12%) is the temporary
logo.** It is in use in the app and the mockup now, so work can start on it. The owner is not
satisfied with it, so the final logo stays open. Reason: the owner wants the work to start without
waiting for a finished logo. The follow-up is a Draft in `SPEC.md` (FR-L29): make the whole
silhouette rounder. It is not scheduled; it starts only when the owner asks again.

**Rejected.** The first four candidates (ring, drop, ember coal, E) ("여전히 처참한거 같아. ... 내가
넣어준 임시 로고가 훨배 나아."); a new symbol unrelated to DarkPyonix.

### D36: The main server is the relay; the transport moves to letify-link

**Decision.** [user, 2026-10-30, answering "채택, SPEC에 반영"; the opinion was relayed from the letify side] "Ember에 relay가 필요하면 main server가 그 역할을 하면 됩니다. main server는 관리하는 기기이고, 위치가 바뀌지 않습니다. 각 기기는 main server와 홀펀칭으로 연결합니다. 기기끼리 직결이 안 될 때는 main server가 중계합니다. 그래서 relay.darkpyonix.dev 같은 별도 relay VPS를 운영할 필요가 없어집니다." The transport moves from iroh (QUIC) to **letify-link**, a Rust/tokio crate: Noise IK sessions over TCP subflows and UDP, TCP hole punching, path migration between TCP and UDP, its own stream multiplexing, ed25519 node keys reusable from the iroh NodeId, version negotiation, rendezvous as a trait, relay as a role any node can run, and relay-to-direct promotion with hysteresis. Spec draft: DarkPyonix/letify#76. **Update 2026-11-04 (#229)**: letify-link has shipped and is the default backend [provisional]; iroh stays behind its feature for one release [provisional], then is removed (follow-up issue). **Update 2026-11-27 (#1163)**: done. The iroh backend, its `iroh` feature and the `EMBER_TRANSPORT_BACKEND` selection are removed [user, 2026-11-27: "iroh 백엔드 당장 지워서 develop에 머지해"]; letify-link is the only backend.

**Previous design.** D8 and `FR-N2`: `darkpyonix.dev` ran an iroh-relay (`relay.darkpyonix.dev`) and an address directory, and iroh's QUIC hole punching fell back to that relay.

**Why.** No relay VPS has to be run, paid for or defended. TCP is tried first, so the transport works on networks that block UDP, where iroh can only reach the relay.

**Consequences.**
- Relayed throughput is capped by the uplink of the main server.
- The main server must be reachable by every device: a public IP, or port forwarding, UPnP or PCP. It also does public-address discovery (the STUN or QAD role) for the devices.
- A device pair that cannot connect directly and cannot reach the main server has no path. There is no public fallback relay.
- The `darkpyonix.dev` hub keeps browser ash sharing and the pkarr rendezvous (account directory); it no longer relays Ember traffic once the swap is done.
- Switching is staged: both transports exist behind `FR-N5`, and the swap uses version negotiation so devices on either side keep working during the rollout.

**Rejected.** Running `relay.darkpyonix.dev` as a separate relay VPS (the previous design). Deleting the iroh backend in the same release that makes letify the default *[provisional]*: one release of overlap keeps a rollback path.

**A device with no hub meets the server at the server's own relay** *[leader 승인 2026-12-28, #898]*. The owner pays for no hosted relay, so a phone outside the LAN must reach the server through something the server itself runs. The main server keeps a standing request at its own relay for every device it allows, under a fixed published token, and a device that has only the server's peer id and relay URL asks the relay for the server under that token (SPEC `FR-N9`). The owner forwards one TCP port at most, the relay port (7443). The relay sits on the server's computer, so this reaches exactly the servers a forwarded direct port would reach; it is chosen because one default port then serves nodes and devices, the device setting is a name that survives restarts, and no second port or variable is needed. Rejected: (1) changing letify-link so that a relay hands a request for its own id to a local acceptor: it needs a new pin and a protocol branch in a library we do not own, for what the existing pairing protocol already does with two requests (kept as a note for the letify side, not filed); (2) a rendezvous over the hub for devices: the phone would need a hub account and token before it can reach its own server, and the hub mailbox adds seconds to every dial; (3) a fixed direct port alone (`EMBER_TRANSPORT_LISTEN`, #866): it works, but it is a second port to choose and forward and its address must be an IP. Not solved by any of these: a server behind carrier-grade NAT with no forwardable port. That case needs a computer both sides can reach, which D36 decided not to host; an owner in that position needs a network that gives the server a reachable port (an IPv6 address, a VPN of their own, or a cheap host running the relay role, which is not built).

**Main server defaults** *[leader 승인 2026-12-28, #229]*. The relay and the address observer start with the server on port 7443 (TCP and UDP), overridable by environment; nodes read the relay URL from the main server's hub device record first, with `EMBER_RELAY_URL` as the explicit override; `derive_relay_url` and the `relay.<host>` derivation are removed from `ember-hub`.

**Punching with letify-link's public driver** *[provisional, #10, leader and the letify infra side, 2026-11-22 and 2026-11-23]*. Ember pins `letify-link = "=3.1.0"` from crates.io and runs every punch with its public driver, `letify_link::driver` (TCP simultaneous open first, UDP beside it, the offer and answer over Ember's existing rendezvous, `SignalAdapter`). Ember's module `drivers/ember-network/src/transport/letify/punching.rs` only routes the driver's rendezvous messages, chooses the options and puts the punched path into the peer's session: on the dialing side the punch (`driver::punch` as initiator, then `Punched::vet`) is a candidate of the same path manager as TCP and the relay, and on the answering side every punched path goes to the acceptor (`Punched::accept_with`), so admission and revocation (`FR-N3`) are unchanged and the relay is used only while no direct path is live. `driver::punch_session` is not used: it opens a session of its own, which would be a second session to a peer that already has one over the relay, and its responder drops a path that joins a live session. The relay fallback stays in Ember: a `PunchError` fails only the punch candidate, and the relay candidate (`RelayDialer`) keeps or redials the relay. This fulfils the infra side's earlier advice not to reimplement the driver in Ember: the stand-in driver written for 3.0.5 (`punch_driver.rs`) is gone. Rejected: (1) keeping the git rev pin (c66d017a) or letify's develop head: a published release is what letify supports; (2) copying letify's private `op_punch`, and later keeping Ember's own stand-in once a public driver shipped: a second copy of the punch drifts; (3) `punch_session` as the whole dial (punch first, relay after a failure): every relayed peer would wait the punch window (about 6 s) for its first byte, against `NFR-N1`'s 1.5 s. The driver classifies a NAT only with three STUN servers; an Ember endpoint has one QAD observer, so it passes its observed public IP (`PunchOptions::public_ip`) and no observers, and each socket is offered on that IP with its bound port. **The letify signalling Worker as an auxiliary rendezvous** *[user, 2026-11-23, ember#10: "써도 된다고"; on by default, leader 2026-11-23]*. Ember uses the Worker at `letify.darkpyonix.dev` through letify-link's own client (`letify_link::signal::SignalRendezvous`, User-Agent `ember/<version>`) to carry the punch exchange, for the short waits of one connect only (`drivers/ember-network/src/transport/letify/worker.rs`). The dialing side wakes the peer with an 18 byte message (kind 0xEB, 0x01, a random nonce) through Ember's own rendezvous, the hub's pkarr mailbox, after the Worker accepted its first offer; the peer, if it admits and watches the dialer, polls the Worker for at most one punch. A Worker failure falls back to the punch over Ember's own rendezvous in the same dial, a 429 keeps the Worker unused for its Retry-After, and the relay stays Ember's own. `EMBER_LETIFY_WORKER_RENDEZVOUS=0` turns it off. Concurrent Worker punches share one letify-link `Demux`, created on the first exchange and dropped with the last, instead of running one at a time *[leader 승인 2026-12-28, leader, 2026-11-23]*; `Demux::accept` is not used, because every answered exchange is named by a wake-up and catching other senders would be a standing wait. Why: the Worker delivers in long-poll time and keeps the punch messages out of the 200 byte mailbox, and it still works when the main server or its relay is down while the hub is up. Rejected: a standing Worker wait (`/recv` all day, or `/ws`), because it spends the free plan for every idle device; an Ember client of the Worker, because letify ships one; off by default, because the leader chose on (2026-11-23). **On by default** *[leader 승인 2026-12-28, leader, 2026-11-22]*: with no `EMBER_LETIFY_OBSERVER`, the public IP is observed through the main server's relay host on UDP 7443 (the default observer port, pinned to the relay's id), so punching needs no setting; `EMBER_LETIFY_UDP_PUNCH=off` turns it off, a dial to the main server itself never punches, and after a failed punch the next offer to that peer waits 30 s, doubling up to 5 minutes. An endpoint with no relay of another endpoint and no observer punches nothing, which keeps loopback setups without a main server as they were.

### D37: The server API is authenticated by device key and local token

**Decision.** [user, 2026-11-06, relayed by the supervisor for issue #338: the model is "기기 키 + 로컬 토큰" (device key plus local token)] Three parts, applied to every HTTP and WebSocket route of the server:

1. A remote device authenticates with its letify-link device key (the Noise IK handshake). A revoked device is dropped within one heartbeat (`FR-N3`, #229).
2. The app and tools on the same computer authenticate with a token file in the data folder, mode 0600. The server creates it if it is missing. The app reads it and sends it as a header.
3. Origin and Host checks are added on every route. Loopback alone is no longer trusted.

A request that fails is answered with 401, and tests fix this (`FR-S9` to `FR-S11`, `FR-N7`). Status: built. P1 (token file, middleware, Host and Origin, CDP nonce) #342, P2 (client and app header) #347, P3 (remote device path, `fr_n7_*`) #361, and #368; CI runs the `fr_s9_*`, `fr_s10_*`, `fr_s11_*` and `fr_n7_*` tests.

**Why.** The server API trusted whoever reached `EMBER_LISTEN`, so any local process, any web page that opens a WebSocket to loopback (browsers apply no CORS to WebSockets) and, on a non-loopback address, the whole LAN could use every route, including agent exec, session input and terminal input.

**Consequence and owner decision [user, 2026-11-06, relayed by the supervisor: "지금은 전체 권한, 범위는 나중에" (full authority for now, scope later)].** A device admitted by the gate is trusted with the server user's full authority in v1. It can create a session and run an agent shell as the server user; that shell can read `<data dir>/server-token` and use the local door, including `/api/devices`; it can also reach `POST /api/computers`, the MCP registry and `/api/accounts`. The trust model is that of an SSH key: every admitted device is assumed to be the owner's own. So the split between the local door and the remote door guards against browsers, other local processes without the token and unadmitted peers, not against an admitted device. A per-device scope (for example read-only or chat only) is a later step, tracked in #366. Revoking a device closes its connections and refuses new ones, but sessions it created keep running (v1 allowed: there is no `created_by` column and the sessions belong to the server user; follow-up #369). Found by the P3 review of #338. [provisional] The same hole is open to any process that runs as the server user, a prompt-injected agent included: mode 0600 stops other OS users, not the server user's own processes. None of the options in #338 closes it; it needs agent sandboxing, an OS-user split or an owner-presence check, and is tracked in its own issue (#784; decided below under "Owner presence").

**Non-loopback owner listener.** [leader 승인 2026-12-28] (leader, 2026-11-13) The owner listener (`EMBER_LISTEN`) speaks plain HTTP, so on a LAN address the bearer token crosses the network in clear. The server therefore refuses to start when `EMBER_LISTEN` is not a loopback address (`0.0.0.0`, `::`, a LAN address, an IPv4-mapped IPv6 address) unless `EMBER_ALLOW_NON_LOOPBACK_LISTEN=1` is set, and logs a startup warning when it is set. Remote devices are meant to come in through the transport door, which checks the device key. This matches the guest door's `EMBER_GUEST_LISTEN_ALLOW_REMOTE`. Rejected: a warning alone (an accidental `0.0.0.0` would expose the token silently in logs nobody reads); removing the option (some owners run behind a TLS proxy or on a trusted host-only network). Tests `fr_s10_non_loopback_listen_*`.

**Keys at rest (FR-S13).** [leader 승인 2026-12-28] (leader, 2026-11-13, #784 answer 6) `secret.key`, `transport.key` and device keys go to the OS keystore where available (Keychain, DPAPI through the Credential Manager, Secret Service), with the 0600 file as the fallback and the residual risk written in the install guide. One cross-platform crate (`keyring`) is used instead of per-OS crates. The default is `auto`, because a headless Linux server has no Secret Service and must still start. Rejected: keystore only (headless servers could not start); keeping files only (a copied data folder carries every key).

**Rejected.** Loopback trust alone, which is today's model and is documented in `docs/guide/en/install.html` as "anyone who can reach `EMBER_LISTEN` can use every route"; a per-process secret; session tokens only. The issue lists the last two as options and gives no reason against them, so none is recorded here.

**Per-device scope (#366, `FR-N8`).** [provisional, 2026-11-13, follow-up of the owner's "범위는 나중에"] Every admitted device carries a scope, set by the owner. The scope is checked on the transport door only, per route family, by a middleware that knows the calling device's peer id. A refused call is answered with 403 and `{"code": "scope_denied"}`. The scopes:

- `full` (the default, and every existing row after the migration): every route the transport serves, which is today's behaviour.
- `read_only`: `GET` and `HEAD` on the route families sessions, projects (git included), accounts, agents, providers, usage, search, channels, schedules, a2a, computers (metrics, ports, list), transfers, hub, health, mcp, browsers, teams, push, guest-door and whoami. Never: any other method; an owner route (`FR-S12`); the server token file and `/api/server-token/*`; terminals (`/api/computers/{id}/terms/*`, `/api/a2a/terminal/*`), whose attach is a `GET` WebSocket that takes input; the IDE launch and its relay (`/api/sessions/{id}/ide`, `/api/computers/{id}/ide/*`), which hand out a code-running editor; a computer's editor settings (`/api/computers/{id}/editor/*`), which can hold credentials; file contents (`/api/computers/{id}/fs/*`, `/api/transfers/received/*`); the browser view, input, CDP and agent-config routes; the Antigravity hook; `/api/chatgpt/*` sign-in material; `/api/devices`. `chat_only` reaches none of these either.
- `chat_only`: an allow-list. `GET /api/health` and `GET /api/whoami`; `GET /api/sessions` and `GET /api/sessions/{id}`, `/events`, `/usage`; `POST /api/sessions/{id}/messages`, `/interrupt` and `/questions/{qid}/answer` on an existing session; `GET /api/push`; `GET /api/channels`, `GET /api/channels/{id}`, `/messages` (and posting to it), `/feed`, `POST /api/channels/{id}/read`, `/mentions/preview`, `/questions/{qid}/answer`. Not session create, fork or patch, not approvals or approve-all (an approval runs a command), not channel create, invites or guests, no shells or terminals, no fs, no IDE, no tokens, no devices.

Anything a scope does not list is refused, so a route added later is closed to scoped devices until it is placed in a family. The scope is set only by the owner, on the local listener with the server token: `PATCH /api/devices/{peer_id}` `{scope}`. The devices router is never served on the transport, and the middleware also refuses `/api/devices` and `/api/server-token/*` to every scope below `full`, so a device cannot raise its own scope.

**What scope does not protect.** A `chat_only` device still talks to agents, and an agent runs with the server user's authority under D37, so a message can ask the agent to run a command. The scope removes the device's direct doors (shells, fs, tokens, new sessions), not the agents' own reach; that needs the agent sandboxing tracked with D37. `read_only` exposes everything the server can show, transcripts included.

**Rejected.** Per-route grants chosen by the owner (too many routes to present; three fixed scopes cover the asked cases). A deny-list for `chat_only` (a new route would be open by default). Checking the scope in each handler (every handler would need the caller; one middleware on the transport door keeps the local door unchanged).

**Owner presence (#784, `FR-S12`).** [provisional] (leader, 2026-11-13) The hole left open above (a process of the server user, a prompt-injected agent included, reads `server-token` and calls any route) is closed in three parts, options 1, 3 and 4 of #784: the agent sandbox hides the data folder (option 1, `FR-A11`, not in this entry), the routes that matter need owner presence (option 3), and the server token becomes the non-owner credential of the local door, the local equivalent of a scope below `full` (option 4). This entry is options 3 and 4. Status: built, with the server side in `ember-units/ember-server/src/owner/`, the app's claim screen in `ember-units/ember-client/src/app/ui/cr/owner_claim.rs` and tests `fr_s12_*`; the mode is enforce by default (`FR-S12`).

- **Owner routes.** A route is an owner route when it grants authority, admits a party or changes a secret. One table, `ember/server/src/owner/routes.rs`, classifies every route of the server and both doors read it. Tier 1: tool approval (`POST /api/sessions/{id}/approvals/{aid}`, `PUT /api/sessions/{id}/approve-all`, `POST /api/channels/{id}/feed/{aid}/answer`); every method on `/api/devices`; account changes (`POST` and `DELETE` on accounts, `default`, `check`, `clear-limit`, every non-GET under `/api/chatgpt/`); `POST /api/computers`, `DELETE /api/computers/{id}`, all of `/api/computers/enrol-codes`, `POST /api/hub/devices/{id}/computer`; `POST /api/server-token/rotate`. Tier 2 (leader answer 2, gated now): every non-GET hub route and `GET /api/hub/link` (a pending link's code, *[leader 승인 2026-12-28]*), MCP writes, `PUT /api/agents/{agent}/settings`, `PUT /api/a2a/settings`, `PUT /api/browsers/{project}/egress`, channel invites, guests and allowances. Not owner routes: reads, messages, session create, terminals, fs, the IDE, schedules and question answers. The reason is that an unsandboxed agent already has a shell and a sandboxed one has no token, so gating them buys nothing and costs every client. Question answers stay ungated by the leader's answer 2.
- **The owner key.** `eok_` plus 32 random bytes in hex, minted per claim. The server keeps only its SHA-256, in memory. The holder keeps the key in memory. It never reaches a file, a log, a query string, an argument or an environment variable, because the app starts child processes that would inherit a variable. It is sent as `X-Ember-Owner` beside the bearer token. Missing or wrong: 403 `{"code": "owner_required"}`. It is 403 and not 401 so a client does not take it for a bad server token and re-read the token file in a loop.
- **The claim.** A unix socket `<data dir>/owner.sock`, mode 0600, removed at stop: the first local IPC in Ember (on Windows a named pipe, below). One connection is one claim, and the key lives while that connection stays open. There is no timer and no refresh. A server restart voids every key; an app exit or crash voids its own. On each claim the server checks the peer credentials (the same user) and walks the peer's parents: a claimant inside the server's own process tree (agents without a shim, the local terminals) or under a session shim gets no key, and neither does a process the table does not show.
- **Strict by default (leader answer 1).** Every claim is confirmed once. The server prints a one-time code on its console, and the claimant sends it back (three tries, 120 seconds). A later claim can instead be approved by an app that already holds a key: holders are told about each pending claim and each granted key over their claim connection, so a foreign claim is visible. `EMBER_OWNER_CONFIRM=off` is the explicit opt-out: the peer checks alone grant the key (best effort).
- **Headless.** `ember-server owner <verb>` (`approve`, `approve-all`, `devices list|add|rm|scope`, `enrol-code`, `rotate-token`, `accounts add`, `call <METHOD> <path> [json]`) claims a key over the same socket for one call. It refuses to run when standard input is not a terminal. The cost is that it does not work in Ember's own terminal panel, which is a process tree the server made. The offline `ember-server rotate-token` stays: it needs only file permission and no running server.
- **The transport door (leader answer 5).** A device sends no owner key: its device key is the credential (`FR-N7`). An owner route needs scope `full` there, and `Scope::allows` refuses every owner route to a narrower scope whatever its allow-list says. Device management, the token, hub admin and enrol codes are served on the local listener only, so a `full` device approves tool calls but does not manage devices; that needs the owner key.
- **Voiding (leader answer 7).** A voided key loses its future authority only. Sessions it approved things for keep running and stop only on an explicit stop, because stopping is interrupting. #369 (`created_by`) is untouched.
- **Warn by default for now.** [provisional] (leader, 2026-11-13) Until the app ships its claim, the default mode is warn: an owner route called with the server token alone is logged and served. `EMBER_OWNER_PRESENCE=enforce` turns the refusal on (403 `owner_required`). Enforce becomes the default in a later one-line change, once the app claims a key. So today the protection is opt-in, and the issue's attack is closed only on a server started with `enforce`. **Update [leader 승인 2026-12-28] (2026-11-22, #784, commit 22e9b1ab, PR #1004):** this later change has landed. Enforce is the default on unix and Windows, and `EMBER_OWNER_PRESENCE=warn` is the opt-out.
- **Windows.** [provisional] (leader, 2026-11-13, #815) The claim door on Windows is a named pipe, `\\.\pipe\ember-owner-<hash>`, where the hash is the first 8 bytes of the SHA-256 of the lower-cased canonical data dir. A hash and not the path, because a pipe name has no folder to live in and must not carry a backslash; lower case, because Windows paths ignore case. The pipe's DACL is protected and has one entry, the server's user (`D:P(A;;GA;;;<SID>)`), because the default pipe DACL lets Everyone read. It refuses remote clients (`PIPE_REJECT_REMOTE_CLIENTS`), because a pipe is reachable over SMB by default. The first instance is created with `FILE_FLAG_FIRST_PIPE_INSTANCE`, so a second server on the same folder, or a process that took the name first to answer the app in the server's place, makes the bind fail instead of sharing the name. The claimant's pid comes from `GetNamedPipeClientProcessId` and its token user is compared with the server's. The parent walk reads the process snapshot (`CreateToolhelp32Snapshot`) and, unlike the unix walk, ends at a parent that has exited: Windows keeps an orphan's parent pid and reparents nothing, and Explorer's parent has always exited, so the unix rule would refuse every app started from the desktop. A walk that returns to a pid it has seen has crossed a reused pid, so it also ends there as an exited parent; refusing it instead (the first version) refused the test process on the Windows CI runner about every other run. [leader 승인 2026-12-28] (this branch, 2026-11-14, #815) That is the same exit as daemonising on unix, and check 2 was never a boundary. The protocol, the confirmation and the key are the unix door's code, made generic over the stream. With the door in place a Windows server follows `EMBER_OWNER_PRESENCE` like a unix one: enforce by default, warn on request (`EMBER_OWNER_PRESENCE=warn`). `ember-server owner` and the client's `OwnerLink` (through `OwnerEndpoint`) claim over the pipe. What the DACL does not stop: a process of the server's user may create another instance of the pipe once the server has the first, as it may replace `owner.sock` on unix; it then gets a key only by relaying a code the owner typed, which the console code already bounds. Rejected: the path itself in the pipe name, with its backslashes replaced (any local user can list pipe names, so it would show the folder layout, and it can pass the 256-character limit); a TCP loopback port with a nonce file (any local user can connect, and the nonce is one more file an agent reads); keeping Windows in warn always (it left the owner routes open on Windows for good). A Windows or phone app also reaches owner routes over the transport as a `full` device.

[leader 승인 2026-12-28] (leader, 2026-11-13, confirmed) `POST /api/providers` and `DELETE /api/providers/{id}` are owner routes with the account family, because a provider row stores an API key and the address agent traffic goes to. Recorded by this branch, each [leader 승인 2026-12-28]: The reads beside owner routes (`GET /api/hub/link-codes/{code}`, the invite and guest lists) need the token only, by the rule that reads are not gated. The console code is printed for every claim, also when a holder could approve it, so a headless `ember-server owner` call works while an app is open. `ember/client` reports the two refusals through `ApiError::is_owner_required` and `is_scope_denied` on the existing `Status` variant, not through new variants, so the app's matches on `ApiError` keep compiling.

**What owner presence does not protect.** The parent walk and the terminal check are not boundaries: a process can daemonise out of its tree and allocate a pty. They stop the attack the issue names (read a file, call curl), and the console code stops an imitated app as long as the claimant cannot read the server's console output. A process that runs arbitrary code as the server user and is not sandboxed can still read or change `ember.db`, `secret.key`, `accounts/` and `transport.key` in the data folder with no API at all, or attach to the app. The boundary against that is the agent sandbox with the data folder hidden (leader answers 3 and 4: the shim sandbox where it works plus per-harness settings, Codex and omp recorded as partial, `agy/` and `ose-data` moved out of the data folder) and the OS keystore for the key files (leader answer 6). Both are separate work under #784 and are not built here.

**Rejected.** Running agents as a separate OS user (option 2 of #784; the leader's direction is "1 + 3 + 4, not 2", and the reasons written here are this entry's own, [leader 승인 2026-12-28]): it needs administrator rights at install on each OS to create the user and to switch to it for every agent start, and the agent CLIs' own logins and the owner's project files belong to the owner's account, so the second user either cannot use them or needs write access to them, which gives back what the split took. A best-effort claim as the default (peer checks only): an agent that leaves its process tree would pass it silently. Enforcing from the first release: the app has no claim yet, so every approval card and account screen would answer 403 until it does. Closing the owner routes on Windows before the named-pipe door existed: with no door, nothing could open them again (moot since #815). Gating only MCP and hub admin in tier 2: settings and invites grant authority or admit a party in the same way. Gating question answers: they carry no authority, and `chat_only` devices answer them on purpose. Letting a `full` device manage devices: one stolen device could then admit others. Stopping what a voided key started: closing the app would interrupt running work. A lifetime timer on the key: the open connection already is the proof of presence, and a timer adds a refresh path to get wrong. The key in an environment variable or a file: both are what the server token already is.

**OSE socket relay and connection token lifetime (C2, #458, #461).** [provisional] The server substitutes no token on the relay. The DarkPyonix manager on the session's computer runs the editor server with no connection token, and the client reaches it through the authenticated relay with the manager's launch ticket (D55, `FR-W4b`, `FR-W4c`).

### D38: Ember 에디터 = the functions of Code-OSS (OSE), the design of the mockup

**Decision.** [user, 2026-11-06: "내가 요구하는건 기능은 oss랑 동일하고 디자인은 목업인거란다 제발 좀 똑바로 일하자."] The Ember 에디터 window does everything Code-OSS (the OSE runtime the server starts) does, and looks like the mockup `.scratch/mockup-v8/editor.html` with `editor.css`: the island style of D25 (rounded island panels for the code area, tabs and tool windows, 40 px icon-only tool-window stripes, breadcrumbs under the tabs), with the light and dark tokens of the mockup's `style.css`. Function parity is tracked row by row in `docs/design/EDITOR-PARITY.md`.

**What went wrong, and the correction.** The leader's brief of 2026-11-05 read D23 as the design source for the window and had it drawn as a Code-OSS look-alike workbench (dark `#1e1e1e` chrome, the vendored Code-OSS CSS) in place of the island layout. D23 decides only *how the chrome is drawn* (rsx with the vendored Code-OSS CSS, built by script): it says nothing about the *design*, which is D25 and the mockup. `FR-L31` had been edited to say the island layout was replaced; that edit was wrong and is reverted by this decision. The Code-OSS CSS stays as the source of behaviour classes and tokens where the mockup uses the same widget; it does not set the look.

**Rejected.** A dark Code-OSS look for the window (the owner asked for the mockup). Leaving the island layout "as a later polish" (the owner's words are a requirement, not a polish item).

**Why.** The owner wants one product: the editor's behaviour is what developers know from VS Code, and its look is the same Ember design as every other screen. The keymap menu stays where `FR-L30` puts it (the ⋯ menu of the top bar).

### D39: A new computer joins with a one-time enrol code, not a pasted token

**Decision.** [provisional, session pZ proposal, needs supervisor confirmation] Adding a computer is a short flow: the server mints a one-time code, the user runs `ember-node enrol <code>` on the other machine, and the machine registers itself and, once the owner confirms it (D4, D5 below), appears online. The requirements are `FR-C1` (minting and storing the code) and `FR-C2` (redeeming and status), issue #491. These are the add-computer rows.

- The code is minted only from the local admin router (token-protected, never the guest door), is single use, lives at most 10 minutes, carries 244+ bits of randomness and is stored only as a SHA-256 hash. Redeem attempts are rate-limited per source address, and a used or expired code gets the same generic refusal.
- The existing hub device-link route (`GET /api/hub/devices`, `POST /api/hub/devices/{id}/computer`) stays the first step for devices already signed in to the account and needs no new server code. The code flow is for machines that are not signed in.

**Rejected** *[leader 승인 2026-12-28]*. Pasting a long-lived node token by hand (today's `POST /api/computers {name, url|peer, token}`): the token is long-lived, travels through chat or a clipboard, and is easy to leak. A reusable or non-expiring code, which is the same leak with a shorter string. Requiring every computer to sign in to the GitHub account first, which fails for headless machines.

**Why.** A code that dies after one use and ten minutes leaves nothing worth stealing, and the server never keeps it in a form that can be replayed.

**Confirm at join (leader approval 2026-11-06).** [provisional, 2026-11-06, leader approval relayed by the supervisor; owner confirmation pending] The independent review of #523 (issue #526) found that a hostile or confused node that redeems a code would get what D37 grants (file read, agents, so remote execution) with no owner act. The door design memo (`.scratch/pz/enrol-door-design.md`) answers it, and the leader approved these decisions. The labels D1 to D13 are the memo's.

- **D4, D5: the owner confirms every enrolment.** A redeemed code makes the enrolment `awaiting_confirmation`. The app shows the machine's reported host name and the observed address next to the owner-chosen name. The server mints the node token only when the owner presses confirm, and delivers it once. The owner can deny. An unconfirmed enrolment expires 10 minutes after the redeem (equal to the code lifetime).
- **D3: the credential is server-minted and released after confirm.** The redeem answer carries only `{enrol_id, poll_secret}`; the node polls with the per-enrol secret and receives the token once.
- **D1, D2: the enrol door is its own listener**, `EMBER_ENROL_LISTEN`, default OFF, with `EMBER_ENROL_PUBLIC_URL` in the printed command. When the door is off the mint answer says `door: off` and prints no command.
- **D6: limits.** A global failure cap of 60 per 10 minutes across all sources, door limits of 5 per second with burst 10, 8 in flight, 32 connections and a 4 KiB body, all in a configurable struct.
- **D9: `ember-node enrol` asks before it redeems** (prompt unless `--yes`). A server address outside the private ranges needs `--allow-http` to use plain http; plain http on a private LAN is allowed. Both the node and the app warn that plain http exposes the code on the network.
- **D10: no enrol over the transport.** A machine that already has a device key uses the hub device-link route.
- **D13: the node keeps its credentials in `enrol.json`** (0600, in its state dir); `EMBER_NODE_TOKEN` wins when set.
- **D11 [provisional, pT/pX].** Replaced by `FR-X9h`: a computer is registered by its transport peer id, so the server proposes no address or port; the observed address is only shown to the owner.
- **D7: the credential is delivered sealed** (`FR-C2d`, #540) [provisional] (leader task, 2026-11-13; owner confirmation pending). The node sends a one-time X25519 public key in `node_public_info.enrol_key`; the door seals the node token to it (X25519, HKDF-SHA256, ChaCha20-Poly1305) and never sends it in clear. Why: over plain http a sniffer holding the poll secret could read the token; now it can at most fetch a sealed credential it cannot open. Cost accepted: one new crate family in `ember-node` (`x25519-dalek`, `hkdf`; the cipher was already in the server), and a hand-assembled construction with no outside review. A node that sends no key is refused at redeem and a node refuses a token in clear: there are no deployments to keep working, so no cleartext path stays in the code. Rejected: accepting keyless nodes in clear for compatibility (nothing to be compatible with, and a downgrade path); TLS on the door itself (certificates on a LAN address are the owner's problem either way, and the door stays a plain listener behind the owner's proxy); the HPKE crate (a larger dependency for one message). An active attacker can still swap the key when the command is run without the pin; TLS in front of the door stays the owner's duty.
- **D8: the server proves the pinned identity before the node asks for a credential** (`FR-C2j`, #541) [provisional] (leader task, 2026-11-13; owner confirmation pending). The server's identity is its Ed25519 transport key, loaded for the enrol flow whether or not the transport is on, so the minted command always carries `--server-fingerprint <64 hex>`. The redeem answer carries the id and a signature over the enrol id and the node's one-time key; the node checks the signature and the pin before it polls, and stops with nothing asked for and nothing written on a mismatch. Why: the earlier pin compared an id the server merely stated, after the credential was already delivered, so a rogue server that knew the real server's public id passed the check. Signing the node's own key also ties the seal of D7 to the pinned server: a swapped key is detected. Rejected: an identity only when the transport is on (the default server would print no pin), a separate enrol identity key (a second fingerprint), and checking only at the delivery (the rogue server would already have chosen the token). What remains: a command run without the pin is trust on first use, as before.
- **Later, not v1.** D12 door auto-close is built and is the default; `EMBER_ENROL_AUTO_CLOSE=0` opts out (`FR-C2l`, #539) [leader 승인 2026-12-28] (leader, 2026-11-13): there are no production deployments to protect, so the safer door is the default; rejected: opt-in only (an owner who forgets it leaves the door open), and a door that is never bound (the node then has nothing to redeem at).
- **The node may cancel its own enrolment** (`FR-C2m`, #617) [leader 승인 2026-12-28] (leader, 2026-11-13). `DELETE /enrol/status/{enrol_id}` with the poll secret, verify first, the poll's limits and 404; it moves only `awaiting_confirmation` to `expired`. Why: a node that gives up must not leave a request the owner may confirm by mistake. Cost accepted: one more public route on the door, and a state change reachable without the owner (only by the holder of the poll secret, and only toward refusing). Rejected: no route (the owner must deny by hand), and a new `cancelled` state (the app would need a new view for the same outcome as `expired`). The v1 residual risks are documented in `COMPUTERS.md` and `FR-C2j`.

**Rejected at this step.** Releasing the credential at redeem time (a hostile node would have it before any owner act, and a sniffer who wins the redeem would hold it). Holding the redeem request open until the owner clicks (it runs into the request timeout and the in-flight cap, and one valid-looking redeem could pin permits). A node-chosen token (the node would send a secret that controls itself to a server the owner has not confirmed, and a rogue server at the URL would collect a working key to the node). Option (b), enrol over the `FR-N5` transport (it weakens the rule that every transport caller is authenticated, and the machines it would serve already have a device key and use the device-link route). A shared listener, a `/enrol/*` prefix on the guest door (it would stay open as long as the guest door, mixes two audiences and two proxy setups, and a guest-door bug would reach enrol).

**Server peer id in the delivery (C3b).** [provisional, 2026-11-06, leader approval relayed by the supervisor; owner confirmation pending] The `joined` answer carries the server's public transport peer id when the transport is on, and omits the key otherwise. It is public, so it is not a `Secret`. The node cannot verify the server, so the value is trust on first use and must not widen the node's reach unchecked. (Since D8 above, #541: with the pin the node does verify the server, at the redeem answer, and the id in the delivery is accepted only when it equals the proven identity; "trust on first use" describes a run without the pin.) Node rules, required and tested: R1 pin first (`--server-fingerprint` from the app's command is compared before anything is written; a mismatch aborts and writes nothing; the pin the app puts in the command is the FULL 64-hex server peer id, because the 16-hex short form is only 64 bits and a determined attacker can grind a key with a chosen prefix: the short form is accepted when a person types it, with the notice "short pin: 64 bits", and is for screens, not for commands) [supervisor, 2026-11-06, security-strengthening correction of the first R1 text]; R2 no pin means no automatic trust (the node asks, and non-interactive use needs `--server-fingerprint` or `--trust-unverified-server`); R3 verify, then write `enrol.json` and `allowed-peers` together, shape-check the id, add that one id only; R4 the node prints what it will allow.

**Rejected for the peer id.** A signed delivery: the node has nothing to verify the signature against, so it is the same trust on first use. Adding the delivered id to `allowed-peers` automatically: it widens the node's reach (the transport crosses NAT through relays) on an unauthenticated value. The id in the redeem answer: it widens an unauthenticated answer for little gain; it can be added later with its own test.

**Status.** `FR-C1` (admin side and redeem core) is built and merged (#523); `FR-C2` and its parts `FR-C2a` to `FR-C2k` are specified and approved, not built (issues #491, #526).

### D40: The Gemini CLI is a harness through the ACP adapter

**Decision.** [user, 2026-11-06, option "(a) Gemini CLI 어댑터 추가" chosen by the owner] Ember adds the Gemini CLI as a harness on top of the generic ACP adapter (`ember/server/src/agents/acp.rs`, issue #53). The mockup's Gemini card and the Home chip stay. Until the adapter is verified against the real CLI, the app shows the card as "preparing" (준비 중입니다). The requirements are `FR-A10` to `FR-A10g` (issue #53).

- [leader 승인 2026-12-28] The harness is an ACP agent named `gemini` with a built-in preset (command `gemini`, ACP flag per `SPEC.md` "Gemini CLI facts"), not a new protocol adapter. This keeps `FR-A3`: adding the agent needs a preset only.
- [leader 승인 2026-12-28] Authentication stays the user's own: Ember never stores or reads Gemini credentials.
- [leader 승인 2026-12-28] Usage limits come from the CLI and its documentation, never from an Ember estimate.

**Rejected** (the owner chose adding the adapter over each of these). Removing the Gemini card from the mockup and the Home chip. Keeping the card as a permanent "preparing" placeholder with no adapter behind it.

**Why.** The owner wants Gemini in the harness list as a working harness, and the ACP adapter already exists, so the cost is a preset plus verification.

**Owner and leader decision, 2026-11-06 (option "(c) 카드 유지 + API 키·엔터프라이즈 전용" tag [user, relayed by the supervisor]).** Research found that Google's Gemini CLI announcement says that since 2026-06-18 the Gemini CLI no longer serves Google AI Pro, Google AI Ultra and free-tier individual accounts (replaced by the Antigravity CLI, `agy`); Enterprise Code Assist licences and API-key authentication are stated as unaffected, and Vertex AI is not addressed. Sources, read on 2026-11-06: <https://github.com/google-gemini/gemini-cli/discussions/28017> (announcement of 2026-06-18) and <https://9to5google.com/2026/06/17/gemini-cli-code-assist-shutting-down/> (consumer accounts only, shutdown on 2026-06-18). The decision: the Gemini card stays, it is marked as for API-key and Enterprise (Code Assist) accounts only, and a user with an individual account is pointed to the Antigravity harness (D14). The adapter authenticates with an API key (and Code Assist) over the ACP adapter; "Login with Google" for individuals is not supported. This narrows the earlier choice "(a) Gemini CLI 어댑터 추가": the adapter is still built, for the accounts the CLI still serves. Rejected: building the adapter around "Login with Google" for individuals (the CLI does not serve them); removing the card; merging it into the Antigravity card.

**Status.** Specified only (`FR-A10`, Draft; issue #53). Not built.

### D41: GitHub is the first integration, read through the session computer's own gh

**Decision.** [user, 2026-11-06, option "(GitHub부터)" chosen by the owner for #498] The home screen's 연동 area starts with one integration, GitHub, in the November scope. Calendar, chat and mail integrations stay specified only (`FR-L23`).

- [user] The GitHub card shows what can be read now: the number of repositories, open pull requests, reviews waiting for the signed-in account, the CI pass rate of the last runs on the default branch, and the work a CI failure can start (a routine linked to a failing CI, `FR-L25`).
- [provisional] Authentication is the `gh` login on the computer that runs the project's sessions, the same path the 버전 관리 screen uses (`FR-G8`). The card stores no GitHub token, and Ember has no OAuth flow of its own (the GitHub tool set of `FR-S14c` uses a token connected on the server); when `gh` is missing or signed out the card says so and offers no connect button that would pretend otherwise.
- [leader 승인 2026-12-28] The server answers from `gh` output on demand with a 90 second cache and one request in flight, never from a background poll. A value `gh` cannot give is null and the card shows "알 수 없음", never an invented number.
- [leader 승인 2026-12-28] Text that comes from GitHub (repository names, account names) is untrusted: it is cleaned of control characters and cut before it is shown; titles and bodies are not part of this card.

**Rejected.** Building the calendar, chat and mail integrations first (the owner chose GitHub). An Ember-owned GitHub OAuth app that stores tokens on the server (a second credential store, and the user's `gh` login already covers it). A demo-only card with invented connection state (`NFR` "no value is invented").

**Why.** GitHub data is already reachable through the same `gh` path as the pull request screen, so the card costs an API and a view, not an identity system.

**Status.** Specified (`FR-L35`, `FR-G13`, #498). The server API is in progress; the card is built by the Home owner against it.

### D42: Per-node OSE deployment for the Ember editor

**Decision.** [provisional, #457] When the Ember editor opens a session whose computer is a registered node, the OSE runtime (`dpx-ose-server`) runs on **that node**, run and supervised by the DarkPyonix manager on it, which `ember-node` asks for a launch (D55, `FR-W4a` to `FR-W4c`), not on the main server against the project mount.

- [provisional] `ember-node` starts no OSE and keeps no connection token file: the manager runs the editor server on a 0700 Unix socket with no connection token and installs its extensions (D55). On a launch `ember-node` checks the folder against its allowed roots (`PathPolicy`) and returns the manager's path, a launch id and a ticket (`FR-W4b`).
- [provisional] The node serves no HTTP route (D58): it takes `OseLaunch`, `OseRelay`, `OseExtensionInstall` and `OseExtensionRemove` as work over `ember.work.v1`, and a relay joins the bytes to the manager's endpoint without rewriting them (`FR-W4b`). The manager token stays on the node.
- [provisional] `ember-server` serves `GET /api/sessions/{id}/ide`, `GET /api/computers/{computer}/ide/relay/{launch_id}` and the extension routes under `/api/computers/{computer}/ide/extensions`, and carries them to the target computer's `ember-node` as that work (`FR-W4c`). The editor client always connects to the main server's `/api/computers/{computer}/ide/relay/{launch_id}` and never holds a node credential or dials a node directly.

**Rejected** *[leader 승인 2026-12-28]*. Option (b), running one OSE on the main server against the project mount (`ember/server/src/computers/mount.rs`):
1. The project mount exists only while a Claude Code turn is live (`COMPUTERS.md` "Project mount / When"); opening the editor on an idle Claude session, a Codex session, or a server built without `mount-nfs`/`mount-fuse` finds no mount at all.
2. Language servers (`rust-analyzer`, `pyright`, `tsserver`), formatters, linters and build tasks spawned by the OSE extension host would execute on the main server's CPU, OS and toolchain instead of the node where the project's compilers, virtual environments and SDKs live.
3. The project mount has a 1 s attribute/listing cache (`EMBER_MOUNT_TTL_MS`), no file-watcher change feed (`inotify`/`FSEvents` do not cross the mount), no exclusive rename, and is not compiled or verified in CI.

**Why.** Running the OSE on the node puts `remoteFilesystem`, native file watching (`fs.watch`), language servers and extension hosts on the same machine and filesystem as the project and the node's persistent terminals (`§P`), while the server relay keeps authentication, device revocation (`FR-N3`) and the guest-door exclusion (`FR-T14`) at one boundary.

**Status.** Built as D55 and D58 changed it: the launch and the relay are work over `ember.work.v1` that ends at the DarkPyonix manager (`FR-W4a` to `FR-W4c`). Update of 2026-11-15 *[provisional]* (#896), replaced by D55: the node runs no `OseManager` and substitutes no token. Not verified: a real Code-OSS runtime on a node, and a second computer. Node file watching (#460) was parked under this decision, because the node's OSE watches its own files; the leader reopened it on 2026-11-15 *[leader 승인 2026-12-28]* for what goes through the server's own relays, not for the editor (`FR-W4d`).

### D43: Hot exit in the Ember 에디터 window writes its backup while the window is open

**Decision.** [provisional, 2026-11-15, #744; replaces the deferral of #451] The Ember 에디터 window implements Code-OSS hot exit (`files.hotExit`: unsaved buffers kept when the window closes and restored when it opens) as `FR-L31.6a`. The dirty buffers are written to a per-device backup file beside the prefs, one per computer, project and folder for each app process, 200 ms after the last change and no later than 1 second after the first change not yet written, and again on the exit path of `FR-L31.1`. When the window opens for the same computer, project and folder, the buffers are put back dirty with `EditorSession::restore`, the building block #451 added for the reconnect. A backup older than 30 days (`Prefs::hot_exit_backup_days`) is dropped.

**Rejected** *[leader 승인 2026-12-28]*. (1) Waiting for a close hook, the decision of #451: compose-rust v0.0.10 has a close-request event for the `Window` nodes of the multi-window mode only, the editor window is the single window of the HTML mode, and a quit ends the process inside the toolkit's run loop. A hook would still not cover a kill or a crash. (2) Writing the backup only on close (the 에디터 닫기 menu item and `shutdown`): most quits would lose the edits while the feature looked present. This was reason (1) of the deferral and still holds. (3) Writing on every keystroke, reason (2) of the deferral: the write is debounced instead, one write per pause in typing, which is what Code-OSS's backup service does (it backs up while the editor is open; hot exit only skips the save question). The clean-up point the deferral missed is the buffer becoming clean or closed, not the window close. (4) Keeping backups on the server: the buffers are the device's unsaved work, and Code-OSS keeps them on the machine of the window too. (5) Storing the disk text each buffer was edited from: only equality is needed to raise the conflict bar, so a length and a hash are stored.

**Why.** The owner rule of `FR-L31` and D38: the function equals Code-OSS, where unsaved work survives closing the window. Losing edits on a close is the most costly gap of the editor window, and the continuous backup removes the dependency on the toolkit.

**Status.** Specified and built in #744 (`FR-L31.6a`, Draft). Not verified in a real window. A close-request event for the single window would let the last second before a quit be saved; that is a toolkit request, not a blocker.

### D44: Extension webviews, custom editors and notebook outputs run in a platform webview inside the Ember 에디터 window

**Decision.** [user, 2026-11-13] Extension webview panels and webview views, custom editors, and notebook outputs that need HTML, JavaScript or widgets run in a platform webview inside the Ember 에디터 window, each contained to its own panel (`FR-E5`, `FR-E8`): WKWebView on macOS and iOS, WebView2 on Windows, WebKitGTK on Linux, Android WebView on Android. Each webview has its own secure origin and runs the extension's HTML under its own CSP; Ember bridges the VS Code webview API (`postMessage` both ways, `asWebviewUri` and local resources limited to `localResourceRoots`, state, `retainContextWhenHidden`). The window composes each webview into the editor layout at its panel's rect and z-order. The toolkit node that hosts a platform view is compose-rust's (p1A, `.scratch/leader/native-webview-plan.md`); Ember owns the bridge, the composition and the requirements (`docs/design/EDITOR-WEBVIEWS.md`). D9a is amended for this (extension content only); `NFR-L2` still holds for the launcher and the conversation UI.

**Rejected.**
1. The #755 proposal (C+B): draw markdown, images and simple notebook outputs natively and send every other webview to "VS Code에서 열기". The owner: "확장 프로그램은 웹뷰 사용하는건데? 몰랐어?" and "VS Code에서 열기 >> 뭐래 확장은 웹뷰 쓰는거야". Extensions are written against the webview API; an editor that cannot run them does not have Code-OSS's function (D38), and a fallback to another IDE is not an answer.
2. Leaving webviews out (D, also in #755): contradicts D38 and FR-E5.
3. A webview for the whole workbench (VS Code Web inside the window): that is the VS Code target of D9a, not the Ember editor, and it would bring the JS engine into the workbench itself.

**Why.** Many extensions show their main UI in a webview (previews, dashboards, custom editors, notebook renderers). Code-OSS hosts them in sandboxed iframes with a per-webview origin; a platform webview per panel gives the same contract natively, while the workbench stays dioxus-compose.

**Status.** Decided by the owner; not built. Toolkit: compose-rust embedded native view (p1A; amending compose-rust INTENT C1 through an opt-in separate crate waits for the owner's OK). Ember: `FR-E8`.

### D45: Local secret files: swept at startup, redacted logs, a week of retention

**Decision** *[provisional, 2026-11-13, #521, #544]*. Files that hold or may hold a secret on the server machine follow two rules. (1) The agent stderr log of the session shim (`<shim dir>/<id>.log`) is written line by line through the upstream redaction without the 300-character cap, as a 0600 file in a 0700 directory. (2) A log of an ended shim is kept for 7 days and then removed when the next shim starts.

**Rejected** *[provisional]*. Leaving stderr raw and only restricting the mode (a log the owner pastes into an issue would carry a key fragment). Capping log lines at 300 characters like events (a debugging log loses the part that explains the error). Deleting the log with the shim (the log is needed after a crash).

**Why.** A SIGKILL skips every drop handler, so only a startup sweep bounds the life of a dead token. The redaction is a heuristic, so the mode stays private as well. Seven days covers a debugging session after a weekend and keeps the directory from growing without bound.

### D46: Workspace trust in the Ember 에디터 guards extensions, not the computer

**Decision.** [provisional, 2026-11-13, #450; basis: D38 "기능은 oss랑 동일하고 디자인은 목업"; owner confirmation pending] The Ember 에디터 window has Code-OSS's workspace trust (`FR-L31.18`): on the first open of a folder it asks whether the user trusts the authors of its files, remembers the answer per device for that computer and folder (a trusted folder covers the folders below it), and runs an untrusted folder in restricted mode with a banner.

What trust protects, in Ember as in Code-OSS: code in the folder is not run by the editor on its own. Extensions that have not declared `capabilities.untrustedWorkspaces` support (and those that depend on them) are not started, the extension host reports `workspace.isTrusted` as false, and run, debug and tasks are refused.

What trust does not protect. Under D37 agents and terminals run with the full authority of the server user on that computer whether or not the folder is trusted. An agent session or a terminal on an untrusted folder can still run its scripts, its git hooks and its build. Trust is not a sandbox and not a per-device scope (#366); the prompt says so in one sentence.

**Why.** Opening a cloned repository in an editor should not run its code by surprise; extensions such as language servers and task runners read settings and binaries from the folder, and Code-OSS guards exactly that path. Saying what is outside the guard keeps users from reading 제한 모드 as a safe place to run an agent.

**Rejected.** Always trusted (the state before #450): it runs a hostile folder's extension-driven code with no question. Applying trust to agents and terminals: that would change D37 and the agent model, and the agents' own harnesses have their own permission prompts. Keeping the answer on the server: trust is a judgement of the person at this device, as Code-OSS keeps it in its local storage.

### D47: Editor settings follow Code-OSS's scopes: user on the client, workspace in the folder, remote on the OSE server

**Decision.** [leader 승인 2026-12-28, #449; basis: D38 "기능은 oss랑 동일하고 디자인은 목업"] The Ember 에디터 window keeps settings where Code-OSS keeps them when it is connected to a remote, and merges them in Code-OSS's order.

- [leader 승인 2026-12-28] **User settings are on the client machine**: `<Ember data folder>/editor/User/settings.json`, with `keybindings.json` beside it (`AppConfig::editor_user_dir`). They are per device, like `prefs.json`, and apply to every project the device opens.
- [leader 승인 2026-12-28] **Workspace settings are in the project folder on the server**: `<folder>/.vscode/settings.json`, read and written through the OSE file channel. They travel with the repository, so VS Code and the VS Code Web fallback read the same file.
- [provisional] **Remote settings are on the OSE server**: `<server data dir>/data/Machine/settings.json`, the path the server reports as `settingsPath` in its environment. Ember reads this scope and does not edit it yet.
- [leader 승인 2026-12-28] **Order.** Default (every extension's `contributes.configuration` plus the settings Ember registers itself), then user, then remote, then workspace. A language block (`"[rust]": {}`) of any scope wins over every plain key, and object values such as `files.exclude` merge key by key. This is `Configuration.getConsolidatedConfigurationModel` of Code-OSS.
- [leader 승인 2026-12-28] **The extension host** gets all four scopes in `$initializeConfiguration` (`defaults`, `userLocal`, `userRemote`, `workspace`; `policy`, `application` and `folders` stay empty) and gets `$acceptConfigurationChanged` with the whole new data and the changed keys whenever a scope changes. Ember does not merge for it: the extension host merges the models itself, as it does under Code-OSS.
- [provisional] **The files are ordinary documents.** `settings.json` and `keybindings.json` open in a tab and are edited and saved like any file; a save applies them at once. The user's two files open under the `vscode-userdata:` scheme and are read and written on the client. The session reads and writes exactly those two local files and refuses every other `vscode-userdata:` URI, because an extension on the server can ask the session to open any URI.
- [leader 승인 2026-12-28] **The settings view** (⌘, / Ctrl+, in the VS Code keymap, ⌘, / Ctrl+Alt+S in the JetBrains keymap) is a tab of the editor area that lists the registered settings with search, and writes one key into the chosen scope's `settings.json` without touching its comments or layout. A file that does not parse is never rewritten.
- [provisional] **What Ember itself honours**: `editor.tabSize` and `editor.insertSpaces` (per language, for documents opened afterwards), and `files.exclude` in the explorer, with Code-OSS's defaults (`**/.git`, `**/.svn`, `**/.hg`, `**/.DS_Store`, `**/Thumbs.db`). *[leader 승인] (darkpyonix leader, 2027-01-02, #1652)* `editor.formatOnSave`, `files.autoSave`, `files.autoSaveDelay`, `editor.wordWrap` and `editor.wordWrapColumn` too, as Code-OSS does. Auto-save has one home, the settings: the choice the device kept in `prefs.json` is moved into the user's `settings.json`. *Rejected:* keeping the device's choice beside the setting, because two places for one choice leave a person with a setting that does nothing.
- [leader 승인 2026-12-28] **`keybindings.json`** is read on top of the chosen keymap (`FR-L30`): an entry binds a key to an Ember action by its Code-OSS command id or to an extension command, and `-command` removes a default. Entries with a `when` clause and two-stroke keys are not applied yet.

**Rejected** *[leader 승인 2026-12-28]*.
1. Keeping user settings on the main server so every device shares them. Code-OSS keeps them on the client and shares them only through Settings Sync, which is a separate feature; a device-independent store would also make the server a party to editor preferences it has no use for. Sharing can be added later as sync without moving the file.
2. Keeping user settings inside `prefs.json`. The file has to be a JSONC document the person can open and edit with comments, and extensions document their settings as `settings.json` keys.
3. Writing user settings into the OSE server's data folder (the remote scope). That scope is per server, so the same person would have different settings on every computer of a project, and a second user of the server would share them.
4. Merging the scopes in Ember and sending the extension host one flat model. The extension host answers `inspect()` and scope-aware reads (`workspace.getConfiguration(section, resource)`) from the separate models; a flat model would report every value as a user value.
5. A settings sheet in the app's base style instead of a tab. Code-OSS opens settings in the editor area, and D38 takes the function from Code-OSS.

**Why.** The owner's rule is that the editor does what Code-OSS does. Settings that live where VS Code expects them make a project's `.vscode/settings.json` work in Ember unchanged, and extensions read the scopes they were written against.

**Status.** Built (`FR-L31.17`, Draft; issue #449): `ember/editor/src/settings.rs`, `ember/app/src/ui/editor_settings.rs`. Not built: editing the remote scope, multi-root folder settings, profiles, Settings Sync, policy, `when` clauses and two-stroke keys in `keybindings.json`, noticing a `.vscode/settings.json` changed by someone else while it is not open.

### D48: Node file operations open first and check the handle; the write relay follows the covered operations

**Decision.** [leader 승인 2026-12-28, #468, 2026-11-13] The node's content file operations (read, pwrite, setattr, grep, and on Unix the atomic write) open first and check the opened handle against the path policy (resolve again, and on Unix compare device and inode), with `O_NOFOLLOW` on the final component and, for the atomic write, a checked directory handle (`openat`, `renameat`). The server write relay may relay only operations covered this way.

[leader 승인 2026-12-28, #456, 2026-11-13] On Unix the namespace operations follow: mkdir, remove, rename, symlink, stat, lstat and readlink open the parent directory with `O_DIRECTORY | O_NOFOLLOW`, check it the same way, and act on the final name relative to it (`mkdirat`, `unlinkat`, `renameat` between two checked parents, `symlinkat`, `fstatat`, `readlinkat`); `mkdir -p` creates one level at a time and a recursive remove walks through `O_NOFOLLOW` directory handles. `list` opens and checks the directory itself and reads it from the handle. `glob` still walks by path and reads every match again with the checked `lstat`. `symlink` also checks its target: a target that resolves outside the roots or into a denied entry is refused. With that, the server relays `mkdir`, `remove`, `rename` and `symlink` like `write`. On Windows these stay path based with the parent resolved again right before the call (std has no directory-relative calls and no stable file id).

**Rejected** *[leader 승인 2026-12-28]*. Accepting the race under D37 without code (an admitted device has full authority, but the local node and denied paths narrow the API on purpose, and a narrowing that a symlink swap defeats is not one). Resolving every component with `openat` from the root on every call (correct, but a rewrite of every operation; the parent check gives the same guarantee for one final name). Linux-only `openat2(RESOLVE_BENEATH)` (not on macOS or Windows). Allowing a symlink target outside the roots because later operations refuse to follow it (true for this API, but a planted link still points a terminal, an agent or another program that trusts the tree outside it).

**Why.** The check-then-open gap is reachable remotely through the server relay (#463). Checking the handle closes it for every operation that reads or writes content; checking the parent handle closes it for the operations that create, remove, move or describe a name, with no change to the API.

**Status.** Content operations built (#803) (`ember/node/tests/fs_toctou.rs`). Namespace operations and their server relay written (#456), not yet compiled or run (`fr_x1_*` in `ember/node/tests/fs_toctou.rs`, `fr_w4_fs_relay_namespace_*` in `ember/server/tests/fr_w4_fs_relay.rs`). Residual: the `glob` walk itself reads directories by path, so a name that exists outside and at the same place inside is not told apart; Windows is not covered by handle checks. SPEC `FR-X1` (open, then check, #468; namespace operations, #456), `FR-W4`.

### D49: OSE has a Windows target, built natively on a Windows runner

**Decision.** [leader, provisional, 2026-11-15] Ember runs on Windows (P1, #83), so OSE gains a fifth target, `windows-x64`. It is built natively on a GitHub `windows-2022` runner with Code-OSS's own `vscode-reh-web-win32-x64-min-ci` gulp task, driven by the same `.github/scripts/ose/build.sh` under Git Bash. The archive keeps the shared shape `dpx-ose-<tag>-windows-x64.tar.gz` plus `.sha256` (Windows 10 and later ship `tar.exe`, which reads it). Ember starts no editor server: the DarkPyonix manager on the computer installs and runs it (D55).

**Rejected** *[leader 승인 2026-12-28]*. Cross-compiling from Linux (native modules such as node-pty and spdlog are compiled for the build host; upstream builds Windows on Windows). A PowerShell twin of `build.sh` (two build scripts drift; Git Bash is on every Windows runner). A `.zip` archive like upstream's (the fetch script, the live job and the release would need two formats). Spawning the `.cmd` (Rust runs it through `cmd.exe`, so killing the child leaves `node.exe` running, and `cmd.exe` argument quoting is its own risk).

**Why.** A Windows computer hosts its own OSE the same way a Mac or a Linux machine does; one script and one archive shape keep the five targets in step.

**Status.** Written, not yet run in CI (#83). Not built: the live tests on Windows (they use Unix process groups and `pkill`), process tree kill of the extension host on Windows, and hardened token file ACLs. SPEC `FR-W4` (acceptance, Windows).

### D50: The editor core supports a set of Code-OSS commits, proven equal by generation

**Decision.** *[leader 승인 2026-12-28, leader 2026-11-20, Q-E3; drafted in PR #980, plan of record `IMPLEMENTATION.md` §7]* The Ember 에디터 connects to a Code-OSS server whose commit is in a supported set. A commit joins the set only when the generator shows the same actor order and the same signatures for every bridged method as the pinned one. Until the generator exists (#32 phase B) the set is the one pin. On any other commit the window offers `VS Code에서 열기` (`SPEC.md` FR-E10).

**Why.** A client that updates itself meets an older or newer OSE; a set proven equal by generation accepts those without branches in code, and an unknown commit could shift a proxy id and deliver calls to the wrong actor.

**Rejected.** One pin only (a self-updated client falls back for no reason); per-commit signature branches (an untestable matrix); connecting to unknown commits.

**Status.** Built: the set (`SUPPORTED_BUILDS`) and the comparison (`ember/editor-conn/scripts/gen-actors/compare.sh`, #1046). The set holds the pin only; on 2026-11-23 the comparison admitted Code-OSS 1.138.0, 1.139.0, 1.140.0, 1.141.0 and 1.142.0, which wait for the leader because the rule does not compare the `ExtHost*` calls Ember makes.

### D51: channel_post answers a mention: the 30-minute window, the open thread, and the open per-harness decisions

**Decision.** [provisional, #380, 2026-11-21; open-thread rule and its 24-hour limit confirmed by the leader 2026-11-21, owner ratification pending] An agent posts into a channel (`channel_post`, `FR-T12`) only as an answer: it is a member, and a person (or a guest) mentioned it in that channel within the last 30 minutes, or its mention thread there is still open. The thread is the latest mention of the agent in the channel; it stays open until the agent's first post in the channel after it, and at most 24 hours. The rate limit (6 posts a minute per session and channel) stays.

[provisional, #380, 2026-11-21] Three questions of the per-harness registration are open, and the behaviour in `FR-T12` holds. One real model turn per harness was measured on 2026-12-05 (#1350); the turns in live Ember sessions are on the owner checklist DarkPyonix/darkpyonix#141.

- **Codex configuration layers.** The name check reads `config.toml` files only. Profile layers (`<CODEX_HOME>/*.config.toml`), plugin servers and managed preferences are not read; when one may exist the server is registered without the allow rule, so Codex asks. Open: whether to read those layers, or to keep asking.
- **agy "allow always" is keyed by `call_mcp_tool`.** An always rule would allow every MCP tool of the run, so the card for `ember-channels` offers allow once only. Open: whether a later agy version keys the rule by server and tool, and then whether to offer always.
- **ACP has no name check.** Where an ACP agent keeps its own MCP servers is not known to Ember, so a server of the same name is not detected. Open: whether to check per known agent (`omp`, `gemini`) or to accept the gap.

**Rejected** *[leader 승인 2026-12-28]*. The 30-minute window alone (an agent whose turn runs longer than 30 minutes could never answer). An open thread with no time limit (a mention left unanswered would let an agent post days later). A thread that stays open for every post until a person speaks again (an agent could post many times unprompted after one mention). Storing thread state of its own (the `a2a_messages` row of the mention and the agent's own channel messages already say everything).

**Why.** The owner's rule is that an agent answers in a channel and does not post on its own. A long turn is normal for a coding agent, so the answer must still be possible after 30 minutes, once.

**Status.** Written, not yet compiled or run (#380). SPEC `FR-T12` (open mention thread).

### D52: Project leader selection, archive and delete scope, and archived projects in search

**Decision.** [user, 2026-11-22, #327, #384, `darkpyonix#141`]:
- **Project leader (Q5):** `"A: 기존 세션 중 선택"`. A project's leader is chosen from the existing live sessions belonging to that project (`leader_session`), or cleared (`null`). `기본 프로젝트` keeps no leader (`D28`).
- **Delete scope (Q2):** `"함께 삭제"`. Deleting a project cascades and removes its sessions, transcripts (`events`, `messages_fts`, `shim_offsets`, `session_forks`, A2A and computer/proxy metadata), channels, schedules, teams, computer assignments and browser egress rules in one transaction, and releases any idle live agent processes.
- **Archive and delete guards (Q3/Q4):** `"보관 거부 + 삭제 전 보관 필수"`. Archiving a project is refused while any of its sessions are running (`running`, `waiting_for_approval`, or draining). A project must be archived before it can be deleted.
- **Archived projects in search (Q6):** `"안 나옴"`. Archived projects and their sessions do not appear in server or client search results.

**Why.** Picking an existing session avoids spawning an unexpected agent session just to name a leader. Requiring archive before delete and refusing archive while sessions run prevents accidental loss of active work, while cascading delete removes orphaned transcripts and records once the user explicitly archives and deletes the project. Hiding archived projects from search keeps search focused on active work.

**Rejected.** Auto-creating a new leader session (Q5 B/C); refusing to delete non-empty projects (`409 project_not_empty`) or moving deleted projects' sessions to `기본 프로젝트` (Q2); force-stopping running sessions on archive or allowing direct deletion of unarchived projects (Q3/Q4); showing archived projects in search results (Q6).

**Status.** Spec updated (#327, #384); implementation and tests landing in the same PR (`FR-L26`, `FR-S4`).

### D53: A phone does not open a computer's editor server; the relay gateway serves the desktop

**Decision.** [leader 승인 2027-01-02, from D73] The phone's IDE is the OSE web build run on the phone (D73, `FR-W5j`). A phone does not open the editor server of a computer. The relay gateway (`FR-W5b`) serves the desktop's VS Code window, which reaches the editor server that the computer's DarkPyonix manager runs (D55). This replaces the decision of 2026-11-20, which sent the phone's VS Code mode through a gateway in the app process to that editor server. D73 fills the D10 mobile-without-Node decision [user]; it does not change it.

Reading and writing files through the server without the editor server was rejected here at first. The owner chose it for the phone, and `FR-W5j` has it.

**Rejected** *[provisional]*. The phone opening the computer's editor server through an in-app gateway (D73 ends it). A `serve-web` protocol server on the phone (an internal protocol that changes with each commit, and an extension-host connection that E4 forbids us to answer). Reaching `ide_url` from a phone (that URL has no transport relay, and the proxy's own login would overlap the device key of D37). Language servers run by the node for the editor (language features come from extensions, D9a and D42).

**Why.** D73 has the owner's reason. The relay, the stream type and the device key stay because the desktop uses them.

**Status.** The gateway is built for the desktop (`FR-W5b`). The phone's IDE is not built (#80, 1.0 work). SPEC `FR-W5`, `FR-W5b` to `FR-W5j`, `NFR-W5a`; `FR-W5a` is withdrawn.

### D54: The Ember 에디터 leaves the VS Code AI chat actors out (Q-E7)

**Decision.** [user, 2026-11-23, Q-E7: "빼기 (권장)"] The Ember 에디터 does not bridge the AI and chat actors of the extension host protocol for now. The 19 actors `MainThreadLanguageModels`, `MainThreadEmbeddings`, `MainThreadChatAgents2`, `MainThreadCodeMapper`, `MainThreadLanguageModelTools`, `MainThreadAgentEditorComments`, `MainThreadSpeech`, `MainThreadMcp`, `MainThreadAiRelatedInformation`, `MainThreadAiEmbeddingVector`, `MainThreadChatStatus`, `MainThreadChatQuota`, `MainThreadChatInputNotification`, `MainThreadAiSettingsSearch`, `MainThreadDataChannels`, `MainThreadChatSessions`, `MainThreadChatOutputRenderer`, `MainThreadChatContext` and `MainThreadChatDebug` are `out` in `ember/editor-conn/coverage.toml` (`SPEC.md` FR-E9). Their calls get the fallback reply and are not recorded as gaps. This is an exception to D38 (the functions of Code-OSS).

**Why.** Ember's own agents are the AI surface of the product; a second chat inside the editor window would need its own UI, accounts and model plumbing, and these actors change with almost every Code-OSS release.

**Rejected.** Bridging them now (a large surface that duplicates Ember's agents); answering them with errors (extensions such as Copilot Chat register at startup and would fail activation instead of staying idle).

**Status.** Ledger classification in the FR-E9 follow-up of #1043. Revisit when a regression-list extension needs one of these actors.

### D55: The VS Code target reaches the computer's OSE through the relay, with no pre-set address

**Decision.** [user, 2026-11-25, on the VS Code target of #1064: "서버에 웹 주소가 왜 미리 지정이 되어 있지? 아닌데? 개도 릴레인데?"] On the desktop, "Open IDE → VS Code" opens the session's folder on the OSE that the session's computer runs (`FR-W4a`), reached through the server's relay route (`FR-W4c`), the same path the Ember 에디터 uses (D42). The server hands the client a launch for the VS Code target as it does for the Ember target, not a web address. The IDE window (`ember-ide-webview`) loads the workbench from a loopback gateway that joins each connection to one relay stream: the gateway of `FR-W5b` (`ember/gateway`), one crate for the desktop window and the phone [leader, 2026-11-25]. On the desktop the gateway runs in an `ember-app` helper process (`ember-app --vscode-window ...`) that reaches the server with the app's own client and device key, over HTTP or the transport, so a `peer:` server works the same way, and that launches `ember-ide-webview` on the gateway's loopback URL and lives as long as that window [leader, 2026-11-25: peer servers are not deferred]; the window holds no server credential and links no transport. The VS Code OSE starts only when VS Code is picked (`POST /api/sessions/{id}/ide/vscode`), not on every listing of the targets [leader, 2026-11-25]. VS Code is always offered in the chooser, with no availability flag [user, 2026-11-25: "편집기 목록에서 vscode를 쓸 수 있는지 알려주는게 무슨 말이지? 못쓰는 경우가 어디 있어? 처음 서버 연결할 때 다크피닉스 매니저 깔거 아냐?"]: the DarkPyonix manager installed at the first connection brings OSE, so a failure shows only as the error of the launch when VS Code is picked. The device key (D37), the node's token and the launch id are the only credentials on the way.

**The editor server is served at the DarkPyonix manager's endpoint** [user, 2026-11-25: "뭔 소리야? 매니저의 엔드포인트에 편집기 서버가 있잖아. 그거 릴레이로 할지 같은 프로세스로 할지도 내가 결정하라 했잖아"; leader decision, 2026-11-25; joint design note with core, `darkpyonix-core/.scratch/leader/node-manager-editor-install-design.md`]. This replaces the node-spawned OSE of D42 for both targets. The manager (darkpyonix-core D26, D27) installs the editor server (OSE by default, the user's own `code serve-web` as an option) and runs it as a separate child it supervises (OSE and `serve-web` are Node.js programs, the manager is Rust), listening only on a 0700 Unix socket with no connection token, with `--server-base-path /ide/<runtime>/`, and serves it at its own endpoint under `/ide/<runtime>/` (HTTP and WebSocket, core D10). `ember-node` neither starts OSE nor dials the editor socket: `POST /ide/ose` gets a launch ticket from the manager's `POST /api/editor/<runtime>/launch`, and the relay joins the bytes to the manager's loopback endpoint. Both targets go this way. The manager authorises relayed requests by the ticket (cookie `dpx-editor`, set by a 302 on the first request's `?dpx-ticket=`; the Ember editor's connection layer sends the cookie itself), because the node joins raw bytes and cannot add a header to each request; the manager's master token stays on the node. Why no token on the editor server: OSE 1.139.1 hands its real connection token to a browser client in three places (the `vscode-tkn` cookie on the redirect after `?tkn=`, the same cookie set from the server's own value on every `GET /`, and `connectionToken` in the remote environment data on the management WebSocket), and the browser masks its WebSocket frames, so no byte-level swap keeps a token on the computer; the 0700 socket gives the same-user boundary a token file gave. D42's placeholder token for the Ember target goes away.

**No proxy on the desktop, and only the colour theme in VS Code** [user, 2026-11-25: "Vscode 너 제안대로 가되, 우리 디자인은 엠버 에디터에서만 전체 적용되고 색상에 대한 부분만 테마로 들어간다는거 헷갈리지마. 엠버 에디터는 그 테마에 ui 형태까지도 약간 다른거고."]. On the desktop the VS Code target has no `ember/proxy/` process in its path. Its login is dropped, because the relay's device key replaces it. Tab detach moves into `ember-ide-webview`, which owns the page: the window injects `detach.js` with its initialization script, `detach.js` already reaches the native window through the `emberBridge` message handler, and the window already opens detached sibling windows (`ember/ide-webview/src/opener.rs`). The `workbench.editor.dragToOpenWindow: false` default the proxy wrote into the workbench HTML is set by the window's script instead, with `detach.js`'s run-time guard behind it. The VS Code target gets Ember's design only as its colour theme (the DarkPyonix theme extension, `FR-W6`); no CSS or DOM injection changes VS Code's UI shapes. The full Ember design, the theme and the changed UI shapes, belongs to the Ember 에디터 target only (D9a, `FR-L31`). This narrows D11 for the desktop VS Code target: "wrap, don't fork" keeps the build unmodified, but the wrap is the theme extension and the window's detach script, not the proxy's overlay.

**Rejected** *[leader 승인 2026-12-28]*. `ember-node` starting OSE itself (D42, #896) or dialing the editor socket (an earlier draft of this decision): the owner put the editor server at the manager. For the VS Code target: keeping the token and accepting that it reaches the device (it breaks D42's rule that the real token never leaves the node, and `FR-W5a`'s acceptance); a gateway that terminates HTTP and WebSocket, strips the cookie and parses OSE's IPC to swap the token back (fragile and redone per Code-OSS commit). A pre-set `ide_url` per computer from `EMBER_IDE_COMPUTERS` or `EMBER_IDE_URL` (SPEC "IDE computers", #454): the address must be configured on the server for each computer, it bypasses the relay and the device key, the proxy's own login is a second credential, and a phone cannot reach it (D53). `EMBER_IDE_COMPUTERS` keeps only what has no relay, the Gateway SSH host.

**Status.** Draft, #1064. Written, not compiled: the on-pick route, the gateway crate and the `ember-app --vscode-window` helper (HTTP and `peer:` servers), and a node-spawned socket OSE that this decision replaces (rewritten in #1064 to the manager client). Not built: the manager's editor install, supervision and serving (core, p2E), the node's manager client and relay, the ticket in the clients' connections.

### D56: Editor server presets live in the main server's settings, and each node inherits and overrides them

**Decision.** [user, 2026-11-25, answering the install design note (`darkpyonix-core/.scratch/leader/node-manager-editor-install-design.md`, Q1 to Q8): "매니저는 pypi에서 받는거야. 매니저랑 노드는 따로야. 매니저가 꺼지면 편집기는 당연히 꺼져야지. 6 7 승인. 8번은 자, 엠어 메인서버 세팅에 에디터 서버와 에디터 서버 프리 인스톨 확장 프로그램 테마 등등 프리셋이 있고, 엠버 노드 연결할 때 에디터 서버 세팅이 있어서 메인서버 세팅 상속해서 수정 가능하게 해야지. 그리고 거기서 에디터 서버 종류를 다운받는 세팅이 있는데 거기에 선택이 Code OSE, VS Code, Manual Script 이렇게 있는거고. 그 세팅도 메인서버에 처음 세팅되고 상속해 수정할 수도 있는거고. 그런 느낌인거야. 그리고 메인 서버 세팅에 또 엠버 에디터를 기본으로 노출할건지 Code를 기본으로 할건지 Gateway를 기본으로 할건지도 지정이 가능하게 하는거고."]

- The main server's settings hold the **editor server presets**: the editor server type to install (**Code OSE**, **VS Code** or **Manual Script**), the extensions to pre-install, the theme, and the other editor server defaults. They also hold the **default IDE** the chooser shows first: Ember 에디터, Code (VS Code) or Gateway (`FR-L7`).
- When an Ember node is connected, it gets **editor server settings** of its own that inherit the main server's and can be changed per node. A field the node does not change follows the main server's value when that changes.
- The node applies its effective settings through its DarkPyonix manager (core): the type decides what the manager installs (OSE, a link to the user's own Microsoft `code serve-web`, or the user's script), and the pre-installed extensions are installed into that editor server. How the manager receives them is core's (darkpyonix-core D26, D27, p2E).
- With the same answer: the manager comes from PyPI (the node installs it from there, not from a separate archive); the manager and the node are separate programs and services; the editor server stops when the manager stops; Q4 to Q7 of the note are approved as recommended (the Ember release pins the OSE version the node asks for, OSE builds and releases stay in this repository, the one-line installer, and the editor server at the manager's endpoint, D55).

- **The DarkPyonix theme is always in the set, for every runtime** [user, 2026-11-30, #1235: "기본 테마는 메인 서버에서 테마를 포함한 확장 프로그램을 지정한다고 했잖아. 그 때 우리 테마는 기본적으로 설치되어 있도록 해야지."]: the server's extension set holds the DarkPyonix theme by default and every node installs the set into `code serve-web` (`vsc`) as well as OSE, with DarkPyonix Dark as the default colour theme (`FR-W6`). This overturns the node's earlier rule that VS Code's extensions are the user's alone. *[leader 승인 2026-12-28, leader 2026-12-03, #1235]* The theme cannot be removed (the server puts it back, the client shows no remove button); one VSIX built from `extensions/vscode-darkpyonix-theme` is embedded in ember-server and sent with the settings; when VS Code was never started on a computer, the node does not start it but keeps the settings as 대기 and applies them at its next start; a manager without core #173 is reported as an error, with no fallback. Rejected: leaving `vsc` without the theme (the owner wants no computer to lack it); an owner-removable default (a save could drop it by accident); starting VS Code just to apply settings.

- **The chooser remembers per project** [user, 2026-11-25: "사용자가 지난번에 고른 편집기를 프로젝트별로 따로 보여주는걸로 해"]: the IDE a user last picked in a project is that project's default for that user; only a project with no pick yet falls back to the computer's effective `default_ide`.

**Why.** One place to decide what every computer's editor looks like, with a per-computer exception where a machine needs it (a different editor server, more extensions), instead of setting each node by hand.

**Rejected** *[leader 승인 2026-12-28]*. Settings per node only (every node set by hand); presets fixed in the release (the owner wants them in the server's settings).

**Status.** Draft. Not built. SPEC `FR-W6`, `FR-W7`, `FR-W7a`, `FR-W7b`, `FR-L7`.


### D57: The JetBrains entry opens remote development through the Toolbox App

**Decision.** [user, 2026-11-27, relayed by the leader: "Toolbox로 해. 근데 나는 Gateway 자체를 fork 해서 우리 vscode 처럼 다룰 생각도 하고 있긴 해."] The chooser's third entry (D32) is **JetBrains (Toolbox)**: Ember opens the Toolbox App's remote development on the user's computer for the session's computer and project, instead of a command to JetBrains Gateway. JetBrains is retiring Gateway in favour of the Toolbox App (Toolbox 2.6, 2025; `jetbrains.com/help/toolbox-app/jetbrains-gateway-migrations-guide.html`). The launch is the documented link `jetbrains://gateway/ssh/environment?h=<host>&u=<user>&p=<port>&launchIde=true&ideHint=<product code>&projectHint=<path>`, which Toolbox confirms with its own Connect dialog.

- **What the node needs.** Toolbox reaches the backend over SSH (an SSH server with SFTP and port forwarding, and a free port for the IDE backend), not over Ember's transport. JetBrains documents only Linux (glibc, amd64 and arm64; not Alpine) as a backend host. *[provisional, 2026-11-27: the owner asked for every node OS; macOS and Windows nodes as backend hosts are not documented by JetBrains, so the entry is offered on Linux nodes and shown as not available on the others until that is confirmed]*
- **Licence.** The remote IDE needs the user's own JetBrains licence. Ember ships no JetBrains binary.
- **Later: a native thin client.** Gateway, JetBrains Client and the remote-dev backend are closed JetBrains products whose User Agreement (§3.5) forbids modifying them or making derivative works, so they cannot be forked the way Code-OSS is (D10). The owner's spec for a compose-rust thin client with a server-side Bridge plugin (`darkpyonix-core/.scratch/leader/intellij-native-thin-client-spec-2026-11-01.md`) is the clean-room route to "a JetBrains IDE like our VS Code". When it is built it becomes its own chooser entry under a new SPEC ID, and Toolbox stays as the fallback for what the Bridge cannot draw.

**Why.** Toolbox is JetBrains' supported launcher for remote development now, and Gateway's own launch path is being retired.

**Rejected.** Forking Gateway or JetBrains Client (closed licences, above). Keeping the Gateway command (Gateway is being deprecated).

**Status.** Draft. Not built. SPEC `FR-L7`.

### D58: Ember is rebuilt as units, drivers and extensions; the node receives work *[user, 2026-11-27]*

The owner reviewed the Ember tree on 2026-11-27 and found it built against the intent. This decision records the target structure. Code is not changed yet; each change goes INTENT, then SPEC, then code.

**Units** (`ember-units/`; a unit never references another unit):

- **ember-client**: the interface only. A CLI endpoint and a GUI endpoint: the Ember agent console (compose-rust) and the Ember editor (dioxus-compose).
- **ember-server**: the main server. It runs every agent CLI. It has a **Tools** section: integrations (GitHub, calendar and others), MCP servers, and CLIs registered on the server. Access to each tool is set per project and per agent.
- **ember-node**: receives work from the server and carries it out. *[user]* "지금 구현은 Intent와 반대로 구현됨 >> 지금은 노드의 자원을 http로 공개하여 ember-server가 쓰도록 하는데 그건 보안상 미친 구현이고, 내가 의도한건 작업을 노드로 보내는 것." The node does not expose its resources over HTTP; the wire is a schema-defined binary protocol (protobuf or the like), not HTTP. Kinds: Common Agent, Computer Use Agent, Mobile Use Agent, Browser Use Agent. A tool CLI registered on the server is found on the node through the terminal abstraction (environment first). Open question for Mobile Use: terminal emulation, OSE on Node, Python only (the DarkPyonix kernel on python-multiplatform), or accessibility only (adb and the like).

Agent CLI processes all run on ember-server, never on a node, a phone included. *[user, 2026-11-27, correcting the leader: "cli는 전부 ember-server에서 도는거지"]* Agents still work on phones and tablets as they do on desktops: a phone is a node that receives Mobile Use work, where a desktop receives Computer Use work (see "Agents work on phones too", D10).

**Drivers** (`drivers/`, each with its own design pattern):

- **ember-network**: OSI-like layers (transport, security, session to application), injected into each unit. letify covers transport, security and session; file transfer sits above them in the same driver (decided 2026-12-23, below).
- **ember-platform**: the OS abstraction each unit takes as a driver.

**Extensions** (`extensions/`): `intellij-darkpyonix` (with the DarkPyonix theme), `vscode-darkpyonix`, `vscode-darkpyonix-theme`.

**Client screens** *[user, 2026-11-27]*: the integration parts of the main page's dashboard move to the Tools section. The dashboard opens by pulling the main page down (overscroll at the top; pulled all the way it pours out) and by pressing the DarkPyonix logo, not by scrolling down. The app bar logo is a simplified mark; the full DarkPyonix logo is used only at the Ember editor's top left and as the app's taskbar/dock icon.

**Update 2026-11-29** *[user, relayed by the leader: "1번 2단으로 해, 2번 지워"]*:
- **Two-level layout:** a unit or driver folder is its crate root: `ember-units/ember-client/`, `ember-units/ember-server/`, `ember-units/ember-node/`, `drivers/ember-network/`, `drivers/ember-platform/`.
- **ember-client is one crate.** Today's crates (core, app, editor, editor-conn, gateway, bridge) are its modules, with a GUI binary (`ember-app`) and later a CLI binary.
- **ember-network is one crate** with layer modules (transport, hub, transfer, and the work protocol). Heavy parts sit behind cargo features.
- **The IDE window host is a cargo feature.** `ember-ide-webview` is an `ide-webview` feature with its own binary, so the launcher's default build links no webview (NFR-L2). It goes away when the extended webview widget lands.
- **`ember/proxy` is deleted** (#1184). Its persistent-terminals companion folds into `vscode-darkpyonix`, because the owner names exactly three extensions.

Rejected:
- a crate per unit part at depth 3;
- a crate per endpoint at depth 2.

**Webviews** *[user, 2026-11-27: "아니 뭔 소리야 extended에 있어야지. 그리고 그걸 compose-rust랑 dioxus-compose에 넣어야지. 왜 자꾸 웹뷰를 안쓴다는 말을 과대 해석하는거지? 개들 UI 구현을 웹뷰로 하면 안된다는거지 웹뷰가 없어도 된다는 말이 아니잖아"]*: "no webview" means a toolkit's own UI is never drawn with a webview; it does not mean the toolkits offer no webview. The OS webview host (WKWebView, WebView2, WebKitGTK, Android WebView) belongs in compose-multiplatform-core-extended and is exposed as a widget by compose-rust and dioxus-compose. Ember's `ember/ide-webview` moves onto that widget.

**Update 2026-11-29: mobile, tools and CLIs** *[user, relayed by the leader]*:
- **Tool access** ("프로젝트 화면이랑 세션별 개별 세팅에는 넣어줘. 각 프로젝트별로, 그리고 각 대화 세션별로 허용할 수 있어야 하니까"): access is set per project, per agent and per conversation session. The project screen and each session's settings have a tool access section, and the Tools screen keeps its place. The most restrictive level that is set wins (SPEC `FR-S14`, `FR-L38`).
- **Registered CLIs run on the server** ("...너는 그럼 cli가 의존하는 로그인 등을 노드마다 따로 할 생각으로 나한테 이런식으로 말을 하는건 아니지? 겨우 그런 원시적인 방법이 우리 방식이 아닐텐데?"). A CLI registered in the Tools section is never installed or logged in per node. When a node's terminal meets its name, the call runs on the server and the I/O is relayed (SPEC `FR-X8`). Rejected: looking the CLI up on the node's environment, with one install and login per computer.
- **The phone** ("5 그렇게 해"):
  1. **The Ember editor on a phone goes the vscode.dev way first.** The OSE workbench runs with the web extension host, and files come through the node's file work (`FR-X9`). There is no Node on the phone and no rewrite of the OSE server. Rejected for now: a `serve-web`-compatible Rust backend on the phone.
  2. **No phone shell in 1.0** (no `ls`, `cp` on the phone). CLIs registered on the server are callable from the phone through the terminal abstraction; they run on the server (`FR-X8`).
  3. **Mobile Use** builds on the DarkPyonix Python kernel (python-multiplatform), plus accessibility for screen control (Android `AccessibilityService`, `adb`). This answers the 2026-11-27 open question. Rejected: terminal emulation and OSE on Node on the phone.

**Update 2026-11-30: process structure and persistent terminals** *[user, relayed by the leader]*:
- **Process structure (나)** ("프로세스 구조 (나)로 이미 하기로 했잖아"): the units are libraries, and each binary composes the units it runs. On one machine the server and the node run in one process and hand work over in memory (an `Arc` hand-off through the same work interface as `FR-X9`, no encoding); across machines the same work goes over the network driver. A unit still never references another unit: the composition is done by the binary, not by a unit. Rejected: the local computer as a child `ember-node` process (the earlier #1183 plan), which adds a process boundary and an encoding step for no isolation the owner asked for. Where the composition lives (owner, 2026-11-30, asked "an `apps/` folder or a root Cargo workspace": "이거만 예외로 허용"): no new root folder; the server binary composing the local node is the one exception to "a unit never references another unit", scoped to the server's binary entry behind one feature (SPEC `FR-D1`).
- **VS Code persistent terminals belong to the OSE side** ("영구 터미널은 OSE 구현이어야 할텐데? 엠버 없이 그냥 다크피닉스 매니저만 켜도 동작이 되어야 하는데?"): they are implemented in the OSE build and the `vscode-darkpyonix` companion, and work with only the DarkPyonix manager running, with no Ember. The Ember node lists and controls them by reading the OSE terminal records on its machine and reports them to the server, so the client's list (`FR-P6`) still shows them. Rejected: an Ember relay serving `/__terms` (the deleted proxy's role).

**Node work wire: transfer efficiency and link stability first** *[user, 2026-11-29]*: "전송 효율을 가장 중요하게 고려해줄래? 통신 안정성이 제일 중요하거든", then, on the second analysis, "그래 그렇게 진행해. 추천대로 갈게". The node work wire (`FR-X9`) is chosen by transfer efficiency and link stability first; version skew in both directions stays a hard requirement. The analysis measured realistic traffic (a terminal session, a progress stream, 16 MiB files, a 2000-entry listing) per format with our framing, letify-link's records and TCP/IP (probe `probe/schema-traffic`, CI run 46226863431). It found that the schema format moves the bytes on the wire by 0.6-8% once compressed, while the framing policy moves them by 25-56%, because each message carries about 93 bytes of fixed transport cost (a 41-byte letify record and about 52 bytes of TCP/IP). The owner accepted the recommendation:

- **Format:** protobuf (`prost`, generated with `protox`). Of the formats that survive version skew (field numbers or names on the wire) it was the smallest or within 1% on every trace.
- **Framing policy:** one zstd stream per work stream for small-message kinds (terminal, exec output, progress, listings); file and relay chunks each tried with zstd and sent raw when they do not shrink; compression negotiated, so an older peer gets uncompressed frames; terminal output merged only while busy, for at most 20 ms, so a keystroke echo is never delayed; progress at most 5 updates a second, the last always sent; byte chunks of about 48 KiB so one chunk fits one letify data frame; one transport stream per unit of work, never several units multiplexed on one stream.
- **Priority:** bulk kinds (files, relayed bytes) open bulk streams and interactive kinds (terminals, exec, progress, control) open interactive streams. Today file transfer opens interactive streams.
- **Stability:** letify-link already covers loss, reordering, retransmission, path changes and per-record integrity within a session, so the work layer adds no per-chunk checksums, heartbeats or per-chunk acknowledgements. It covers what outlives a session: an idempotent work id, file transfers resumed from a committed offset and checked by a whole-file hash, terminal re-attach from a byte offset (with a snapshot when the offset has left the node's buffer), and an exec whose stream is lost is detached for a 10-minute grace period instead of killed; only an explicit `Cancel` cancels. The node session's letify resume window goes from 300 s to 1 h, so a phone in power save keeps its work.

**Node reachability and the exec shim** *[user, 2026-11-30, relayed by the leader]*: every node runs the letify transport and takes work only from its enrolled server; a registration URL is only an address hint beside the peer id, the transport-off mode and the node's bearer check on work go. The `ember-exec` shim, which has no transport identity, speaks work frames to the server's bridge on a user-only Unix socket or named pipe with a per-launch secret, and the server forwards them to the node. How `ember-term` reaches terminals is still open.

*[user, 2026-12-04, #81, leader relay: "상한 + 큰 결과는 id만"]* The results the node keeps by work id are bounded (`FR-X9c`). A measurement found the node's memory growing about 7 KiB per session, because every unary answer stayed for 10 minutes with no bound. Small results stay for 10 minutes under 4,096 entries and 32 MiB, the oldest dropped first; results that read state (listings, Git) or are over 64 KiB keep only their id and run again on a repeat; writes stay de-duplicated. Rejected: keeping everything for 10 minutes (memory grows with sessions), and a shorter window alone (it still grows with the request rate).

**File transfer stays in the network driver** *[user, 2026-12-23, relayed by the leader: "추천대로 해"]*. This answers the question of 2026-11-27. The rules that protect files (safe names, limits, receive modes, resuming, hash checks) stay in `drivers/ember-network`'s `transfer` module, as today. The server and the node each choose the folder files go to and decide who may accept. Reason: units share no code, so the driver is the one place where these rules exist once. Rejected:
- transfer in the units, with the driver only carrying bytes: the same safety rules would exist twice, and one copy could be fixed without the other;
- a third driver for file transfer: it changes the two-driver structure of this decision and adds a crate, with no gain the owner asked for.

### D59: CLI & Skill, the PWA window and app install, the 지식 and 에이전트 chat modes, and runtime-editable UI in chat *[user, 2026-11-30]*

The owner added four Ember features on 2026-11-30, relayed by the leader. Each is quoted as given.

1. **CLI & Skill** *[user]*: "기존에 도구-CLI 부분 CLI & Skill로 바꿔. 도구랑 스킬이랑 둘다 같이 설치되는 경우도 많고 해서 그렇게 하는게 나을거 같아. CLI 설치할 때 recommended skill 리스트도 표기되게 하면 좋을거같은데 그걸 리스트를 어떻게 관리할지는 좀 더 생각을 해보자 나중에." The CLI kind of the Tools section (`FR-S14`, `FR-X8`) becomes **CLI & Skill**: registered CLIs and agent skills in one kind, because a CLI and its skill are often installed together. Installing a CLI shows its recommended skills. **Open** (owner: "나중에"): how the recommended-skill list is kept and who maintains it. SPEC `FR-S18`, issue #1242.
2. **PWA window and app install** *[user]*: "PWA 앱 즉시 설치 기능: CLI 중에서 웹 화면을 지원하는 cli나 클로드 아티펙트 처럼 대화창에서 생성한 웹 대시보드 등의 화면을 띄울 때 기본적으로는 PWA 모드로 Ember 웹뷰창을 하나 더 열어서 띄워주고, 앱으로 설치 버튼을 누르면 앱을 빌드해서 보여주는거도 추가해주자. 빌드는 최적화 모드를 둬서 온라인 페이지 모드, 오프라인 페이지 모드, 네이티브 모드(dioxus-compose) 이렇게 구성해줘." A web screen (from a CLI that serves one, or made in a conversation like an artifact) opens by default in a second Ember window in PWA mode. 앱으로 설치 builds an app and shows it, in one of three build modes: online page, offline page, native (dioxus-compose). *[leader 승인 2026-12-28, leader]* The window is the toolkit `webview` widget from extended (D58 "Webviews"); Ember's own UI stays non-webview. SPEC `FR-L41`, issue #1243.
   **Update 2026-12-04** *[user, relayed by the leader, answers on #1243]*:
   - **Where an installed app goes**: "둘 다". Both the OS app list and an 앱 list in Ember that can remove it. Rejected: one of the two only.
   - **Native mode**: "고정 변환기". A fixed translator turns the page's HTML and CSS into dioxus-compose. Rejected: an agent writing the app (the proposal), since the same page should always build the same app.
   - **A node's own web page**: "리벳에서 여는건데 그건?". A node's listening port (the session bar's 웹 페이지 menu) opens in Rivet, the Ember browser (LogitAI/rivet-browser), not in the PWA window. The PWA window shows web screens from conversations and registered CLIs only. Rejected: node ports as web screens (the proposal).
   - **Offline mode for a page that needs its server**: the proposal stands. The mode is shown disabled with the reason.
   - **The phone**: "휴대폰도 설치". Phones install apps too, in the same three modes. Rejected: desktop-only install in 1.0 (the proposal).
   **Update 2026-12-04 (phone install)** *[user, relayed by the leader, answers on #1243]*:
   - **iOS**: "iOS용 Ember 앱을 만듬". Ember gets an iOS client built with compose-rust, distributed through TestFlight and then the App Store (#1333). Installed web screens open inside it, native mode included, and iOS install waits for that app. Rejected: the Safari web-app path (Add to Home Screen, a per-screen read-only key, a Safari-cache offline copy), which is not kept as an alternative.
   - **Android native**: "사이드로드 APK 별도 배포". A separately distributed, sideloaded Ember APK outside Google Play holds the install permission and offers native mode. The Play build shows native disabled with the reason. Rejected: leaving native out of Android. SPEC `FR-L41.3`, `FR-L36`.
   **Update 2027-01-02 (where a native app is built)** *[leader 승인] (darkpyonix leader, 2027-01-02, #1243)*: on the computer the Ember server runs on. When its tools are missing, Ember says which and why instead of building. Reason: the page's files and the translator are already there, and a person's other computers and phone need no Rust. A native app is therefore for the server computer's own system. Rejected: building on the device that installs (every computer would need Rust and a C compiler, and a phone cannot). SPEC `FR-L41.5`.
3. **Chat modes 지식 and 에이전트** *[user]*: "채팅 모드 구분 추가: 프로젝트의 채팅은 `지식`과 `에이전트`로 구분되고 대화를 시작할 때 지정 가능. 지식은 그냥 채팅이고 프로젝트 내 채팅 검색도 list-agent가 아니라 RAG 처럼 검색(클로드의 chat 모드), 에이전트는 list-agent로 질문을 전송하는 방식임. 지식은 지식처럼 쌓아두는 느낌이고 그 지식으로부터 에이전트 만들기가 가능. 개념 구분은 영속성 측면에 있음." A project conversation is 지식 or 에이전트, chosen when it starts. The difference is persistence. SPEC `FR-S19`, `FR-L42`, issue #1244.
4. **Runtime-editable UI in chat** *[user]*: "채팅에서 python-multiplatform/pythonx-compose 기반 런타임 편집 가능 UI 지원 -- 이거 어떻게 구현할지 compose-rust 상태에서도 파이썬이 컴포즈에 접근이 가능할지 확인 필요". Research first, by the compose-rust owner with the thisisthepy leader: can Python reach Compose through compose-rust. No design or code until it answers. SPEC `FR-L43` is reserved, issue #1245.

*[user, 2026-12-05, leader relaying the owner, #1242]* **CLI & Skill, the recommended-skill list.** The installer reports the list (`FR-S18b`), which is how `FR-S18a` works today; register is one click that opens the prefilled skill form and the user confirms; the API name `clis` stays. *[provisional, open for the owner]* Other sources, not built and not in SPEC: (B) a curated file in this repository (CLI command to skill ids and names), shipped with the server, the installer's list taking priority: works offline and is reviewed in PRs, but Ember's maintainers carry it and it ages with releases; (C) a remote index the server fetches, cached, falling back to (B): always current, but adds a network dependency, a trust question for what it may suggest, and a service to run. The owner decides (B) later; (C) only if (B) goes stale.

### D60: Everything comes back after a machine reboot *[user, 2026-11-30]*

The owner, 2026-11-30, after the Mac rebooted from a memory panic and herdr brought every pane back with its agent session resumed: "일단 이번 herdr을 보니까 재부팅 되어도 세션들이 다 다시 돌아오던데 우리 ember도 그렇게 동작하도록 보장해줘".

Ember guarantees the same (`FR-P8`, #1259). After the server and every node restart, whether from a reboot, a crash or a kill, every agent session, terminal and IDE or editor window comes back as it was, and the client shows it as resumed. Until now only a server restart with the machine still up was covered: the shims and PTY keepers outlive the server (`FR-S8`, `FR-P6`), and a reboot kills them too. *[leader 승인 2026-12-28]* How it comes back: agent sessions through the harness's own resume with the stored session id (`FR-A4`), never a new session; each login shell started again by the core with the same id, tags, size and folder (a process that died cannot be revived); windows reopened by the client from its own record.

Rejected: relaunching only on the next message for sessions that had a live agent (a herdr pane comes back running, so an Ember session must too); a fresh session that copies the transcript (it loses the harness's own state and breaks `FR-A4`).

*[leader, 2026-12-26; basis: core INTENT D28]* Terminals follow herdr, as the owner answered on core ("herdr이 어떻게 구현했는지 확인해"): no environment, argv or screen is kept on disk, so a terminal's environment and its old screen do not come back, and a terminal that ran a command is not run again. Rejected: storing the environment, the command and the screen to restore them, which this entry said before (secrets would stay on disk, and a command's side effects would repeat).

*[leader, 2026-12-03]* Windows and the client: the client keeps its own record of open windows (`open-windows.json`, no tickets or URLs in it) and reopens them at its next start, and the client itself starts at login, on by default, with a switch in 설정 to turn it off, because windows come back after a reboot only if the client starts. Rejected: writing the record at exit (a crash or a reboot never reaches exit); reopening a window the user closed; leaving login start off by default (a reboot would then bring back the server and the sessions but no windows).

### D61: Persistent terminals are the core keepers; the node and the VS Code extension are their clients *[user, 2026-11-30; leader, 2026-12-01]*

The owner answered #1238 (2026-11-30): terminals live in keeper processes of the core darkpyonix package, found by multicast like kernels, with no record files; they outlive the editor server and the manager, and they are the default terminals of OSE and of Microsoft's `code serve-web`. Reboot restore follows herdr: cwd, label, kind and an agent's resume id only, no environment and no screen (core INTENT D28, core SPEC FR-M11, FR-M12). The leader, 2026-12-01: the move to them is one Ember PR that also deletes the old path, because no interim code merges.

So Ember owns no PTY for a persistent terminal. *[leader 승인 2026-12-28]*

- The `vscode-darkpyonix` extension talks to the keepers directly (`darkpyonix term` and the keeper socket or pipe, core PROTOCOL §7). Its profile is "DarkPyonix (persistent)" and it works with only the manager running.
- ember node keeps its terminal API for the Ember client, agents and A2A (`FR-P1` to `FR-P7`, `FR-X9e`), with its screen model, input order and control. Each node session is a client of one core keeper: `darkpyonix term new` creates it, the node attaches over PROTOCOL §7 and lists the keepers through discovery. Terminals made by VS Code and by Ember are then one list.
- Deleted in the same PR: `ember-term`, the node's own PTY spawn and PTY keeper (`ember_platform::pty` keeper and adopt), the node terminal record store, and the `/__terms` route that only `ember-term` used.

Rejected: keeping the node's own PTY sessions beside the keepers (two terminal systems, one of them unreachable without Ember, and two restore rules); moving the node's screen model into the keeper (the core keeper stays a byte ring with offsets, standard library only).

### D62: The owner's time zone and language live on the server *[leader, 2026-12-04]*

What the server counts by day or week (usage, the weekly summary mail) and what it writes for the owner (mail, notes) need one time zone and one language. They are kept on the server, as owner preferences, because the server does the counting and the writing when no client is open. SPEC `FR-S27`. The default time zone is the server machine's own zone (UTC when it cannot be detected), so a server that is never configured counts days the way its owner's clock does; the default language is Korean, the owner's.

Rejected: keeping them in the client (a mail sent at night would have no client to ask); one setting per feature (usage and the summary mail would disagree about where a day ends); storing the detected zone as the value (moving the server to another zone would then keep the old one, so `null` means "the server's zone" and is resolved on every read).

### D63: A Windows main server and a Mac or Linux node *[user]*

The owner's answer to a question dialog on or before 2026-11-22, before #1237: "Windows 마운트 만들기". A Windows main server mounts the remote session's project itself, as a ProjFS projection (`FR-X8`, #1236), so a session on a Mac or Linux node works on a Windows server. Owner, 2026-12-05, when asked again: "이미 정했어 이건 이전 결정 찾아봐".

Not done: no WSL route, and a Windows server does not refuse such a session. A 2026-12-05 entry here that said "refuse now, WSL2 later" was wrong (the owner never chose it) and is replaced by this one.

*[leader 승인 2026-12-28, #1237]* Path comparison: the node's project path is read by the node's rules (`FR-X2a`); a Windows root is compared without case, and names inside the project are left to the node's file API.

### D64: Extension regressions block a release, against our own record *[user, 2026-12-04, Q-E84a and Q-E84b, leader relay]*

The owner decided both open questions of #84 on 2026-12-04:

- Q-E84a, "안 함": the extension regression is not run against Microsoft's VS Code build for a side-by-side comparison. A run compares with `expected.json`, recorded from Ember's own green OSE runs.
- Q-E84b, "이 5개로 확정, 릴리스 차단": the pinned list stays `ms-python.python`, `ms-python.debugpy`, `dbaeumer.vscode-eslint`, `redhat.vscode-yaml` and `mhutchie.git-graph`, and both NFR-W1 steps (activation and deep checks) of `test-ose.yml` block the OSE build, so a regression blocks a release (`publish-ose.yml` runs only after a green OSE build).

### D65: A fresh node's manager installs the pinned OSE release on first start *[leader, 2026-12-05]*

Decision [leader, 2026-12-05, #83]: "yes, a fresh node's manager installs the pinned OSE release on first start (OSE is our own open-source build; D27's no-download rule is about Microsoft's VSC only), with a visible progress/failure state, and the explicit install command stays for retries."

Relation to darkpyonix-core D27: D27 forbids the manager from downloading Microsoft's VS Code server (`vsc`) on its own, because that server comes with Microsoft's licence terms the user must accept. OSE (`ose`) is the DarkPyonix build of Code-OSS, released by this project with `SHA256SUMS`, so installing it unasked is not covered by that rule. The `vsc` runtime keeps D27 unchanged: it is installed only with the licence accepted (`FR-W7a`).

Consequences: when the node starts and its manager answers that OSE is not installed, the node runs `darkpyonix editor install --runtime ose --release <OSE_RELEASE>` once, whether or not the server ever sent editor settings. The install state (installing, installed, failed with the reason) is shown where the Ember target's status is shown. A failed install is not retried by itself; the refusal keeps naming the explicit command, which is the retry (`FR-W4` acceptance step 6).

### D66: Another machine reaches a node's DarkPyonix manager only through Ember *[user, 2026-12-05]*

The owner decided core issue DarkPyonix/darkpyonix#131 (core PROJECT Q20) on 2026-12-05: a CLI, IDE or agent on another machine reaches a dedicated DarkPyonix manager only through Ember. The Ember node exposes the manager's port over Ember's own transport (`drivers/ember-network`, the node work wire); core has no letify dependency.

So the node carries the manager's bytes as work. *[leader 승인 2026-12-28, leader]*

- A work kind `ManagerOpen` opens one byte tunnel from an admitted peer to the manager this node already uses for its editor work (`manager.json`, else `DARKPYONIX_MANAGER_URL`, FR-W4b). The tunnel uses the pipe frames of the egress work (FR-X6), with independent half-closes.
- The node adds nothing to the bytes: the caller authenticates to the manager with the manager's own token, unchanged. The node never sends its copy of the token on a tunnel.
- The node serves no new HTTP (D58). On the calling machine a loopback TCP port forwards each connection over one tunnel, so a CLI or IDE there talks to `http://127.0.0.1:<port>` as it would to a local manager.
- Only peers the node's work gate admits (the server peer allow-list, FR-X9b) open a tunnel.

Rejected: a letify or other transport dependency in core (the owner's decision); a manager route on the node's own HTTP (the node serves none); the node injecting the manager token (a tunnel would then grant the manager's full rights to anyone the node admits, beyond what the caller holds).

### D67: The Windows sandbox token restricts with Everyone again, as codex-rs does *[leader, 2026-12-09, #1196]*

The leader, 2026-12-09: Everyone goes back among the restricting SIDs of the Windows sandbox's `WRITE_RESTRICTED` token, as in codex-rs, still without Users, Authenticated Users and the logon SID (`FR-X9l`). This replaces the leader's 2026-12-03 choice, which left Everyone out so that an Everyone-writable folder would stay read-only to the command.

Why: `bcrypt.dll` opens `\Device\CNG` and `\Device\KsecDD` for writing when it loads. Both devices carry the DACL `D:(A;;0x1201bf;;;WD)(A;;FA;;;SY)(A;;FA;;;BA)(A;;0x1200a9;;;RC)(A;;0x1201bf;;;AC)(A;;0x1201bf;;;S-1-15-2-2)` (read on a Windows 11 VM, 2026-12-09). `RESTRICTED` may only read them; write goes to Everyone, SYSTEM, Administrators and the two app package groups. Without one of those among the restricting SIDs, every command that imports `bcrypt.dll` exits with `STATUS_DLL_INIT_FAILED` before `main`: Rust programs that use the system random source, and OpenSSL in Node and Python. In the same VM, `cmd`, `whoami`, `rundll32` and a plain Rust program ran in the sandbox, while `LoadLibrary("bcrypt.dll")` failed with error 1114 (CI run 48210379782, TRAIN 7).

Rejected: the app package groups `S-1-15-2-1` and `S-1-15-2-2` as restricting SIDs (`CreateRestrictedToken` refuses both with `ERROR_INVALID_PARAMETER`); Administrators or SYSTEM (the command could write wherever they may); keeping Everyone out (most commands an agent runs could not start); deny ACEs on Everyone-writable folders found by a scan, as codex-rs's audit does (it covers only the folders it scans). The cost: a folder whose ACL lets Everyone write becomes writable to the command. Folders that only Users, Authenticated Users or the logon session may write stay read-only.

### D68: An agent reaches GitHub through the server's connection, not the session computer's gh *[leader 2026-12-11, #1371]*

Integrations reach a session's agent as MCP tool sets of the Ember MCP gateway (`FR-S14c`, #1269). For those tool sets the server provisions and holds the GitHub connection (`FR-S14`), and calls GitHub with it; the agent never receives the credential.

This narrows D41 for agents only. D41's `gh` login on the session computer stays the path of the GitHub card and the 버전 관리 screen (`FR-L35`, `FR-G8`); an agent's integration tools never use it.

Rejected: letting the GitHub tool set use the session computer's `gh` login (the agent on that computer could then act with the user's whole GitHub identity outside the per-project and per-agent access of `FR-L38`, and the call would not be recorded as Ember activity); not offering GitHub to agents at all (#1269 asks for it).

Why: FR-S14 acceptance 4 keeps integration credentials on the server, and only a server-held connection lets the gateway decide and record every call.

### D69: The app starts on demo data until the account is set up *[user, 2026-12-12, leader relay, #1443]*

The owner, 2026-12-12: "앱 시작했을 때 계정 셋업 전에는 데모로 시작되는게 맞아. 계정 버튼 누르면 그때서야 첫 메인 서버 셋업 화면이 떠야지. 이건 목업 먼저 수정하고 UI도 맞추자."

**Decision.** Until a main server is chosen, the app runs on its demo data and contacts no server. Nothing asks for a server at start: the account button at the foot of the sidebar (on a phone, the menu) is the one way into the first main server setup, and it says that the app is running on demo data. The setup offers this computer's server (with the owner code, `FR-S12`), pairing through the hub and a hand-typed address (`FR-N9`). After a server is chosen the button shows the user and the server line, and pressing it again offers to disconnect, which returns to demo data. The mockup was changed first (the 'Ember 목업' artifact, 12-12 card); the app follows it (`FR-L44`).

Demo data is therefore a state of the shipped app ("no main server chosen"), not a flag. `EMBER_DEMO_DATA` and `EMBER_DEMO_OSE` are removed.

**Overturned.** The leader's 2026-12-05 decision behind #1366 ("`EMBER_DEMO_DATA` is a demo stand-in in the shipping app with no SPEC ID. It is removed, with no flag left") is overturned for the demo source itself: the flags go, the source stays and gets a SPEC ID. AGENTS.md "No stand-ins for a missing part" still holds for a connected app: a screen whose server side is missing gets the server side, and no connected screen shows demo rows.

**Rejected.** Starting on the local default `http://127.0.0.1:8740` and showing not-connected screens (what the app did: the first thing a new user saw was empty screens and, with a server on the same computer, the owner code sheet). A first-run wizard that blocks the app until a server is set (the owner wants the app usable at once). Keeping the flag beside the new state (two ways into one state).

### D70: The user's name comes from an owner profile on the main server *[leader 승인 2026-12-28, 2026-12-12, #1445]*

The client showed a constant, `DEMO_USER` ("BREW"), as the user on every run, also against a real main server: at the foot of the sidebar, in 홈's greeting, in the phone menu and in 계정. No server, hub or OS value stood behind it (AGENTS.md "No stand-ins for a missing part").

**Decision.** The main server keeps an owner profile: one name, beside the owner key (`FR-S12`). When the server is linked to a hub account, the name is that account's GitHub login until a person sets another. The client shows the server's answer and has a state for "not known". On demo data the name is the demo source's. No name is hardcoded in the shell.

**Rejected.** The OS account name of the computer the server runs on, as the source or as a fallback (it names a machine account, not the person, and differs per computer). Reading the hub account from the client (a device that is not paired through the hub has none, and two devices of one owner would disagree with a server that has a set name). Keeping the constant as the value shown before the profile loads (a stand-in again).

### D71: The local computer accepts the working folder of every session on it *[leader 승인 2026-12-28, 2026-12-13, #1453]*

The server's own computer is one in-process node whose allowed roots were `$HOME` alone. The server starts an agent in any folder its user can reach, so a session on a second volume (`/Volumes/...`, `D:\work`) had a working agent and a refused pull request card, file tree, source control and terminals: the node answered "path is outside the allowed roots" for the same folder (real-server run of 2026-12-13).

**Decision.** The working folder of a session on the server's own computer is an allowed root of the local node, beside `$HOME`, from the moment the session exists there (created, or switched back to this computer) and again after a restart. The server data dir and the OSE data root stay denied wherever the roots reach. A filesystem root (`/`, a drive root) is never added: a session started there keeps the `$HOME` rule. A refusal that remains is shown in Korean.

**Why this adds no authority.** Whoever may create a session may already run an agent in that folder with the server user's rights; the roots confine the file API and working directories, not what a command does (`ember-node` `policy.rs`).

**Rejected.** A list of extra roots the owner fills in 설정 (a second step the owner must know about before a project on another volume works). Rooting the local node at `/` (the file API of a paired device would then reach every folder, with or without a session there). Leaving the roots and only translating the refusal (the screens stay broken).

### D72: The release keeps the function names of its programs in files beside them *[leader 승인] (darkpyonix leader, 2027-01-02, #1563)*

The client's programs carried a table of their own function names. It took about 11 MB of the packed 0.4.0 download on Linux x86_64, and nobody needs it to run Ember. It is needed to read a crash report: without it a report shows addresses.

**Decision.** The programs are packed without the names, and every GitHub release holds them in one file for each desktop target (`NFR-R1` (S)). Reason: the file stands beside the version it belongs to, for as long as that version can be downloaded, and the source is public, so the names tell nobody anything new.

**Rejected.** `strip = "symbols"` in the release profile (the names are gone before a copy can be kept). Workflow artifacts (GitHub deletes them after a time, while the version stays in use). A store or symbol server of our own (one more thing to run, for a file that is read rarely). Keeping the names in the programs (every download and every update pays for them).

### D73: The phone's IDE runs on the phone, with a WebAssembly engine in the app in place of Node *[user, 2027-01-02, #80]*

**Decision.** [user, 2027-01-02: "컴퓨터의 서버 연결 옵션 제거 하고 vscode.dev 방식으로 하되, wasm 엔진을 앱 안에 넣어서 node를 대신하는걸로 하자. 그거 좋네. 적어도 너가 이전에 반대했던 노드 호환레이어를 만들거나 노드를 새로 만드른거보다는 나은거잖아."]

1. On Android and iOS the IDE is the OSE web build, run on the phone as vscode.dev runs it (`FR-W5j`).
2. A phone no longer opens the editor server of a computer. `FR-W5a` and what exists only for it on a phone are withdrawn. The desktop is not changed: its VS Code window still opens the computer's editor server (D55).
3. What an extension needs Node for runs in a WebAssembly engine inside the app. We write neither a Node compatibility layer nor a Node of our own.

**What does not change.** VS Code's source is not patched and its extension host is not rewritten (E4): what runs in the engine is VS Code's own code. Files come from the session's computer through the node's file work (`FR-X9`), or from the working copy on the phone (`FR-W5d`).

**Still to be found out** [darkpyonix leader, 2027-01-02]. Which engine, and how much of an extension that needs Node runs in it. To be compared on a real phone: the webview's own engine with VS Code's WASI support, and an engine in the app with an existing Node-compatible runtime for WebAssembly. Memory, start time, licence and, for iOS, running without a JIT and the App Store's rule on downloaded code decide. A program an extension starts by itself (a compiled language server) runs only when it exists as WebAssembly.

**First version** [leader 승인 2027-01-02]. The engine of the first version is the web view with VS Code's own WASI support, so web extensions and WASI programs run. Extensions that need Node are decided after Edge.js's QuickJS edition has been tried on Android, and item 3 is not met for them until then. Not in the first version: an engine in the app that runs Node code, because none is shown to run VS Code's extension host on a phone (`docs/design/POST-1-0-MOBILE-NO-NODE.md` section 2.1).

**Status.** Not built. It starts after the memory work and the toolkit (compose-rust#59). SPEC `FR-W5` to `FR-W5j` follow this.
