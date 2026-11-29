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
