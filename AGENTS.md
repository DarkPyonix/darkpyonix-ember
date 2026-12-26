# AGENTS.md

Working agreements for every agent (Claude Code, Codex, Antigravity, sub-agents) in this
repository.

## Project

`darkpyonix-ember` (repo `DarkPyonix/darkpyonix-ember`) is Ember: a multi-provider, LLM-based
development environment and remote IDE. `PROJECT.md` has scope and milestones; `docs/INTENT.md`
decisions; `docs/SPEC.md` requirements; `docs/ARCHITECTURE.md` processes; `docs/IMPLEMENTATION.md`
VS Code questions. Kernel, manager and hub APIs belong to `darkpyonix-core`; Ember links to them.

## Spec and tests first

1. An ID exists in `docs/SPEC.md` before the behaviour lands. A decision that changes scope goes
   into `docs/INTENT.md` first, with what it rejected.
2. Every decision in INTENT and SPEC is tagged **[user]** or **[provisional]**. A tag changes in its
   own commit when the user confirms or overturns it.
3. Failing test first, then code. A requirement with no test is not done.
4. A wrapped agent is integrated against its actual current behaviour (CLI flags, protocol,
   session files), verified by an integration test, never by assumption.
5. The client stays on `dioxus-compose`, with no webview in the launcher or conversation UI
   (`.github/scripts/checks/check-no-webview.sh`). [user, 2026-10-03]

## No legacy or interim code

Owner, 2026-11-29: "레거시 코드들 임시로 남겨둔것들 있던데 왜 일을 그딴식으로 하는거야? 이번에 정상적으로
바로잡도록 하고, 그딴식으로 작업하게 허용한 규정 메모리 문서 전부 리바이즈 진행해".

1. **Nothing temporary merges.** No legacy, interim, transitional, compatibility or parallel code
   path, no "kept for now", no "removed in a later PR". A migration deletes the old path in the
   same PR that adds the new one.
2. **Toolkit bugs are fixed in the toolkit.** A bug in compose-rust, dioxus-compose or
   compose-multiplatform-core-extended gets an issue there and is fixed there first. No workaround
   for it merges in the code that uses the toolkit; that PR waits for the fix or lands with the new
   pin. When a fix ships, the code that waited is cleaned in the next PR and checked on a display
   then, never "kept until checked".
3. **No stand-ins for a missing part.** A screen or client whose server side is missing gets the
   server side built (SPEC first), not a local or demo stand-in in production code.
4. **Old data formats** are migrated once, on read, by a tested migration that has a removal
   date in the SPEC; no field is kept only "for backwards compatibility".
5. Plans and reviews reject any step that schedules a leftover. An existing marker of this kind
   (`TODO(server)`, `TODO(<toolkit>#N)`, "workaround kept until", "legacy", "transitional") is a
   bug to fix, not a convention to copy.

## Sub-agents and builds

- **Coding, research and document sub-agents never run builds.** No `cargo build`, `test`,
  `check`, `clippy` or `run`, and no Chrome or `code serve-web` smoke runs. They write code and
  tests, research, and write documents, and their report says what was not compiled. (User rule,
  2026-10-03: seven sub-agents building at once drove the machine to load 189.)
- **Builds and tests go to one temporary builder sub-agent**, one build at a time with
  `CARGO_BUILD_JOBS=2`, each worktree in its own `target/`. The session does not build itself;
  without a builder, push and let CI build. Never share a `CARGO_TARGET_DIR` between worktrees.
  (User, 2026-10-03: "빌드 작업 니가 직접 하지 말고 서브 에이전트 하나 임시로 만들어서 개한테
  시켜야지", "니가 작업 붙잡고 있으면 다른 일들도 진행이 안되잖아".)
- **CI builds with one fixed Rust, 1.101.0** (leader, 2026-12-26), so a new Rust release cannot fail
  a pull request that did not change the code. `.github/scripts/checks/check-rust-version.sh` checks
  it. A newer Rust comes in its own pull request, which also fixes its new lints.
- Use sub-agents generously for parallel work, each in its own worktree under
  `.claude/worktrees/<name>/`.
- Crates depend on each other by path, and CI runs `cargo test --locked` per crate. When a
  dependency changes, rebuild the dependants so their `Cargo.lock` files update, and commit them
  in the same PR. Today `ember-units/ember-server/` still depends on
  `ember-units/ember-node/`, and the client crate uses both in tests; D58 removes every
  unit-to-unit dependency (FR-D1, lane B of the D58 plan).

## Where files go

Everything an agent makes stays inside this repository: worktrees in `.claude/worktrees/<name>/`,
throwaway work, probes and downloads in `.scratch/<name>/` (both ignored). Not `/tmp`, not a
directory beside this checkout, not the home directory. Large files in a worktree are linked, not
copied. If a task seems to need a path outside the repository, ask first.

**The repository root is fixed.** The root holds `.github/`, `.gitignore`, `.vscode/`,
`AGENTS.md`, `CLAUDE.md`, `LICENSE`, `PROJECT.md`, `README.md`, `docs/`, `drivers/`,
`ember-units/` and `extensions/`, plus the ignored `.claude/` and `.scratch/`. [user, 2026-10-04: the
root holds one product folder like core; the previous root set was never approved.] A new root
entry is added only after the user approves it, and the approval is recorded beside it with the
date and the user's quote. `ember-units/` and `drivers/` are approved root folders [user,
2026-11-27, INTENT D58: "ember-units 폴더 (유닛 간은 절대 참조해서는 안됨)", "drivers 폴더",
"extentions 폴더"]: the units (ember-client, ember-server, ember-node, which never reference each
other) live in `ember-units/`, the shared drivers (ember-network, ember-platform) in `drivers/`, and
the IDE extensions in `extensions/`. A unit or driver folder is its crate root, two levels deep
[user, 2026-11-29: "1번 2단으로 해"]: `ember-units/<unit>/` and `drivers/<driver>/` each hold one
crate, and its former crates are modules under `src/` (#1173). The root no longer has `ember/`: its
last content, the VS Code Web wrapper, was deleted [user, 2026-11-29: "2번 지워"] (#1184). The OSE build pipeline lives in `.github/scripts/ose/` [user, 2026-11-27: "아니 근데 왜 빌드하는 코드를 크레이트 폴더에 넣는데? script에 넣어야지"], shared test vectors in `ember-units/ember-server/vectors/`,
and CI scripts and repository checks in `.github/scripts/`.

## Git

- Branches: `develop` (integration, where work lands) and `main` (protected, default). Only
  `main`, `develop` and `release` live on the remote permanently.
- Work branches are named `feat/<topic>` (existing `feature/*` branches keep their names until
  merged).
- **Push right after every commit.** Never push to `main` directly. Force-push only with the
  user's confirmation.
- **Outside repositories need the owner's approval.** No issue, comment, pull request or fork on
  a repository outside the DarkPyonix, thisisthepy and LogitAI organizations (for example
  DioxusLabs/blitz) without the owner's explicit approval, asked through the leader first. An
  upstream bug stays as our own issue, patch and SPEC note until the owner approves posting
  (owner, 2026-12-12).
- **External libraries stay on their latest release, and local patches go as soon as they are
  unneeded.** An upstream fix we need stays as our own patch. Every external library is kept on
  its latest release; each upgrade re-tests every patch against the new release and deletes, in
  the same PR, each patch the release makes unneeded, so no patch outlives its reason (owner,
  2026-12-12: "계속 패치로 유지하되, 외부 라이브러리 버전은 계속해서 최신 버전으로 업데이트
  해서 패치가 필요 엇ㅂ어지면 바로 제거해.").
- New features: search issues first
  (`gh issue list -R DarkPyonix/darkpyonix-ember --state all --search "<keyword>"`). If none
  fits, write one with completion criteria. Commit on a feature branch off `develop`, push, and
  open a PR into `develop` with `Closes #<N>`. Merge only through that PR. `develop` is not the
  default branch, so close the issue by hand after merging:
  `gh issue close <N> --comment "Landed via #<PR>"`.
- **Merge gate:** wait for every check to finish and merge only if none failed. Merge with
  `gh pr merge --delete-branch`, then remove the local branch and its worktree. Delete a branch
  only after `gh pr view --json state` says `MERGED`.
- **A branch lives until its work is done, and is deleted in the same step** (owner,
  2026-12-14, after finding 148 branches in the Ember repository: "합쳐지면 바로 바로
  지우라고 했지?"; same rule as thisisthepy's repositories). Only `main`, `develop` and
  `release` are standing branches.
  - Merge with `gh pr merge --delete-branch`. In the same step remove the local branch, its
    worktree and every build output made for it (its `target/`, `build/`, scratch folder).
    Work is not finished while any of these remain.
  - A pull request closed without merging: its branch is deleted when it is closed, with the
    reason in a closing comment (superseded by #N, landed through #N, decided against).
  - A CI, train or probe branch, here or on a fork used only to run CI, is deleted as soon as
    its run has been read.
  - No archive tags for deleted branches. A closed pull request keeps its commits on GitHub.
- **No work branch is left behind** (owner, 2026-12-14: "담당이 바뀌거나 사용 상한으로
  멈추면서 중간에 손을 놓은 경우는 발생해서는 안되는거야"). Every pushed work branch has an
  open pull request (a draft while unfinished) that says what is done and what is left. When a
  worker stops, runs out of budget or hands the work to someone else, the pull request is updated
  with that state and the next owner named, in the same step. Splitting work into several
  branches that are then folded into one is not done; when it happens, the folded branches are
  deleted when the combined pull request opens. A branch older than a day with no pull request
  is a finding the leader's hourly check fixes: landed, given its pull request, or deleted.
- Merged branches get no archive tags (user, 2026-10-03: "머지된거 전부
  정리하고, 아카이브는 왜 남겨?").
- Doc-only changes may be committed on `develop` and pushed directly.
- Subject format `<Type>: <imperative summary>` with `Feat`, `Fix`, `Refactor`, `Docs`, `Test`,
  `Chore`. Reference SPEC IDs when relevant.
- **No `Co-Authored-By` trailer and no "Generated with" line** in commits or PR bodies.
- Do not commit `.DS_Store`, `.scratch/`, build outputs or local databases.

## Issues

Owner, 2026-12-26, after finding 182 open issues, dozens of them already landed: "왜 자꾸 이슈
관리가 똑바로 안되는거야? 너의 규정에 문제가 있는거같은데". `develop` is not the default branch, so
GitHub never closes an issue when a pull request merges into it.

1. **An issue is closed in the step that merges its work.** Whoever merges runs
   `gh issue close <N> --comment "Landed via #<PR>"` for every issue the pull request closes. The
   merge is not finished while one of them is open.
2. **`Closes` means every criterion is met.** Write the keyword before each number
   (`Closes #1, closes #2`). A pull request that does part of an issue says `Refs #<N>`, and the
   merge step comments on the issue with what is left.
3. **An issue that waits only for a check** (a display, a device, the owner) says so in its last
   comment, with who checks and how.
4. **One issue per outcome.** Search open and closed issues first. The same work on several
   platforms or harnesses is one issue with a checklist.
5. **The leader's hourly check counts issues too**: open issues, and open issues whose pull
   request has merged. The second number is brought to zero each time: closed, or commented with
   what is left.

## Writing

The house style is thisisthepy/pythonx-compose `docs/style/writing.md` (develop) [user,
2026-10-03: "문서 말투는 pythonx-compose 쪽 기준으로"]. In short: present facts in the present
tense, and anything not built yet with its status and issue number; short declarative sentences;
a reason beside every rule; English and Korean carry the same content without translating word
for word; user documents in 합니다체, internal documents in 한다체.

- **No em-dash (U+2014)** in documents or code (comments, doc strings, strings), because the user
  ruled it out (2026-10-03). Use a comma, a colon or parentheses, or split the sentence. An en-dash
  in a numeric range is fine. `.github/scripts/checks/check-no-em-dash.sh` enforces it in CI; recorded data
  (`.json`, `.jsonl` and test fixtures captured from real CLIs) is exempt.
- **Install and run examples use uv, ppp (pypackpack) and tcl (toolchain-lite) only**, never
  `pip install`, because those are the toolchains the user supports (2026-10-03). Rust examples use
  cargo; Node examples stay as they are.

## CI names


- **Development CI runs only by explicit dispatch, one run at a time** (owner, 2026-11-14).
  Only the leader dispatches `ci.yml` on the latest ref; teammates ask the leader. Batch suites
  and changes into one run. The `dev-ci` group lets a running run finish and replaces a queued
  run with the newest dispatch. Release, tag, release-sync, publishing and Pages triggers remain, and so does the daily
  extension index build of `FR-L31.14b` (owner, 2026-12-16).

Workflows follow the shared thisisthepy naming rule [user, 2026-10-04], so the same check has the
same name in every repository and main's required checks stay readable:
`test.yml` "Test" (basic checks), `test-<target>.yml` "<Target> ..." (special checks such as
`test-ose.yml`), `publish-<target>.yml` "Publish to <target>" (tag releases), `release-sync.yml`
"Release sync" (develop to main, script `.github/scripts/release/sync-release.sh`), `pages.yml`
"Pages". Job names are short English sentence case saying what the job does; a matrix job is
"<What> (<os>, <version>)".

## Who to ask

Questions about project information or Ember's direction go to the darkpyonix leader session, not
the user. The user is asked only for what needs their own approval (force-push, permissions,
publishing) or what the leader cannot answer.

## Verification

A milestone is complete only when its SPEC acceptance criteria pass. Report failures with the
actual output; never mark an item done on assumption. Checks that need real hardware or a person
(a second computer, a real network, the screen) are reported as not yet verified.
