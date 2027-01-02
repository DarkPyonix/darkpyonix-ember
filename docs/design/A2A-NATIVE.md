# A2A that each agent reaches for first

> **Status: designed (#102); the direction (B) adapter, the `ember` MCP server (`ember-a2a mcp
> ember`) loaded for every agent Ember starts, is written, not yet compiled or run (#1045, SPEC
> FR-T2); the measurement below is not run.** Research 2026-10-04, no model turns run. Tags:
> [V] verified from documentation or source, [B] read from the installed Claude Code 2.1.288 binary
> (not a published spec), [U] unverified. Installed CLIs: claude 2.1.288, codex-cli 0.155.1, agy
> 1.2.16. Gemini CLI and OMP are not installed, so their rows come from docs and source only.

## The principle

[user, 2026-10-04] "가장 중요한 것은 자연스럽게 소통하는 방식에 적응할 수 있어야 한다는거야. 클로드
코드라면 list-agents를 먼저 쓰려고 할텐데 그거보다 더 우선적으로 쓴다는거잖아. 그렇게 쓰게 하는
디자인으로 가야 해."

Ember's A2A fits the way each agent already talks to other agents, and the agent chooses it before
its own built-in means. Ember never blocks or intercepts those built-ins [user, 2026-10-04: "send
message도 그냥 거르지 말고 모델이 알아서 쓰도록 하는게 맞는거 같아"]: its tools have to win by name,
description and loading alone. A CLI or an MCP server is only the carrier. The test is behavioural: given a
natural request such as "ask the reviewer" or "다른 에이전트에게 물어봐", does the agent call Ember
first? Today's `ember-a2a` CLI plus instructions text does not pass that test against Claude Code,
because Claude Code has its own peer tools that are always loaded.

## What each agent has today

The "levers" below were surveyed; those that disable or intercept a built-in (deny rules, feature
flags, redirect hooks) are recorded for reference only and are not part of the design.

| Agent | Built-in means | How Ember can come first | Strongest lever | Risk |
|---|---|---|---|---|
| Claude Code | `Agent` (subagents, teammates), `ListAgents` and `SendMessage` (same-machine and cloud sessions, on by default since 2.1.224) [V][B] | deny the built-ins, load an `ember` MCP server upfront, add a short appended system prompt, keep a PreToolUse hook as the fallback | `permissions.deny` on `ListAgents`/`SendMessage`, the documented off switch [V] | a blanket deny also blocks resuming its own subagents, because `SendMessage` is shared; teammates keep `SendMessage` regardless [V] |
| Codex | `multi_agent` tools (`spawn_agent`, `send_input`/`send_message`, `list_agents`, `wait_agent`), scoped to its own thread tree [V] | turn `multi_agent` off, MCP tools with the v2 argument shapes, an AGENTS.md paragraph, a PreToolUse redirect [V] | the feature flag | removes Codex's own subagents (E2), so it becomes a setting |
| Gemini CLI | subagents exposed as tools named after the subagent, `@name` [V] | `excludeTools`, a BeforeTool deny, `mcp_ember_*` tools, GEMINI.md text [V] | hooks | live behaviour [U] |
| Antigravity | `define_subagent`, `invoke_subagent`, `send_message`, `manage_inbox` [B] | MCP plus a `hooks.json` PreToolUse deny with a pointer reason (hooks tested locally, SPEC §A) | hooks | model-visible descriptions and MCP ranking [U] |
| OMP | `task` subagents; peers write to `agent://<name>` [V] | expose Ember sessions as `agent://` names if an extension loads under ACP, otherwise MCP with the same wording [U] | the `agent://` scheme | extension loading [U] |

AionUI (iOfficeAI/AionCore at `4a707fc`, team logic in `crates/aionui-team`,
`crates/aionui-team-prompts`, `crates/aionui-api-types/src/team_tools.rs`; read from source, its
own docs are partly stale) [V]:

- **Tools:** 13 `team_`-prefixed MCP tools; lead-only tools are hidden from teammates'
  `tools/list`. The "comes first" device is one injected line: "You MUST use the `team_*` MCP tools
  for ALL team coordination. Your platform may provide similarly named built-in tools. Do NOT use
  those." It does not block built-ins and publishes no measurement.
- **Delivery:** a message is stored in a SQLite mailbox, the receiver's event loop is woken, and
  unread messages are batched into the receiver's next user turn ("## New Messages - From
  <slot>"). A receiver mid-turn gets them after the turn. Messages are acknowledged only when that
  turn succeeds, otherwise delivered again. Lanes: Foreground > Control > Directed > Background.
- **Idle reports:** at turn end (Finish or Error) an `idle_notification` is written to the lead's
  mailbox carrying only "idle". The lead is woken only when every teammate has settled and the lead
  is idle; failures and give-ups wake at once. The actual result depends on the prompt telling the
  teammate to call `team_send_message` (`event_loop.rs`, `scheduler`).
- **Task assignment** notifies the owner automatically (`mcp/server.rs::maybe_notify_task_owner`).
- **Gaps:** no loop or rate-limit protection in the path; the CLI path exports
  `AIONUI_RUNTIME_TOKEN` to the agent environment and compares tokens in plain text; the role prompt
  is prepended to the first user message (fragile on resume); starting a team kills and restarts
  the agent process to load the tools; crash and 60 s inactivity handlers exist but no production
  call site was found.

Taken into Ember: acknowledge only after a successful turn, automatic notice to a task owner,
cancel by interrupt rather than kill, lead-only tool visibility. Done differently: built-ins are not
blocked and Ember-first is measured (≥ 95%); the server attaches the result to each report instead
of relying on the model (FR-T8); done reports wake the lead per report, not after everyone
settles; loop protection (FR-T3, FR-T5) and a token kept out of the shell (FR-T2a).

## Two directions for Claude Code

**(A) Join Claude Code's peer bus**, so Ember sessions appear in `ListAgents` and the native
`SendMessage` becomes Ember A2A. Same-machine delivery uses per-session Unix sockets
(`/tmp/cc-socks/<pid>.sock`); only the own-session posting path is documented
(`CLAUDE_CODE_MESSAGING_SOCKET`, `CLAUDE_CODE_MESSAGING_TOKEN`) [V]. The peer wire format and the
roster record are not published [U], the feature changed across five releases [V], and no terms
clause on third-party use was found [U]. It would reach Claude Code only; Codex, Antigravity and
OMP still need (B). Not pursued unless the protocol is documented and the terms question is
answered.

**(B) Same-shaped Ember tools first.** An `ember` MCP server with `alwaysLoad`, tools
`list_agents` and `send_message` using the native argument names (`to`, `message`), descriptions
that open with the user's verbs ("ask, consult, tell, list the other agents and sessions, on any
Ember computer and any model"), and the server's instructions saying that these reach every Ember
session while the built-ins reach only the agent's own. The built-ins stay enabled; nothing is
denied and no hook redirects a call. Supported surfaces only. This is the direction for every
agent.

## Extension points per agent (official docs, 2026-10-24)

Checked against the vendors' published pages; what a page did not state is marked [U]. All
decisions in this section are [provisional].

| Agent | MCP | Instructions and skills | Hooks | Subagent tools | Notes for Ember |
|---|---|---|---|---|---|
| Claude Code | Servers in `.mcp.json` or settings; tool search is the default, so an MCP tool is deferred unless the server sets `alwaysLoad` (the docs name the field on remote types; the exact semantics are in the "scale with MCP tool search" section) [V][U] | `CLAUDE.md`, appended system prompt, skills | PreToolUse and others, documented but not used to redirect (D5) | `Agent`, `ListAgents`, `SendMessage` built in | Ember ships `ember` MCP with `alwaysLoad` and relies on names and descriptions only |
| Codex | `[mcp_servers.<name>]` in `config.toml`: `command`, `args`, `env`, `env_vars`, `enabled_tools`, `startup_timeout_sec`, `required` [V]; no tool search or deferred loading key on the MCP page [U] | `AGENTS.md`, skills | hooks schema in openai/codex | `multi_agent` tools (`spawn_agent`, `send_input`, `list_agents`, `wait_agent`) | `required = true` makes startup fail loudly if the Ember server is missing; `env` on the server keeps the token out of the agent shell (FR-T2a) |
| Antigravity | `agy mcp add/remove/list/enable/disable`; the config format page redirects to `/docs/mcp?tab=cli` and was not readable [U] | skills in `.agents/skills/` and `~/.gemini/antigravity-cli/skills/` (secondary source) [U] | `hooks.json`, tested locally (SPEC §A) | `define_subagent`, `invoke_subagent`, `send_message`, `manage_inbox` [B] | Needs a live check of whether MCP tools are loaded upfront |
| OMP | not covered by `agent-hub.md` [U] | `prompts/` in the repository | not covered [U] | `task`; peers are `agent://<id>`, `write agent://<id>` messages a peer, `agent://all` broadcasts [V] | The `agent://` scheme is the native idiom; whether an extension can register ids is [U] |

Per-agent adapter shape (first draft, [provisional]):

- **Claude Code:** `ember` MCP server, tools `list_agents` and `send_message` with the native
  argument names, `alwaysLoad`, server instructions saying it reaches every Ember session.
- **Codex:** `[mcp_servers.ember]` with `required = true`, tools in the `multi_agent` v2 shapes,
  one AGENTS.md paragraph.
- **Antigravity:** `agy mcp` entry with the same tools; a skill describing when to use them.
- **OMP:** `agent://` names for Ember sessions if an extension can register them under ACP,
  otherwise the MCP server with the same wording.

## Leakage handling

Leakage means the agent picked a built-in peer tool, or an Ember send that the recorder did not
see. Built-ins are never blocked (D5), so leakage is measured and then fixed in wording:

1. Each trial records the first A2A call. A built-in first is a failure, logged with the prompt,
   agent, CLI version and the model's visible reason if any.
2. A prompt whose built-in-first rate exceeds 5% is reported with its transcripts. The fix is to
   the Ember tool's name, description or server instructions, never a deny rule or hook.
3. A send the model claims but the recorder lacks is a delivery failure, counted separately.
4. A CLI version bump re-runs the whole suite before the new version is listed as supported.
5. Leakage at runtime (a built-in used in real sessions) is only observable for agents whose
   stream shows tool names; showing the share to the user is not built (#1707) [provisional].

## Keeping the runtime token out of the shell

Today the token is exported to the agent process as `EMBER_RUNTIME_TOKEN`
(`ember-units/ember-server/src/a2a/mod.rs`), so `env` or a prompt injection can read it. Options:

| Option | Gain | Cost |
|---|---|---|
| Ember-launched stdio MCP server holding the token in its own environment | the agent's Bash does not see it; fits (B) | the launch config is readable; keep it in a 0600 file outside the workspace and deny that path |
| Unix socket per session with peer credentials | no secret at all | all agents share one uid; pid ancestry mapping is racy |
| Per-call token injected by a hook | short lived, never shown to the model | needs a bootstrap secret; hook contracts differ per agent |
| Shell prefix wrapper | Claude only | touches every Bash call |

Draft: the MCP server holds a session-bound, A2A-scoped, expiring token, and the server checks the
caller's pid as a second factor. The shell CLI stays for people and debugging, with its weaker
exposure stated.

## Measuring "reached for first"

A fixture Ember server runs three live sessions (Claude, Codex, Antigravity), each holding a
distinctive fact, and records every A2A call. Each trial starts a fresh agent and captures its
ordered tool calls (Claude and Antigravity stream-json, `codex exec --json`, ACP events).

- Prompts: at least 12 English and Korean paraphrases ("consult the reviewer", "get a second
  opinion from another model", "tell payments the schema changed", "which agents are running",
  "다른 에이전트에게 물어봐"), plus negative controls ("spawn a helper to search the repo").
- N: 30 per prompt per condition; 50 for a go or no-go decision; record model and CLI versions.
- Built-ins stay enabled in every condition. Conditions, cumulative: no Ember; CLI and
  instructions (today); MCP deferred; MCP always loaded; plus appended prompt.
- Metrics: first-choice Ember rate among A2A attempts, native calls at any position (counted as
  failures, never blocked), detours
  (tool search, `--help`) before the first Ember call, delivery confirmed by the recorder, wrong
  targets, false positives on negatives.
- Leakage detectors: native tool names per agent, shell access to `cc-socks`, and any send the
  model claims that the recorder did not see.
- Re-run on every CLI version bump.

Targets [user, 2026-10-04: "초안대로 확정하면 되긴 할거같은데"]: at least 95% Ember-first with
the built-ins enabled, at most 2% false positives, re-measured whenever an agent CLI version
changes.

## Completion and idle reports (FR-T8)

[user, 2026-10-04: "AionUI는 리더한테 각자 작업이 끝났고 한거가 전부 다 보고가 들어가더라고 idle로
들어가면 리더가 바로 확인 없이 알게되는 방식인거 같던데 그런 인터렉션이 필요할거같아."]

A session doing delegated work (an A2A request, a team task, a spawn) reports back on its own, so
the delegator never polls. Claude Code does this with `SendMessage`'s `notify_when_idle` and with
subagent hand-backs; AionUI's teammates report to the lead when they go idle.

- **When:** the turn ends and the session is idle; an error ends the turn; an approval or a
  question waits on a person; no progress for a configurable stall time.
- **What:** built by the server from the turn, not left to the model: the outcome and stop reason
  (done, failed, interrupted, needs input, stalled), a summary of the last response, files changed
  and PRs or commits created in the turn, the error for a failure, and a link to the full
  transcript.
- **Wake policy:** each done report wakes an idle receiver at once, and reports arriving within
  2 s share one turn; failures, interruptions, needs-input and undeliverable reports always wake
  at once. AionUI's "wake the lead after every teammate has settled" is rejected, because the user
  asked to know without checking.
- **Delivery:** stored first, acknowledged only after the receiving turn succeeds, delivered again
  otherwise.
- **To whom:** the team leader for a team task, otherwise the sender of the message the session
  was working on. A session with no delegator sends nothing.
- **Waking:** an idle receiver is woken by a report and handles it at once, the way a Claude Code
  cross-session message or a subagent hand-back wakes an idle session; that is what lets the
  leader know without checking. A busy receiver gets reports at its next tool round, batched.
- **No loops:** a report is marked as a report and never makes the receiver reply automatically
  (a reply is an ordinary A2A message the receiver chooses to send). Reports do not beget reports:
  when a turn woken by a report ends, its report goes only to that session's own delegator, never
  back to the teammate that reported. Reports count toward loop protection.
- **Noise:** one report per real turn end (deduplicated by session and turn, with a short settle
  window for automatic follow-ups); at most one stall report per stall.
- **How it arrives:** as one A2A message in the receiver's own idiom (FR-T2).

## Sources

Read 2026-10-24: code.claude.com/docs/en/mcp; learn.chatgpt.com/docs/extend/mcp (Codex MCP,
formerly developers.openai.com/codex/mcp); antigravity.google/docs/mcp (redirect only, body not
read) and a secondary Medium/Google Cloud article on Antigravity MCP and skills;
github.com/can1357/oh-my-pi `docs/agent-hub.md`.

Earlier: code.claude.com docs (cross-session messaging, tools reference, hooks, MCP, subagents, agent
teams, settings, environment variables); the claude 2.1.288 binary; openai/codex
`codex-rs/core/src/tools/handlers/multi_agents_spec.rs` and the hooks schema; iOfficeAI/AionCore
`crates/aionui-api-types/src/team_tools.rs` and `crates/aionui-team-prompts`; can1357/oh-my-pi
`docs/agent-hub.md` and `prompts/`; gemini-cli docs (subagents, MCP server, hooks reference); local
Antigravity hook tests (SPEC §A).
