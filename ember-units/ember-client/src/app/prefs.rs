//! Per-device UI choices: the last-used new-session combination per project (FR-L8), the
//! project selected last, and the remembered "Open IDE" target per project (FR-L7, FR-W7b).
//!
//! Pins, archive marks and titles (FR-L9) and computer assignments (FR-L4) live on the main
//! server so every client sees them (`PATCH /sessions/{id}`, `/projects/…/computers/…`). Older
//! prefs files carried `pinned`, `archived` and `titles`; those keys are ignored when read and
//! dropped on the next save. Older files also carried one global `ide_target`; since D56 the
//! remembered IDE is per project (`ide_targets`), so the old key is ignored when read (it names no
//! project to file it under) and dropped on the next save. Files from before D31 carry an
//! `account` in each `last_used` entry; the account comes from the harness profile now
//! (FR-L8, FR-L17), so that key is dropped the same way. SPEC FR-L8 dates the removal of this
//! reading rule and its test (`fr_l8_older_prefs_account_is_dropped_on_read_and_save`).

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

pub const PREFS_FORMAT: u32 = 2;
/// The format before the saved choice of this computer's server (FR-L44.6). Its reader,
/// [`migrate_format_1`], is removed on 2027-03-01.
const PREFS_FORMAT_1: u32 = 1;
/// The client cache beside the prefs file ([`crate::app::config::AppConfig::cache_path`]).
const CACHE_FILE: &str = "client-cache.json";

/// The combination a new session in a project starts from (FR-L8).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastUsed {
    pub agent: String,
    /// Computer id; `None`: the session's default (the main server itself).
    #[serde(default)]
    pub computer: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    /// Effort key (e.g. `"High"`, `"Medium"`, `"Low"`) from the model picker (FR-L15).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Permission mode key (`"ask"`, `"edits"`, `"bypass"`, `"plan"`) from the mode picker (FR-L16).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default)]
    pub cwd: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prefs {
    #[serde(default = "format_default")]
    pub format: u32,
    #[serde(default)]
    pub last_used: BTreeMap<String, LastUsed>,
    /// The project selected on the main screen last time.
    #[serde(default)]
    pub last_project: Option<String>,
    /// The IDE last picked in the chooser, per project (FR-W7b, INTENT D56): project name to
    /// `ember`, `vscode` or `gateway`. A project with no entry follows the computer's effective
    /// `default_ide` ([`crate::app::ide::effective_default_ide`]).
    #[serde(default)]
    pub ide_targets: BTreeMap<String, String>,
    /// System, Light or Dark (FR-L28). Older files have none, which reads as System.
    #[serde(default)]
    pub theme: crate::app::ui::theme::ThemePref,
    /// The session screen's view: `multi`, `single` or `status` (FR-L18).
    #[serde(default)]
    pub session_view: Option<String>,
    /// Pane tabs per project (FR-L18).
    #[serde(default)]
    pub panes: BTreeMap<String, crate::app::ui::session::ProjectPanes>,
    /// The team character style per project that clients before FR-L26.3 kept on the device.
    /// The style lives on the project record now; this field is read only by the one on-read
    /// migration ([`Prefs::style_migration`]) that moves each entry to the server, and is written
    /// only while an entry is still waiting to move. Removal date 2026-12-31 (`FR-L26.3`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub character_styles: BTreeMap<String, crate::app::ui::characters::CharStyle>,
    /// The per-member character overrides per project that clients before FR-L26.3 kept on the
    /// device. They live on the project record now (`character_overrides`); this field is read
    /// only by the one on-read migration ([`Prefs::overrides_migration`]) and written only while
    /// an entry is still waiting to move. Removal date 2026-12-31 (`FR-L26.3`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub character_overrides: BTreeMap<String, BTreeMap<String, crate::core::wire::CharacterOverride>>,
    /// The editor's shortcut set (FR-L30). Older files have none, which reads as VS Code.
    #[serde(default)]
    pub keymap: crate::app::ui::keymap::Keymap,
    /// The editor's auto-save (Code-OSS `files.autoSave`, FR-L31.6). Older files have none, which reads
    /// as off, Code-OSS's default.
    #[serde(default)]
    pub auto_save: crate::app::ui::editor_states::AutoSave,
    /// How many days the editor keeps a hot exit backup of unsaved buffers (FR-L31.6a); an older
    /// one is removed when an editor window opens. Older files have none, which reads as 30.
    #[serde(default = "hot_exit_backup_days_default")]
    pub hot_exit_backup_days: u32,
    /// The editor window's zoom level, Code-OSS's `window.zoomLevel` (FR-L31.15). Older files
    /// have none, which reads as 0 (the system's size).
    #[serde(default)]
    pub editor_zoom_level: i8,
    /// The editor's workspace trust answers (FR-L31.18), keyed by
    /// [`crate::app::ui::workspace_trust::trust_key`] (computer and folder). `true` is trusted, `false`
    /// restricted mode. Older files have none: every folder asks once.
    #[serde(default)]
    pub workspace_trust: BTreeMap<String, bool>,
    /// The debugger state each editor workspace keeps across a reopen (FR-L31.42), keyed by
    /// [`crate::app::ui::workspace_trust::trust_key`] (computer and folder): Code-OSS's `DebugStorage`
    /// in its workspace storage. Older files have none.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub debug_storage: BTreeMap<String, DebugStore>,
    /// Extension ids disabled in the Ember 에디터, per computer id (FR-L31.14). Kept on the device
    /// because Code-OSS keeps its disabled list in the workbench's own storage, not on the server.
    /// Ids are stored in lower case and sorted.
    #[serde(default)]
    pub disabled_extensions: BTreeMap<String, Vec<String>>,
    /// The main server's peer address, as set in 메인 서버 설정 (FR-N9, FR-L44.3): a peer id,
    /// `<peer id>@<ip>:<port>`, or the `PeerAddr` JSON the server prints. Read at start
    /// (`config::main_server`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_peer: Option<String>,
    /// The relay for that reach, as `EMBER_RELAY_URL` takes it. `None`: the environment's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_relay: Option<String>,
    /// This computer's server is the chosen main server (FR-L44.1): plain HTTP to the local
    /// default. With no address and this unset, no server is chosen and the app runs on demo.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub server_local: bool,
    /// 로그인할 때 Ember 시작 (FR-P8 (4b)): the app starts at this user's login
    /// (`crate::app::login_start`). On by default; older files have none, which reads as on.
    #[serde(default = "start_at_login_default")]
    pub start_at_login: bool,
}

/// What one editor workspace keeps of its debugger (FR-L31.42), as Code-OSS's `DebugStorage`
/// keeps it under `debug.breakpoint`, `debug.functionbreakpoint`, `debug.exceptionbreakpoint`
/// and `debug.watchexpressions`: the breakpoints with their condition, hit condition, log message
/// and enabled flag, the function breakpoints, the exception filters chosen, and the watch
/// expressions in their order. It also keeps the answers of the task error dialog's "Remember my
/// choice for this task", by the dialog's message, as `debugTaskRunner` keeps them under
/// `debug.taskerrorchoice` in the workspace's storage (0 Debug Anyway, 1 Configure Task, 2 Cancel).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebugStore {
    #[serde(flatten)]
    pub breakpoints: crate::editor::debugger::storage::StoredBreakpoints,
    #[serde(default, rename = "watchExpressions", skip_serializing_if = "Vec::is_empty")]
    pub watch_expressions: Vec<String>,
    #[serde(default, rename = "taskErrorChoice", skip_serializing_if = "BTreeMap::is_empty")]
    pub task_error_choices: BTreeMap<String, u8>,
}

impl DebugStore {
    pub fn is_empty(&self) -> bool {
        self.breakpoints.is_empty() && self.watch_expressions.is_empty() && self.task_error_choices.is_empty()
    }
}

/// The plan of an FR-L26.3 migration, per project: entries to drop at once and entries to upload
/// (each dropped once the server accepts it, or refuses it as invalid).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceMove<T> {
    pub drop: Vec<String>,
    pub upload: Vec<(String, T)>,
}

impl<T> Default for DeviceMove<T> {
    fn default() -> Self {
        DeviceMove { drop: Vec::new(), upload: Vec::new() }
    }
}

impl<T> DeviceMove<T> {
    pub fn is_empty(&self) -> bool {
        self.drop.is_empty() && self.upload.is_empty()
    }
}

fn format_default() -> u32 {
    PREFS_FORMAT
}

fn start_at_login_default() -> bool {
    true
}

fn hot_exit_backup_days_default() -> u32 {
    crate::app::editor_backup::DEFAULT_BACKUP_DAYS
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            format: PREFS_FORMAT,
            last_used: BTreeMap::new(),
            last_project: None,
            ide_targets: BTreeMap::new(),
            theme: crate::app::ui::theme::ThemePref::default(),
            session_view: None,
            panes: BTreeMap::new(),
            character_styles: BTreeMap::new(),
            character_overrides: BTreeMap::new(),
            keymap: crate::app::ui::keymap::Keymap::default(),
            auto_save: crate::app::ui::editor_states::AutoSave::default(),
            hot_exit_backup_days: hot_exit_backup_days_default(),
            editor_zoom_level: 0,
            workspace_trust: BTreeMap::new(),
            debug_storage: BTreeMap::new(),
            disabled_extensions: BTreeMap::new(),
            server_peer: None,
            server_relay: None,
            server_local: false,
            start_at_login: start_at_login_default(),
        }
    }
}

impl Prefs {
    /// What the on-read migration of FR-L26.3 does with the styles this device kept.
    /// `server_style(project)` is `None` when the server has no such project, else the project's
    /// `character_style`. The server wins: an entry whose project already has a known style, or
    /// whose project is gone, is dropped; an entry whose project has none is uploaded.
    pub fn style_migration(
        &self,
        server_style: impl Fn(&str) -> Option<Option<String>>,
    ) -> DeviceMove<crate::app::ui::characters::CharStyle> {
        use crate::app::ui::characters::CharStyle;
        let mut m = DeviceMove::default();
        for (project, style) in &self.character_styles {
            match server_style(project) {
                None => m.drop.push(project.clone()),
                Some(Some(id)) if CharStyle::from_id(&id).is_some() => m.drop.push(project.clone()),
                Some(_) => m.upload.push((project.clone(), *style)),
            }
        }
        m
    }

    /// Forget the moved or dropped entries of the FR-L26.3 migration.
    pub fn drop_device_styles(&mut self, projects: &[String]) {
        for p in projects {
            self.character_styles.remove(p);
        }
    }

    /// What the on-read migration of FR-L26.3 does with the per-member overrides this device
    /// kept. `server_has(project)` is `None` when the server has no such project, else whether the
    /// project already has overrides. The server wins: an entry whose project has overrides, or
    /// whose project is gone, is dropped; an entry whose project has none is uploaded whole.
    pub fn overrides_migration(
        &self,
        server_has: impl Fn(&str) -> Option<bool>,
    ) -> DeviceMove<BTreeMap<String, crate::core::wire::CharacterOverride>> {
        let mut m = DeviceMove::default();
        for (project, map) in &self.character_overrides {
            match server_has(project) {
                None | Some(true) => m.drop.push(project.clone()),
                Some(false) if map.is_empty() => m.drop.push(project.clone()),
                Some(false) => m.upload.push((project.clone(), map.clone())),
            }
        }
        m
    }

    /// Forget the moved or dropped entries of the FR-L26.3 overrides migration.
    pub fn drop_device_overrides(&mut self, projects: &[String]) {
        for p in projects {
            self.character_overrides.remove(p);
        }
    }

    /// A rename moves every per-project entry to the new name (FR-L26, #412): last-used
    /// combination, pane tabs, IDE pick and the last selected project. If the new name
    /// already has an entry, it is kept and the old one is dropped, because the new key is the
    /// one this device used most recently under that name.
    pub fn rename_project_keys(&mut self, old: &str, new: &str) {
        if old == new {
            return;
        }
        if let Some(v) = self.last_used.remove(old) {
            self.last_used.entry(new.to_string()).or_insert(v);
        }
        if let Some(v) = self.panes.remove(old) {
            self.panes.entry(new.to_string()).or_insert(v);
        }
        if let Some(v) = self.ide_targets.remove(old) {
            self.ide_targets.entry(new.to_string()).or_insert(v);
        }
        if self.last_project.as_deref() == Some(old) {
            self.last_project = Some(new.to_string());
        }
    }

    /// The IDE the user last picked in `project` (FR-W7b); `None` when none was picked there.
    pub fn picked_ide(&self, project: &str) -> Option<crate::app::ide::IdeKind> {
        self.ide_targets.get(project).and_then(|k| crate::app::ide::IdeKind::from_key(k))
    }

    /// The IDE every "IDE 열기" header launches for a session of `project` (FR-L7, FR-W7b): the
    /// project's pick, else `default_ide`, the session's computer's effective default
    /// ([`crate::app::ide::effective_default_ide`] of the header's IDE listing). `None`: the button
    /// opens the chooser.
    pub fn ide_for(&self, project: &str, default_ide: Option<crate::app::ide::IdeKind>) -> Option<crate::app::ide::IdeKind> {
        self.picked_ide(project).or(default_ide)
    }

    /// Record a pick in the chooser as `project`'s IDE (FR-W7b). A session with no known project
    /// (an empty name) records nothing, so one stray pick never becomes every such session's.
    pub fn set_ide_target(&mut self, project: &str, kind: crate::app::ide::IdeKind) {
        if project.is_empty() {
            return;
        }
        self.ide_targets.insert(project.to_string(), kind.key().to_string());
    }

    /// The debugger state the workspace `folder` on `computer` kept (FR-L31.42); empty when it
    /// kept none.
    pub fn debug_store(&self, computer: &str, folder: &str) -> DebugStore {
        let key = crate::app::ui::workspace_trust::trust_key(computer, folder);
        self.debug_storage.get(&key).cloned().unwrap_or_default()
    }

    /// Change what the workspace keeps of its debugger. Returns whether anything changed, so a
    /// caller saves the file only then; a workspace that keeps nothing has no entry (Code-OSS
    /// removes a key that has nothing to store).
    pub fn update_debug_store(&mut self, computer: &str, folder: &str, f: impl FnOnce(&mut DebugStore)) -> bool {
        let key = crate::app::ui::workspace_trust::trust_key(computer, folder);
        let before = self.debug_storage.get(&key).cloned().unwrap_or_default();
        let mut after = before.clone();
        f(&mut after);
        if after == before {
            return false;
        }
        if after.is_empty() {
            self.debug_storage.remove(&key);
        } else {
            self.debug_storage.insert(key, after);
        }
        true
    }

    /// The extension ids disabled on `computer` (FR-L31.14), in lower case.
    pub fn disabled_extensions_for(&self, computer: &str) -> Vec<String> {
        self.disabled_extensions.get(computer).cloned().unwrap_or_default()
    }

    /// Enables or disables one extension on `computer`. Ids compare without regard to case; a
    /// computer with nothing disabled keeps no entry.
    pub fn set_extension_enabled(&mut self, computer: &str, id: &str, enabled: bool) {
        let key = id.trim().to_lowercase();
        if key.is_empty() {
            return;
        }
        let list = self.disabled_extensions.entry(computer.to_string()).or_default();
        list.retain(|d| *d != key);
        if !enabled {
            list.push(key);
            list.sort();
        }
        if list.is_empty() {
            self.disabled_extensions.remove(computer);
        }
    }
}

/// Read prefs; a missing or unreadable file is the defaults (prefs never block start-up).
pub fn load(path: &Path) -> Prefs {
    match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<Prefs>(&bytes) {
            Ok(p) if p.format == PREFS_FORMAT => p,
            Ok(p) if p.format == PREFS_FORMAT_1 => {
                let cache = path.parent().is_some_and(|d| d.join(CACHE_FILE).exists());
                let p = migrate_format_1(p, cache);
                // Once, on read (FR-L44.6): the file is format 2 from here on.
                if let Err(e) = save(path, &p) {
                    tracing::warn!("could not write migrated prefs to {}: {e}", path.display());
                }
                p
            }
            Ok(p) => {
                tracing::info!(format = p.format, "ignoring prefs in another format");
                Prefs::default()
            }
            Err(e) => {
                tracing::warn!("ignoring unreadable prefs {}: {e}", path.display());
                Prefs::default()
            }
        },
        Err(_) => Prefs::default(),
    }
}

/// Format 1 to 2 (FR-L44.6). Format 1 had no choice of this computer's server: an app without
/// a saved address used the local default. Such a file beside a client cache (`cache_exists`)
/// had server data, so it reads as this computer's server; without one it reads as no choice.
/// A saved address is kept as it is.
fn migrate_format_1(mut p: Prefs, cache_exists: bool) -> Prefs {
    p.format = PREFS_FORMAT;
    p.server_local = p.server_peer.is_none() && cache_exists;
    p
}

/// Write atomically (temp file + rename), like the client cache.
pub fn save(path: &Path, prefs: &Prefs) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(prefs).map_err(std::io::Error::other)?;
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_l8_last_used_round_trips_per_project() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/prefs.json");
        assert_eq!(load(&path), Prefs::default());
        let mut p = Prefs::default();
        p.last_used.insert(
            "ember".into(),
            LastUsed {
                agent: "codex".into(),
                computer: Some("c1".into()),
                model: Some("o3".into()),
                effort: Some("Medium".into()),
                mode: Some("edits".into()),
                cwd: "/w".into(),
            },
        );
        p.set_ide_target("ember", crate::app::ide::IdeKind::VsCode);
        save(&path, &p).unwrap();
        assert_eq!(load(&path), p);
        std::fs::write(&path, b"{nope").unwrap();
        assert_eq!(load(&path), Prefs::default());
    }

    #[test]
    fn fr_l8_last_used_round_trips_effort_and_mode_and_loads_older_json() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prefs.json");

        // Older prefs files lack `effort` and `mode`.
        std::fs::write(
            &path,
            br#"{"format":2,"last_used":{"ember":{"agent":"codex","account":"a1","computer":"c1","model":"gpt-5","cwd":"/w"}}}"#,
        )
        .unwrap();
        let old = load(&path);
        let old_entry = old.last_used.get("ember").expect("ember entry");
        assert_eq!(old_entry.agent, "codex");
        assert_eq!(old_entry.model.as_deref(), Some("gpt-5"));
        assert_eq!(old_entry.effort, None);
        assert_eq!(old_entry.mode, None);

        // New prefs round-trip `effort` and `mode`.
        let mut p = Prefs::default();
        p.last_used.insert(
            "ember".into(),
            LastUsed {
                agent: "claude-code".into(),
                computer: None,
                model: Some("opus".into()),
                effort: Some("High".into()),
                mode: Some("plan".into()),
                cwd: "/work".into(),
            },
        );
        save(&path, &p).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("\"effort\": \"High\""), "effort persisted: {raw}");
        assert!(raw.contains("\"mode\": \"plan\""), "mode persisted: {raw}");
        assert_eq!(load(&path), p);
    }

    /// SPEC FR-L8: a prefs file from before D31 carries `account` in a `last_used` entry. It
    /// is dropped when read (the other choices of the entry stay) and gone after the next save.
    /// This test and the reading rule it checks go on the date FR-L8 names.
    #[test]
    fn fr_l8_older_prefs_account_is_dropped_on_read_and_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prefs.json");
        std::fs::write(
            &path,
            br#"{"format":2,"last_used":{"ember":{"agent":"codex","account":"a1","computer":"c1","model":"gpt-5","cwd":"/w"}}}"#,
        )
        .unwrap();
        let p = load(&path);
        assert_eq!(
            p.last_used.get("ember"),
            Some(&LastUsed {
                agent: "codex".into(),
                computer: Some("c1".into()),
                model: Some("gpt-5".into()),
                cwd: "/w".into(),
                ..Default::default()
            }),
            "the entry survives without its account"
        );
        save(&path, &p).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(!saved.contains("\"account\""), "dropped on save: {saved}");
        assert_eq!(load(&path), p);
    }

    #[test]
    fn fr_l31_15_editor_zoom_level_persists_and_defaults_to_zero() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prefs.json");
        std::fs::write(&path, br#"{"format":2}"#).unwrap();
        assert_eq!(load(&path).editor_zoom_level, 0);
        let p = Prefs {
            editor_zoom_level: -2,
            ..Prefs::default()
        };
        save(&path, &p).unwrap();
        assert_eq!(load(&path).editor_zoom_level, -2);
    }

    #[test]
    fn fr_l28_theme_choice_persists_and_defaults_to_system() {
        use crate::app::ui::theme::ThemePref;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prefs.json");
        std::fs::write(&path, br#"{"format":2}"#).unwrap();
        assert_eq!(load(&path).theme, ThemePref::System);
        let p = Prefs {
            theme: ThemePref::Dark,
            ..Prefs::default()
        };
        save(&path, &p).unwrap();
        assert_eq!(load(&path).theme, ThemePref::Dark);
    }

    // FR-L26.3: the style a device kept moves to the server once, on read.
    fn device_styles(entries: &[(&str, crate::app::ui::characters::CharStyle)]) -> Prefs {
        let mut p = Prefs::default();
        for (k, v) in entries {
            p.character_styles.insert((*k).to_string(), *v);
        }
        p
    }

    #[test]
    fn fr_l26_3_migration_server_wins() {
        use crate::app::ui::characters::CharStyle;
        let p = device_styles(&[("ember", CharStyle::Crew)]);
        let m = p.style_migration(|_| Some(Some("cream".to_string())));
        assert_eq!(m, DeviceMove { drop: vec!["ember".into()], upload: vec![] });
    }

    #[test]
    fn fr_l26_3_migration_drops_unknown_projects() {
        use crate::app::ui::characters::CharStyle;
        let p = device_styles(&[("gone", CharStyle::Pocket)]);
        let m = p.style_migration(|_| None);
        assert_eq!(m, DeviceMove { drop: vec!["gone".into()], upload: vec![] });
    }

    #[test]
    fn fr_l26_3_migration_uploads_when_the_server_has_none() {
        use crate::app::ui::characters::CharStyle;
        let p = device_styles(&[("a", CharStyle::Crew), ("b", CharStyle::Keyring), ("c", CharStyle::Cream)]);
        let m = p.style_migration(|name| match name {
            "a" => Some(None),
            // An id this client does not know counts as none.
            "b" => Some(Some("neon".to_string())),
            _ => Some(Some(String::new())),
        });
        assert!(m.drop.is_empty());
        assert_eq!(
            m.upload,
            vec![("a".to_string(), CharStyle::Crew), ("b".to_string(), CharStyle::Keyring), ("c".to_string(), CharStyle::Cream)]
        );
        assert!(Prefs::default().style_migration(|_| None).is_empty());
    }

    #[test]
    fn fr_l26_3_migration_keeps_a_failed_upload() {
        use crate::app::ui::characters::CharStyle;
        let mut p = device_styles(&[("ok", CharStyle::Crew), ("refused", CharStyle::Malang)]);
        // Only the accepted upload is dropped; the refused one waits for the next refresh.
        p.drop_device_styles(&["ok".to_string()]);
        assert_eq!(p.character_styles.len(), 1);
        assert_eq!(p.character_styles.get("refused"), Some(&CharStyle::Malang));
        let again = p.style_migration(|_| Some(None));
        assert_eq!(again.upload, vec![("refused".to_string(), CharStyle::Malang)]);
    }

    #[test]
    fn fr_l26_3_old_prefs_file_reads_and_rewrites_without_moved_entries() {
        use crate::app::ui::characters::CharStyle;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prefs.json");
        std::fs::write(&path, br#"{"format":2,"character_styles":{"ember":"crew","old":"cream"}}"#).unwrap();
        let mut p = load(&path);
        assert_eq!(p.character_styles.get("ember"), Some(&CharStyle::Crew));
        p.drop_device_styles(&["ember".to_string()]);
        save(&path, &p).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("\"old\": \"cream\""), "an entry still waiting is kept: {raw}");
        p.drop_device_styles(&["old".to_string()]);
        save(&path, &p).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("character_styles"), "nothing left to move, no field: {raw}");
        assert_eq!(load(&path), p);
    }

    #[test]
    fn older_prefs_with_local_pins_still_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prefs.json");
        std::fs::write(
            &path,
            br#"{"format":2,"ide_target":"ember","pinned":["s"],"archived":["t"],"titles":{"s":"x"}}"#,
        )
        .unwrap();
        let p = load(&path);
        // The global `ide_target` of older files is ignored (FR-W7b).
        assert!(p.ide_targets.is_empty());
        save(&path, &p).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(!saved.contains("pinned"), "dropped on save");
        assert!(!saved.contains("\"ide_target\""), "dropped on save");
    }

    /// SPEC FR-W7b, INTENT D56: the IDE picked in a project is that project's default only. After
    /// a pick of Gateway in project A, A launches Gateway directly and B, with no pick and no
    /// effective `default_ide` (no listing yet), opens the chooser.
    #[test]
    fn fr_w7b_the_remembered_ide_is_per_project() {
        use crate::app::ide::IdeKind;
        use crate::app::ui::cr::session::{IdeClick, ide_click};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prefs.json");
        let mut p = Prefs::default();
        assert_eq!(p.ide_for("A", None), None);
        p.set_ide_target("A", IdeKind::Gateway);
        save(&path, &p).unwrap();
        let p = load(&path);
        assert_eq!(p.picked_ide("A"), Some(IdeKind::Gateway));
        // The pick wins over the computer's default.
        assert_eq!(p.ide_for("A", Some(IdeKind::VsCode)), Some(IdeKind::Gateway));
        assert_eq!(ide_click(p.ide_for("A", None)), IdeClick::Launch(IdeKind::Gateway));
        assert_eq!(p.picked_ide("B"), None);
        assert_eq!(p.ide_for("B", None), None);
        assert_eq!(ide_click(p.ide_for("B", None)), IdeClick::Choose);
        // A later pick in A replaces A's only.
        let mut p = p;
        p.set_ide_target("A", IdeKind::VsCode);
        p.set_ide_target("B", IdeKind::Ember);
        assert_eq!(p.ide_for("A", None), Some(IdeKind::VsCode));
        assert_eq!(p.ide_for("B", None), Some(IdeKind::Ember));
        // A session with no project records nothing.
        p.set_ide_target("", IdeKind::Gateway);
        assert!(!p.ide_targets.contains_key(""));
        // A renamed project keeps its pick (FR-L26).
        p.rename_project_keys("A", "A2");
        assert_eq!(p.picked_ide("A2"), Some(IdeKind::VsCode));
        assert_eq!(p.picked_ide("A"), None);
        // An unknown key in the file is no pick.
        p.ide_targets.insert("C".into(), "cursor".into());
        assert_eq!(p.ide_for("C", None), None);
    }

    /// SPEC FR-W7b: a prefs file from before the per-project map (with or without the old global
    /// `ide_target`) loads with no picks, keeping its other choices.
    #[test]
    fn fr_w7b_old_prefs_without_the_map_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prefs.json");
        std::fs::write(&path, br#"{"format":2,"ide_target":"gateway","last_project":"ember"}"#).unwrap();
        let p = load(&path);
        assert!(p.ide_targets.is_empty());
        assert_eq!(p.last_project.as_deref(), Some("ember"));
        assert_eq!(p.ide_for("ember", None), None);
        std::fs::write(&path, br#"{"format":2,"last_project":"ember"}"#).unwrap();
        let p = load(&path);
        assert!(p.ide_targets.is_empty());
        assert_eq!(p.last_project.as_deref(), Some("ember"));
        // The map round-trips.
        let mut p = p;
        p.set_ide_target("ember", crate::app::ide::IdeKind::Gateway);
        save(&path, &p).unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().contains("\"ide_targets\""));
        assert_eq!(load(&path), p);
    }

    fn device_overrides(projects: &[&str]) -> (Prefs, BTreeMap<String, crate::core::wire::CharacterOverride>) {
        let ov = crate::core::wire::CharacterOverride { role: Some("lead".into()), ..Default::default() };
        let map = BTreeMap::from([("kim".to_string(), ov)]);
        let mut p = Prefs::default();
        for name in projects {
            p.character_overrides.insert((*name).to_string(), map.clone());
        }
        (p, map)
    }

    #[test]
    fn fr_l26_3_overrides_migration_server_wins_and_drops_unknown_projects() {
        let (p, _) = device_overrides(&["has", "gone"]);
        let m = p.overrides_migration(|name| if name == "has" { Some(true) } else { None });
        assert_eq!(m.drop, vec!["gone".to_string(), "has".to_string()]);
        assert!(m.upload.is_empty());
    }

    #[test]
    fn fr_l26_3_overrides_migration_uploads_when_the_server_has_none() {
        let (mut p, map) = device_overrides(&["a", "b"]);
        p.character_overrides.insert("empty".into(), BTreeMap::new());
        let m = p.overrides_migration(|_| Some(false));
        assert_eq!(m.drop, vec!["empty".to_string()]);
        assert_eq!(m.upload, vec![("a".to_string(), map.clone()), ("b".to_string(), map)]);
        // Only the accepted upload is forgotten; the other waits for the next refresh.
        p.drop_device_overrides(&["a".to_string(), "empty".to_string()]);
        assert_eq!(p.character_overrides.keys().collect::<Vec<_>>(), vec!["b"]);
    }

    #[test]
    fn fr_l26_3_old_overrides_file_reads_and_rewrites_without_moved_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prefs.json");
        std::fs::write(&path, br#"{"format":2,"character_overrides":{"ember":{"kim":{"role":"lead"}}}}"#).unwrap();
        let mut p = load(&path);
        assert_eq!(p.character_overrides["ember"]["kim"].role.as_deref(), Some("lead"));
        p.drop_device_overrides(&["ember".to_string()]);
        save(&path, &p).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("character_overrides"), "nothing left to move, no field: {raw}");
    }

    #[test]
    fn fr_l26_prefs_key_moves_on_rename() {
        // A rename moves this device's per-project choices; the character data is the server's.
        let (mut p, map) = device_overrides(&["old"]);
        p.rename_project_keys("old", "new");
        assert_eq!(p.character_overrides.get("old"), Some(&map), "the migration's entry is not renamed");
        assert!(!p.character_overrides.contains_key("new"));
    }

    #[test]
    fn fr_l26_rename_moves_last_used() {
        let mut p = Prefs::default();
        p.last_used.insert("old".into(), LastUsed { agent: "claude".into(), ..Default::default() });
        p.rename_project_keys("old", "new");
        assert_eq!(p.last_used.get("new").map(|l| l.agent.as_str()), Some("claude"));
        assert!(!p.last_used.contains_key("old"));
    }

    #[test]
    fn fr_l26_rename_moves_pane_tabs() {
        use crate::app::ui::session::ProjectPanes;
        let mut p = Prefs::default();
        p.panes.insert("old".into(), ProjectPanes { tabs: Vec::new(), active: 3 });
        p.rename_project_keys("old", "new");
        assert_eq!(p.panes.get("new").map(|v| v.active), Some(3));
        assert!(!p.panes.contains_key("old"));
    }

    #[test]
    fn fr_l26_rename_moves_last_project() {
        let mut p = Prefs {
            last_project: Some("old".into()),
            ..Default::default()
        };
        p.rename_project_keys("old", "new");
        assert_eq!(p.last_project.as_deref(), Some("new"));
    }

    #[test]
    fn fr_l31_14_disabled_extensions_round_trip_per_computer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prefs.json");
        std::fs::write(&path, br#"{"format":2}"#).unwrap();
        assert!(load(&path).disabled_extensions_for("local").is_empty(), "older files have none");
        let mut p = Prefs::default();
        p.set_extension_enabled("local", "RedHat.Java", false);
        p.set_extension_enabled("local", " golang.go ", false);
        p.set_extension_enabled("local", "redhat.java", false);
        p.set_extension_enabled("mini", "a.b", false);
        p.set_extension_enabled("local", "", false);
        save(&path, &p).unwrap();
        let back = load(&path);
        assert_eq!(back.disabled_extensions_for("local"), ["golang.go", "redhat.java"]);
        assert_eq!(back.disabled_extensions_for("mini"), ["a.b"]);
        assert!(back.disabled_extensions_for("other").is_empty());
        let mut back = back;
        back.set_extension_enabled("local", "REDHAT.java", true);
        back.set_extension_enabled("mini", "a.b", true);
        back.set_extension_enabled("mini", "never.disabled", true);
        assert_eq!(back.disabled_extensions_for("local"), ["golang.go"]);
        assert!(!back.disabled_extensions.contains_key("mini"), "an empty list keeps no entry");
    }

    /// SPEC FR-L31.42, Code-OSS `DebugStorage`: the breakpoints, the exception filters chosen and
    /// the watch expressions are kept per workspace (computer and folder) and survive a reopen;
    /// a workspace with nothing keeps no entry, and older files have none.
    #[test]
    fn fr_l31_42_debug_store_round_trips_per_workspace() {
        use crate::editor::debugger::storage::{StoredBreakpoint, StoredExceptionBreakpoint};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prefs.json");
        std::fs::write(&path, br#"{"format":2}"#).unwrap();
        let mut p = load(&path);
        assert!(p.debug_store("mac", "/w").is_empty(), "older files keep nothing");
        let changed = p.update_debug_store("mac", "/w/", |d| {
            d.breakpoints.breakpoints.push(StoredBreakpoint {
                path: "/w/a.py".into(),
                line_number: 3,
                column: None,
                enabled: false,
                condition: Some("x > 1".into()),
                hit_condition: Some("2".into()),
                log_message: Some("x={x}".into()),
            });
            d.breakpoints.exception_breakpoints.push(StoredExceptionBreakpoint {
                filter: "raised".into(),
                label: "Raised Exceptions".into(),
                enabled: true,
                supports_condition: false,
                condition: None,
            });
            d.watch_expressions = vec!["x + 1".into(), "order.items".into()];
            d.task_error_choices.insert("Could not find the task 'build'.".into(), 0);
        });
        assert!(changed);
        assert!(!p.update_debug_store("mac", "/w", |_| {}), "the same folder, no change");
        save(&path, &p).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("\"lineNumber\": 3") && raw.contains("\"watchExpressions\""), "{raw}");
        let back = load(&path);
        let store = back.debug_store("mac", "/w");
        assert_eq!(store.breakpoints.breakpoints[0].condition.as_deref(), Some("x > 1"));
        assert!(store.breakpoints.exception_breakpoints[0].enabled);
        assert_eq!(store.watch_expressions, ["x + 1", "order.items"]);
        assert_eq!(store.task_error_choices.get("Could not find the task 'build'."), Some(&0));
        assert!(raw.contains("\"taskErrorChoice\""), "{raw}");
        assert!(back.debug_store("mac", "/other").is_empty());
        assert!(back.debug_store("mini", "/w").is_empty(), "another computer's folder");
        let mut back = back;
        assert!(back.update_debug_store("mac", "/w", |d| *d = DebugStore::default()));
        assert!(back.debug_storage.is_empty());
        save(&path, &back).unwrap();
        assert!(!std::fs::read_to_string(&path).unwrap().contains("debug_storage"));
    }

    #[test]
    fn fr_n9_server_peer_and_relay_persist_and_older_files_have_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prefs.json");
        std::fs::write(&path, br#"{"format":2}"#).unwrap();
        let old = load(&path);
        assert_eq!((old.server_peer.as_deref(), old.server_relay.as_deref()), (None, None));
        let p = Prefs {
            server_peer: Some("ab@127.0.0.1:1".into()),
            server_relay: Some("none".into()),
            ..Prefs::default()
        };
        save(&path, &p).unwrap();
        assert_eq!(load(&path), p);
        save(&path, &Prefs::default()).unwrap();
        assert!(!std::fs::read_to_string(&path).unwrap().contains("server_peer"), "unset is left out");
    }

    /// SPEC FR-P8 (4b): starting at login is on by default and in an older file, and turning it
    /// off persists.
    #[test]
    fn fr_p8_login_start_at_login_defaults_on_and_persists_off() {
        assert!(Prefs::default().start_at_login);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prefs.json");
        std::fs::write(&path, br#"{"format":2}"#).unwrap();
        assert!(load(&path).start_at_login, "an older file has none: on");
        let p = Prefs { start_at_login: false, ..Prefs::default() };
        save(&path, &p).unwrap();
        assert!(!load(&path).start_at_login);
        assert!(std::fs::read_to_string(&path).unwrap().contains("\"start_at_login\": false"));
    }

    #[test]
    fn fr_l26_rename_keeps_existing_new_entry() {
        use crate::app::ui::session::ProjectPanes;
        let mut p = Prefs::default();
        p.panes.insert("old".into(), ProjectPanes { tabs: Vec::new(), active: 1 });
        p.panes.insert("new".into(), ProjectPanes { tabs: Vec::new(), active: 2 });
        p.rename_project_keys("old", "new");
        assert_eq!(p.panes.get("new").map(|v| v.active), Some(2));
        assert!(!p.panes.contains_key("old"));
        p.last_project = Some("other".into());
        p.rename_project_keys("old", "new");
        assert_eq!(p.last_project.as_deref(), Some("other"));
    }
    /// FR-L44.6: the three format 1 cases, and the file is format 2 afterwards.
    #[test]
    fn fr_l44_6_format_1_prefs_are_migrated_once_on_read() {
        let v1 = |peer: Option<&str>| {
            let mut v = serde_json::to_value(Prefs { server_peer: peer.map(str::to_string), ..Prefs::default() }).unwrap();
            v["format"] = serde_json::json!(1);
            serde_json::to_vec(&v).unwrap()
        };
        // A saved address is kept, cache or not.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prefs.json");
        std::fs::write(&path, v1(Some("ab@127.0.0.1:1"))).unwrap();
        std::fs::write(dir.path().join(CACHE_FILE), b"{}").unwrap();
        let p = load(&path);
        assert_eq!((p.format, p.server_peer.as_deref(), p.server_local), (2, Some("ab@127.0.0.1:1"), false));
        // No address beside a client cache: that app used this computer's server.
        std::fs::write(&path, v1(None)).unwrap();
        let p = load(&path);
        assert_eq!((p.format, p.server_peer.as_deref(), p.server_local), (2, None, true));
        let on_disk: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(on_disk["format"], 2, "written back as format 2");
        assert_eq!(on_disk["server_local"], true);
        // The second read migrates nothing.
        assert_eq!(load(&path), p);
        // No address and no cache: no choice, so demo.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prefs.json");
        std::fs::write(&path, v1(None)).unwrap();
        let p = load(&path);
        assert_eq!((p.format, p.server_local), (2, false));
        assert!(!std::fs::read_to_string(&path).unwrap().contains("server_local"), "unset is left out");
    }

    /// FR-L44.1: the choice of this computer's server persists.
    #[test]
    fn fr_l44_1_the_local_server_choice_persists() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prefs.json");
        save(&path, &Prefs { server_local: true, ..Prefs::default() }).unwrap();
        assert!(load(&path).server_local);
        assert!(!Prefs::default().server_local, "no choice by default");
    }
}
