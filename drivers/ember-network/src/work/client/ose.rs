use std::path::Path;

use super::{Receiving, Result, Sending, WorkClient, WorkError, WorkStream};
use crate::transport::Connection;
use crate::work::{self as wire, input, ose_relay_event, ose_relay_input, output, work};

impl WorkClient {
    /// Asks the node's manager for an Ember editor launch.
    pub async fn ide_ose(&self, folder: impl AsRef<Path>) -> Result<wire::OseLaunched> {
        self.ide_ose_for(folder, wire::OseTarget::Ember).await
    }

    /// Asks the node's manager for an editor launch for the specified target.
    pub async fn ide_ose_for(
        &self,
        folder: impl AsRef<Path>,
        target: wire::OseTarget,
    ) -> Result<wire::OseLaunched> {
        let folder = folder
            .as_ref()
            .to_str()
            .ok_or_else(|| WorkError::Protocol("non-UTF-8 editor folder".into()))?;
        let kind = work::Kind::OseLaunch(wire::OseLaunch {
            folder: folder.into(),
            target: target as i32,
        });
        match self.start(kind).await?.read().await? {
            output::Kind::OseLaunched(launch) => Ok(launch),
            _ => Err(WorkError::Protocol("expected an OSE launch".into())),
        }
    }

    /// Opens a bounded, bidirectional relay to an OSE launch on the node.
    pub async fn ide_ose_relay(&self, id: &str) -> Result<OseRelay> {
        let kind = work::Kind::OseRelay(wire::OseRelayOpen {
            launch_id: id.into(),
        });
        let mut stream = self.start(kind).await?;
        match stream.read().await? {
            output::Kind::OseRelayReady(_) => Ok(OseRelay(stream)),
            _ => Err(WorkError::Protocol("expected an admitted OSE relay".into())),
        }
    }

    /// Stores the VSIX `data` in the node's manager under its SHA-256 (SPEC `FR-L31.14a` (4)). A
    /// node from before this kind refuses it with [`wire::RefusalCode::UnknownKind`].
    pub async fn put_ose_vsix(&self, sha256: &str, data: &[u8]) -> Result<()> {
        self.put_vsix(sha256, data, false).await
    }

    /// Sends the VSIX `data` for the editor settings that will name it by `sha256` (SPEC `FR-W6`
    /// (3)); the node keeps it in its state folder.
    pub async fn put_editor_vsix(&self, sha256: &str, data: &[u8]) -> Result<()> {
        self.put_vsix(sha256, data, true).await
    }

    /// Those of `sha256s` the node has no good copy of (SPEC `FR-W6` (3)). A node from before this
    /// kind refuses it with [`wire::RefusalCode::UnknownKind`].
    pub async fn missing_editor_vsix(&self, sha256s: Vec<String>) -> Result<Vec<String>> {
        let kind = work::Kind::EditorVsixMissing(wire::EditorVsixMissing { sha256s });
        match self.start(kind).await?.read().await? {
            output::Kind::EditorVsixMissing(missing) => Ok(missing.sha256s),
            _ => Err(WorkError::Protocol("expected the missing VSIX files".into())),
        }
    }

    async fn put_vsix(&self, sha256: &str, data: &[u8], keep: bool) -> Result<()> {
        let put = wire::OseVsixPut { sha256: sha256.into(), size: super::data_size(data)?, keep };
        let mut stream = self.start(work::Kind::OseVsixPut(put)).await?;
        let sent = stream.send_chunks(0, data).await;
        super::done(stream.answer_after(sent).await?)
    }

    /// Installs the VSIX [`WorkClient::put_ose_vsix`] stored under `sha256`.
    pub async fn install_ose_vsix(&self, id: &str, version: &str, sha256: &str) -> Result<(u16, Vec<u8>)> {
        self.ose_extension(work::Kind::OseExtensionInstall(wire::OseExtensionInstall {
            id: id.into(),
            version: Some(version.into()),
            vsix: Some(sha256.into()),
        }))
        .await
    }

    /// Installs an extension from Open VSX through the node's manager.
    pub async fn install_ose_extension(
        &self,
        id: &str,
        version: Option<&str>,
    ) -> Result<(u16, Vec<u8>)> {
        self.ose_extension(work::Kind::OseExtensionInstall(wire::OseExtensionInstall {
            id: id.into(),
            version: version.map(str::to_owned),
            vsix: None,
        }))
        .await
    }

    /// Uninstalls an extension through the node's manager.
    pub async fn remove_ose_extension(&self, id: &str) -> Result<(u16, Vec<u8>)> {
        self.ose_extension(work::Kind::OseExtensionRemove(wire::OseExtensionRemove {
            id: id.into(),
        }))
        .await
    }

    async fn ose_extension(&self, kind: work::Kind) -> Result<(u16, Vec<u8>)> {
        match self.start(kind).await?.read().await? {
            output::Kind::OseExtension(result) => {
                let status = u16::try_from(result.status)
                    .map_err(|_| WorkError::Protocol("invalid OSE extension status".into()))?;
                Ok((status, result.body))
            }
            _ => Err(WorkError::Protocol(
                "expected an OSE extension result".into(),
            )),
        }
    }

}

/// An admitted OSE relay. Both halves can run independently after splitting.
pub struct OseRelay(WorkStream);

impl OseRelay {
    pub fn into_split(self) -> (OseRelaySender, OseRelayEvents) {
        let WorkStream { conn, sending, receiving } = self.0;
        (
            OseRelaySender { sending: Some(sending), _conn: conn.clone() },
            OseRelayEvents { receiving, _conn: conn },
        )
    }

    pub async fn send_bytes(&mut self, bytes: &[u8]) -> Result<()> {
        send_bytes(&mut self.0.sending, bytes).await
    }

    pub async fn next(&mut self) -> Result<Option<ose_relay_event::Kind>> {
        next(&mut self.0.receiving).await
    }
}

pub struct OseRelaySender {
    /// `None` once [`OseRelaySender::close`] ended the inputs.
    sending: Option<Sending>,
    _conn: Option<Connection>,
}

impl OseRelaySender {
    pub async fn send_bytes(&mut self, bytes: &[u8]) -> Result<()> {
        send_bytes(self.open()?, bytes).await
    }

    pub async fn keepalive(&mut self) -> Result<()> {
        send(self.open()?, ose_relay_input::Kind::Keepalive(wire::Empty {})).await
    }

    pub async fn close(&mut self) -> Result<()> {
        match self.sending.take() {
            Some(sending) => sending.close().await,
            None => Ok(()),
        }
    }

    fn open(&mut self) -> Result<&mut Sending> {
        self.sending.as_mut().ok_or(WorkError::Closed)
    }
}

pub struct OseRelayEvents {
    receiving: Receiving,
    _conn: Option<Connection>,
}

impl OseRelayEvents {
    pub async fn next(&mut self) -> Result<Option<ose_relay_event::Kind>> {
        next(&mut self.receiving).await
    }
}

async fn send_bytes(sending: &mut Sending, bytes: &[u8]) -> Result<()> {
    for bytes in wire::chunks(bytes) {
        send(sending, ose_relay_input::Kind::Data(bytes.to_vec())).await?;
    }
    Ok(())
}

async fn send(sending: &mut Sending, kind: ose_relay_input::Kind) -> Result<()> {
    sending
        .send(wire::Input { kind: Some(input::Kind::OseRelay(wire::OseRelayInput { kind: Some(kind) })) })
        .await
}

async fn next(receiving: &mut Receiving) -> Result<Option<ose_relay_event::Kind>> {
    match receiving.next().await? {
        None => Ok(None),
        Some(output::Kind::OseRelay(wire::OseRelayEvent { kind: Some(event) })) => Ok(Some(event)),
        _ => Err(WorkError::Protocol("expected an OSE relay event".into())),
    }
}
