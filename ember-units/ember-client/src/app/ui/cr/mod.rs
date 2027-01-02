//! The base UI on compose-rust (#220, INTENT D9). Each module mirrors the Dioxus module of the
//! same name in `ui/` and replaces it when its last screen has moved (phase 8 deletes the
//! originals). Nothing in here imports `dioxus_compose`.

pub mod theme;
pub mod components;
pub mod a11y;
pub mod compat;
pub mod a2ui_view;
// A review window: compiled in review-capture builds only (FR-L37).
#[cfg(any(test, feature = "review-capture"))]
pub mod gallery;
/// The `#[Preview]` entries. Unit tests only: the preview tool builds the crate's library tests.
#[cfg(test)]
pub mod previews;
pub mod drawn_picture;
#[cfg(test)]
pub mod picture_count;
#[cfg(test)]
pub mod live_bytes;
#[cfg(test)]
pub mod bounded;
pub mod shell;
pub mod launcher;
pub mod notice;
pub mod search;
pub mod new_session;
pub mod knowledge;
pub mod a2ui_edit;
pub mod ko;
pub mod characters;
pub mod characters_screen;
pub mod add_computer;
pub mod monitor;
pub mod channel_owner;
pub mod new_channel;
pub mod channels;
pub mod home;
pub mod project;
pub mod files;
pub mod conversation;
pub mod transcript_list;
pub mod session;
pub mod routines;
pub mod agents;
pub mod tools;
pub mod vcs;
pub mod settings;
pub mod apps;
pub mod device_scope;
pub mod editor_settings;
pub mod vscode_import;
pub mod account;
pub mod manager_forward;
pub mod owner_preferences;
pub mod hub_pairing;
pub mod this_device;
pub mod key_problem;
pub mod port_taken;
pub mod self_update;
pub mod owner_claim;
pub mod proxy_down;
