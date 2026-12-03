# ember-platform

The platform driver (SPEC `FR-D3`, INTENT D58): the OS abstraction each Ember unit takes as a
driver, so OS differences live in one place and a unit's logic is the same on every OS.

Unit code has no `cfg(target_os)` (`.github/scripts/checks/check-no-target-os-in-units.sh`): a
unit asks the driver.

Always built: the OS of the build as a value (`os`), the URL handler (`open`) and the
non-blocking read open (`file`).

Feature `host` (default; ember-server and ember-node): the PTY layer with its keeper (`pty`),
starting commands with pipes or a PTY (`exec`), the environment description (`envinfo`), local
disk or network share detection (`fs_kind`), file hashes and portable errno names (`fs`), the
listening ports of owned processes (`ports`), the OS name, process energy and GPU counters
(`machine`), and the value types these take and return (`types`).

Other features: `fuse` (a filesystem served through FUSE, Linux), `keychain` (the OS keychain),
`login-item` (starting the app at login: a LaunchAgent, the registry's `Run` value or an XDG
autostart entry, FR-P8), `self-update` (Velopack) and `webview` (the IDE window's native parts).
ember-client takes `keychain`, `login-item` and `self-update` without `host`, and `webview` with
its `ide-webview` feature.
