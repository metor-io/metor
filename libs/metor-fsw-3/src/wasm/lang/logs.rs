//! Turns the records a guest leaves in its log buffer into log lines.

use std::sync::Arc;

use metor_lang::manifest::{FieldType, Level, Log, LogSite, LogValue, SiteKind};
use metor_proto::types::Timestamp;
use metor_proto_wkt::{LogEvent, LogLevel};

use crate::log::{LogEventExt, LogPort};
use crate::wasm::WasmError;

use super::Machine;

use super::value::{byte_len, fits_at, format_value};

/// Bytes before the records: the length used, and the count dropped.
pub(super) const HEADER: u32 = 8;
/// Records start at a multiple of this.
const ALIGN: u32 = 8;
/// Bytes of a record's site index, which comes first.
const INDEX: usize = 4;

/// Bytes of a slice in a record: its address, and how many elements.
const SLICE: u32 = 12;

/// One thing a guest left.
#[derive(Clone, Debug)]
pub enum Sent {
    Line(LogEvent),
    Message(Message),
}

/// A call of a `@message` function.
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    /// The function's name.
    pub name: String,
    /// The line that called it, from 1.
    pub line: u32,
    /// Its arguments by name.
    pub fields: Vec<(String, MessageValue)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MessageValue {
    Text(String),
    /// A value, as its bytes.
    Value(FieldType, Vec<u8>),
    /// The elements of a slice, one after another.
    Slice(FieldType, Vec<u8>),
    /// A slice of a local variable, which was gone before it could be read.
    Gone,
}

/// The log buffer of a pack's guests.
#[derive(Clone, Debug)]
pub(super) struct Logs(Arc<Log>);

impl Logs {
    /// Checks a manifest's `log`, whose buffer must end by `heap`.
    pub(super) fn new(log: Log, heap: u32) -> Result<Self, WasmError> {
        let end = log.at.checked_add(HEADER);
        let end = end.and_then(|at| at.checked_add(log.size));
        let sound = |site: &LogSite| {
            let record = ALIGN..=log.size;
            record.contains(&site.size)
                && site.size.is_multiple_of(ALIGN)
                && site.fields.iter().all(|field| match &field.value {
                    LogValue::Text(_) => true,
                    LogValue::At(at, FieldType::Slice(element)) => {
                        let end = at.checked_add(SLICE);
                        site.kind == SiteKind::Message
                            && byte_len(element) > 0
                            && end.is_some_and(|end| end <= site.size)
                    }
                    LogValue::At(at, ty) => fits_at(ty, *at, site.size),
                })
        };
        if end.is_none_or(|end| end > heap) || !log.sites.iter().all(sound) {
            return Err(WasmError::Manifest("the log has a bad layout".into()));
        }
        Ok(Self(Arc::new(log)))
    }

    /// Validates a `log` whose buffer starts at offset 0 of its system's memory.
    #[cfg(feature = "host")]
    pub(super) fn at_start(log: Log) -> Result<Self, WasmError> {
        let heap = log.size.saturating_add(HEADER);
        Self::new(Log { at: 0, ..log }, heap)
    }

    /// Moves every line from `guest` to `port`.
    pub(super) fn drain(
        &self,
        guest: &mut impl Machine,
        port: &mut LogPort,
        now: Timestamp,
    ) -> Result<(), WasmError> {
        let mut messages = 0;
        let dropped = self.take(guest, 0, now, |left| match left {
            Sent::Line(line) => port.emit(line),
            Sent::Message(_) => messages += 1,
        })?;
        port.lost(dropped);
        if messages > 0 {
            port.fault(
                now,
                "message",
                "a system can only log so far, not send messages",
            );
        }
        Ok(())
    }

    /// Hands every record in `guest` to `to`, and returns how many did not
    /// fit. What a message views has to be at `heap` or above, which the stack
    /// is not.
    pub(super) fn take(
        &self,
        guest: &mut impl Machine,
        heap: u32,
        now: Timestamp,
        mut to: impl FnMut(Sent),
    ) -> Result<u32, WasmError> {
        let Log { at, size, sites } = &*self.0;
        let header = guest.bytes(*at, HEADER as usize)?;
        if header == [0; HEADER as usize] {
            return Ok(0);
        }
        let used = word(header);
        let dropped = word(&header[INDEX..]);
        if used > *size {
            return Err(WasmError::OutOfBounds {
                offset: *at,
                len: used as usize,
            });
        }
        let mut rest = guest.bytes(*at + HEADER, used as usize)?;
        while !rest.is_empty() {
            let site = rest.get(..INDEX).map(word);
            let site = site.and_then(|index| sites.get(index as usize));
            let record = site.and_then(|site| rest.split_at_checked(site.size as usize));
            let (Some(site), Some((record, after))) = (site, record) else {
                return Err(WasmError::OutOfBounds {
                    offset: *at,
                    len: used as usize,
                });
            };
            to(match site.kind {
                SiteKind::Line(level) => Sent::Line(line(site, level, record, now)),
                SiteKind::Message => Sent::Message(message(&*guest, heap, site, record)?),
            });
            rest = after;
        }
        guest.write(*at, &[0; HEADER as usize])?;
        Ok(dropped)
    }
}

/// Copies out a message and what it views.
fn message(
    guest: &impl Machine,
    heap: u32,
    site: &LogSite,
    record: &[u8],
) -> Result<Message, WasmError> {
    let value = |value: &LogValue| -> Result<MessageValue, WasmError> {
        Ok(match value {
            LogValue::Text(text) => MessageValue::Text(text.clone()),
            LogValue::At(at, FieldType::Slice(element)) => {
                let view = &record[*at as usize..][..SLICE as usize];
                // An address takes 8 bytes, and a guest's fills the low 4.
                let (at, count) = (word(view), word(&view[8..]));
                let len = count as usize * byte_len(element) as usize;
                if at < heap && len > 0 {
                    return Ok(MessageValue::Gone);
                }
                let bytes = if len == 0 { &[] } else { guest.bytes(at, len)? };
                MessageValue::Slice((**element).clone(), bytes.to_vec())
            }
            LogValue::At(at, ty) => {
                let bytes = &record[*at as usize..][..byte_len(ty) as usize];
                MessageValue::Value(ty.clone(), bytes.to_vec())
            }
        })
    };
    let fields = site.fields.iter();
    let fields = fields.map(|field| Ok((field.name.clone(), value(&field.value)?)));
    Ok(Message {
        name: site.message.clone(),
        line: site.line,
        fields: fields.collect::<Result<_, WasmError>>()?,
    })
}

/// Reads the little-endian `u32` at the start of `bytes`.
fn word(bytes: &[u8]) -> u32 {
    // PANIC Safety: all callers pass a slice of at least `INDEX` (4) bytes.
    u32::from_le_bytes(bytes[..INDEX].try_into().expect("4 bytes"))
}

fn line(site: &LogSite, level: Level, record: &[u8], now: Timestamp) -> LogEvent {
    let level = match level {
        Level::Debug => LogLevel::Debug,
        Level::Info => LogLevel::Info,
        Level::Warn => LogLevel::Warn,
        Level::Error => LogLevel::Error,
    };
    let fields = site.fields.iter().map(|field| {
        let value = match &field.value {
            LogValue::Text(text) => text.clone(),
            LogValue::At(at, ty) => format_value(ty, &record[*at as usize..]),
        };
        (field.name.clone().into(), value.into())
    });
    LogEvent {
        file: Some(site.file.clone().into()),
        line: Some(site.line),
        ..LogEvent::line(now, level, site.message.clone(), fields.collect())
    }
}
