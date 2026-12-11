//! Aerolith-backed command recording. Records are synced before book mutation;
//! replay emits no external effects. Each book owns one archive directory.
use crate::{
    book::{OrderBook, Trade},
    messages::trading::{Side, WireMessage, wire_message::Payload},
};
use aerolith_archive::storage::{
    ArchiveStorage, Checksum, RecordingId, RecordingSpec, StorageConfig, SyncLevel,
};
use prost::Message;
use std::{io, path::Path};
const MAGIC: &[u8; 8] = b"TSJRNL02";
const GROUP_MAGIC: &[u8; 8] = b"TSJGRP01";
pub(crate) const MAX_GROUP: usize = 16;
const STREAM_ID: i32 = 44;

#[derive(Debug, Clone, Copy)]
pub enum Command {
    Place {
        side: Side,
        price: u64,
        quantity: u64,
    },
    Cancel {
        order_id: u64,
    },
}
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Placed { order_id: u64, trades: Vec<Trade> },
    Cancelled { order_id: u64 },
    Rejected(&'static str),
}
impl Command {
    fn encode(self) -> Vec<u8> {
        use crate::messages::trading::{CancelOrder, PlaceLimitOrder};
        let payload = match self {
            Self::Place {
                side,
                price,
                quantity,
            } => Payload::PlaceLimitOrder(PlaceLimitOrder {
                side: side as i32,
                price,
                quantity,
                ..Default::default()
            }),
            Self::Cancel { order_id } => Payload::CancelOrder(CancelOrder { order_id }),
        };
        WireMessage {
            payload: Some(payload),
        }
        .encode_to_vec()
    }
    fn decode(bytes: &[u8]) -> io::Result<Self> {
        let message = WireMessage::decode(bytes).map_err(invalid)?;
        match message.payload {
            Some(Payload::PlaceLimitOrder(p)) => Ok(Self::Place {
                side: Side::try_from(p.side).map_err(invalid)?,
                price: p.price,
                quantity: p.quantity,
            }),
            Some(Payload::CancelOrder(c)) => Ok(Self::Cancel {
                order_id: c.order_id,
            }),
            _ => Err(invalid("record is not a book command")),
        }
    }
    fn apply(self, book: &mut OrderBook) -> Outcome {
        match self {
            Self::Place {
                side,
                price,
                quantity,
            } => match book.add_limit_order(side, price, quantity) {
                Ok((order_id, trades)) => Outcome::Placed {
                    order_id,
                    trades: trades.clone(),
                },
                Err(reason) => Outcome::Rejected(reason),
            },
            Self::Cancel { order_id } => match book.cancel_order(order_id) {
                Ok(()) => Outcome::Cancelled { order_id },
                Err(reason) => Outcome::Rejected(reason),
            },
        }
    }
}
fn invalid(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}
fn decode_record(bytes: &[u8], sequence: u64) -> io::Result<Vec<(u64, Command)>> {
    if bytes.len() < 16 {
        return Err(invalid("truncated command envelope"));
    }
    let first = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
    if Some(first) != sequence.checked_add(1) {
        return Err(invalid("invalid command sequence"));
    }
    if &bytes[..8] == MAGIC {
        return Ok(vec![(first, Command::decode(&bytes[16..])?)]);
    }
    if &bytes[..8] != GROUP_MAGIC || bytes.len() < 20 {
        return Err(invalid("unsupported command version"));
    }
    let count = u32::from_le_bytes(bytes[16..20].try_into().unwrap()) as usize;
    if !(2..=MAX_GROUP).contains(&count) {
        return Err(invalid("invalid group size"));
    }
    let mut tail = &bytes[20..];
    let mut commands = Vec::with_capacity(count);
    for offset in 0..count {
        if tail.len() < 4 {
            return Err(invalid("truncated group length"));
        }
        let len = u32::from_le_bytes(tail[..4].try_into().unwrap()) as usize;
        tail = &tail[4..];
        if tail.len() < len {
            return Err(invalid("truncated grouped command"));
        }
        commands.push((
            first
                .checked_add(offset as u64)
                .ok_or_else(|| invalid("sequence exhausted"))?,
            Command::decode(&tail[..len])?,
        ));
        tail = &tail[len..];
    }
    if !tail.is_empty() {
        return Err(invalid("trailing group data"));
    }
    Ok(commands)
}

/// One command recording per archive directory. Aerolith owns storage and locking.
pub struct JournaledBook {
    archive: ArchiveStorage,
    recording: RecordingId,
    book: OrderBook,
    sequence: u64,
    failed: bool,
}
impl JournaledBook {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        Self::open_inner(path.as_ref(), None)
    }
    /// Bind a server archive to its market configuration. Demo archives are not
    /// implicitly adopted because they do not establish currency/scaling identity.
    pub(crate) fn open_for_market(path: &Path, identity: &[u8]) -> io::Result<Self> {
        Self::open_inner(path, Some(identity))
    }
    fn open_inner(path: &Path, identity: Option<&[u8]>) -> io::Result<Self> {
        let mut archive = ArchiveStorage::open(
            path,
            StorageConfig {
                catalog_sync: SyncLevel::DataAndMetadata,
                segment_sync: SyncLevel::DataAndMetadata,
                checksum: Some(Checksum::Crc32),
                ..StorageConfig::default()
            },
        )
        .map_err(io::Error::other)?;
        let descriptors = archive
            .recordings_from(RecordingId(0), 2)
            .collect::<Result<Vec<_>, _>>()
            .map_err(io::Error::other)?;
        if descriptors.len() > 1 {
            return Err(invalid("expected one book recording"));
        }
        let mut book = OrderBook::new();
        let mut sequence = 0u64;
        let recording = if let Some(descriptor) = descriptors.into_iter().next() {
            if descriptor.stream.stream_id != STREAM_ID {
                return Err(invalid("unexpected stream ID"));
            }
            {
                let mut reader = archive
                    .event_reader(descriptor.id)
                    .map_err(io::Error::other)?;
                if let Some(identity) = identity {
                    let metadata = reader.next_event().map_err(io::Error::other)?;
                    if metadata != Some(identity) {
                        return Err(invalid(
                            "archive market/version mismatch or missing market identity",
                        ));
                    }
                }
                while let Some(bytes) = reader.next_event().map_err(io::Error::other)? {
                    for (next, command) in decode_record(bytes, sequence)? {
                        command.apply(&mut book);
                        sequence = next;
                    }
                }
            }
            let mut spec = descriptor.stream;
            spec.start_position = descriptor
                .stop_position
                .ok_or_else(|| invalid("recording not recovered"))?;
            archive
                .extend_recording(descriptor.id, &spec)
                .map_err(io::Error::other)?;
            descriptor.id
        } else {
            let id = archive
                .start_recording(RecordingSpec::embedded(STREAM_ID))
                .map_err(io::Error::other)?;
            if let Some(identity) = identity {
                archive
                    .append_event(id, identity)
                    .map_err(io::Error::other)?;
            }
            id
        };
        Ok(Self {
            archive,
            recording,
            book,
            sequence,
            failed: false,
        })
    }
    /// Append durably before applying. Failed writes require reopening; retries
    /// have uncertain outcomes and are not automatically idempotent.
    pub fn execute(&mut self, command: Command) -> io::Result<Outcome> {
        self.record(command)?;
        Ok(command.apply(&mut self.book))
    }
    pub(crate) fn book_mut(&mut self) -> &mut OrderBook {
        &mut self.book
    }
    pub(crate) fn record(&mut self, command: Command) -> io::Result<()> {
        if self.failed {
            return Err(io::Error::other("journal failed; reopen required"));
        }
        let sequence = self
            .sequence
            .checked_add(1)
            .ok_or_else(|| invalid("sequence exhausted"))?;
        let mut record = MAGIC.to_vec();
        record.extend_from_slice(&sequence.to_le_bytes());
        record.extend_from_slice(&command.encode());
        if let Err(error) = self.archive.append_event(self.recording, &record) {
            self.failed = true;
            return Err(io::Error::other(error));
        }
        self.sequence = sequence;
        Ok(())
    }
    /// A single synced Aerolith frame commits this bounded group before mutation.
    pub(crate) fn record_group(&mut self, commands: &[Command]) -> io::Result<()> {
        if commands.is_empty() {
            return Ok(());
        }
        if commands.len() == 1 {
            return self.record(commands[0]);
        }
        if self.failed {
            return Err(io::Error::other("journal failed; reopen required"));
        }
        if commands.len() > MAX_GROUP {
            return Err(invalid("group exceeds 16 commands"));
        }
        let end = self
            .sequence
            .checked_add(commands.len() as u64)
            .ok_or_else(|| invalid("sequence exhausted"))?;
        let mut bytes = GROUP_MAGIC.to_vec();
        bytes.extend_from_slice(&(self.sequence + 1).to_le_bytes());
        bytes.extend_from_slice(&(commands.len() as u32).to_le_bytes());
        for command in commands {
            let payload = command.encode();
            bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            bytes.extend_from_slice(&payload);
        }
        if bytes.len() > 992 {
            return Err(invalid("group exceeds embedded frame payload"));
        }
        if let Err(error) = self.archive.append_event(self.recording, &bytes) {
            self.failed = true;
            return Err(io::Error::other(error));
        }
        self.sequence = end;
        Ok(())
    }
    pub fn close(self) -> io::Result<()> {
        self.archive.close().map_err(io::Error::other)
    }
    pub fn book(&self) -> &OrderBook {
        &self.book
    }
    pub fn sequence(&self) -> u64 {
        self.sequence
    }
}

#[cfg(test)]
mod group_tests {
    use super::*;
    fn envelope(count: u32, first: u64) -> Vec<u8> {
        let mut bytes = GROUP_MAGIC.to_vec();
        bytes.extend_from_slice(&first.to_le_bytes());
        bytes.extend_from_slice(&count.to_le_bytes());
        bytes
    }
    #[test]
    fn rejects_malformed_groups_before_replaying_any_command() {
        for count in [0, 1, 17, u32::MAX] {
            assert!(decode_record(&envelope(count, 1), 0).is_err());
        }
        let payload = Command::Cancel { order_id: 1 }.encode();
        let mut valid = envelope(2, 1);
        for _ in 0..2 {
            valid.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            valid.extend_from_slice(&payload);
        }
        assert_eq!(decode_record(&valid, 0).unwrap().len(), 2);
        for end in 0..valid.len() {
            assert!(decode_record(&valid[..end], 0).is_err());
        }
        valid.push(0);
        assert!(decode_record(&valid, 0).is_err());
        assert!(decode_record(&envelope(2, 5), 0).is_err());
    }
    #[test]
    fn full_group_with_maximum_values_fits_and_reopens() {
        let path = std::env::temp_dir().join(format!("group-max-{}", uuid::Uuid::new_v4()));
        let mut journal = JournaledBook::open(&path).unwrap();
        let command = Command::Place {
            side: Side::Buy,
            price: i64::MAX as u64,
            quantity: i64::MAX as u64,
        };
        journal.record_group(&[command; 16]).unwrap();
        journal.close().unwrap();
        let mut reopened = JournaledBook::open(&path).unwrap();
        assert_eq!(reopened.sequence(), 16);
        assert_eq!(reopened.book().active_orders().count(), 16);
        assert!(reopened.record_group(&[command; 17]).is_err());
        assert_eq!(reopened.sequence(), 16);
        reopened.close().unwrap();
        std::fs::remove_dir_all(path).unwrap();
    }
}
