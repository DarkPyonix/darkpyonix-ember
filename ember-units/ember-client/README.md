# ember-client: Ember's native client (M3, SPEC §L)

One crate (INTENT D58): the modules under `src/` are the client core (`core`), the launcher and
conversation UI (`app`), the editor core (`editor`, `editor_conn`), the OSE gateway (`gateway`),
the IDE window bridge (`bridge`) and, behind the `ide-webview` feature, the standalone IDE
window host (`ide_webview`). The binaries are `ember-app` (the GUI endpoint, this page) and
`ember-ide-webview` (`cargo build --no-default-features --features ide-webview --bin ember-ide-webview`). The CLI
endpoint is not built yet.

The launcher and conversation UI, written in Rust on
[dioxus-compose](https://github.com/DarkPyonix/dioxus-compose): `rsx!` components drawn by a
Compose renderer, with **no webview** (E1, NFR-L2). All data comes from the core module
(`src/core/`): sync engine, state reducer, transcripts, cache.

## Run

```sh
cd ember-units/ember-client
cargo run                                             # demo data until a main server is chosen (FR-L44.1)
EMBER_SERVER_URL=http://127.0.0.1:8740 cargo run      # a main server for this run
```

| Variable | Default | Meaning |
|---|---|---|
| `EMBER_SERVER_URL` | (none) | Main server base URL for this run, plain HTTP. With neither this, `EMBER_SERVER_PEER` nor a server chosen in 메인 서버 설정 (the account button), the app runs on demo data and contacts no server (FR-L44.1) |
| `EMBER_SERVER_PEER` | (none) | The main server over the transport for this run (FR-N9): its peer id, `<peer id>@<ip>:<port>`, or the address JSON it prints. Beats `EMBER_SERVER_URL` and the server chosen in 메인 서버 설정 |
| `EMBER_RELAY_URL` | (backend default) | The relay for that reach, `letify://<server peer id>@host:7443`. Beats the relay saved with the chosen server |
| `EMBER_DATA_DIR` | `<OS data dir>/ember` | Cache (`client-cache.json`), prefs (`prefs.json`), `exports/` |
| `EMBER_LOG` | `warn,ember_client::app=info,ember_client::core=info` | `tracing` filter |
| `DIOXUS_COMPOSE_RENDERER_DIR` | (download) | Use a renderer you built instead of the released one (absolute path) |

The OS data dir is `~/Library/Application Support` on macOS, `$XDG_DATA_HOME` (or
`~/.local/share`) on Linux and `%APPDATA%` on Windows.

### Local dioxus-compose

`Cargo.toml` depends on dioxus-compose by git (`branch = "develop"`) so it does not depend on
where this checkout sits. To build against a local checkout instead:

```sh
cargo run --config 'patch."https://github.com/DarkPyonix/dioxus-compose".dioxus-compose.path="/abs/path/to/dioxus-compose/dioxus-compose"'
```

## Android

The same screens run on Android as one APK (FR-L36, #770), built the way the compose-rust
samples are: this crate is also a `cdylib`, `src/app/android.rs` declares the entry with
`compose_rust::android_application!`, and dx (dioxus-cli 0.7, the packager only) generates the
Gradle project into which compose-rust's build script puts the renderer's Kotlin.

Needs: dx (`cargo install dioxus-cli`), the Android SDK with NDK 27.1.12297006
(`ANDROID_HOME`, `ANDROID_NDK_HOME`; the script defaults to `~/Library/Android/sdk`), the Rust
target (`rustup target add aarch64-linux-android`) and a JDK no newer than 21 in `JAVA_HOME`
(the Android Gradle plugin's `jlink` step fails above 21).

```sh
cd ember-units/ember-client
JAVA_HOME=$(/usr/libexec/java_home -v 21) ./scripts/build-android.sh     # debug APK, arm64-v8a
adb install -r target/dx/ember-app/debug/android/app/app/build/outputs/apk/debug/app-debug.apk
adb shell am start -n dev.darkpyonix.ember/dev.dioxus.main.MainActivity  # demo data until a server is chosen
adb shell am start -n dev.darkpyonix.ember/dev.dioxus.main.MainActivity \
    --es EMBER_SERVER_URL http://192.168.0.10:8740                       # a main server
```

The script is `dx build --bin ember-app --platform android --target aarch64-linux-android` with
`COMPOSE_RUST_ANDROID_KOTLIN_DIR` set to the generated project's Kotlin source root, so that
compose-rust writes no Activity over Ember's own, and with the Gradle daemon off
(`GRADLE_OPTS=-Dorg.gradle.daemon=false`: dx generates the Gradle project, so there is no
`gradle.properties` of Ember's to put it in).

| Piece | What |
|---|---|
| `android/MainActivity.kt` | The Activity (named by `android_main_activity` in `Dioxus.toml`). It sets `EMBER_DATA_DIR` to the application's files directory, passes the launch settings of a debug run, and reports the battery saver to the client. It has no back code: the renderer turns the system back into the toolkit's `BackRequested` on the shell's root (`src/app/ui/back.rs`). Its package (`dev.dioxus.main`) and the library name (`libmain.so`) are dx's; the application id is `dev.darkpyonix.ember` |
| `android/buildSrc/` | The Gradle plugin `ember-package`, named by `gradle_plugins` in `Dioxus.toml`: the version code and the one processor (#1625). The build script copies it into the generated project |
| `src/app/android.rs` | The entry point and the JNI function behind the battery-saver report |
| `src/app/ui/back.rs` | The back order: sheet, detail view, 홈, then leave the app |

The launch settings are the string extras `EMBER_SERVER_URL`,
`EMBER_CR_SHELL` and `EMBER_CR_ROUTE`, read as the variables of the same names (the last two
only when the library is built with the `review-capture` feature, SPEC FR-L37). Only a
debuggable build reads them, and only when the process starts (stop the app first:
`adb shell am force-stop dev.darkpyonix.ember`). A release build names a remote server only
through 설정 (below). The process is killed, not shut down, so prefs are written when they change and
the cache by the client's own writer.

### A phone or a second computer as a device (FR-N9, #856)

A second device reaches the main server over the peer-to-peer transport, never by plain HTTP
(the token is not sent to a remote host, FR-S11, and the server's TCP listener takes loopback
only, D37). The device's key is its credential (FR-N7). Until a pairing flow exists, the owner
copies the device's peer id to the server by hand:

1. Start the server with the transport on a fixed port (`EMBER_TRANSPORT_LISTEN`, #863), so
   the address the device saves survives a server restart. It prints its peer id, its address
   and the line for the device:

   ```sh
   cd ember-units/ember-server
   EMBER_TRANSPORT=1 EMBER_TRANSPORT_LISTEN=0.0.0.0:7444 cargo run
   # ember server peer id: 6f1c...
   # ember server peer addr: {"peer":"6f1c...","relays":[...],"direct":["192.168.0.10:7444"]}
   # ember server device address: 6f1c...@192.168.0.10:7444
   ```

   The host in that line is the bind IP, or with `0.0.0.0` the first address the server
   advertises (`EMBER_LETIFY_ADVERTISE`, or the observed public address). When it knows none,
   the line reads `6f1c...@<host>:7444 (replace <host> ...)`: put in the address or name the
   device reaches this computer by. Any port works; the transport admits only allowed device
   keys, so binding `0.0.0.0` is fine. Without `EMBER_TRANSPORT_LISTEN` the direct port is
   random at every start.

   With the server's relay role on (the default on letify, TCP 7443, `EMBER_SERVER_RELAY_PORT`)
   the line also names that relay, and without a fixed port it names only the relay (#898, not
   yet compiled or run on a phone):

   ```sh
   EMBER_TRANSPORT=1 cargo run
   # ember server device address: 6f1c... relay letify://6f1c...@192.168.0.10:7443
   ```

   A device with only that line reaches the server through the relay: the server waits there
   for every device it allows. For a phone outside the network, forward TCP 7443 to the server
   and replace the host with the public address or a DNS name. A server with no forwardable
   port (carrier-grade NAT) is not reachable from outside.

2. On the device, press the account button (the foot of the sidebar; on a phone, the menu) and read "이 기기의 peer id" under 직접 입력 in 메인 서버 설정 (복사 copies it). The key behind it is
   `<data dir>/device.key`, made on first use with mode 0600.
3. On the server's computer, allow the device:

   ```sh
   cd ember-units/ember-server
   cargo run -- owner devices add <peer id> phone
   ```

4. On the device, paste the `ember server device address:` line into 메인 서버 설정 > 직접 입력 >
   서버 주소 as printed (or type `<peer id>@<ip>:<port>`, or the `peer addr` JSON line) and press
   연결. The desktop app starts again into the server; on a phone, open the app again.

A device the server does not admit shows "이 기기가 서버에 등록되어 있지 않거나 등록이
해제되었습니다." at start and in 설정. With `EMBER_TRANSPORT_LISTEN` the saved address keeps
working after the server restarts; without it the direct port changes at every start and the
address is entered again, unless the line names the server's relay (#898): the relay port is
fixed. 저장 keeps the pasted line as its two parts, the address and the relay; a relay typed in
the relay field, or `EMBER_RELAY_URL`, beats the one in the line.
Clearing the address and saving goes back to the local server. Not over the transport yet: the
terminal relay and the separate Ember 에디터 window, which still need an HTTP address.

Not on Android yet: the Ember 에디터 window and VS Code Web (FR-W5), the share sheet (FR-F7),
opening a URL in the system browser, a CI job on pull requests for this build.

The release workflow builds the APK (`publish-release.yml`, job "Client app (android-arm64)",
NFR-R1, #880) with `./scripts/build-android.sh --release --cargo-args=--locked`. Options after
`--release` go to `dx build` unchanged. dx 0.7.10 signs with a keystore only from
`[bundle.android]` in `Dioxus.toml` (the job writes it from the `EMBER_ANDROID_*` secrets on the
runner) and then runs `assembleRelease`, with R8 kept from removing anything by
`android/proguard-keep.pro` (which also tells R8 to ignore errorprone's reference to
`javax.lang.model`) and lint switched off by `android/lint.xml`, which the script copies into the
generated module first (lint crashed on the first signed build, run 43874185801); without it, `--release` builds the Rust library optimised and the
APK debug-signed under `outputs/apk/debug`. The
crate version is the `versionName`, and the Gradle plugin in `android/buildSrc` computes the
`versionCode` from it (0.5.1 is 5001, 1.0.0 is 1000000) and keeps only the arm64-v8a libraries.

## Tests

`cargo test` runs the view-model, prefs, config, IDE, export and server-shape unit tests, and
`tests/no_webview.rs` (NFR-L2): no webview crate in the resolved dependency graph on any
target, no webview API named in the app's or `ember-client`'s sources.
`../../.github/scripts/checks/check-no-webview.sh` does the same without compiling (CI job `no-webview`).

## Structure

| File | What |
|---|---|
| `src/bin/ember-app.rs` | One line: `ember_client::app::launch()` |
| `src/app/mod.rs` | `launch()`: runtime, `Client::new` (loads cache) + `start`, services, window |
| `src/app/config.rs` | `EMBER_SERVER_URL`, data paths |
| `src/app/services.rs` | Global services; `run()` = tokio work then a UI-thread continuation |
| `src/app/bridge.rs` | `Client::subscribe` / `watch_revision` → sync signals; refresh of accounts, agents, computers |
| `src/app/model.rs` | Pure view models: project badges, rows, search, time, outbox (FR-L6) |
| `src/app/prefs.rs` | Per-device choices: last-used per project (FR-L8), last project, IDE target (FR-L7) |
| `src/app/ide.rs` | "Open IDE": URL safety check and OS URL handler |
| `src/app/export.rs` | Session export (FR-L9): the server's export file plus the reduced transcript |
| `src/app/ui/mod.rs` | Root: `Scaffold` + adaptive `Navigation` (bar / rail / sidebar), routes |
| `src/app/ui/launcher.rs` | Main screen (FR-L1–L4) |
| `src/app/ui/conversation.rs` | Conversation view (FR-L5–L7) |
| `src/app/ui/new_session.rs` | New session dialog (FR-L8) |
| `src/app/ui/search.rs` | Search (FR-L9): server full-text hits (FR-S4), then title/detail matches |
| `src/app/ui/compat.rs` | Stand-ins for widgets dioxus-compose does not have yet |

### Reactivity

Screens read the client's `State` directly (`Client::read`) while rendering and subscribe to
sync **revision signals** (`launcher`, `transcripts`, `outbox`) that the bridge bumps from
tokio threads, the way dioxus-compose's chat sample streams a reply. `Client::subscribe`
gives targeted invalidation (a streamed delta redraws the transcript, not the project grid);
`Client::watch_revision` recovers after the broadcast receiver lags. User actions run on
the runtime and continue on the UI thread through `dioxus_core::spawn` (the notepad sample's
pattern).

## Stand-ins (swap when the widget lands)

| Stand-in (`src/app/ui/compat.rs`) | Replaced by |
|---|---|
| `Badge`, `Dot`, bullet in nav titles | Chip/badge widget (dioxus-compose M9, ~10-08) |
| `MessageText` (plain `Text`) | `dioxus-compose-markdown` `Markdown` / `MarkdownStream` (~10-14), text selection (M9) |
| `CodeText` (monospace `Text`, wraps) | Syntax highlighting (~10-14), horizontal scroll + selection (M9), code editor widget (FR-38) |
| `SplitPane` (`Row` with weights) | Split pane widget (~10-14) |
| Computers as a vertical list | Horizontal scroll strip (M9) |
| Title `Button` inside `Card` | A clickable `Card` |
| Remembered text shown as placeholder | `TextField` initial value |

## Not done yet, and why

- **Search hit → message**: a hit opens its session; scrolling to the matching message
  (`seq`) waits for a `LazyColumn` scroll-to API.
- **FR-S5 fork**: no agent supports it yet (`can_fork: false`), so the UI offers no action.
- Pins, archive marks and renames kept in an older `prefs.json` are not uploaded to the
  server; they are dropped on the next prefs save.
- **Ember IDE target**: placeholder until the editor core (M8).
- **Auto-scroll** to the newest message: `LazyColumn` has no scroll-to API yet.

### Linux GUI test container

On an arm64 Docker host, run `scripts/linux-gui/start.sh` from this checkout. The first
start builds the release binary in the container with two Cargo jobs. The named
`ember-linux-gui-target` volume caches build output. Check progress with
`docker logs -f ember-linux-gui`.

Use `scripts/linux-gui/capture.sh home` to save `.scratch/linux-gui/home.png`,
`scripts/linux-gui/click.sh 100 100` to click, and `scripts/linux-gui/key.sh Tab` to
send a key. The display is 1440 by 900 and uses Mesa software rendering. The app
runs with demo data and without a server.

When finished, remove the container with `docker rm -f ember-linux-gui` and the
build cache with `docker volume rm ember-linux-gui-target`.
