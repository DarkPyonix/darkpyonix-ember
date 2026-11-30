use crate::editor_config::{
    ApplyFields, ApplyReport, EditorExtension, EditorServer, EditorSettingsState, FieldReport,
    NodeEditorSettings,
};

use super::{
    EditorApplyField, EditorApplyResult, EditorPresetExtension, EditorRuntime,
    EditorSettingsRecord, EditorSettingsSnapshot,
};

pub(crate) fn encode_settings(
    settings: &NodeEditorSettings,
) -> Result<EditorSettingsRecord, String> {
    let runtime = match settings.editor_server {
        EditorServer::CodeOse => EditorRuntime::CodeOse,
        EditorServer::Vscode => EditorRuntime::Vscode,
        EditorServer::ManualScript => EditorRuntime::ManualScript,
    };
    Ok(EditorSettingsRecord {
        runtime: runtime as i32,
        script: settings.script.clone(),
        vscode_license_accepted: settings.vscode_license_accepted,
        extensions: settings
            .extensions
            .iter()
            .map(|extension| EditorPresetExtension {
                id: extension.id.clone(),
                version: extension.version.clone(),
            })
            .collect(),
        theme: settings.theme.clone(),
        settings_json: serde_json::to_vec(&settings.settings).map_err(|error| error.to_string())?,
    })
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
            })
            .collect(),
        theme: record.theme,
        settings: if record.settings_json.is_empty() {
            Default::default()
        } else {
            serde_json::from_slice(&record.settings_json).map_err(|error| error.to_string())?
        },
    })
}

fn encode_field(field: &FieldReport) -> EditorApplyField {
    EditorApplyField {
        applied: field.applied,
        reason: field.reason.clone(),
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
