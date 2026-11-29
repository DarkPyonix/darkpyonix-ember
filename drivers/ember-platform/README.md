# ember-platform

The platform driver (SPEC `FR-D3`, INTENT D58): the OS abstraction each Ember unit takes as a
driver, so OS differences live in one place and a unit's logic is the same on every OS.

It holds the PTY layer with its keeper (`pty`), starting commands with pipes or a PTY (`exec`),
the environment description (`envinfo`), local disk or network share detection (`fs_kind`), file
hashes and portable errno names (`fs`), and the listening ports of owned processes (`ports`).
The value types these take and return are in `types`; ember-node's wire module re-exports them
unchanged. It moved out of ember-node in #1178, the first cut toward `FR-D1`.
