//! The runtime dir (SPEC FR-A11, #784 answer 4): state that agents and editor servers must use,
//! kept out of the data dir so the agent sandbox can deny the whole data dir.
//!
//! It is the data dir's sibling `<parent>/<name>-runtime` ([`runtime_dir`]; `~/.ember` gives `~/.ember-runtime`,
//! `EMBER_DATA_DIR=/srv/e` gives `/srv/e-runtime`). It holds:
//! - `agy/`: Antigravity session roots and the conversation index (agy itself reads them);
//! - `ose-data/`: the OSE data root, unless `EMBER_OSE_DATA_DIR` names another one.
//!
//! Every released build (v0.1.0 on) keeps these in the runtime dir; no data dir holds them, so
//! there is nothing to migrate.

use std::path::{Path, PathBuf};

/// The runtime dir for the server's `data_dir`: its sibling `<name>-runtime` (SPEC FR-A11).
pub fn runtime_dir(data_dir: &Path) -> PathBuf {
    let name = data_dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "ember".into());
    let parent = data_dir.parent().map(Path::to_path_buf).unwrap_or_default();
    parent.join(format!("{name}-runtime"))
}

/// The OSE data root from the environment values (kept pure so tests need no env):
/// `EMBER_OSE_DATA_DIR`, else `<runtime dir>/ose-data` of `EMBER_DATA_DIR`, else of
/// `<home>/.ember`. With none of them it is an error: a relative path is never used.
pub fn ose_data_root_from(ose_dir: Option<PathBuf>, data_dir: Option<PathBuf>, home: Option<PathBuf>) -> Result<PathBuf, String> {
    let non_empty = |p: Option<PathBuf>| p.filter(|p| !p.as_os_str().is_empty());
    if let Some(p) = non_empty(ose_dir) {
        return Ok(p);
    }
    let base = match non_empty(data_dir) {
        Some(d) => d,
        None => non_empty(home)
            .ok_or_else(|| "cannot resolve the OSE data dir: set EMBER_OSE_DATA_DIR or EMBER_DATA_DIR, or HOME".to_string())?
            .join(".ember"),
    };
    Ok(runtime_dir(&base).join("ose-data"))
}

/// The server's data folder over the variables `var` returns (an empty value counts as unset):
/// `EMBER_DATA_DIR`, else `<home>/.ember` where `<home>` is `HOME`, or `USERPROFILE` when `HOME`
/// is unset or empty (a Windows program started from the Start menu has no `HOME`). It is the
/// folder the app looks in for `server-token` and the owner door (FR-S11, FR-S12, #1042). With
/// neither set it is the relative `.ember`, as before.
pub fn data_dir_from_vars(var: impl Fn(&str) -> Option<std::ffi::OsString>) -> std::path::PathBuf {
    let path = |name: &str| var(name).filter(|v| !v.is_empty()).map(std::path::PathBuf::from);
    path("EMBER_DATA_DIR")
        .unwrap_or_else(|| path("HOME").or_else(|| path("USERPROFILE")).unwrap_or_default().join(".ember"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_a11_runtime_dir_is_the_data_dir_sibling() {
        assert_eq!(runtime_dir(Path::new("/h/.ember")), PathBuf::from("/h/.ember-runtime"));
        assert_eq!(runtime_dir(Path::new("/srv/e")), PathBuf::from("/srv/e-runtime"));
    }

    #[test]
    fn fr_w4_ose_data_root_prefers_the_override_then_the_data_dir() {
        assert_eq!(ose_data_root_from(Some("/o".into()), Some("/d".into()), None), Ok(PathBuf::from("/o")));
        assert_eq!(ose_data_root_from(None, Some("/d".into()), None), Ok(PathBuf::from("/d-runtime/ose-data")));
        assert_eq!(ose_data_root_from(None, None, Some("/h".into())), Ok(PathBuf::from("/h/.ember-runtime/ose-data")));
        assert!(ose_data_root_from(None, None, None).is_err());
    }

    #[test]
    fn fr_s12_data_dir_uses_userprofile_without_home() {
        use std::ffi::OsString;
        let vars = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| OsString::from(*v))
        };
        assert_eq!(data_dir_from_vars(vars(&[("EMBER_DATA_DIR", "/d"), ("HOME", "/h")])), PathBuf::from("/d"));
        assert_eq!(data_dir_from_vars(vars(&[("HOME", "/h"), ("USERPROFILE", "/u")])), PathBuf::from("/h/.ember"));
        assert_eq!(data_dir_from_vars(vars(&[("HOME", ""), ("USERPROFILE", "/u")])), PathBuf::from("/u/.ember"));
        assert_eq!(data_dir_from_vars(vars(&[("EMBER_DATA_DIR", ""), ("USERPROFILE", "/u")])), PathBuf::from("/u/.ember"));
        assert_eq!(data_dir_from_vars(vars(&[])), PathBuf::from(".ember"));
    }
}
