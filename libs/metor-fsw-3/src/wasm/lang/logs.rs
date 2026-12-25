//! Turns the records a guest leaves in its log buffer into log lines.

use std::sync::Arc;

use metor_lang::manifest::{Level, Log, LogSite, LogValue};
use metor_proto::types::Timestamp;
use metor_proto_wkt::{LogEvent, LogLevel};

use crate::log::{LogEventExt, LogPort};
use crate::wasm::WasmError;

use super::Machine;
use super::value::{fits_at, text};

/// Bytes before the records: the length used, and the count dropped.
pub(super) const HEADER: u32 = 8;
/// Records start at a multiple of this.
const ALIGN: u32 = 8;
/// Bytes of a record's site index, which comes first.
const INDEX: usize = 4;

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
                    LogValue::At(at, ty) => fits_at(ty, *at, site.size),
                })
        };
        if end.is_none_or(|end| end > heap) || !log.sites.iter().all(sound) {
            return Err(WasmError::Manifest("the log has a bad layout".into()));
        }
        Ok(Self(Arc::new(log)))
    }

    /// Checks a `log` whose buffer starts its system's memory.
    pub(super) fn alone(log: Log) -> Result<Self, WasmError> {
        let heap = log.size.saturating_add(HEADER);
        Self::new(Log { at: 0, ..log }, heap)
    }

    /// Moves every record from `guest` to `port`.
    pub(super) fn drain(
        &self,
        guest: &mut impl Machine,
        port: &mut LogPort,
        now: Timestamp,
    ) -> Result<(), WasmError> {
        let Log { at, size, sites } = &*self.0;
        let header = guest.bytes(*at, HEADER as usize)?;
        if header == [0; HEADER as usize] {
            return Ok(());
        }
        let used = word(header);
        port.lost(word(&header[INDEX..]));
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
            port.emit(line(site, record, now));
            rest = after;
        }
        guest.write(*at, &[0; HEADER as usize])
    }
}

/// Reads the `u32` that `bytes` starts with.
fn word(bytes: &[u8]) -> u32 {
    let (word, _) = bytes.split_at(INDEX);
    word.iter()
        .rev()
        .fold(0, |value, byte| (value << 8) | u32::from(*byte))
}

fn line(site: &LogSite, record: &[u8], now: Timestamp) -> LogEvent {
    let level = match site.level {
        Level::Debug => LogLevel::Debug,
        Level::Info => LogLevel::Info,
        Level::Warn => LogLevel::Warn,
        Level::Error => LogLevel::Error,
    };
    let fields = site.fields.iter().map(|field| {
        let value = match &field.value {
            LogValue::Text(text) => text.clone(),
            LogValue::At(at, ty) => text(ty, &record[*at as usize..]),
        };
        (field.name.clone().into(), value.into())
    });
    LogEvent {
        file: Some(site.file.clone().into()),
        line: Some(site.line),
        ..LogEvent::line(now, level, site.message.clone(), fields.collect())
    }
}
