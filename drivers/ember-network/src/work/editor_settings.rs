use prost::Message;

use crate::editor_config::{
    ApplyFields, ApplyReport, BundledVsix, EditorExtension, EditorServer, EditorSettingsState,
    FieldReport, NodeEditorSettings,
};

use super::{
    EditorApplyField, EditorApplyResult, EditorPresetExtension, EditorRuntime,
    EditorSettingsRecord, EditorSettingsSnapshot, EditorVsix, MAX_FRAME,
};

/// The record for `settings`, the VSIX bytes as they are (SPEC FR-W6). A record whose encoding is
/// over [`MAX_FRAME`] is refused here, with its size, rather than when the frame is written.
pub(crate) fn encode_settings(
    settings: &NodeEditorSettings,
) -> Result<EditorSettingsRecord, String> {
    let runtime = match settings.editor_server {
        EditorServer::CodeOse => EditorRuntime::CodeOse,
        EditorServer::Vscode => EditorRuntime::Vscode,
        EditorServer::ManualScript => EditorRuntime::ManualScript,
    };
    let record = EditorSettingsRecord {
        runtime: runtime as i32,
        script: settings.script.clone(),
        vscode_license_accepted: settings.vscode_license_accepted,
        extensions: settings
            .extensions
            .iter()
            .map(|extension| EditorPresetExtension {
                id: extension.id.clone(),
                version: extension.version.clone(),
                vsix: extension.vsix.clone(),
            })
            .collect(),
        theme: settings.theme.clone(),
        settings_json: serde_json::to_vec(&settings.settings).map_err(|error| error.to_string())?,
        vsix: settings
            .vsix
            .iter()
            .map(|vsix| EditorVsix {
                id: vsix.id.clone(),
                sha256: vsix.sha256.clone(),
                data: vsix.data.clone(),
            })
            .collect(),
    };
    let length = record.encoded_len();
    if length > MAX_FRAME {
        return Err(format!(
            "the editor settings encode to {length} bytes, over the {MAX_FRAME} byte frame limit"
        ));
    }
    Ok(record)
}

pub fn decode_settings(record: EditorSettingsRecord) -> Result<NodeEditorSettings, String> {
    let editor_server = match EditorRuntime::try_from(record.runtime) {
        Ok(EditorRuntime::CodeOse) => EditorServer::CodeOse,
        Ok(EditorRuntime::Vscode) => EditorServer::Vscode,
        Ok(EditorRuntime::ManualScript) => EditorServer::ManualScript,
        _ => return Err("unknown editor runtime".into()),
    };
    Ok(NodeEditorSettings {
        editor_server,
        script: record.script,
        vscode_license_accepted: record.vscode_license_accepted,
        extensions: record
            .extensions
            .into_iter()
            .map(|extension| EditorExtension {
                id: extension.id,
                version: extension.version,
                vsix: extension.vsix,
            })
            .collect(),
        theme: record.theme,
        settings: if record.settings_json.is_empty() {
            Default::default()
        } else {
            serde_json::from_slice(&record.settings_json).map_err(|error| error.to_string())?
        },
        vsix: record
            .vsix
            .into_iter()
            .map(|vsix| BundledVsix {
                id: vsix.id,
                sha256: vsix.sha256,
                data: vsix.data,
            })
            .collect(),
    })
}

fn encode_field(field: &FieldReport) -> EditorApplyField {
    EditorApplyField {
        applied: field.applied,
        reason: field.reason.clone(),
        pending: field.pending,
    }
}

pub fn encode_report(report: &ApplyReport) -> EditorApplyResult {
    EditorApplyResult {
        applied_at: report.applied_at,
        editor_server: Some(encode_field(&report.fields.editor_server)),
        extensions: Some(encode_field(&report.fields.extensions)),
        theme: Some(encode_field(&report.fields.theme)),
        settings: Some(encode_field(&report.fields.settings)),
    }
}

fn decode_field(field: Option<EditorApplyField>) -> Result<FieldReport, String> {
    let field = field.ok_or("incomplete editor apply report")?;
    Ok(FieldReport {
        applied: field.applied,
        reason: field.reason,
        pending: field.pending,
    })
}

pub(crate) fn decode_report(report: EditorApplyResult) -> Result<ApplyReport, String> {
    Ok(ApplyReport {
        applied_at: report.applied_at,
        fields: ApplyFields {
            editor_server: decode_field(report.editor_server)?,
            extensions: decode_field(report.extensions)?,
            theme: decode_field(report.theme)?,
            settings: decode_field(report.settings)?,
        },
    })
}

pub fn encode_state(state: &EditorSettingsState) -> Result<EditorSettingsSnapshot, String> {
    Ok(EditorSettingsSnapshot {
        settings: state.settings.as_ref().map(encode_settings).transpose()?,
        applied: state.applied.as_ref().map(encode_report),
    })
}

pub(crate) fn decode_state(state: EditorSettingsSnapshot) -> Result<EditorSettingsState, String> {
    Ok(EditorSettingsState {
        settings: state.settings.map(decode_settings).transpose()?,
        applied: state.applied.map(decode_report).transpose()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor_config::THEME_EXTENSION;

    fn settings_with_vsix(data: Vec<u8>) -> NodeEditorSettings {
        let vsix = BundledVsix::from_bytes(THEME_EXTENSION, data);
        NodeEditorSettings {
            editor_server: EditorServer::Vscode,
            vscode_license_accepted: true,
            extensions: vec![
                EditorExtension {
                    id: THEME_EXTENSION.into(),
                    version: Some("0.0.2".into()),
                    vsix: Some(vsix.sha256.clone()),
                },
                EditorExtension { id: "a.b".into(), version: None, vsix: None },
            ],
            theme: Some("DarkPyonix Dark".into()),
            vsix: vec![vsix],
            ..Default::default()
        }
    }

    #[test]
    fn fr_w6_a_record_with_vsix_round_trips() {
        let settings = settings_with_vsix((0..=255u8).cycle().take(4096).collect());
        let record = encode_settings(&settings).unwrap();
        assert_eq!(record.vsix.len(), 1);
        // Raw bytes on the wire, no base64.
        assert_eq!(record.vsix[0].data, settings.vsix[0].data);
        assert_eq!(record.extensions[0].vsix.as_deref(), Some(settings.vsix[0].sha256.as_str()));

        let bytes = record.encode_to_vec();
        let back = decode_settings(EditorSettingsRecord::decode(bytes.as_slice()).unwrap()).unwrap();
        assert_eq!(back, settings);
        assert!(back.validate().is_ok());
    }

    #[test]
    fn fr_w6_pending_round_trips() {
        let report = ApplyReport {
            applied_at: 7,
            fields: ApplyFields {
                editor_server: FieldReport::pending("applied when VS Code next starts"),
                extensions: FieldReport::pending("applied when VS Code next starts"),
                theme: FieldReport::ok(),
                settings: FieldReport::failed("x"),
            },
        };
        let bytes = encode_report(&report).encode_to_vec();
        let back = decode_report(EditorApplyResult::decode(bytes.as_slice()).unwrap()).unwrap();
        assert_eq!(back, report);
        assert!(back.fields.extensions.pending && !back.fields.extensions.applied);

        let state = EditorSettingsState { settings: Some(settings_with_vsix(b"v".to_vec())), applied: Some(report) };
        let bytes = encode_state(&state).unwrap().encode_to_vec();
        let back = decode_state(EditorSettingsSnapshot::decode(bytes.as_slice()).unwrap()).unwrap();
        assert_eq!(back, state);
    }

    #[test]
    fn fr_w6_a_record_over_the_frame_limit_is_refused() {
        let settings = settings_with_vsix(vec![0u8; MAX_FRAME]);
        let error = encode_settings(&settings).unwrap_err();
        assert!(error.contains("frame limit"), "{error}");
        let state = EditorSettingsState { settings: Some(settings), applied: None };
        assert!(encode_state(&state).is_err());

        assert!(encode_settings(&settings_with_vsix(vec![0u8; MAX_FRAME / 2])).is_ok());
    }
}
