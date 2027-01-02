//! `editor.formatOnSave` (FR-L31.17): a save that runs the document's formatter first, as Code-OSS's
//! `FormatOnSaveParticipant` does. The formatter is asked, its edits go to the widget, and the file is
//! written once the widget has sent them back. Whatever goes wrong on the way, the text is written as
//! it is: a formatter never keeps a file from being saved.

use std::time::{Duration, Instant};

use serde_json::Value;

use super::language::PendingLang;
use super::{SessionCore, SessionUpdate, Token};
use crate::editor::language::edits::{apply_text_edits, parse_text_edits};
use crate::editor::settings::EditorSettings;

/// How long a save waits for the formatter. Code-OSS offers to skip it after 3 to 5 seconds
/// (`textFileSaveParticipant.ts`); Ember skips it then.
pub const FORMAT_ON_SAVE_LIMIT: Duration = Duration::from_secs(5);

/// How long a save waits for the widget to send the formatter's edits back. A widget that is gone (the
/// tab was changed meanwhile) never does.
const EDITS_LIMIT: Duration = Duration::from_secs(1);

/// A save on its way through the formatter.
#[derive(Debug)]
pub(super) struct FormatSave {
    step: Step,
    deadline: Instant,
}

#[derive(Debug)]
enum Step {
    /// The formatter was asked about the text of (`generation`, `version`).
    Asked { token: Token, generation: u64, version: u32 },
    /// The widget has the edits `requests`, and the document is formatted when its text is `expected`.
    Editing { requests: Vec<u32>, expected: String },
}

impl FormatSave {
    pub(super) fn deadline(&self) -> Instant {
        self.deadline
    }
}

impl SessionCore {
    /// Ask the formatter of document `key`. `false` when the setting is off for its language or no
    /// extension formats it, and the save goes on at once.
    pub(super) fn start_format_save(&mut self, key: &str) -> bool {
        let Some(doc) = self.docs.get(key) else { return false };
        let on = self.settings.as_ref().is_some_and(|s| EditorSettings::resolve(s, Some(&doc.language_id)).format_on_save);
        if !on {
            return false;
        }
        let (uri, generation, version) = (doc.uri.clone(), doc.generation(), doc.widget_version());
        let Some(call) = self.lang_ctx(&uri, None).and_then(|ctx| self.lang_format_call(&ctx, None)) else { return false };
        let token = self.lang_call(call, PendingLang::FormatSave { doc: key.to_owned() });
        let deadline = self.now + FORMAT_ON_SAVE_LIMIT;
        self.format_saves.insert(key.to_owned(), FormatSave { step: Step::Asked { token, generation, version }, deadline });
        true
    }

    pub(super) fn format_save_reply(&mut self, token: Token, key: &str, result: Result<Value, String>) {
        let Some(FormatSave { step: Step::Asked { token: asked, generation, version }, .. }) = self.format_saves.get(key) else { return };
        let (generation, version) = (*generation, *version);
        if *asked != token {
            return;
        }
        self.format_saves.remove(key);
        let edits = match result {
            Ok(v) => parse_text_edits(&v),
            Err(error) => {
                tracing::warn!("ember-editor: formatting {key} before its save failed: {error}");
                Vec::new()
            }
        };
        let Some(doc) = self.docs.get(key) else { return };
        // Typed in meanwhile: the edits are of a text that is no more (Code-OSS drops them too).
        if edits.is_empty() || (doc.generation(), doc.widget_version()) != (generation, version) {
            return self.start_save(key);
        }
        let (uri, text) = (doc.uri.clone(), doc.widget_text());
        let expected = match apply_text_edits(&text, &edits) {
            Ok(formatted) => formatted.replace("\r\n", "\n"),
            Err(error) => {
                tracing::warn!("ember-editor: the formatter's edits of {key} do not fit: {error}");
                return self.start_save(key);
            }
        };
        if expected == text {
            return self.start_save(key);
        }
        if self.active.as_deref().is_some_and(|a| a != key) {
            // No widget shows it, so the session's buffer takes the edits.
            self.restore_doc(key, &expected, None);
            return self.write_formatted(key);
        }
        let requests = self.lang_edit_widget(&uri, version, &edits);
        let deadline = self.now + EDITS_LIMIT;
        self.format_saves.insert(key.to_owned(), FormatSave { step: Step::Editing { requests, expected }, deadline });
    }

    /// The text of `key` changed: when that was the last of the formatter's edits, the save goes on.
    pub(super) fn format_save_text_changed(&mut self, key: &str) {
        let Some(FormatSave { step: Step::Editing { expected, .. }, .. }) = self.format_saves.get(key) else { return };
        if self.docs.get(key).is_some_and(|d| d.widget_text() == *expected) {
            self.format_saves.remove(key);
            self.write_formatted(key);
        }
    }

    /// The widget refused an edit, so the text will not become what the formatter wanted.
    pub(super) fn format_save_edit_rejected(&mut self, key: &str, request_id: u32) {
        let Some(FormatSave { step: Step::Editing { requests, .. }, .. }) = self.format_saves.get(key) else { return };
        if requests.contains(&request_id) {
            self.format_saves.remove(key);
            self.write_formatted(key);
        }
    }

    /// The saves whose wait ran out go on with the text as it is.
    pub(super) fn run_format_save_deadlines(&mut self) {
        let now = self.now;
        let due: Vec<String> = self.format_saves.iter().filter(|(_, s)| s.deadline <= now).map(|(k, _)| k.clone()).collect();
        for key in due {
            tracing::warn!("ember-editor: {key} is saved without waiting longer for its formatter");
            self.end_format_save(&key);
            self.write_formatted(&key);
        }
    }

    /// Forget the save of `key` that waits for its formatter.
    pub(super) fn end_format_save(&mut self, key: &str) {
        if let Some(FormatSave { step: Step::Asked { token, .. }, .. }) = self.format_saves.remove(key) {
            self.cancel(vec![token]);
        }
    }

    /// Write `key` after the formatter's edits, and tell the window which version is being written.
    fn write_formatted(&mut self, key: &str) {
        let Some(doc) = self.docs.get(key) else { return };
        let (uri, version) = (doc.uri.clone(), doc.widget_version());
        self.ui(SessionUpdate::FormattedForSave { uri, version });
        self.start_save(key);
    }
}
