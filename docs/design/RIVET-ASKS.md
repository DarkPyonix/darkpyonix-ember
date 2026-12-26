# What Ember asks of Rivet

Status: filed 2026-12-04 for #12 as LogitAI/rivet-browser#248 (a) and LogitAI/rivet-browser#249 (b). Basis: owner answers of 2026-12-04 (`docs/INTENT.md`, D6 and
"Rivet answers"), SPEC `FR-R2` and `FR-R6`.

Rivet is Ember's browser on the user's device (`FR-R6`). Two things Ember needs cannot be built
on Ember's side alone, because Rivet owns the browser's launch path and its profile. Going around
Rivet (copying Chromium's User Data by hand, or passing `--proxy-server` to Chromium directly)
would bypass that launch path, so Ember asks instead.

## (a) Server-backed profile mode (LogitAI/rivet-browser#248)

**Why.** D6 stands (owner, 2026-12-04: "메인 서버에 두기 유지"): browser data, logins included,
lives on Ember's main server, so the same logged-in browser follows the user from device to
device. Today the Rivet profile lives only on the device (`rivet setup --profile <name>`).

**What Ember needs.** One of two shapes; Rivet picks the one that fits its design.

1. *Export and import of the profile directory.* A command that writes the Rivet profile (the
   browser data Rivet keeps for it) to one archive while no session uses it, and one that
   replaces it from an archive. Ember stores the archive on the main server and moves it.
2. *A profile store interface.* Rivet reads and writes the profile through a store Ember
   provides (for example a local socket or a command Rivet calls), instead of a directory.

Either way Rivet keeps its own launch path: it still starts the browser, chooses the flags and
refuses profiles inside the browser's own User Data. Ember never starts the browser itself.

**Offline.** The device keeps a working local copy. A session starts from it when the main server
cannot be reached, and the changes go back when it can. Rivet reports the profile's version (or a
content hash) so Ember can tell which copy is newer. When both changed, Rivet says so and Ember
asks the user which to keep, because merging cookies silently can log the user out or mix
accounts.

**Encryption at rest.** Cookies and saved logins are encrypted wherever the profile rests: on the
device, in the archive and on the server. The key belongs to the user, not to the server, so the
main server stores only an opaque blob it cannot read.

**Acceptance criteria.**

- Log in to a site in a Rivet session on device A, end the session, start one on device B after
  Ember synced: still logged in.
- With the main server unreachable, a session starts from the local copy, and its changes reach
  the server once it is reachable.
- A copy changed on two devices is reported as a conflict, never merged silently.
- The archive or store contents read on the server show no cookie or password in plain text.
- The profile is never placed inside the browser's own User Data.

## (b) `--proxy socks5://...`, failing closed (LogitAI/rivet-browser#249)

**Why.** A page should see the network of the computer the user chose (D6, `FR-R1`). Ember runs a
SOCKS5 listener on the device's loopback and carries each connection to that computer's node
(`FR-X6`). Rivet has no proxy option today (Rivet `FR-7` and `PR-3` are Draft).

**What Ember needs.**

- `rivet session start --proxy socks5://127.0.0.1:<port> ...` starts the browser with every
  connection through that proxy, name resolution included.
- `rivet-launcher --open-link <address> --proxy socks5://127.0.0.1:<port>`, so a link handed over
  by Ember opens in a window that uses the proxy: a running window with the same proxy, or a new
  one.
- **Fail closed.** If the proxy cannot be reached, or refuses a connection, the page fails to load
  with an error. The browser never falls back to a direct connection, and a window started with a
  proxy never loses it.

**Until it exists.** Ember refuses another computer's loopback address and shows the reason
(`FR-R6` (4)), and never opens it over the device's own network.

**Acceptance criteria.**

- A what-is-my-IP page opened with `--proxy` pointing at a computer's egress shows that
  computer's IP.
- With the proxy stopped, the page fails to load; no request leaves the device directly.
- `--open-link` with `--proxy` never reuses a window that has no proxy or a different one.
- A loopback address of the chosen computer (`http://127.0.0.1:3000/`) opens that computer's port,
  not the device's.
