# Runtime-editable Python UI in a conversation: research (#1245, SPEC FR-L43 reserved, INTENT D59.4)

Status: **answered by the owner on 2026-12-04** ("Owner's answers" at the end). Path 1 (A2UI)
is being built in #1310, which also carries the text of FR-L43. Path 2 has not started. The facts
below are those of the code on 2026-12-04.

The owner's question (2026-11-30, #1245): "채팅에서 python-multiplatform/pythonx-compose 기반 런타임
편집 가능 UI 지원 -- 이거 어떻게 구현할지 compose-rust 상태에서도 파이썬이 컴포즈에 접근이 가능할지 확인
필요".

The owner's answers to the first draft (2026-12-04, relayed by the leader): the research was
doubted, so every claim below was rechecked against code; **compose-rust must not change at all**;
**both the agent and the person edit at runtime**. The owner also remarked that A2UI needs no work
on our side and that the goal is to replace HTML rendering. That remark has no written source in
any repository or issue (searched below), so it is taken from the relay.

Sources (all read 2026-12-04): Ember `develop` ce17dcd3 (client paths under `ember-units/ember-client`), compose-rust `origin/develop` a3942164,
dioxus-compose `origin/develop` 02b01ad65, PythonMultiplatform `origin/develop` e4350e98 (its
`-compose`, `-ksp` and `-gradle-plugin` are subdirectories of it), pythonx-compose `develop`
c3e50de, A2UI v1.0 (https://a2ui.org/specification/v1.0-a2ui/, github.com/google/A2UI).
Paths without a repository name are in the repository named in the heading of that section.

## Short answer

1. **Python cannot reach Compose through compose-rust**, and with compose-rust frozen it cannot be
   made to. Python only calls composables that are linked into a Kotlin host it runs inside, and
   compose-rust's renderer can gain a widget only by patching compose-rust (evidence in "What
   compose-rust allows").
2. **Inline in the conversation is still reachable without touching compose-rust**, two ways:
   - **A2UI (recommended first).** The agent, or a Python program, sends the UI as JSON and Ember
     draws it with the compose-rust widgets it already uses. Agent and person both change it at
     runtime. The work is all in Ember. pythonx-compose code does not run as written.
   - **A Python process shown in a NativeView.** A separate pythonx-compose process renders, and
     Ember shows its output in the existing `nativeview` slot. pythonx-compose code runs as
     written. The work is in Ember and on the PythonMultiplatform side; macOS (Kotlin/Native
     renderer) and Windows only.
3. The first draft's path A (an extension node inside the renderer) is **ruled out** by the
   owner's constraint, and its path B is superseded by A2UI.

## How Python reaches Compose today (PythonMultiplatform, pythonx-compose)

- **The Kotlin host owns the window and the Compose runtime; Python runs inside its
  composition.** JVM desktop: `sample/src/desktopMain/.../demo/main.kt:20` (`application {`).
  Kotlin/Native macOS: `sample/src/macosArm64Main/.../main.kt:19-41` (NSApplication and the fork's
  `MacosWindowPlatform`). Entry points: `PythonAppView(module, attribute)`
  (`PythonAppView.kt:54`), `PythonWidget(name)` and `PythonWidget(root)` (`:70`, `:105`).
- **Python calls each `@Composable` directly.** `withPythonComposer` pushes the live
  `currentComposer` to Python (`python-multiplatform-compose/.../PythonComposer.kt:24-37`); Python
  fills `$composer`, `$changed`, `$default` (`_bind_composable`, Python embedded in
  `PythonxAdapter.kt` near line 2104) and calls the bound function inside `PythonRoot`
  (`PythonAppView.kt:140-149`). The function table is generated at build time by
  `python-multiplatform-ksp` (`NativeImageMain.kt:31-32`). No UI path emits a tree, JSON or
  records (searched; a negative result).
- **Runtime editing exists.** `@app` writes the root into `app_root`, a `MutableState`
  (pythonx-compose `pythonx/compose/runtime/__init__.py:41-47, 125, 155, 272-274`), and
  `PythonAppView` reads it in composition, so a swap recomposes (`PythonAppView.kt:84-89,
  106-112`). The dev agent listens on 127.0.0.1 with a token of at least 32 bytes and speaks
  newline-delimited JSON with `hello`, `execute`, `complete`, `push`
  (`python_multiplatform_devagent.py:1-28, 160, 220`). It is **debug-only**: it needs a marker
  staged into debug payloads plus `PYTHON_MULTIPLATFORM_DEV_AGENT` (`PythonDevAgent.kt:10-58`).
- **Offscreen rendering exists and is tested.** `ImageComposeScene` draws Python UI without a
  window (`fixtures/compose/src/desktopTest/.../ComposableRenderTest.kt:373`,
  `NotebookHost.kt:132-134` draws `PythonAppView(..., "app_root")`; Kotlin/Native:
  `compose-native/.../NativeComposableRenderTest.kt:66`).
- **Embedding in another process does not exist.** No `ComposePanel` use, no native-image
  `--shared` or `CEntryPoint`; the only shared library built is Android's CPython JNI bridge
  (`python-multiplatform/build.gradle.kts:1354-1359`). No server or remote rendering.
- **Platforms, with what actually ran:**
  - JVM `desktopTest` on macOS, Ubuntu, Windows; the Compose window test on macOS only
    (`.github/workflows/desktop.yml:19, 59, 152`).
  - GraalVM native-image: the notebook end-to-end gate requires 20/20 with no libjvm, on
    `macos-latest` (`desktop.yml:479, 517`; `notebook-e2e/build.gradle.kts:377, 391`). It draws
    offscreen, not in a window. The 25.1 MB Mach-O in
    `docs/platforms/graal-native-image-verification.md:103-104, 218` is a headless demo, not a UI
    app. Linux and Windows native-image: not verified.
  - Kotlin/Native: `compose-native` tests on macosArm64 and linuxX64 in CI (`desktop.yml:148,
    253`); mingwX64 CPython-level only (`:292, 321`).
- **Corrections to the first draft:**
  - The Compose version is the fork `1.11.1-ext.3` (plugin) and `ext.4` (libraries)
    (`gradle/libs.versions.toml:13-14`), not 1.6.11. 1.6.11 appears only in a test comment
    (pythonx-compose `tests/fake_host.py:12`).
  - The Kotlin/Native gap for klib composables with many defaulted parameters is closed (the B3
    compiler plugin runs in CI, `docs/design/klib-composable-and-defaults.md:5`); pythonx-compose
    `PROJECT.md:31` is stale.
  - The Python home lookup beside the executable is in
    `desktopNativeMain/.../PackagedPythonHome.desktopNative.kt:17, 54`; desktop JVM sets it in
    `PackagedPythonHome.desktop.kt:31-44`. The "about 40 MB" size is not verified.
- No PythonMultiplatform or pythonx-compose file mentions A2UI, Ember, compose-rust or
  dioxus-compose (`git grep -i`, zero hits).

## What compose-rust allows without a change

- **No new widget without patching compose-rust.** "It is not a runtime plugin: a deployed
  Renderer has no way to load a new widget" (compose-rust `src/extensions.rs:1-10`). An app adds an
  extension by owning a patched copy of the `pub(crate)` registry macros, rerunning codegen and
  adding Kotlin (compose-rust `docs/SPEC.md:2188-2230`); the schema hash changes and every renderer
  is rebuilt. A dynamic `Custom` slot (E3) was rejected (SPEC:2188). So an in-renderer Python node
  is out under the owner's constraint.
- **One host per process**: a second `init` returns `STATUS_ALREADY_INITIALIZED`
  (`src/boundary.rs:1901`). Ember is that host.
- **NativeView (FR-81) exists and Ember can reach it.** A leaf (`WidgetKind` 48, SPEC:5331-5385):
  the window reports its parent handle in `NativeViewParent` (handle, kind, scale), the host
  attaches a platform view with `AttachNativeView`, and the renderer moves, clips and focuses it
  every frame (`src/native_view.rs:43`, `src/runtime/seam.rs:308`,
  `src/ui/functions/overlays.rs:224`, `renderer/desktop/src/renderer/HostNativeView.kt`).
  Implemented on macOS Kotlin/Native (acceptance proven, SPEC:5375-5385) and Windows (child HWND,
  `CHANGELOG.md:5`); Android and iOS have renderer code; the GraalVM macOS window refuses with
  `NATIVE_VIEW_UNSUPPORTED` (SPEC:5350); Linux and web are not done. dioxus-compose exposes it as
  `nativeview { handle, native_visible }` (dioxus-compose `src/lib.rs:373, 878`,
  `src/widgets.rs:3907`, `src/host.rs:655`). The view must belong to Ember's process; the
  renderer does not report its rectangle to the host (placement is internal,
  `HostNativeView.kt:324, 411`).
- **Images from bytes**: `Batch::register_asset` (`src/runtime/seam.rs:118`) and `Image` by asset
  id (`src/schema.rs:4180`), with pointer input back (`schema.rs:4314`). Every frame is copied and
  decoded in the renderer call; there is no shared-texture path.
- **No webview widget**: FR-92 is only a forward reference inside FR-81 (SPEC:5350), and nothing in
  `src` or `renderer/desktop/src` matches it. Ember INTENT E1 keeps webviews out of conversation
  screens (Ember `docs/INTENT.md:81`); FR-L41 opens web screens in a second window
  (`docs/SPEC.md:277`).

## A2UI

- **What it is** (A2UI v1.0): agents send UI as data and the client draws it with its own native
  components. Agent-to-client messages: `createSurface`, `updateComponents`, `updateDataModel`,
  `deleteSurface`. Components are a flat list with ids and a required `root`. Values bind to a data
  model by JSON Pointer (`{"@path": ...}`). Client-to-agent: `action` with the resolved bindings in
  `context`, and `error`. No code crosses the wire; logic is limited to named client functions and
  checks. The basic catalog is Text, Image, Icon, Video, AudioPlayer, Row, Column, List, Card,
  Tabs, Divider, Modal, Button, CheckBox, TextField, DateTimeInput, ChoicePicker, Slider; an app
  can publish its own catalog as JSON Schema. Renderers exist for Lit, Angular, React, Flutter and
  SwiftUI. There is none for Rust or Compose to reuse.
- **What it would replace in Ember.** The conversation draws turns as Markdown blocks with
  compose-rust widgets: `TranscriptRow` (`ember-units/ember-client/src/app/ui/cr/conversation.rs:1814`)
  calls `MessageText` (`src/app/ui/cr/compat.rs:294`), which parses fenced code blocks with their
  language (`parse_markdown_blocks`, `MdBlock::Code`), so a fenced `a2ui` block is a natural carrier.
  The HTML path is the editor's agent panel: `turn_bubble` builds `div`s with CSS through
  `dioxus_compose::html::prelude` (`src/app/ui/editor_agent.rs:431, 494`), on dioxus-compose's HTML
  engine (dioxus-compose `src/html_view.rs:1-12`).
- **Fit.** Nearly every basic-catalog component maps to a compose-rust widget Ember already uses
  (Text, Row, Column, Card, Divider, Button, CheckBox, TextField, Image, Icon, Tabs, Slider, List as
  `LazyColumn`). JSON is parsed in Ember's host, so nothing new crosses the boundary. "No work on
  our side" holds for compose-rust and dioxus-compose; Ember still needs the parser, the data model
  in signals, and the catalog mapping. To check against compose-rust's widget list:
  DateTimeInput, ChoicePicker, Modal inside a turn, Video, AudioPlayer, and markdown inside Text.
- **Runtime editing by both.** The agent edits by sending `updateComponents` or
  `updateDataModel`. The person edits bound values, which go back to the agent in `action`.
  Editing the structure by hand is not in the protocol; Ember would offer it by letting the person
  edit the surface JSON and re-applying it. A Python program (including pythonx-compose logic
  rewritten to emit A2UI) can send the same messages, so Python never has to reach Compose.

## Paths

| | What runs | Inline | pythonx-compose code runs as written | Agent and person edit | compose-rust change | Works today | Work, and where |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | A2UI surfaces drawn with Ember's widgets | yes | no, A2UI JSON instead | yes (data; structure via JSON edit) | none | no | Ember: A2UI client |
| 2 | A pythonx-compose process rendering offscreen, shown in a `nativeview` | yes, macOS K/N and Windows | yes | yes, over the dev agent | none | no | Ember: native view and input forwarding; PythonMultiplatform: a surface-export runner and a non-debug agent |
| 3 | The same process streamed as images | yes | yes | yes | none | no | Ember; slow at large sizes, and text input bypasses Compose's IME |
| 4 | A separate pythonx-compose window | no | yes | yes | none | macOS window: yes, as a JVM app | Ember: launch and drive it |
| n/a | Extension node inside the renderer (first draft's A) | yes | yes | yes | **yes** | no | ruled out |
| n/a | Webview | in a window | no | n/a | yes, or a new crate, and Ember E1 | no | ruled out |

Path 2 in more detail, all unbuilt:
- PythonMultiplatform: a runner that draws `PythonAppView` with `ImageComposeScene` (which exists)
  into a surface another process can show: an `IOSurface` on macOS, a child window on Windows.
  The dev agent needs a mode that is not debug-only for released Ember; that is the thisisthepy
  leader's decision.
- Ember: an `NSView` showing that surface (macOS) or a reparented child HWND (Windows), passed as
  `nativeview { handle }`; pointer and key events forwarded to the runner. `CALayerHost` would
  avoid a copy but is private Apple API, so `IOSurface` is the public route.
- Not covered: Linux, and the GraalVM macOS renderer, until compose-rust's own FR-81 work reaches
  them. Text input inside the Python view is the runner's own Compose, not Ember's IME.

## Recommendation

1. **Answer to the owner:** Python cannot reach Compose through compose-rust, and compose-rust stays
   as it is. Inline UI is still possible.
2. **Path 1, A2UI, first.** It replaces HTML rendering as the owner described, runs inline on
   every platform Ember runs on, and lets the agent and the person edit, the structure included. It
   needs only Ember work.
3. **Path 2, pythonx-compose offscreen, after path 1.** It is the path that runs pythonx-compose code
   unchanged and inline. It needs PythonMultiplatform work (thisisthepy's agreement comes first) and
   covers macOS and Windows only.
4. Not paths 3 and 4, the extension node or the webview. Path 4 was a stopgap for the time before an
   inline path was chosen.

## Owner's answers (2026-12-04, relayed by the leader, recorded on #1245)

1. **Which path: "둘 다".** Both: A2UI surfaces first, then pythonx-compose offscreen (path 2).
2. **What the person may edit on path 1: "구조까지".** The structure too, not only the values. A
   surface has 편집, which opens its JSON (components and data model), and the applied edit goes to the
   agent (FR-L43 in #1310).
3. **compose-rust: "compose-rust에는 영향 안가도록 해".** It does not change.

Open, and asked only when path 2 starts: whether macOS and Windows only is acceptable, and whether a
released Ember may open the connection to a running Python process, which today exists in debug
payloads only.
