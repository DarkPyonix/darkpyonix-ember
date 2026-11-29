# ember-platform

The platform driver (SPEC `FR-D3`, INTENT D58): the OS abstraction each Ember unit takes as a
driver, so OS differences live in one place and a unit's logic is the same on every OS.

It holds the PTY layer with its keeper (`pty`), starting commands with pipes or a PTY (`exec`),
the environment description (`envinfo`), local disk or network share detection (`fs_kind`), file
hashes and portable errno names (`fs`), the listening ports of owned processes (`ports`), and the
filesystem a unit serves to the OS (`vfs`), which feature `projfs` projects into a Windows directory
through the Projected File System (the project mount on a Windows server, SPEC `FR-X8`).
The value types these take and return are in `types`, and ember-node's wire embeds them. Units
name everything here by its `ember_platform` path.
