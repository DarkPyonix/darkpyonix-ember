//! File transfers to a node's receiver (SPEC `FR-X9d`, `FR-F13`): one call per kind. A write
//! sends its bytes as `FileChunk` inputs on a bulk stream; the others are unary.

use super::{data_size, done, unexpected, Result, WorkClient};
use crate::work::{self as wire, output, work, Empty};

impl WorkClient {
    /// The receiver's transfers, offers, received files, history and settings.
    pub async fn transfer_state(&self) -> Result<wire::TransferState> {
        match self.unary(work::Kind::TransferState(Empty {})).await? {
            output::Kind::TransferState(state) => Ok(state),
            other => Err(unexpected("the transfer state", other)),
        }
    }

    /// Offers files to the receiver: the accepted transfer, or the offer waiting for an answer.
    pub async fn transfer_offer(&self, offer: wire::TransferOffer) -> Result<wire::transfer_offered::Kind> {
        match self.unary(work::Kind::TransferOffer(offer)).await? {
            output::Kind::TransferOffered(wire::TransferOffered { kind: Some(kind) }) => Ok(kind),
            other => Err(unexpected("an offered transfer", other)),
        }
    }

    /// Accepts the pending offer `id`.
    pub async fn transfer_accept(&self, id: impl Into<String>) -> Result<wire::TransferRow> {
        let answer = wire::TransferAnswer { id: id.into(), accept: true };
        transfer_row(self.unary(work::Kind::TransferAnswer(answer)).await?)
    }

    /// Declines the pending offer `id`.
    pub async fn transfer_decline(&self, id: impl Into<String>) -> Result<wire::TransferRecord> {
        let answer = wire::TransferAnswer { id: id.into(), accept: false };
        transfer_record(self.unary(work::Kind::TransferAnswer(answer)).await?)
    }

    /// Writes `data` into file `file` of transfer `id` at `offset`, its committed offset.
    pub async fn transfer_write(&self, id: impl Into<String>, file: u32, offset: u64, data: &[u8]) -> Result<wire::TransferRow> {
        let write = wire::TransferWrite { id: id.into(), file, offset, size: data_size(data)? };
        let mut stream = self.start(work::Kind::TransferWrite(write)).await?;
        let sent = stream.send_chunks(offset, data).await;
        transfer_row(stream.answer_after(sent).await?)
    }

    /// The bytes of file `file` of transfer `id` committed to storage.
    pub async fn transfer_resume_offset(&self, id: impl Into<String>, file: u32) -> Result<u64> {
        let kind = work::Kind::TransferResumeOffset(wire::TransferResumeOffset { id: id.into(), file });
        match self.unary(kind).await? {
            output::Kind::TransferOffset(offset) => Ok(offset.offset),
            other => Err(unexpected("a transfer offset", other)),
        }
    }

    /// Checks each whole-file hash of transfer `id` and moves its files into place.
    pub async fn transfer_complete(&self, id: impl Into<String>) -> Result<Vec<wire::TransferStored>> {
        match self.transfer_control(id.into(), wire::TransferOp::Complete).await? {
            output::Kind::TransferStored(list) => Ok(list.files),
            other => Err(unexpected("the stored files", other)),
        }
    }

    /// Pauses transfer `id`.
    pub async fn transfer_pause(&self, id: impl Into<String>) -> Result<wire::TransferRow> {
        transfer_row(self.transfer_control(id.into(), wire::TransferOp::Pause).await?)
    }

    /// Resumes transfer `id`.
    pub async fn transfer_resume(&self, id: impl Into<String>) -> Result<wire::TransferRow> {
        transfer_row(self.transfer_control(id.into(), wire::TransferOp::Resume).await?)
    }

    /// Cancels the offer or transfer `id`; its partial folder goes.
    pub async fn transfer_cancel(&self, id: impl Into<String>) -> Result<wire::TransferRecord> {
        transfer_record(self.transfer_control(id.into(), wire::TransferOp::Cancel).await?)
    }

    /// Clears the receiver's history; received files stay.
    pub async fn transfer_clear_history(&self) -> Result<()> {
        done(self.unary(work::Kind::TransferHistoryClear(Empty {})).await?)
    }

    async fn transfer_control(&self, id: String, op: wire::TransferOp) -> Result<output::Kind> {
        self.unary(work::Kind::TransferControl(wire::TransferControl { id, op: op as i32 })).await
    }
}

fn transfer_row(kind: output::Kind) -> Result<wire::TransferRow> {
    match kind {
        output::Kind::TransferRow(row) => Ok(row),
        other => Err(unexpected("a transfer", other)),
    }
}

fn transfer_record(kind: output::Kind) -> Result<wire::TransferRecord> {
    match kind {
        output::Kind::TransferRecord(record) => Ok(record),
        other => Err(unexpected("a history record", other)),
    }
}
