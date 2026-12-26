use std::path::Path;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use ember_network::editor_config::{extension_spec, BundledVsix};

use super::{input, out, output, policy_refusal, wire, Inputs, Node, Outputs, RefusalCode};
use crate::editor_manager::{
    connect_endpoint, valid_sha256, ManagerError, RelayLookupError, CONNECT_TIMEOUT, OSE_RELEASE, OSE_RUNTIME,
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
    let mut body = serde_json::json!({ "id": request.id });
    if let Some(version) = request.version {
        body["version"] = version.into();
    }
    if let Some(sha256) = request.vsix {
        if !valid_sha256(&sha256) {
            return wire::refused(RefusalCode::BadRequest, format!("invalid VSIX hash: {sha256:?}"));
        }
        body["vsix"] = sha256.into();
    }
    extension_answer(
        node,
        node.editor()
            .install_extension(OSE_RUNTIME, body.to_string().into_bytes())
            .await,
    )
}

/// The version of the OSE the manager has, if it answers and has one (`FR-L31.14a` (4)).
pub(super) async fn version(node: &Node) -> Option<String> {
    let status = node.editor().source().client().ok()?.status().await.ok()?;
    let ose = status.runtimes.into_iter().find(|r| r.runtime == OSE_RUNTIME)?;
    (!ose.version.is_empty()).then_some(ose.version)
}

/// Stores a VSIX the server sent, after checking it against its hash: in the manager
/// (`FR-L31.14a` (4)), or, marked `keep`, in the state folder for the editor settings that will
/// name it (`FR-W6` (3)).
pub(super) async fn put_vsix(node: &Node, put: wire::OseVsixPut, data: Vec<u8>) -> wire::Output {
    let vsix = BundledVsix { id: "the server's file".into(), sha256: put.sha256, data };
    let vsix = match tokio::task::spawn_blocking(move || vsix.verify().map(|()| vsix)).await {
        Ok(Ok(vsix)) => vsix,
        Ok(Err(error)) => return wire::refused(RefusalCode::BadRequest, error),
        Err(error) => return wire::refused(RefusalCode::Internal, error.to_string()),
    };
    if put.keep {
        let node = node.clone();
        return match tokio::task::spawn_blocking(move || node.editor_settings().keep(&vsix)).await {
            Ok(Ok(())) => out(output::Kind::Done(wire::Done {})),
            Ok(Err(error)) => wire::refused(RefusalCode::Internal, error),
            Err(error) => wire::refused(RefusalCode::Internal, error.to_string()),
        };
    }
    let client = match node.editor().source().client() {
        Ok(client) => client,
        Err(error) => return manager_error(node, OSE_RUNTIME, error),
    };
    match client.put_vsix(&vsix.sha256, vsix.data).await {
        Ok(()) => out(output::Kind::Done(wire::Done {})),
        Err(error) => manager_error(node, OSE_RUNTIME, error),
    }
}

/// Which files of the next editor settings this node lacks (`FR-W6` (3)).
pub(super) async fn missing_vsix(node: &Node, asked: wire::EditorVsixMissing) -> wire::Output {
    let node = node.clone();
    match tokio::task::spawn_blocking(move || node.editor_settings().missing(asked.sha256s)).await {
        Ok(sha256s) => out(output::Kind::EditorVsixMissing(wire::EditorVsixMissing { sha256s })),
        Err(error) => wire::refused(RefusalCode::Internal, error.to_string()),
    }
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

/// A byte tunnel to this computer's DarkPyonix manager (`FR-X12`, D66). The node adds no bytes:
/// the caller authenticates to the manager with the manager's own token.
pub(super) async fn tunnel(node: &Node, inputs: &mut Inputs, output: &mut Outputs) {
    let endpoint = match node.editor().source().resolve() {
        Ok(endpoint) => endpoint,
        Err(error) => {
            let _ = output.send(&manager_error(node, OSE_RUNTIME, error)).await;
            return;
        }
    };
    let stream = match tokio::time::timeout(CONNECT_TIMEOUT, connect_endpoint(&endpoint)).await {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) => {
            let message = format!("the manager does not accept connections: {error}");
            let _ = output.send(&wire::refused(RefusalCode::ManagerUnreachable, message)).await;
            return;
        }
        Err(_) => {
            let message = "the manager did not accept the connection in time";
            let _ = output.send(&wire::refused(RefusalCode::ManagerUnreachable, message)).await;
            return;
        }
    };
    if output.send(&out(output::Kind::PipeReady(wire::PipeReady {}))).await.is_err() {
        return;
    }
    let (mut read, mut write) = tokio::io::split(stream);
    if let Err(error) = super::bridge_pipe(&mut read, &mut write, inputs, output).await {
        tracing::debug!("manager tunnel: {error}");
    }
}
