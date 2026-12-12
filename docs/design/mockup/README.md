# Client mockup

The browser mockup of the Ember client (#151, v8, 2026-10-25). Each page behaves like the app
with demo data kept in browser storage; `index.html` lists the screens. It is the reference the
client screens are compared with: `.github/scripts/preview/side-by-side.sh` renders its pages at
the capture sizes and joins them with the app captures (FR-L37, #222), and the CI job "Screen
previews" (`.github/workflows/test-previews.yml`) does the same on every dispatched run.

Kept in this public repository by the owner's approval (2026-11-21, through the leader: "commit
the mockup to darkpyonix-ember docs/design/mockup/ (public OK)"). Only the files the pages load
are here: the pages, their CSS and JS, the phoenix-fold logo and the DarkPyonix logo image. The
review notes, reference screenshots of other products, the icon-pack comparison and the logo
review stayed out, because the comparison does not need them and the screenshots are not ours to
publish.

Open it from a local server (`uv run python -m http.server 4000` in this folder), because the pages
load each other's scripts.

`icons.js` holds icon paths from Heroicons (MIT, Copyright (c) Tailwind Labs, Inc.,
https://github.com/tailwindlabs/heroicons).

## Tools, dashboard reveal and the app bar mark (2026-11-27, INTENT D58)

The owner asked for these on 2026-11-27: "도구 섹션에서 프로젝트별로 에이전트 별로 접근 권한 설정 따로
할 수 있게 해줘야지. 지금 목업 기준으로 메인 페이지에 있는 대시보드 같은거에 있는 여러 연동 관련 부분들을
도구 섹션으로 분리해야 하고 대시보드는 아래쪽 스크롤이 아니라 메인 페이지 위쪽 스크롤을 하면 나오는걸로
수정해야 해. 스크롤을 끝까지 당기면 쏟아져 나오는걸로 하고 다크피닉스 로고 눌러도 나오는걸로 하고. 그리고
목업 앱바에 있는 다크피닉스 로고는 좀 심플리파이드 한 버전으로 수정이 필요할거 같아. 실제 다크피닉스 로고를
그대로 쓰는 케이스는 Ember editor의 왼쪽 상단 로고, 그리고 앱 작업 표시줄 로고 자체. 이렇게 두군데에서만
사용되도록 해야지."

- **도구 (Tools)**, `tools.html` (`tools.js`, `tools.css`, data in `EMBER_DEMO.tools`): ember-server's Tools section,
  in the sidebar after 에이전트 and in the phone's 더보기 sheet. It has three sections: 연동 (the integration cards
  that were on the Home dashboard), MCP 서버, and 서버 CLI. Every agent CLI runs on ember-server. Each tool opens
  an access sheet; the access model changed on 2026-11-29 (next section). Captures: `tools.html#mcp` filters,
  `tools.html#cli:gh` or `tools.html#int:github` opens the sheet, `tools.html#int:calendar/rules` opens the rules
  tab.
- **Home dashboard**: no longer below the composer. Pulling Home down from the top (wheel or touch) shows a
  progress hint; a full pull pours the dashboard out over the page. The app bar mark, the phone's top-left mark
  and the "오늘의 팀" pill also open it. The close button, Escape, the bottom pill and pushing past the bottom edge
  close it. Reduced motion swaps the pour for a short fade. Captures: `home.html#dash` (open), `home.html#pull`
  (partial pull), or `Ember.dash.open()`, `Ember.dash.pull(px)`, `Ember.dash.close()`.
- **App bar mark**: `logo/phoenix-fold/mark-simple.svg`, a flat single-colour trace of the phoenix silhouette
  (inlined by `core.js` as `BRAND.mark`, colour `--brand-mark`). The full logo (`mark-sm.svg`, `BRAND.full`) stays
  only at the Ember editor's top left and as the taskbar/dock icon (the favicon in the mockup). The sidebar
  toggle is its own button next to the brand again, because the mark now opens the dashboard.

## Tool access per project, agent and session (2026-11-29, INTENT D58)

The owner asked on 2026-11-29: "아냐 그냥 거기 있어도 될거같은데 프로젝트 화면이랑 세션별 개별 세팅에는 넣어줘.
각 프로젝트별로, 그리고 각 대화 세션별로 허용할 수 있어야 하니까". The Tools screen stays where it is in the nav, and
the same access model also appears in the project settings and in each conversation.

- **Model** (`toolacc.js`, `toolacc.css`, loaded by `tools.html`, `project.html` and `conversation.html`): each tool
  (integration, MCP server, server CLI) is set on three levels, project, agent (the agent kind of a conversation:
  Claude Code, Codex, Gemini CLI) and session (one conversation), each 허용, 요청 시 확인, 차단 or unset. A session
  gets the most restrictive of its project's, its agent's and its own setting: any 차단 wins, and 확인 beats 허용.
  A level left unset takes no part; with all three unset the tool's 기본값 applies. A session therefore cannot loosen
  a project or agent setting, and the session control shows the looser options disabled with the reason. Data:
  `EMBER_DEMO.tools.access[toolKey] = {def, projects, agents, sessions}`. Saved demo state in the old shape is
  replaced on load.
- **Tools screen**: the access sheet has 기본값 and three groups, 프로젝트, 에이전트 and 세션 (filterable by project).
  Each session row shows its own control and the effective result with a reason such as "프로젝트 차단" or
  "에이전트에서 확인". Row summaries count the effective mode over all sessions, plus the number of agent and
  session settings ("개별").
- **Project settings**: a 도구 접근 section lists every tool with this project's setting and a link
  "도구 화면에서 보기" to `tools.html#<kind>:<id>`. A change applies at once.
- **Session**: the conversation's 세션 정보 panel has a 도구 접근 section (effective counts and 설정), and the
  top bar has a shield button. Both open the session sheet: each tool's session setting, the project and agent
  values, and the effective mode with its reason.
- **Server CLIs**: a CLI registered on the server runs on the server, with the server's install and login. It is
  never installed or logged in per node. When a node's terminal meets the CLI's name, the call runs on the server
  and its input and output are relayed to the node's terminal; each CLI row says "서버에서 실행 · 노드 터미널로
  중계". The per-node lookup chips (PATH, environment variable) are gone.
- **Hash hooks**: `tools.html#int:github` (access sheet), `project.html#<projectId>/tools` (settings scrolled to
  도구 접근; `project.html#tools` uses the first project), `conversation.html#<sessionId>/tools` (session sheet,
  e.g. `#s1/tools`).
- **Captures**: `captures/2026-11-29-tools-access/`, light and dark at 1440 and 390: `tools-access` (sheet top:
  기본값 and 프로젝트), `tools-access-groups` (scrolled to 에이전트 and 세션), `tools-cli` (the server CLI rows),
  `project-tools`, `session-tools`.

## CLI & Skill, 지식 and 에이전트 conversations, the PWA window (2026-11-30, INTENT D59)

The owner's four D59 features, as relayed by the leader. This mockup draws three of them. The fourth, runtime-editable UI (`FR-L43`), waits on research and has no screen yet.

- **CLI & Skill** (`FR-S18`, #1242): the Tools section's CLI kind is now titled **CLI & Skill**. It lists CLIs and agent skills together, and each row carries a kind pill (**CLI** or **Skill**) plus the same access summary and **접근 권한** sheet as before (default, project, agent, session). Only CLI rows show **서버에서 실행 · 노드 터미널로 중계**, because a skill goes to the allowed sessions' agents and is not relayed. The register button is **CLI 또는 Skill 등록**, and it opens a sheet with a CLI/Skill switch (`tools.html#cli/add`, `#cli/add:skill`). A CLI's register sheet and its access sheet both carry a dashed **추천 스킬** box. In the app, the access sheet lists the skills the CLI's installer reported, each marked 등록됨 or 등록 안 됨. For the owner, one that is not registered has **스킬 등록**, which opens the register sheet on Skill prefilled with it (`FR-S18b`, decided 2026-12-05; the earlier **미정** placeholder is gone). Skill rows are stored in `D.tools.clis` with `kind:"skill"`, and their keys stay `cli:<id>`, because the API name of the kind (`clis` today) is still open.
- **지식 / 에이전트** (`FR-S19`, `FR-L42`, #1244): the home composer and the **새 팀원** dialog both get a required **대화 종류** picker (**지식**, **에이전트**). Neither option is picked at first, and sending without one outlines the picker in red and shows the toast "대화 종류를 고르세요: 지식 또는 에이전트". A conversation shows its mode as a badge in the session list, in the project member rows and in the conversation top bar. A 지식 conversation opens with a strip that explains the mode and carries **에이전트 만들기** marked **아직 없음**, because what it produces is still open. The data field is `chat:"knowledge"|"agent"`, and sessions saved without it count as 에이전트. Demo: `conversation.html#k1` (지식) and `s9`.
- **PWA window** (`FR-L41`, #1243): `pwa.html` is the second Ember window. It has a native top bar (title, **ember-지식 대화에서 열림** link back, address, a **PWA** pill, reload, **앱으로 설치**) around a dashed frame labelled **웹뷰 (툴킷 webview 위젯)**, which holds the dashboard that `k1` made. Only that frame is a webview, so the launcher and conversation still pass check-no-webview. **앱으로 설치** (`pwa.html#install`, `#install:offline`, `#install:native`) offers three build modes: **온라인 페이지**, **오프라인 페이지** and **네이티브 (dioxus-compose)**, each with one line of description. A dashed **아직 정하지 않은 것** box lists the open points (where an app is installed, how native mode converts a page). The conversation's web card links there with **PWA 창으로 열기**.
- **Captures**: `captures/2026-11-30-d59/`, light and dark at 1440 and 390: `tools-cli` (full page), `tools-cli-gh`, `tools-cli-skill`, `tools-cli-add`, `home-chatmode`, `home-chatmode-need`, `session-new`, `session-knowledge`, `session-multi`, `pwa`, `pwa-install`.

### Owner review of #1250 (2026-11-30, FR-L10.6, FR-S19, FR-L42)

- **Session list holds 에이전트 conversations only.** `projSessions` leaves 지식 conversations out, so they are missing from the session tab, the project member list, the multi view and every count. The 지식/에이전트 badge in list rows is gone because every row there is 에이전트; the badge stays in the conversation top bar. The project screen has a **지식** card (`projKnowledge`; capture `project-knowledge`), whose rows open the conversation.
- **대화 종류 toggle.** One button sits at the composer's top-left, on the text input's line, and the text starts beside it. It starts at **지식**; one press switches it to **에이전트** and back. No label, hint or missing-mode toast. The 새 팀원 dialog uses the same toggle with the same default (provisional in FR-L42).
- **Composer chips** run 프로젝트, 기기, 모델, 보안 on Home and in the conversation. In the conversation, project and device are fixed for the session and show as read-only chips; at 390 they show icons only and the row wraps. The model chip shows the model and effort only (`Opus 5.5 · 높음`), without the harness name, through `Ember.modelPicker.html({short:true})`.
- **에이전트 만들기** is enabled and repeatable. The 지식 strip lists the agents already made from it ("이 지식으로 만든 에이전트 N" and their names).
- **Sidebar** (FR-L10.6): collapse and expand animate the grid width (`.22s cubic-bezier(.2,0,0,1)`; labels fade over `.16s`; no transition under `prefers-reduced-motion`). Collapsing changes only the width, and every icon keeps its x and y. The footer's second line is the main server and its state (`mac-mini · 연결됨`). Padding: `.side` bottom `var(--sp2)` (8px, was 20px); `.me` padding `var(--sp2)` (8px, was 12px 8px). Line heights: footer name and server line `1.25`; logo `Ember` and `darkpyonix` `1.2`.
- **Captures** added: `project-knowledge`, `home-chatmode-agent` (replaces `home-chatmode-need`), and `sidebar-expanded`, `sidebar-collapsed`, `sidebar-mid` (1440 only; `sidebar-mid` is 90 ms into the collapse).
- **Toggle above the composer** (FR-L42, owner 2026-11-30): compose-rust's text field has no first-line indent, so the 지식/에이전트 toggle sits just above the Home composer at its top-left. `.hm-cwrap` has the composer's width (`min(720px,100%)`) and a gap of `var(--sp2)` (8px) above the composer; the toggle is inset `var(--sp2)` (8px) from the composer's left edge. The input uses the full width from the composer's left padding. The 새 팀원 dialog already had the toggle in its own field, outside any input, so it is unchanged. Capture `home-chatmode-long` shows a long message wrapping across the full width.

## Demo until a main server is chosen (2026-12-12, INTENT D68)

The owner asked for this on 2026-12-12: "앱 시작했을 때 계정 셋업 전에는 데모로 시작되는게 맞아. 계정 버튼
누르면 그때서야 첫 메인 서버 셋업 화면이 떠야지."

- The mockup starts on demo data. The account button (the foot of the sidebar, the avatar in the
  rail, the first row of the phone menu) shows a dashed avatar, **계정 설정** and **데모로 실행 중**.
- Pressing it opens **메인 서버 설정** (`core.js` `setupSheet`): **이 컴퓨터의 서버** (the row 이 컴퓨터
  with its address, what the check found and 연결), **허브로 연결** (register this device, the code,
  the account's main servers) and **직접 입력** (this device's peer id with 복사, the server
  address, the relay). Nothing asks for a server at start.
- After 연결 the button shows the user and the server, and opens **계정** (`accountSheet`) with
  **연결 해제**, which goes back to demo data. 데모 초기화 also clears the choice
  (`localStorage` key `ember.account`).
- The app's rule is SPEC `FR-L44`.

## The user's name is the main server's owner name (2026-12-13, INTENT D69)

- **계정** (`core.js` `accountSheet`) shows the owner's name, then an **이름** field with **저장**
  and the line "사이드바와 홈 인사말에 표시됩니다. 메인 서버에 저장됩니다." The line
  "GitHub 계정 · darkpyonix.dev 허브" under the name is gone: the server fills the name from the
  hub account's GitHub login until a person sets one, and the sheet shows the one name.
- The mockup's name is its demo data's (`data.js` `me`). In the app, a server with no name shows
  **이름 없음**, a person glyph in the avatar, and the greeting without a name.
- The app's rule is SPEC `FR-L44.7`; the server's is `FR-S20`.
