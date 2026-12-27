//! What running a cell left, as it is stored for everyone.
//!
//! Whoever changes a cell runs it, and writes a [`Ran`] to the notebook's log. The rows are in
//! pieces in a log of their own ([`log_of`]), so that opening a notebook reads only those it
//! shows. A piece is known by a hash of its bytes: one that is stored already isn't stored again.

use serde::{Deserialize, Serialize};

use crate::document::CellId;
use crate::log::LogId;

/// The log for the rows of the notebook `id`.
pub fn log_of(id: LogId) -> LogId {
    let mut log = id;
    log[7] ^= 0x40;
    log
}

/// A piece's name: the FNV-1a hash of its bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PieceId(u128);

impl PieceId {
    pub fn of(bytes: &[u8]) -> Self {
        const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
        const BASIS: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
        let step = |hash: u128, byte: &u8| (hash ^ u128::from(*byte)).wrapping_mul(PRIME);
        Self(bytes.iter().fold(BASIS, step))
    }

    /// Half of it, where that is enough to tell things apart.
    pub fn short(self) -> u64 {
        self.0 as u64
    }
}

/// Where some of a result's rows are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Piece {
    pub id: PieceId,
    /// The time its message has in the log, in microseconds. It finds the message, and says
    /// nothing of when it was written.
    pub at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredRows {
    pub count: u32,
    /// Whether there were more than were kept.
    pub truncated: bool,
    /// In order. None for a result without rows.
    pub pieces: Vec<Piece>,
}

/// A line that was logged: its level, from 0 for the least important, and its text.
pub type StoredLine = (u8, String);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredReplay {
    pub name: String,
    pub rows: Result<StoredRows, String>,
    pub lines: Vec<StoredLine>,
    /// Why it stopped before the end of its input.
    pub stopped: Option<String>,
}

/// What a Python cell's statements left.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredRun {
    /// Each chart's name, and the rows of each of its plots.
    pub charts: Vec<(String, Vec<StoredRows>)>,
    pub lines: Vec<StoredLine>,
    pub errors: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Rows(StoredRows),
    /// Why a query has no result.
    Failed(String),
    Python {
        replays: Vec<StoredReplay>,
        /// `None` for a cell of definitions only.
        ran: Option<StoredRun>,
    },
}

impl Outcome {
    /// Everything it has rows for.
    pub fn rows_mut(&mut self) -> Vec<&mut StoredRows> {
        match self {
            Self::Rows(rows) => vec![rows],
            Self::Failed(_) => Vec::new(),
            Self::Python { replays, ran } => {
                let replays = replays.iter_mut().filter_map(|r| r.rows.as_mut().ok());
                let charts = ran.iter_mut().flat_map(|ran| &mut ran.charts);
                replays.chain(charts.flat_map(|(_, plots)| plots)).collect()
            }
        }
    }

    pub fn pieces(&self) -> Vec<Piece> {
        let mut all = Vec::new();
        match self {
            Self::Rows(rows) => all.extend(&rows.pieces),
            Self::Failed(_) => {}
            Self::Python { replays, ran } => {
                let replays = replays
                    .iter()
                    .filter_map(|replay| replay.rows.as_ref().ok());
                let charts = ran.iter().flat_map(|ran| &ran.charts);
                let rows = replays.chain(charts.flat_map(|(_, plots)| plots));
                rows.for_each(|rows| all.extend(&rows.pieces));
            }
        }
        all
    }
}

/// One run of a cell, which holds until the next.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ran {
    pub cell: CellId,
    /// A hash of what was run, and of what it uses in other cells. The result is out of date
    /// if that is something else now.
    pub recipe: u64,
    /// The time range it was run for, in microseconds since 1970, if it uses that.
    pub range: Option<(i64, i64)>,
    /// Who ran it, by the number that [`name`](crate::presence::name) takes.
    pub by: u64,
    /// When it ended, in microseconds since 1970.
    pub at: i64,
    /// How long it took, in microseconds.
    pub took: u64,
    pub outcome: Outcome,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pieces_are_named_by_what_they_hold() {
        // As published for FNV-1a with 128 bits.
        let name = PieceId::of(b"foobar");
        assert_eq!(name.0, 0x343e_1662_793c_64bf_6f0d_3597_ba44_6f18);
        assert_ne!(name, PieceId::of(b"foobas"));
    }

    #[test]
    fn a_run_lists_every_piece() {
        let rows = |n: u8| StoredRows {
            count: 1,
            truncated: false,
            pieces: vec![Piece {
                id: PieceId::of(&[n]),
                at: 0,
            }],
        };
        let mut outcome = Outcome::Python {
            replays: vec![StoredReplay {
                name: "a".into(),
                rows: Ok(rows(1)),
                lines: Vec::new(),
                stopped: None,
            }],
            ran: Some(StoredRun {
                charts: vec![(String::new(), vec![rows(2), rows(3)])],
                ..StoredRun::default()
            }),
        };
        let ids: Vec<_> = outcome.pieces().iter().map(|piece| piece.id).collect();
        assert_eq!(ids, [1, 2, 3].map(|n| PieceId::of(&[n])));
        assert_eq!(outcome.rows_mut().len(), 3);
    }
}
