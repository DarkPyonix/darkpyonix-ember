use std::path::Path;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use ember_network::editor_config::extension_spec;

use super::{input, out, output, policy_refusal, wire, Inputs, Node, Outputs, RefusalCode};
use crate::editor_manager::{
    connect_endpoint, ManagerError, RelayLookupError, CONNECT_TIMEOUT, OSE_RELEASE, OSE_RUNTIME,
};
use crate::editor_settings::OseInstall;

/// The refusal text when the manager has no `runtime` (its 409). For OSE it is the manager's
/// own text, the state of the node's first-start install, and the step that installs the pinned
/// release, which is also the retry (SPEC FR-W4 acceptance step 6, `INTENT.md` D65, #83); another
/// runtime is installed through the editor settings (FR-W7a), so its text stays as is.
fn not_installed(runtime: &str, error: String, install: OseInstall) -> String {
    if runtime != OSE_RUNTIME {
        return error;
    }
    let step = format!("`darkpyonix editor install --runtime {OSE_RUNTIME} --release {OSE_RELEASE}`");
    match install {
        OseInstall::Installing => format!(
            "OSE is being installed on this computer ({step} runs since the node started); \
             open the editor again when it finishes"
        ),
        OseInstall::Failed(reason) => format!(
            "OSE is not installed on this computer ({error}); the install at start failed: {reason}; \
             install it with {step}"
        ),
        OseInstall::Idle | OseInstall::Installed => {
            format!("OSE is not installed on this computer ({error}); install it with {step}")
        }
    }
}

/// The refusal for a manager error on `runtime`.
fn manager_error(node: &Node, runtime: &str, error: ManagerError) -> wire::Output {
    let (code, message) = match error {
        ManagerError::NotInstalled(message) => (RefusalCode::ManagerNotInstalled, message),
        ManagerError::Refused { status: 409, error } => (
            RefusalCode::OseNotInstalled,
            not_installed(runtime, error, node.editor_settings().ose_install()),
        ),
        ManagerError::Refused { status, error } => (
            RefusalCode::ManagerError,
            format!("the manager answered {status}: {error}"),
        ),
        ManagerError::VsixMissing(error) | ManagerError::EditorServerMissing(error) => {
            (RefusalCode::ManagerError, error)
        }
        ManagerError::Unreachable(message) => (RefusalCode::ManagerUnreachable, message),
    };
    wire::refused(code, message)
}

pub(super) async fn launch(node: &Node, request: wire::OseLaunch) -> wire::Output {
    let Ok(target) = wire::OseTarget::try_from(request.target) else {
        return wire::refused(RefusalCode::BadRequest, "unknown OSE target");
    };
    let folder = match node.policy().resolve_existing(Path::new(&request.folder)) {
        Ok(folder) => folder,
        Err(error) => return policy_refusal(&error),
    };
    if !folder.is_dir() {
        return wire::refused(
            RefusalCode::BadRequest,
            format!("not a directory: {}", request.folder),
        );
    }
    // The Ember target uses the OSE runtime; the VS Code target the runtime of this node's
    // editor server (FR-W7a: `vsc` for `vscode`), OSE when no settings were sent. The first
    // browser request chooses the folder.
    let runtime = match target {
        wire::OseTarget::Ember => OSE_RUNTIME,
        wire::OseTarget::Vscode => node.editor_settings().runtime().unwrap_or(OSE_RUNTIME),
    };
    match node.editor().launch(runtime).await {
        Ok(launched) => {
            // Settings that waited for this editor server are applied now that it runs
            // (FR-W6 (4)); the launch answer does not wait for them.
            let _ = crate::editor_settings::spawn_apply_pending(node, runtime);
            out(output::Kind::OseLaunched(wire::OseLaunched {
                launch_id: launched.launch_id,
                path: launched.launch.path,
                ticket: launched.launch.ticket,
                ose_commit: launched.launch.commit,
            }))
        }
        Err(error) => manager_error(node, runtime, error),
    }
}

pub(super) async fn install(node: &Node, request: wire::OseExtensionInstall) -> wire::Output {
    if let Err(error) = extension_spec(&request.id, request.version.as_deref()) {
        return wire::refused(RefusalCode::BadRequest, error);
    }
    let body = match request.version {
        Some(version) => serde_json::json!({ "id": request.id, "version": version }),
        None => serde_json::json!({ "id": request.id }),
    };
    extension_answer(
        node,
        node.editor()
            .install_extension(OSE_RUNTIME, body.to_string().into_bytes())
            .await,
    )
}

pub(super) async fn remove(node: &Node, id: &str) -> wire::Output {
    if let Err(error) = extension_spec(id, None) {
        return wire::refused(RefusalCode::BadRequest, error);
    }
    extension_answer(node, node.editor().uninstall_extension(OSE_RUNTIME, id).await)
}

fn extension_answer(node: &Node, answer: Result<(u16, Vec<u8>), ManagerError>) -> wire::Output {
    match answer {
        Ok((status, body)) => out(output::Kind::OseExtension(wire::OseExtensionResult {
            status: u32::from(status),
            body,
        })),
        Err(error) => manager_error(node, OSE_RUNTIME, error),
    }
}

fn relay_event(kind: wire::ose_relay_event::Kind) -> wire::Output {
    out(output::Kind::OseRelay(wire::OseRelayEvent {
        kind: Some(kind),
    }))
}

pub(super) async fn relay(
    node: &Node,
    launch_id: &str,
    inputs: &mut Inputs,
    output: &mut Outputs,
) {
    use wire::{ose_relay_event, ose_relay_input};

    let target = match node.editor().open_relay(launch_id) {
        Ok(target) => target,
        Err(error) => {
            let refusal = match error {
                RelayLookupError::NotFound => wire::refused(
                    RefusalCode::NotFound,
                    format!("unknown OSE launch: {launch_id}"),
                ),
                RelayLookupError::TooManyRelays => {
                    wire::refused(RefusalCode::Conflict, "too many active IDE relays")
                }
            };
            let _ = output.send(&refusal).await;
            return;
        }
    };
    if output
        .send(&out(output::Kind::OseRelayReady(wire::Empty {})))
        .await
        .is_err()
    {
        return;
    }
    let stream =
        match tokio::time::timeout(CONNECT_TIMEOUT, connect_endpoint(&target.endpoint)).await {
            Ok(Ok(stream)) => stream,
            _ => {
                let _ = output
                    .send(&relay_event(ose_relay_event::Kind::ManagerUnavailable(
                        wire::Empty {},
                    )))
                    .await;
                return;
            }
        };
    let (mut reader, mut writer) = tokio::io::split(stream);
    let (activity, mut last_activity) = tokio::sync::watch::channel(tokio::time::Instant::now());
    let upstream = async {
        while let Some(Ok(frame)) = inputs.recv().await {
            let Some(input::Kind::OseRelay(frame)) = frame.kind else {
                break;
            };
            activity.send_replace(tokio::time::Instant::now());
            match frame.kind {
                Some(ose_relay_input::Kind::Data(data)) if data.len() <= wire::MAX_CHUNK => {
                    if writer.write_all(&data).await.is_err() {
                        break;
                    }
                }
                Some(ose_relay_input::Kind::Keepalive(_)) => {}
                _ => break,
            }
        }
    };
    let downstream = async {
        let mut bytes = vec![0u8; wire::MAX_CHUNK];
        while let Ok(n) = reader.read(&mut bytes).await {
            if n == 0 {
                break;
            }
            activity.send_replace(tokio::time::Instant::now());
            if output
                .send(&relay_event(ose_relay_event::Kind::Data(
                    bytes[..n].to_vec(),
                )))
                .await
                .is_err()
            {
                break;
            }
        }
    };
    let idle = async {
        loop {
            let deadline = *last_activity.borrow_and_update() + target.idle_timeout;
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => break,
                changed = last_activity.changed() => {
                    if changed.is_err() {
                        break;
                    }
                }
            }
        }
    };
    tokio::select! {
        _ = upstream => {}
        _ = downstream => {}
        _ = idle => {}
    }
}
