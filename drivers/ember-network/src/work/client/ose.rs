use std::path::Path;

use tokio::io::AsyncWriteExt;

use super::{read_output, refusal_error, transport_err, Result, WorkClient, WorkError, WorkStream};
use crate::transport::{Connection, RecvHalf, SendHalf};
use crate::work::{
    self as wire, input, ose_relay_event, ose_relay_input, output, work, FrameReader, FrameWriter,
};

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
        match self.open_ose(kind).await?.read().await? {
            output::Kind::OseLaunched(launch) => Ok(launch),
            _ => Err(WorkError::Protocol("expected an OSE launch".into())),
        }
    }

    /// Opens a bounded, bidirectional relay to an OSE launch on the node.
    pub async fn ide_ose_relay(&self, id: &str) -> Result<OseRelay> {
        let kind = work::Kind::OseRelay(wire::OseRelayOpen {
            launch_id: id.into(),
        });
        let mut stream = self.open_ose(kind).await?;
        match stream.read().await? {
            output::Kind::OseRelayReady(_) => Ok(OseRelay(stream)),
            _ => Err(WorkError::Protocol("expected an admitted OSE relay".into())),
        }
    }

    /// Installs an extension through the node's manager.
    pub async fn install_ose_extension(
        &self,
        id: &str,
        version: Option<&str>,
    ) -> Result<(u16, Vec<u8>)> {
        self.ose_extension(work::Kind::OseExtensionInstall(wire::OseExtensionInstall {
            id: id.into(),
            version: version.map(str::to_owned),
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
        match self.open_ose(kind).await?.read().await? {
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

    async fn open_ose(&self, kind: work::Kind) -> Result<WorkStream> {
        let encoding = self.encoding().await?;
        let work = wire::Work {
            kind: Some(kind.clone()),
            context: Some(self.context()),
            encoding: encoding as i32,
        };
        let compression = wire::compression(&work, &kind).map_err(refusal_error)?;
        self.open(work, compression).await
    }
}

/// An admitted OSE relay. Both halves can run independently after splitting.
pub struct OseRelay(WorkStream);

impl OseRelay {
    pub fn into_split(self) -> (OseRelaySender, OseRelayEvents) {
        let WorkStream {
            conn,
            send,
            recv,
            writer,
            reader,
        } = self.0;
        (
            OseRelaySender {
                send,
                writer,
                _conn: conn.clone(),
            },
            OseRelayEvents {
                recv,
                reader,
                _conn: conn,
            },
        )
    }

    pub async fn send_bytes(&mut self, bytes: &[u8]) -> Result<()> {
        send_bytes(&mut self.0.send, &mut self.0.writer, bytes).await
    }

    pub async fn next(&mut self) -> Result<Option<ose_relay_event::Kind>> {
        next(&mut self.0.recv, &mut self.0.reader).await
    }
}

pub struct OseRelaySender {
    send: SendHalf,
    writer: FrameWriter,
    _conn: Option<Connection>,
}

impl OseRelaySender {
    pub async fn send_bytes(&mut self, bytes: &[u8]) -> Result<()> {
        send_bytes(&mut self.send, &mut self.writer, bytes).await
    }

    pub async fn keepalive(&mut self) -> Result<()> {
        send(
            &mut self.send,
            &mut self.writer,
            ose_relay_input::Kind::Keepalive(wire::Empty {}),
        )
        .await
    }

    pub async fn close(&mut self) -> Result<()> {
        self.send.shutdown().await.map_err(transport_err)
    }
}

pub struct OseRelayEvents {
    recv: RecvHalf,
    reader: FrameReader,
    _conn: Option<Connection>,
}

impl OseRelayEvents {
    pub async fn next(&mut self) -> Result<Option<ose_relay_event::Kind>> {
        next(&mut self.recv, &mut self.reader).await
    }
}

async fn send_bytes(
    send_half: &mut SendHalf,
    writer: &mut FrameWriter,
    bytes: &[u8],
) -> Result<()> {
    for bytes in wire::chunks(bytes) {
        send(
            send_half,
            writer,
            ose_relay_input::Kind::Data(bytes.to_vec()),
        )
        .await?;
    }
    Ok(())
}

async fn send(
    stream: &mut SendHalf,
    writer: &mut FrameWriter,
    kind: ose_relay_input::Kind,
) -> Result<()> {
    writer
        .write(
            stream,
            &wire::Input {
                kind: Some(input::Kind::OseRelay(wire::OseRelayInput {
                    kind: Some(kind),
                })),
            },
        )
        .await?;
    stream.flush().await.map_err(transport_err)
}

async fn next(
    recv: &mut RecvHalf,
    reader: &mut FrameReader,
) -> Result<Option<ose_relay_event::Kind>> {
    match read_output(reader, recv).await? {
        None => Ok(None),
        Some(output::Kind::OseRelay(wire::OseRelayEvent { kind: Some(event) })) => Ok(Some(event)),
        _ => Err(WorkError::Protocol("expected an OSE relay event".into())),
    }
}
