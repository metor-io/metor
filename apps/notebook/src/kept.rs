//! Turns what cells left into what is stored of it (see [`crate::results`]), and back.

use std::io::Cursor;
use std::sync::Arc;

use arrow::array::RecordBatch;
use arrow::compute::concat_batches;
use arrow::ipc::reader::StreamReader;
use arrow::ipc::writer::StreamWriter;
use metor_proto_wkt::LogLevel;

use crate::feed::PART;
use crate::python::{self, Chart, Line, Ran, Replayed};
use crate::results::{Outcome, Piece, PieceId, StoredLine, StoredReplay, StoredRows, StoredRun};
use crate::sql::Rows;

const LEVELS: [LogLevel; 5] = [
    LogLevel::Trace,
    LogLevel::Debug,
    LogLevel::Info,
    LogLevel::Warn,
    LogLevel::Error,
];

/// A result as it is stored, and the pieces it is in.
pub struct Packed {
    pub outcome: Outcome,
    pub pieces: Vec<(PieceId, Vec<u8>)>,
}

/// Packs a query's result.
pub fn pack_rows(result: Result<&Rows, String>) -> Packed {
    let mut pieces = Vec::new();
    let outcome = result.and_then(|rows| split(rows, &mut pieces));
    let outcome = outcome.map_or_else(Outcome::Failed, Outcome::Rows);
    Packed { outcome, pieces }
}

/// Packs what a Python cell left.
pub fn pack_python(outcome: &python::Outcome) -> Packed {
    let mut pieces = Vec::new();
    let replays = outcome.replays.iter().map(|(name, done)| StoredReplay {
        name: name.clone(),
        rows: match &done.rows {
            Ok(rows) => split(rows, &mut pieces),
            Err(err) => Err(err.clone()),
        },
        lines: store_lines(&done.lines),
        stopped: done.stopped.clone(),
    });
    let replays = replays.collect();
    let ran = outcome.ran.as_ref().map(|ran| {
        let mut errors = ran.errors.clone();
        let mut charts = Vec::new();
        for chart in &ran.charts {
            let plots = chart.plots.iter().map(|rows| split(rows, &mut pieces));
            match plots.collect() {
                Ok(plots) => charts.push((chart.name.clone(), plots)),
                Err(err) => errors.push(err),
            }
        }
        StoredRun {
            charts,
            lines: store_lines(&ran.lines),
            errors,
        }
    });
    let outcome = Outcome::Python { replays, ran };
    Packed { outcome, pieces }
}

/// The rows in `stored`, as far as `piece` has its pieces from the first on.
pub fn unpack_rows(
    stored: &StoredRows,
    piece: impl Fn(PieceId) -> Option<RecordBatch>,
) -> Option<Rows> {
    let batches: Vec<_> = stored.pieces.iter().map_while(|p| piece(p.id)).collect();
    if batches.is_empty() && !stored.pieces.is_empty() {
        return None;
    }
    Some(Rows {
        count: batches.iter().map(RecordBatch::num_rows).sum(),
        truncated: stored.truncated,
        batches,
    })
}

/// What a Python cell left. `None` unless `piece` has all of it.
pub fn unpack_python(
    replays: &[StoredReplay],
    ran: Option<&StoredRun>,
    piece: impl Fn(PieceId) -> Option<RecordBatch>,
) -> Option<python::Outcome> {
    let whole = |stored: &StoredRows| {
        unpack_rows(stored, &piece).filter(|rows| rows.count == stored.count as usize)
    };
    let replays = replays.iter().map(|replay| {
        let rows = match &replay.rows {
            Ok(rows) => Ok(Arc::new(whole(rows)?)),
            Err(err) => Err(err.clone()),
        };
        let done = Replayed {
            rows,
            lines: read_lines(&replay.lines),
            stopped: replay.stopped.clone(),
        };
        Some((replay.name.clone(), Arc::new(done)))
    });
    let replays = replays.collect::<Option<_>>()?;
    let ran = match ran {
        None => None,
        Some(ran) => {
            let charts = ran.charts.iter().map(|(name, plots)| {
                Some(Chart {
                    name: name.clone(),
                    plots: plots.iter().map(whole).collect::<Option<_>>()?,
                })
            });
            Some(Arc::new(Ran {
                charts: charts.collect::<Option<_>>()?,
                lines: read_lines(&ran.lines),
                errors: ran.errors.clone(),
            }))
        }
    };
    Some(python::Outcome { replays, ran })
}

/// Reads one piece.
pub fn read_piece(bytes: &[u8]) -> Option<RecordBatch> {
    let mut batches = StreamReader::try_new(Cursor::new(bytes), None).ok()?;
    batches.next()?.ok()
}

fn store_lines(lines: &[Line]) -> Vec<StoredLine> {
    let lines = lines.iter().map(|line| {
        let level = LEVELS.iter().position(|level| *level == line.level);
        (level.unwrap_or(0) as u8, line.text.clone())
    });
    lines.collect()
}

fn read_lines(lines: &[StoredLine]) -> Vec<Line> {
    let lines = lines.iter().map(|(level, text)| Line {
        level: *LEVELS.get(usize::from(*level)).unwrap_or(&LogLevel::Info),
        text: text.clone(),
    });
    lines.collect()
}

/// Splits rows so that each piece fits a message, whatever batches they came in: the same rows
/// make the same pieces.
fn split(rows: &Rows, pieces: &mut Vec<(PieceId, Vec<u8>)>) -> Result<StoredRows, String> {
    let mut stored = StoredRows {
        count: rows.count as u32,
        truncated: rows.truncated,
        pieces: Vec::new(),
    };
    let Some(schema) = rows.schema().filter(|_| rows.count > 0) else {
        return Ok(stored);
    };
    let batch = concat_batches(&schema, &rows.batches).map_err(|err| err.to_string())?;
    // Of the values alone: how much memory they have depends on the batches.
    let columns = batch.columns().iter();
    let size = columns.map(|column| column.to_data().get_slice_memory_size());
    let size = size
        .sum::<Result<usize, _>>()
        .map_err(|err| err.to_string())?;
    let each = size.div_ceil(rows.count).max(1);
    let mut step = (PART * 9 / 10 / each).clamp(1, rows.count);
    let mut from = 0;
    while from < rows.count {
        let len = step.min(rows.count - from);
        let bytes = write(&batch.slice(from, len)).map_err(|err| err.to_string())?;
        if bytes.len() > PART {
            if len == 1 {
                return Err("A row of the result is too large to store.".into());
            }
            step = len / 2;
            continue;
        }
        let id = PieceId::of(&bytes);
        stored.pieces.push(Piece { id, at: 0 });
        pieces.push((id, bytes));
        from += len;
    }
    Ok(stored)
}

fn write(batch: &RecordBatch) -> Result<Vec<u8>, arrow::error::ArrowError> {
    let mut bytes = Vec::new();
    let mut writer = StreamWriter::try_new(&mut bytes, batch.schema_ref())?;
    writer.write(batch)?;
    writer.finish()?;
    drop(writer);
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use futures_lite::future::block_on;

    use super::*;
    use crate::sql::Source;
    use crate::sql::tests::database;

    fn rows(count: i64, query: &str) -> Rows {
        let (_dir, db) = database(count);
        block_on(Source::Local(db).run(query.into())).unwrap()
    }

    fn read(packed: &Packed) -> HashMap<PieceId, RecordBatch> {
        let pieces = packed.pieces.iter();
        pieces
            .map(|(id, bytes)| (*id, read_piece(bytes).unwrap()))
            .collect()
    }

    #[test]
    fn rows_come_back_from_pieces_that_fit_a_message() {
        let rows = rows(
            30_000,
            "select time, value, 'some text' as note from adcs.rate",
        );
        let packed = pack_rows(Ok(&rows));
        let Outcome::Rows(stored) = &packed.outcome else {
            panic!("it failed");
        };
        assert!(stored.pieces.len() > 3);
        assert!(packed.pieces.iter().all(|(_, bytes)| bytes.len() <= PART));
        let size: usize = packed.pieces.iter().map(|(_, bytes)| bytes.len()).sum();
        assert!(size < 30_000 * 60, "{size} bytes");
        let pieces = read(&packed);
        let back = unpack_rows(stored, |id| pieces.get(&id).cloned()).unwrap();
        assert_eq!(back.count, 30_000);
        for row in [0, 9_999, 29_999] {
            assert_eq!(back.text(row, 1), rows.text(row, 1));
        }

        // The first piece alone gives the first rows.
        let first = stored.pieces[0].id;
        let some = unpack_rows(stored, |id| {
            pieces.get(&id).filter(|_| id == first).cloned()
        });
        assert!((1..30_000).contains(&some.unwrap().count));
        assert!(unpack_rows(stored, |_| None).is_none());

        // Other batches of the same rows make the same pieces.
        let batches = rows.batches.iter();
        let halves = batches.flat_map(|b| {
            let half = b.num_rows() / 2;
            [b.slice(0, half), b.slice(half, b.num_rows() - half)]
        });
        let again = Rows {
            batches: halves.collect(),
            ..rows.clone()
        };
        assert_eq!(pack_rows(Ok(&again)).outcome, packed.outcome);
    }

    #[test]
    fn a_result_without_rows_and_an_error_need_no_pieces() {
        let packed = pack_rows(Ok(&Rows::default()));
        assert!(packed.pieces.is_empty());
        let Outcome::Rows(stored) = packed.outcome else {
            panic!("it failed");
        };
        assert_eq!(unpack_rows(&stored, |_| None).unwrap().count, 0);
        let failed = pack_rows(Err("no".into())).outcome;
        assert_eq!(failed, Outcome::Failed("no".into()));
    }

    #[test]
    fn what_python_left_comes_back() {
        let rows = rows(5, "select time, value from adcs.rate");
        let line = |level, text: &str| Line {
            level,
            text: text.into(),
        };
        let left = python::Outcome {
            replays: vec![(
                "speeds".into(),
                Arc::new(Replayed {
                    rows: Ok(Arc::new(rows.clone())),
                    lines: vec![line(LogLevel::Warn, "fast")],
                    stopped: Some("it stopped".into()),
                }),
            )],
            ran: Some(Arc::new(Ran {
                charts: vec![Chart {
                    name: "both".into(),
                    plots: vec![rows.clone(), rows],
                }],
                lines: vec![line(LogLevel::Error, "bad")],
                errors: vec!["no plot".into()],
            })),
        };
        let packed = pack_python(&left);
        let pieces = read(&packed);
        assert_eq!(pieces.len(), 1, "the same rows are stored once");
        let Outcome::Python { replays, ran } = &packed.outcome else {
            panic!("it isn't Python");
        };
        let back = unpack_python(replays, ran.as_ref(), |id| pieces.get(&id).cloned()).unwrap();
        assert_eq!(format!("{back:?}"), format!("{left:?}"));
        assert!(unpack_python(replays, ran.as_ref(), |_| None).is_none());
    }
}
