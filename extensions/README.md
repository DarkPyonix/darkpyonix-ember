# Editor extensions

Editor extensions for DarkPyonix notebooks live here [user, 2026-10-03]. Tracking issue:
[#15](https://github.com/DarkPyonix/darkpyonix-ember/issues/15). They talk to the DarkPyonix kernel
manager through its HTTP API (darkpyonix-core `docs/api/manager.openapi.yaml`) and read the notebook
format of darkpyonix-core `docs/FORMAT.md`. All of them are licensed under Apache-2.0, like the
rest of this repository.

| Extension | Folder | ID | Status |
|---|---|---|---|
| DarkPyonix Notebooks for VS Code | [`vscode-darkpyonix/`](vscode-darkpyonix/README.md) | `darkpyonix.vscode-darkpyonix` | **Working** against a fake manager (unit, module-level integration and in-VS Code e2e tests); not yet run against the real manager. Installed by default in Ember's VS Code runtime. |
| DarkPyonix theme for VS Code | [`vscode-darkpyonix-theme/`](vscode-darkpyonix-theme/README.md) | `DarkPyonix.vscode-darkpyonix-theme` | The DarkPyonix (phoenix) theme and the default colour theme ("DarkPyonix Dark") in Ember's VS Code runtimes. OSE has it built in, its staged copy contributing the defaults. With #1235 (not landed yet; it needs darkpyonix-core#173) it is always in the extension set the Ember server gives every computer and cannot be removed: ember-server embeds a VSIX of this folder and sends it with the editor settings, and the DarkPyonix manager installs it into your own VS Code (`code serve-web`) too. Where VS Code has never been started, the settings wait (대기) and apply at its next start. A user's own setting wins (SPEC FR-W6). |
| DarkPyonix for IntelliJ / PyCharm | [`intellij-darkpyonix/`](intellij-darkpyonix/README.md) | `dev.darkpyonix.intellij` | In progress; built and tested in CI (`test-intellij-plugin.yml`). The same notebook features for JetBrains IDEs. |
