# Runtime-editable Python UI in a conversation: research (#1245, SPEC FR-L43 reserved, INTENT D59.4)

Status: **research only.** Nothing here is built or decided. FR-L43 stays reserved until the
owner picks a path below; its text is proposed after that.

The owner's question (2026-11-30): "채팅에서 python-multiplatform/pythonx-compose 기반 런타임 편집
가능 UI 지원 -- 이거 어떻게 구현할지 compose-rust 상태에서도 파이썬이 컴포즈에 접근이 가능할지 확인
필요".

Sources read (2026-12-04): compose-rust `origin/develop` a3942164, dioxus-compose `origin/develop`,
pythonx-compose c3e50de, python-multiplatform 3438df43 (with -compose, -ksp, -gradle-plugin).

## Short answer

**Not today, and not without a change in compose-rust.** Python reaches Compose only through
python-multiplatform's Kotlin host, which must have the composables it calls linked in and a
generated binding table for them. compose-rust's renderer is a closed, ahead-of-time compiled
binary with one Rust host and no Python in it. The two meet only if python-multiplatform's
runtime is linked into compose-rust's renderer as a new extension node (path A). That is a
compose-rust decision with real costs, listed below.

A separate window that runs pythonx-compose in its own process (path C) works on macOS with
what exists now, and it gives the runtime editing the owner asked for. It is not inline in the
conversation.

## How Python reaches Compose today

- pythonx-compose is pure Python with no renderer of its own. It re-exports `androidx.compose.*`
  under the Kotlin names (pythonx-compose `PROJECT.md:8-11`; `README.md:166-167`: "it is not a
  standalone desktop toolkit").
- python-multiplatform embeds CPython in a Kotlin Multiplatform app. Kotlin calls Python through
  the CPython stable ABI (Panama FFM on the JVM, JNI on Android, cinterop on Kotlin/Native).
  Python calls Kotlin through **one function table generated at build time**: KSP for the app's
  own code, a Gradle artifact walker for jars such as Compose (`README.md:38-45, 179-180`).
- **Python calls each `@Composable` directly.** The host pushes the live `currentComposer` to
  Python (`python-multiplatform-compose/.../PythonComposer.kt:25-28`); Python fills `$composer`,
  `$changed` and `$default` and calls the bound Kotlin function
  (`python-multiplatform/.../ffi/pythonx/PythonxAdapter.kt:2104`). No tree description crosses a
  boundary. So Python can only call composables that are in the host's generated table.
- The Kotlin host owns the process and the UI thread; Python runs synchronously inside the
  composition (`PythonAppView.kt:141-147`).
- Runtime editing exists:
  - `@app` writes the root composable into `app_root`, a Compose `MutableState`. Replacing it
    recomposes on the next frame (pythonx-compose `pythonx/compose/runtime/__init__.py:41-47`,
    `docs/SPEC.md:425-436`).
  - In debug builds, the dev agent (`python_multiplatform_devagent.py`, python-multiplatform
    L-12, #233) listens on 127.0.0.1 with a token. It can `execute` code in a persistent
    `__main__`, `complete`, and `push` files to an overlay and re-import them behind the type
    check gate. Code sent from outside the app changes its screen while it runs.
- Status:
  - Desktop JVM on macOS works. Linux and Windows are wired but have never run
    (python-multiplatform `README.md:186-187`).
  - GraalVM native-image works as an **executable**: 20/20 notebook end-to-end scenarios, a
    25.1 MB Mach-O (`docs/platforms/graal-native-image-verification.md`).
  - Kotlin/Native desktop (macosArm64, linuxX64) is partly in. Klib composables with more than
    six defaulted parameters are still open (pythonx-compose `PROJECT.md:28-32`).
  - Nothing builds or tests a shared library that another program's renderer could load.
  - pythonx-compose is pinned to Compose 1.6.11 (compose-rust `INTENT.md:426`).
  - CPython ships from python-build-standalone as a Python home of about 40 MB (19.4 MB of it
    `libpython`). Desktop moves to 3.15t free-threaded. The home is looked up next to the
    process executable (`PackagedPythonHome.jvm.kt:50, 87-89`).
- None of these repositories plans a foreign host, and none mentions compose-rust or
  dioxus-compose. Ember appears once, in the toolchain's live-connection design: mobile notebook
  execution, planned.

## What compose-rust allows

- **One host per process.** The boundary is plain C: the host calls `compose_rust_renderer_*`,
  the renderer calls `compose_rust_host_*`, on the UI thread, with fixed-layout records. A second
  `init` returns `STATUS_ALREADY_INITIALIZED` (`compose-rust/src/boundary.rs:1901`), and the
  renderer binds the host symbols from the executable. Ember is that one host.
- **The widget set is closed at build time.** A dynamic `Custom { kind, props }` slot (E3) was
  rejected because it turns type safety into a runtime check (compose-rust `docs/SPEC.md:2195`).
  An extension (FR-11) is a compiled pair: a Rust declaration plus a Kotlin implementation. The
  renderer has no script engine and no class loading.
- **The desktop renderer is Kotlin/Native on every desktop**, with no VM (compose-rust
  `docs/platforms.md`). GraalPy cannot exist there; CPython through cinterop can, which is
  python-multiplatform's Kotlin/Native path.
- **A guest tree has a precedent, but only in Rust.** dioxus-compose's `HtmlView` islands let a
  second runtime write into the same batch from node id `0x8000_0000` with its own handler ids
  (`dioxus-compose/src/html_view.rs:35`). That multiplexes inside the one Rust host; it is not a
  second host.
- **Foreign content:** `NativeView` (FR-81) places a host-made platform view in a node's
  rectangle. The webview widget (compose-rust SPEC around line 5335, Ember D58 "Webviews") sits on
  it.
- The wire is language-neutral in practice (a C smoke host, `renderer/desktop/c/smoke_host.c`,
  drives it), but there is no published C header or wire spec outside the SPEC and the byte
  vectors.

## Paths

| | What runs | Inline in chat | pythonx-compose code runs as written | Works with what exists | Owner of the change |
| --- | --- | --- | --- | --- | --- |
| A | python-multiplatform linked into compose-rust's renderer as an extension node | yes | yes, for composables linked into the renderer | no | compose-rust, thisisthepy |
| B | Python writes compose-rust records, multiplexed through Ember's host like islands | yes | **no**: only compose-rust's schema widgets | no | compose-rust, Ember |
| C | A separate pythonx-compose app process in its own window, driven over the dev agent | no, a second window | yes | macOS yes | Ember, thisisthepy |
| D | Python renders a web page in the webview window (FR-L41) | in a window | no, not Compose | after the webview widget lands | Ember |

### A. An extension node that runs Python inside the renderer

A compose-rust extension (FR-11) `PythonView { module, attribute }` whose Kotlin side is
`PythonAppView` from python-multiplatform-compose. The renderer links CPython by cinterop plus the
generated binding table for the Compose libraries it ships. Ember places the node in a
conversation turn. The agent edits the UI through the dev agent (`push`, `execute`), and the
`app_root` swap redraws it in place.

Costs and open points:
- The renderer grows by the Python home (about 40 MB) and the binding tables, for every compose-rust
  app, unless it becomes a separately built renderer variant.
- Compose versions must match. pythonx-compose binds Compose 1.6.11; the renderer uses the fork.
  compose-rust INTENT already asks the fork to keep the public API stable for this reason
  (`INTENT.md:426`).
- Python must run in the renderer's process and on its UI thread during composition. Its
  workers, imports and the dev agent's socket then live inside Ember's client.
- The Kotlin/Native gap (klib composables with more than six defaulted parameters) must close
  first, since every compose-rust desktop is Kotlin/Native.
- compose-rust INTENT C4 says a compose-rust app's UI is written in Rust. Ember's UI stays Rust;
  this node shows Python *content*, the way a webview shows a page. Whether that reading is
  acceptable is the compose-rust owner's call.
- python-multiplatform needs an embedded-in-a-library mode: an explicit Python home instead of
  "next to the executable", and no ownership of the process.

### B. Python as a guest writer of compose-rust records

Python would encode compose-rust's records itself and Ember's host would splice them in like an
island. This reaches Compose through compose-rust, but **it is not pythonx-compose**. pythonx-compose
calls real composables and never produces a tree, so its code would not run. Python would need
its own codec with no code generator (the schema is generated from Rust only), and every widget
would be limited to compose-rust's schema. It answers the letter of the question and loses its
point.

### C. A separate pythonx-compose window

Ember starts a pythonx-compose runner (a python-multiplatform native-image executable, which works
on macOS today) as a second window, like the PWA window of FR-L41. The agent sends code through
the dev agent on loopback with a token. The person edits it in the conversation or in the editor,
and the window redraws through `app_root`. Ember's own process stays free of Python and the JVM.

Costs: not inline in the turn. It is a second Compose (1.6.11) with its own look and fonts. It is
a GraalVM executable per platform, and Linux and Windows have not run. The dev agent is debug-only
today, so a release mode for it is thisisthepy's decision.

### D. A web page in the webview window

FR-L41's window can already show a page an agent writes. It is runtime-editable, but it is not
Python and not Compose, so it does not answer this request. It is listed for comparison.

## Recommendation

1. **Answer to the owner:** Python cannot reach Compose through compose-rust as it is. It can only
   with path A, which needs the compose-rust owner and the thisisthepy leader to agree on an
   embedded mode.
2. If the owner wants something soon, **C first**, on macOS, as a window. It reuses what works in
   python-multiplatform now and changes no toolkit.
3. **A as the target** if the owner wants the UI inline in the conversation. It starts with
   compose-rust and thisisthepy issues: an extension node, an embedded runtime mode with an
   explicit Python home, the Kotlin/Native defaulted-parameter gap, and Compose version alignment.
4. Not B.

## Questions for the owner

1. Inline in the conversation (A, toolkit work first) or a window (C, sooner)?
2. May compose-rust's renderer carry CPython (about 40 MB), or only as a separate renderer variant
   that Ember opts into?
3. Who edits at runtime: the agent only, or the person too (an editor beside the preview)?
