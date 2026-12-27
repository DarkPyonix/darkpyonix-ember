//! Why the app cannot get this device's key at start, in the words the window shows (SPEC
//! `FR-S13`, #1496). The window is `crate::app::ui::cr::key_problem`.

use std::path::PathBuf;

use ember_network::keystore::{KeyUnavailable, Mode, Unavailable};
use serde::{Deserialize, Serialize};

pub const TITLE: &str = "기기 키를 읽지 못했습니다";
/// What the key is for, so the reason below makes sense.
pub const LEAD: &str = "Ember는 이 기기만의 키로 서버에 연결합니다. 키를 읽을 때까지 시작하지 않습니다.";
pub const RETRY: &str = "다시 시도";
pub const QUIT: &str = "끝내기";
/// In place of the buttons where the OS starts apps (Android and iOS).
pub const REOPEN: &str = "앱을 완전히 닫은 뒤 다시 여세요.";

/// What stands between the app and its key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Cause {
    /// The keystore is locked, refused access or does not answer.
    Refused,
    /// `EMBER_KEYSTORE=file` turns off the keystore that holds the key.
    TurnedOff,
    /// The keystore answers and no longer has the key.
    Gone,
    /// Anything else: the data folder, a damaged key, a bad setting. The detail names it.
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyProblem {
    pub cause: Cause,
    /// The error as the driver words it, for a report.
    pub detail: String,
    /// The file to delete to give the key up and start as a new device.
    pub marker: Option<PathBuf>,
}

impl KeyProblem {
    /// The key could not be loaded. `unavailable` is the driver's own reason, when the keystore
    /// holds the key; `mode` is this run's `EMBER_KEYSTORE`.
    pub fn loading(detail: String, unavailable: Option<&KeyUnavailable>, mode: Option<Mode>) -> Self {
        let cause = match unavailable.map(|u| &u.why) {
            Some(Unavailable::NotInUse) if mode == Some(Mode::File) => Cause::TurnedOff,
            Some(Unavailable::NotInUse | Unavailable::NoAnswer(_)) => Cause::Refused,
            Some(Unavailable::Gone) => Cause::Gone,
            None => Cause::Other,
        };
        Self { cause, detail, marker: unavailable.map(|u| u.marker.clone()) }
    }

    /// The keystore could not be set up: `EMBER_KEYSTORE=os` and none answers, or a value it
    /// does not take (`mode` is `None`).
    pub fn installing(detail: String, mode: Option<Mode>) -> Self {
        let cause = if mode == Some(Mode::Os) { Cause::Refused } else { Cause::Other };
        Self { cause, detail, marker: None }
    }

    pub fn reason(&self) -> &'static str {
        match self.cause {
            Cause::Refused => "키 저장소가 잠겨 있거나 Ember의 접근이 거부되었습니다.",
            Cause::TurnedOff => "이 기기의 키는 키 저장소에 있는데, EMBER_KEYSTORE=file 설정 때문에 키 저장소를 쓰지 못합니다.",
            Cause::Gone => "키 저장소에 있던 이 기기의 키가 없어졌습니다.",
            Cause::Other => "키를 읽거나 만드는 중에 오류가 났습니다.",
        }
    }

    pub fn advice(&self) -> &'static str {
        match self.cause {
            Cause::Refused => {
                "키 저장소의 잠금을 풀고 다시 시도하세요. macOS가 키체인 접근을 물으면 '항상 허용'을 누르세요. \
                 업데이트한 뒤에는 다시 물을 수 있습니다."
            }
            Cause::TurnedOff => "EMBER_KEYSTORE 설정을 지우고 Ember를 다시 여세요.",
            Cause::Gone => "키 저장소를 백업에서 되돌릴 수 있으면 되돌린 뒤 다시 시도하세요.",
            Cause::Other => "아래 내용을 확인하고 다시 시도하세요.",
        }
    }

    /// How to start over, when there is a key to give up.
    pub fn start_over(&self) -> Option<String> {
        let marker = self.marker.as_ref()?;
        Some(format!(
            "키를 되찾을 수 없으면 다음 파일을 지우고 다시 시도하세요. 새 기기로 시작하므로 서버에서 이 기기를 다시 허용해야 합니다: {}",
            marker.display()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::device_link::{load_key_with, key_path};
    use ember_network::keystore::{migrated_marker, MemoryKeyStore};

    fn data_with_a_stored_key() -> (tempfile::TempDir, MemoryKeyStore) {
        let scratch = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let dir = tempfile::tempdir_in(scratch).unwrap();
        let store = MemoryKeyStore::default();
        load_key_with(Some(&store), dir.path()).unwrap();
        (dir, store)
    }

    /// FR-S13: a locked store, a store turned off and a store that lost the key are three
    /// different things to do, and each names the file that starts over.
    #[test]
    fn fr_s13_each_cause_has_its_own_reason_and_advice() {
        let (dir, mut store) = data_with_a_stored_key();
        let marker = migrated_marker(&key_path(dir.path()));
        store.unavailable = true;
        let refused = load_key_with(Some(&store), dir.path()).unwrap_err();
        assert_eq!(refused.cause, Cause::Refused);
        assert!(refused.detail.contains("memory store unavailable"), "{}", refused.detail);

        store.unavailable = false;
        store.entries.lock().unwrap().clear();
        let gone = load_key_with(Some(&store), dir.path()).unwrap_err();
        assert_eq!(gone.cause, Cause::Gone);
        for problem in [&refused, &gone] {
            assert_eq!(problem.marker.as_ref(), Some(&marker));
            assert!(problem.start_over().unwrap().contains(&marker.display().to_string()));
        }

        // The store was locked when the app asked at start, so none was installed.
        let unavailable = KeyUnavailable { path: key_path(dir.path()), marker, why: Unavailable::NotInUse };
        let at = |mode| KeyProblem::loading(String::new(), Some(&unavailable), Some(mode)).cause;
        assert_eq!((at(Mode::Auto), at(Mode::File)), (Cause::Refused, Cause::TurnedOff));

        let all = [Cause::Refused, Cause::TurnedOff, Cause::Gone, Cause::Other]
            .map(|cause| KeyProblem { cause, detail: String::new(), marker: None });
        for (i, a) in all.iter().enumerate() {
            assert!(a.reason().ends_with("다."));
            assert!(a.advice().ends_with("다.") || a.advice().ends_with("요."));
            for b in &all[i + 1..] {
                assert!(a.reason() != b.reason() && a.advice() != b.advice());
            }
        }
    }

    /// FR-S13: a failure that is not the keystore's keeps its own text and offers no file to
    /// delete, because no stored key is at stake.
    #[test]
    fn fr_s13_other_failures_show_their_text_and_no_file_to_delete() {
        let (dir, store) = data_with_a_stored_key();
        for key in store.entries.lock().unwrap().values_mut() {
            key.truncate(5);
        }
        let damaged = load_key_with(Some(&store), dir.path()).unwrap_err();
        assert_eq!((damaged.cause, damaged.start_over()), (Cause::Other, None));
        assert!(damaged.detail.contains("32 bytes"), "{}", damaged.detail);

        let setting = KeyProblem::installing("EMBER_KEYSTORE must be file, os or auto".into(), None);
        assert_eq!((setting.cause, setting.start_over()), (Cause::Other, None));
        assert_eq!(KeyProblem::installing(String::new(), Some(Mode::Os)).cause, Cause::Refused);
    }
}
