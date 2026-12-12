# Multi-computer and multi-account team run (FR-T7, #82)

Status: **the server side is built and the T0 runner judges I1 to I7 in CI
(`ember-units/ember-server/tests/live_team.rs`). The real-agent tiers are not built (G3, V2 of
`docs/design/POST-1-0-REAL-TEAMS.md`), so a real two-computer, two-account run still follows the
manual steps in section 3. It is not yet verified and requires the owner (G4). This document keeps
only what the runner does not do.**

Requirement (`docs/SPEC.md` `FR-T7`, `FR-T1`, `FR-X1`..`FR-X3`, `FR-U1`..`FR-U2`, #82): a leader
session spawns teammate sessions across two real computers and two isolated accounts (Claude Code
and Codex), assigns tasks, exchanges team mail and A2A messages, and verifies that each teammate's
tool calls run on its assigned computer and under its assigned account.

---

## 0. The runner (`ember-units/ember-server/scripts/team-run.sh`)

The manual steps below are to become one command (`docs/design/POST-1-0-REAL-TEAMS.md` 4.2):

```sh
EMBER_E2E_TEAM_LEAD_ACCOUNT=<claude account id> EMBER_E2E_TEAM_MATE_ACCOUNT=<codex account id> \
  EMBER_E2E_TEAM_COMPUTER=<computer B id> EMBER_E2E_TEAM_DIR=<path on both computers> \
  ember-units/ember-server/scripts/team-run.sh
```

What the runner does (tier T0, in CI, `fr_t7_team_runner_judges_a_scripted_team`): a scripted
team copies a marker only "computer B" has, mails it to the leader and closes its task. Midway,
computer B stops answering and comes back (simulated through the same `teammate_moved` call the
FR-X3 watcher makes). The runner judges I1 to I7 and writes `evidence.json` from an allow list,
with no token, account credential, marker value or prompt text in it:

- I1 to I5: roles, accounts apart, the marker reported, the file on B, task done and mail sent.
- I6: the leader holds the FR-T8 report of the teammate's finished turn without asking for it.
- I7: the teammate continued on the main server while B was away and returned to B, and the
  leader got exactly one notice per move.

`team-run.sh` reads the configuration and reports `skipped`; logins are the owner's, so a missing
account is a skip, not a failure (FR-U1). Until V2 the owner does section 1 and one run of
section 3.

---

## 1. What requires the owner's action (`[OWNER ACTION REQUIRED]`)

An agent session on this machine cannot complete #82 alone because three parts need physical
hardware and interactive vendor sign-ins:

1. **`[OWNER ACTION REQUIRED]` Second physical computer (`computer-b`) running `ember-node`**:
   - Start `ember-node` on a second machine (LAN or behind NAT; the node always runs the letify
     transport and the main server reaches it only by its peer id, never by an HTTP address,
     FR-X9h) and pair it with the main server using the one-time enrol code
     (`POST /api/computers/enrol-codes` or the app's `+ 컴퓨터 추가` sheet,
     `ember-node enrol <code> --server <door-url> --transport`, plus `--addr <host:port>` of the
     node's letify listener on a LAN without the hub, then confirm in the app or via
     `POST /api/computers/enrol-requests/{id}/confirm`).
   - Verify the project folder exists at the same absolute path on both machines. A spawn onto
     computer B is refused, with the reason, when the leader's directory is missing there
     (FR-T7 (b), #82). Alternatively, enable `EMBER_MOUNT` when using remote file mounts.
2. **`[OWNER ACTION REQUIRED]` Two isolated accounts logged into the vendor CLIs (`FR-U1`)**:
   - Ember never automates vendor login or copies credentials (`ember-units/ember-server/src/accounts/mod.rs`).
   - After creating two account slots via `POST /api/accounts` (for example one `claude-code`
     account `cc-acct-1` and one `codex` account `cx-acct-2`, or two accounts per harness), run the
     login command printed in `login.command` of the response on the main server host:
     - Claude Code: `CLAUDE_CONFIG_DIR=<data-dir>/accounts/<id> claude auth login`
     - Codex: `CODEX_HOME=<data-dir>/accounts/<id> codex login`
   - Ensure `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, and `CODEX_API_KEY` are **unset** in the
     `ember-server` process environment so they do not override the per-account directories.
3. **`[OWNER ACTION REQUIRED]` Real model turns**:
   - The run spends a small number of real tokens on Claude Code (`haiku` or `sonnet`) and Codex to
     execute `ember-a2a team spawn`, `task add`, `task update`, and `mail send`.

---

## 2. Architecture of a multi-computer, multi-account team (`FR-T7`)

```
Main server (Computer A: ember-server + ember-shim + ember-a2a + ember-exec)
 ├── Leader session ("lead", Claude Code, account: cc-acct-1, computer: local)
 │     └── runs `ember-a2a team spawn worker-b --agent codex --account <cx-acct-2> --computer <comp-b> "..."`
 └── Teammate session ("worker-b", Codex, account: cx-acct-2, computer: comp-b)
       ├── Process runs on Main server under `ember-shim`, with `CODEX_HOME=<data>/accounts/<cx-acct-2>`
       ├── API egress (`HTTPS_PROXY`) tunnels through `comp-b`'s `/egress` (`FR-X6`)
       └── Tool calls / commands execute on Computer B (`ember-node`) and return results
```

Every arrow to Computer B goes over the server's transport to B's peer id (FR-X9h): Codex's
executor on the server (its process and file requests become work, FR-X9l), `/egress`, file
calls and the work wire. A Claude Code teammate's Bash tool
runs `ember-exec`, which has no transport identity of its own: it speaks work frames to the
server's exec bridge on a 0600 socket (an owner-only pipe on Windows) with its launch's secret
(`EMBER_EXEC_BRIDGE`, `EMBER_EXEC_SECRET`), and the bridge forwards them to B's `ember-work`
service (FR-X9i). No node URL or node token is in any agent's environment.

- All agent processes and shims (`ember-shim`) live on the main server (`INTENT.md` D3, `FR-S8`),
  and `ember-a2a` talks to the main server over loopback (`EMBER_URL`, `EMBER_RUNTIME_TOKEN`).
- A teammate runs under its harness's profile (`INTENT.md` D30): the project's override, else the
  account router. `--account` pins one account and is kept for verification runs like this one,
  which must prove the two accounts are apart (FR-T7 (a)).
- When the leader passes `--account <account-id>` and `--computer <computer-id>` to
  `ember-a2a team spawn`:
  1. `Sessions::create_with_account` binds the teammate session to `<account-id>` (`FR-U1`/`FR-U2`),
     injecting `CLAUDE_CONFIG_DIR` or `CODEX_HOME` at process start.
  2. `a2a.set_computer_setter` (`ember-units/ember-server/src/main.rs`) calls
     `Computers::switch(&sessions, &session_id, &computer_id)` (`FR-X3`), placing the teammate's
     tool execution and egress proxy on `<computer-id>`. It also designates that computer, so the
     D20 fallback applies: when computer B stops answering, the teammate continues on the main
     server and returns later, and the leader is told of each move (FR-T7 (c)).
  3. The initial prompt is delivered as an A2A message from `lead` (`FR-T3`), waking the teammate.

---

## 3. Step-by-step run procedure

Assume `BASE="http://127.0.0.1:8740"` (or `18740` under `real-server-smoke.sh`) and
`HDR="<data-dir>/secrets/auth.header"` containing `Authorization: Bearer <server-token>`.

### Step 1: Verify binaries next to `ember-server`

`ember-server`, `ember-shim`, `ember-a2a`, and `ember-exec` must sit in the same binary directory:

```sh
(cd ember-units/ember-server && CARGO_BUILD_JOBS=2 cargo build --release --bins)
(cd ember-units/ember-node   && CARGO_BUILD_JOBS=2 cargo build --release)
```

### Step 2: Create and sign in two accounts (`[OWNER ACTION REQUIRED]`)

Create one account for Claude Code and one for Codex (or two accounts for the same harness):

```sh
# 1. Create the Claude Code account slot
curl -sS -H @"$HDR" -H 'content-type: application/json' \
  -d '{"agent":"claude-code","label":"team-claude-a"}' \
  "$BASE/api/accounts" | jq .

# 2. Create the Codex account slot
curl -sS -H @"$HDR" -H 'content-type: application/json' \
  -d '{"agent":"codex","label":"team-codex-b"}' \
  "$BASE/api/accounts" | jq .
```

Copy the `id` (`CC_ACCT`, `CX_ACCT`) and run each account's `login.command` in a terminal on the
main server (`[OWNER ACTION REQUIRED]`), then verify both report `logged_in`:

```sh
curl -sS -X POST -H @"$HDR" "$BASE/api/accounts/$CC_ACCT/check" | jq '.status'
curl -sS -X POST -H @"$HDR" "$BASE/api/accounts/$CX_ACCT/check" | jq '.status'
```

### Step 3: Enrol the second computer (`[OWNER ACTION REQUIRED]`)

Ensure `ember-server` is started with `EMBER_ENROL_LISTEN` set and with its transport on
(`EMBER_TRANSPORT=1`): every computer joins by its peer id and the server reaches it only over the
transport (FR-X9h), so a server without the transport registers no computer. The door stays closed until a code is minted and closes when no enrolment needs it; set
`EMBER_ENROL_AUTO_CLOSE=0` to keep it open from startup (`FR-C2l`). Mint a one-time code on the main server:

```sh
curl -sS -X POST -H @"$HDR" "$BASE/api/computers/enrol-codes" | jq .
```

On the second computer (`computer-b`), run the printed `ember-node enrol ...` command with
`--transport` (and `--addr <host:port>` of its letify listener on a LAN without the hub), then
confirm the join request on the main server (or in the app's `+ 컴퓨터 추가` sheet):

```sh
# List pending enrol requests to get ENROL_ID and fingerprint
curl -sS -H @"$HDR" "$BASE/api/computers/enrol-requests" | jq .

# Confirm the request
curl -sS -X POST -H @"$HDR" -H 'content-type: application/json' \
  -d "{\"expect_fingerprint\":\"$FINGERPRINT\"}" \
  "$BASE/api/computers/enrol-requests/$ENROL_ID/confirm" | jq .
```

Record the new computer's `id` as `COMP_B`, and verify `reachable: true`:

```sh
curl -sS -H @"$HDR" "$BASE/api/computers/$COMP_B" | jq '{id, name, reachable}'
```

### Step 4: Create the project and the leader session on Computer A (`local`)

Create a shared project path `/tmp/ember-team-run` on both Computer A and Computer B, then create
the leader session on `local` with account `$CC_ACCT`:

```sh
curl -sS -H @"$HDR" -H 'content-type: application/json' \
  -d '{"name":"team-verify"}' "$BASE/api/projects" | jq .

curl -sS -H @"$HDR" -H 'content-type: application/json' \
  -d "{\"project\":\"team-verify\",\"agent\":\"claude-code\",\"model\":\"haiku\",\"account\":\"$CC_ACCT\",\"cwd\":\"/tmp/ember-team-run\",\"title\":\"lead\"}" \
  "$BASE/api/sessions" | jq .
```

Record the leader session's `id` as `LEAD_ID`.

### Step 5: Instruct the leader to spawn a teammate on `COMP_B` and `$CX_ACCT`

Send the leader a prompt that spawns `worker` on `--agent codex --account $CX_ACCT --computer $COMP_B`,
creates a task, and waits for the teammate's mail:

```sh
curl -sS -X POST -H @"$HDR" -H 'content-type: application/json' \
  -d "{\"text\":\"Use ember-a2a via Bash to: (1) add a task 'Check hostname on computer B' with 'ember-a2a task add', (2) spawn a teammate named worker with 'ember-a2a team spawn worker --agent codex --account $CX_ACCT --computer $COMP_B -- Check uname -n and hostname, update task 1 to done, and send the hostname to lead with ember-a2a mail send lead <hostname>'. Stop after spawning.\"}" \
  "$BASE/api/sessions/$LEAD_ID/messages"
```

Approve the Bash tool calls (or enable approve-all on both sessions for the test run:
`PUT /api/sessions/$LEAD_ID/approve-all` `{"enabled":true}`).

### Step 6: Verify the completion criteria (`FR-T7`, #82)

Once both turns settle, check the invariants the T0 runner judges in-process (section 0), here
against real agents and hardware, and record the outputs in `docs/SPEC.md` under `FR-T7`:

1. **Team membership and roles**:
   ```sh
   curl -sS -H @"$HDR" "$BASE/api/teams" | jq .
   ```
   - One team exists in project `team-verify` with `lead` (`role: "leader"`, `agent: "claude-code"`)
     and `worker` (`role: "teammate"`, `agent: "codex"`).
2. **Account isolation (`FR-U1`, `FR-U2`)**:
   ```sh
   curl -sS -H @"$HDR" "$BASE/api/sessions/$LEAD_ID" | jq '.session | {id, agent, account_id, account_reason}'
   curl -sS -H @"$HDR" "$BASE/api/sessions/$WORKER_ID" | jq '.session | {id, agent, account_id, account_reason}'
   ```
   - `lead` has `account_id == $CC_ACCT`; `worker` has `account_id == $CX_ACCT`.
3. **Computer placement (`FR-X1`..`FR-X3`)**:
   ```sh
   curl -sS -H @"$HDR" "$BASE/api/sessions/$WORKER_ID/computer" | jq .
   ```
   - `worker` reports `computer_id == $COMP_B`, and the hostname reported in its transcript / mail
     is Computer B's hostname, not Computer A's.
   - In `GET /api/teams`, `worker` has `designated_computer` and `current_computer` equal to
     `$COMP_B`.
4. **Shared task list and mailbox (`FR-T7`)**:
   - Task `#1` in the team's task list has `status: "done"`.
   - The team mailbox contains the message from `worker` to `lead` with Computer B's hostname, and
     `lead`'s transcript shows the delivered `[ember a2a]` mail.
5. **Report without polling (`FR-T8`)**:
   - `lead`'s transcript has an `[ember a2a] Report ... from session $WORKER_ID` message with
     `Outcome: done`, `Computer: <computer B's name>` and `Account: <the Codex account's label>`.
     Before it arrived, the leader made no status call.
6. **Lost computer (I7, D20)**: give `worker` a second task, then stop `ember-node` on computer B
   while it works. Within about 20 s (`EMBER_FALLBACK_PROBES` x `EMBER_FALLBACK_INTERVAL_SECS`)
   `GET /api/teams` shows `worker` with `current_computer: "local"` and `lead` has one
   `[Ember team notice]` naming the move. Start `ember-node` again: `current_computer` returns to
   `$COMP_B` and `lead` has exactly one more notice. Only this step needs the owner's hands on B.
