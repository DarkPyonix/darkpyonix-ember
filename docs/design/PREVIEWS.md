# Previews: app next to mockup (SPEC FR-L37)

Status (#222): CI runs the mockup-pair script. The `#[Preview]` entries are
written; exporting them to PNG in CI is not built (compose-rust#1183).

## English

### What it does

`.github/scripts/preview/side-by-side.sh` captures every client screen next to its mockup render.
For each row of `.github/scripts/preview/screens.tsv`, at each size and theme, it:

1. renders the mockup page in headless Chromium at the same size and theme
   (`side_by_side.py render`, Playwright through `uv run --with playwright`);
2. starts the client, built with the `review-capture` feature, on demo data (a fresh `EMBER_DATA_DIR` and no server variable, FR-L44.1) with `EMBER_CR_SHELL`,
   `EMBER_CR_SIZE`, `EMBER_CR_ROUTE` and the row's other `EMBER_CR_*` hooks, waits for the first
   frame, and captures the window by its own window id (`window-id.js`);
3. converts the capture to sRGB with `sips`, because a capture carries the display profile and
   token colours match only on the converted copy;
4. joins the two images, app on the left and mockup on the right
   (`side_by_side.py join`, Pillow through `uv run --with pillow`).

Sizes: 1440x900, 1024x800, 768x900, 390x844. Themes: light and dark.

It runs on macOS only for now, because it uses `screencapture`, CoreGraphics window ids and
`sips`. It needs a display and the Screen Recording permission for the terminal that runs it. The
CI job "Screen previews" (`.github/workflows/test-previews.yml`, #222) runs it on a hosted
`macos-15` runner and uploads the images as the artifact `ember-previews-macos`. A capture,
render or join failure fails the job. The job still uploads any images and logs that were written.
It pairs every capture with the mockup in `docs/design/mockup/` (committed with the owner's
approval, 2026-11-21).

### How to run

```sh
MOCKUP_DIR=/path/to/design-mockup .github/scripts/preview/side-by-side.sh
MOCKUP_DIR=/path/to/design-mockup .github/scripts/preview/side-by-side.sh --only home --size 390 --theme dark
.github/scripts/preview/side-by-side.sh --list
```

| Variable | Meaning | Default |
|---|---|---|
| `MOCKUP_DIR` | The mockup folder, `docs/design/mockup` in this repository. Without it, only the app is captured (no pairs, no `uv` needed). | none |
| `EMBER_APP_BIN` | The client binary, built with `cargo build --features review-capture`, because no other build reads the review hooks (FR-L37). | `ember-units/ember-client/target/debug/ember-app` |
| `OUT_DIR` | Output folder. | `.scratch/preview/` |
| `OSE_ADDR` | `host:port` of an editor server on this computer. With it the `editor` row opens its files through that server, and the capture waits until the file is on screen. | none |
| `CHROME_BIN` | The browser that renders the mockup. A headless shell is refused: on macOS its screenshots do not finish (#1447). | The newest full Chromium Playwright installed (in `PLAYWRIGHT_BROWSERS_PATH` when it is set), then Google Chrome |

Output under `OUT_DIR`: `pairs/<screen>-<size>-<theme>-pair.png`, `app/` (sRGB), `raw/` (as
captured), `mockup/`, `logs/` and `index.md`, which lists every pair and every missing one with
its reason.

Exit status: 0 when every pair is written, 1 when a mockup render or a join failed, 2 for wrong
usage or a missing tool, 3 when an app window was not found or not captured.

### Rules the script keeps

- The window is found by the window id of the app's own pid, never by front-most, so the owner's
  windows are never captured.
- No key or click is sent to any application. Every state comes from an environment hook (app)
  or from the page's hash, `localStorage` and one script call (mockup).
- Only the processes the script started are stopped, by pid, also when it is interrupted.
- The app never reaches a real server: `EMBER_SERVER_URL` is removed from its environment.

### The screen table

`screens.tsv` has one row per screen: name, app route, extra app env, mockup page with its hash,
mockup `localStorage`, mockup action. A new screen or state is one new row. A row whose mockup
column is `-` is captured in the app only and gets no pair.

Known limits:

- The app shows demo data and the mockup shows its own sample data, so the pair compares layout
  and tokens, not content.
- `monitor`: the mockup's values move every second, so its render is not the same between runs.
- `search` and `new-session` have no mockup state with a deterministic entry: app only.
- `account-setup`: `EMBER_CR_ACCOUNT_SHEET=1` starts with the account button's sheet
  open, which is 메인 서버 설정 on demo data (FR-L44.3); the mockup presses its account button.
- `editor`: `EMBER_CR_ROUTE=editor` (demo data) opens the Ember editor window alone
  on the demo project's sample folder, so the window found by the pid is the editor's. The demo
  has no editor server, so without `OSE_ADDR` the editor shows its no-connection state and the pair
  compares the chrome only (#477). With it the window connects to that server and shows the files;
  a file that never comes fails the row (`no-editor-file`, FR-L37 (e)). CI starts the published OSE
  of `.github/scripts/ose/VERSION` for it. The route stores trust for
  the demo folder as the prompt's 신뢰 does, the folder holds the mockup's tree, and the window opens
  the mockup's three tabs (FR-L37 (a), (b)). It opens the project `darkpyonix-ember` on
  `feat/session-shim` with the mockup's changed files, a dirty current tab (a hot exit backup), the
  mockup's expanded folders and caret, and `git.openRepositoryInParentFolders: never` in the demo
  profile (FR-L37 (d)).
- `editor-terminal`: the same window with a sample screen in the terminal panel and its cursor
  (`EMBER_EDITOR_TERMINAL=cursor`, FR-L31.21). `unfocused`, `composing` and `paste` show the other
  states by hand. The mockup's terminal has no cursor of its own: app only.
- A sheet that is opened by a click in the mockup (`project-sheet-*`, `files-share`,
  `vcs-pr-detail`) depends on that control being present at every width.

### `#[Preview]` entries

Each row of the table is also a `#[Preview]` function in
`ember-units/ember-client/src/app/ui/cr/previews.rs`, at the four sizes in light and dark. It opens
the row's route and hooks on demo data and holds the clock at the preview context's time, so the
same preview draws the same frame on every run. The functions exist in the crate's unit tests only,
because `compose-rust-preview` builds those. A new row of the table needs a new function: a unit
test fails without it.

The rows on the `editor` route (`editor`, `editor-terminal`) have none. The editor is a window of its own that holds a Dioxus tree, and a preview
draws one compose-rust function.

Not built: a CI job that exports the entries to PNG. The toolkit's own export does not run in CI yet
(compose-rust#1183), so the pair script keeps taking the app image from a window capture (#222).

## 한국어

### 하는 일

`.github/scripts/preview/side-by-side.sh`는 클라이언트의 모든 화면을 목업 렌더 옆에 놓고
캡처한다. `.github/scripts/preview/screens.tsv`의 각 행을 크기와 테마마다 다음 순서로 처리한다.

1. 목업 페이지를 헤드리스 Chromium에서 같은 크기와 테마로 그린다
   (`side_by_side.py render`, `uv run --with playwright`로 Playwright를 쓴다).
2. `review-capture` 기능으로 빌드한 클라이언트를 데모 데이터로(새 `EMBER_DATA_DIR`, 서버 변수 없음, FR-L44.1) `EMBER_CR_SHELL`,
   `EMBER_CR_SIZE`, `EMBER_CR_ROUTE`, 그리고 그 행의 다른 `EMBER_CR_*` 훅과 함께 띄우고, 첫
   프레임을 기다린 뒤 그 창을 자기 창 id로 캡처한다 (`window-id.js`).
3. 캡처를 `sips`로 sRGB로 바꾼다. 캡처에는 디스플레이 프로필이 붙어 있어서, 바꾼 사본에서만
   토큰 색이 맞기 때문이다.
4. 두 이미지를 붙인다. 왼쪽이 앱, 오른쪽이 목업이다
   (`side_by_side.py join`, `uv run --with pillow`로 Pillow를 쓴다).

크기는 1440x900, 1024x800, 768x900, 390x844이고 테마는 라이트와 다크다.

지금은 macOS에서만 돈다. `screencapture`, CoreGraphics 창 id, `sips`를 쓰기 때문이다. 디스플레이와
실행하는 터미널의 화면 기록 권한이 필요하다. CI 작업 "Screen previews"(`.github/workflows/test-previews.yml`,
#222)가 호스팅 `macos-15` 러너에서 이 스크립트를 돌리고 이미지를 아티팩트 `ember-previews-macos`로 올린다.
캡처, 렌더링, 이미지 합치기 중 하나라도 실패하면 작업이 실패한다. 그때도 이미 만들어진 이미지와 로그는
올린다. 모든 캡처를 `docs/design/mockup/`의 목업(소유자 승인, 2026-11-21)과 짝짓는다.

### 실행 방법

```sh
MOCKUP_DIR=/path/to/design-mockup .github/scripts/preview/side-by-side.sh
MOCKUP_DIR=/path/to/design-mockup .github/scripts/preview/side-by-side.sh --only home --size 390 --theme dark
.github/scripts/preview/side-by-side.sh --list
```

| 변수 | 뜻 | 기본값 |
|---|---|---|
| `MOCKUP_DIR` | 목업 폴더, 이 저장소의 `docs/design/mockup`. 주지 않으면 앱만 캡처한다(짝 이미지 없음, `uv` 불필요). | 없음 |
| `EMBER_APP_BIN` | 클라이언트 바이너리. `cargo build --features review-capture`로 빌드한다. 다른 빌드는 리뷰 훅을 읽지 않기 때문이다(FR-L37). | `ember-units/ember-client/target/debug/ember-app` |
| `OUT_DIR` | 출력 폴더. | `.scratch/preview/` |
| `OSE_ADDR` | 이 컴퓨터에서 도는 편집기 서버의 `host:port`. 주면 `editor` 행이 그 서버로 파일을 열고, 파일이 화면에 나온 뒤에 캡처한다. | 없음 |
| `CHROME_BIN` | 목업을 그리는 브라우저. headless shell은 받지 않는다. macOS에서는 화면을 찍다가 멈추기 때문이다(#1447). | Playwright가 받아 둔 가장 새 전체 Chromium(`PLAYWRIGHT_BROWSERS_PATH`가 있으면 그 폴더), 없으면 Google Chrome |

`OUT_DIR` 아래에 `pairs/<screen>-<size>-<theme>-pair.png`, `app/` (sRGB), `raw/` (캡처 원본),
`mockup/`, `logs/`, `index.md`가 생긴다. `index.md`는 모든 쌍과, 빠진 쌍의 이유를 적는다.

종료 코드: 모든 쌍을 썼으면 0, 목업 렌더나 붙이기가 실패하면 1, 사용법이 틀렸거나 도구가 없으면
2, 앱 창을 찾지 못했거나 캡처하지 못하면 3이다.

### 스크립트가 지키는 규칙

- 창은 앱 자신의 pid가 가진 창 id로 찾는다. 맨 앞 창으로 찾지 않으므로 오너의 창은 캡처되지
  않는다.
- 어떤 앱에도 키나 클릭을 보내지 않는다. 상태는 모두 환경 변수 훅(앱)이나 페이지의 해시,
  `localStorage`, 스크립트 호출 한 번(목업)으로 만든다.
- 스크립트가 띄운 프로세스만 pid로 끝낸다. 중간에 멈춰도 같다.
- 앱은 실제 서버에 닿지 않는다. 앱의 환경에서 `EMBER_SERVER_URL`을 지운다.

### 화면 표

`screens.tsv`는 화면마다 한 행이다: 이름, 앱 라우트, 추가 앱 환경 변수, 해시를 포함한 목업
페이지, 목업 `localStorage`, 목업 동작. 화면이나 상태를 더하려면 행 하나를 더한다. 목업 칸이
`-`인 행은 앱만 캡처하고 쌍을 만들지 않는다.

알려진 한계:

- 앱은 데모 데이터를, 목업은 자체 샘플 데이터를 보여 준다. 그래서 쌍은 배치와 토큰을 비교하는
  것이고 내용을 비교하는 것이 아니다.
- `monitor`: 목업의 값이 1초마다 움직이므로 렌더가 실행마다 같지 않다.
- `search`와 `new-session`은 목업에 결정적으로 들어갈 수 있는 상태가 없다. 앱만 캡처한다.
- `account-setup`: `EMBER_CR_ACCOUNT_SHEET=1`은 계정 버튼의 시트를 연 채로 시작한다. 데모
  데이터에서는 메인 서버 설정이다 (FR-L44.3). 목업은 계정 버튼을 누른다.
- `editor`: `EMBER_CR_ROUTE=editor`(데모 데이터)는 셸 창 없이 데모 프로젝트의 예제 폴더로
  Ember 에디터 창 하나만 연다. 그래서 pid로 찾은 창이 에디터 창이다. 데모에는 에디터 서버가 없으므로
  `OSE_ADDR`가 없으면 에디터는 연결 없음 상태를 보여 주고, 쌍은 크롬만 비교한다 (#477). `OSE_ADDR`를
  주면 창이 그 서버에 연결해 파일을 보여 주고, 파일이 끝내 나오지 않으면 그 행은 실패한다
  (`no-editor-file`, FR-L37 (e)). CI는 `.github/scripts/ose/VERSION`의 배포된 OSE를 띄워 쓴다. 이 경로는 신뢰 프롬프트의 신뢰 응답과 같은 방식으로 데모 폴더의 신뢰를 저장하고, 폴더에는
  목업의 트리가 있으며, 창은 목업의 탭 세 개를 연다 (FR-L37 (a), (b)).
  프로젝트는 `darkpyonix-ember`, 브랜치는 `feat/session-shim`이고, 목업의 변경 파일, 저장하지 않은 현재 탭(핫
  종료 백업), 목업의 펼친 폴더와 커서, 데모 프로필의 `git.openRepositoryInParentFolders: never`를 쓴다
  (FR-L37 (d)).
- `editor-terminal`: 같은 창의 터미널 판에 예시 화면과 커서를 보여 준다
  (`EMBER_EDITOR_TERMINAL=cursor`, FR-L31.21). 다른 상태는 `unfocused`, `composing`, `paste`로 직접 연다.
  목업의 터미널에는 커서가 없으므로 앱만 캡처한다.
- 목업에서 클릭으로 여는 시트(`project-sheet-*`, `files-share`, `vcs-pr-detail`)는 그 컨트롤이
  모든 폭에 있어야 열린다.

### `#[Preview]` 항목

표의 각 행은 `ember-units/ember-client/src/app/ui/cr/previews.rs`의 `#[Preview]` 함수이기도 하다. 크기 네
가지와 라이트, 다크로 그린다. 그 행의 경로와 훅을 데모 데이터로 열고, 시계를 미리보기가 준 시각에
멈춰 둔다. 그래서 같은 미리보기는 언제 그려도 같은 화면이다. 이 함수들은 크레이트의 단위 시험에만
있다. `compose-rust-preview`가 그것을 빌드하기 때문이다. 표에 행을 더하면 함수도 더해야 한다. 없으면
단위 시험이 실패한다.

경로가 `editor`인 행(`editor`, `editor-terminal`)에는 함수가 없다. 에디터는 Dioxus 트리를 담은 별도의 창이고, 미리보기는 compose-rust 함수
하나를 그리기 때문이다.

아직 없는 것: 이 항목들을 CI에서 PNG로 내보내는 작업. 툴킷의 내보내기가 아직 CI에서 돌지 않아서
(compose-rust#1183), 짝 스크립트는 계속 창 캡처에서 앱 이미지를 가져온다 (#222).
