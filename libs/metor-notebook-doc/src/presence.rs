//! Who is in a notebook, and what they are doing in it.
//!
//! Everyone says all of it each time in a log beside the notebook's own, so a message that is
//! lost doesn't matter, and nobody has to read what came before. It is said again now and then,
//! and whoever is silent for long has left.

use metor_text::Anchor;
use serde::{Deserialize, Serialize};

use crate::document::{CellId, Landing};
use crate::log::LogId;

/// How often to say again what hasn't changed, in milliseconds.
pub const REPEAT: u64 = 15_000;
/// How long someone may be silent before they have left, in milliseconds.
pub const SILENT: u64 = 45_000;
/// How many colors people have.
pub const COLORS: u8 = 8;

const MANNERS: [&str; 32] = [
    "Able", "Bold", "Brave", "Brisk", "Calm", "Careful", "Clever", "Curious", "Eager", "Early",
    "Fair", "Fleet", "Gentle", "Glad", "Handy", "Happy", "Honest", "Keen", "Kind", "Lively",
    "Lucky", "Merry", "Nimble", "Patient", "Polite", "Proud", "Quick", "Quiet", "Steady", "Sunny",
    "Swift", "Witty",
];
const ANIMALS: [&str; 32] = [
    "Badger", "Beaver", "Bison", "Crane", "Dolphin", "Falcon", "Ferret", "Finch", "Fox", "Gecko",
    "Hare", "Hedgehog", "Heron", "Ibis", "Jackdaw", "Kestrel", "Lemur", "Lynx", "Marten", "Mole",
    "Narwhal", "Newt", "Orca", "Osprey", "Otter", "Owl", "Panda", "Puffin", "Robin", "Seal",
    "Tapir", "Wren",
];

/// The log for the people in the notebook `id`.
pub fn log_of(id: LogId) -> LogId {
    let mut log = id;
    log[7] ^= 0x80;
    log
}

/// The top bits of an agent's number. A number tells who a visitor is wherever they are named.
const AGENT: u64 = 0xa6e7 << 48;
const TOP: u64 = 0xffff << 48;

/// A number for a new visitor.
pub fn visitor() -> u64 {
    loop {
        let me = fastrand::u64(..);
        if !is_agent(me) {
            return me;
        }
    }
}

/// A number for a new visitor that is an agent.
pub fn agent() -> u64 {
    fastrand::u64(..) & !TOP | AGENT
}

pub fn is_agent(me: u64) -> bool {
    me & TOP == AGENT
}

/// The name of the visitor `me`, which says so if it is an agent.
pub fn name(me: u64) -> String {
    let pick = |words: [&'static str; 32], by: u64| words[(by % 32) as usize];
    let agent = if is_agent(me) { " (agent)" } else { "" };
    format!("{} {}{agent}", pick(MANNERS, me), pick(ANIMALS, me / 32))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Doing {
    /// Closed the notebook, or looks at something else.
    Away,
    /// Nothing that others see. The cell is the last one they did something in.
    Reading(Option<CellId>),
    /// Has the caret in a cell: `tail` to `head` is selected.
    Typing {
        cell: CellId,
        tail: Anchor,
        head: Anchor,
    },
    Dragging {
        cells: Vec<CellId>,
        /// Where they would land.
        to: Option<Landing>,
    },
}

impl Doing {
    /// The cell to show whoever looks for them.
    pub fn cell(&self) -> Option<CellId> {
        match self {
            Doing::Away => None,
            Doing::Reading(cell) => *cell,
            Doing::Typing { cell, .. } => Some(*cell),
            Doing::Dragging { cells, .. } => cells.first().copied(),
        }
    }
}

/// What someone says of themselves.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Presence {
    /// A random number for their visit, which their name comes from.
    pub me: u64,
    /// Whom the notebook's log knows them as.
    pub replica: u16,
    pub color: u8,
    /// Set by someone who has just come, to have the others say who they are.
    pub hello: bool,
    pub doing: Doing,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Person {
    pub me: u64,
    pub replica: u16,
    pub color: u8,
    pub doing: Doing,
    /// What they did before, for as long as the text that `doing` is about isn't here.
    pub before: Doing,
    heard: u64,
}

/// The others in a notebook, in the order they came to it.
#[derive(Clone, Debug, Default)]
pub struct People(Vec<Person>);

impl People {
    pub fn iter(&self) -> impl Iterator<Item = &Person> {
        self.0.iter()
    }

    /// Takes what someone else said at `now`, in milliseconds.
    pub fn hear(&mut self, said: Presence, now: u64) {
        let known = self.0.iter().position(|person| person.me == said.me);
        if said.doing == Doing::Away {
            if let Some(ix) = known {
                self.0.remove(ix);
            }
            return;
        }
        let Presence {
            me,
            replica,
            color,
            doing,
            ..
        } = said;
        match known {
            Some(ix) => {
                let person = &mut self.0[ix];
                if person.doing != doing {
                    person.before = std::mem::replace(&mut person.doing, doing);
                }
                (person.replica, person.color, person.heard) = (replica, color, now);
            }
            None => self.0.push(Person {
                me,
                replica,
                color,
                before: doing.clone(),
                doing,
                heard: now,
            }),
        }
        self.0.sort_by_key(|person| person.replica);
    }

    /// Forgets those who have been silent. Returns whether there were any.
    pub fn forget_silent(&mut self, now: u64) -> bool {
        let count = self.0.len();
        self.0
            .retain(|person| now.saturating_sub(person.heard) < SILENT);
        self.0.len() != count
    }

    /// The color for `replica`, who has `color`. Of two with one color, whoever came last takes
    /// another while there is one.
    pub fn color(&self, replica: u16, color: u8) -> u8 {
        let taken = |color: u8| self.0.iter().any(|person| person.color == color);
        let earlier = |person: &Person| person.color == color && person.replica < replica;
        match self.0.iter().any(earlier) {
            true => (0..COLORS).find(|other| !taken(*other)).unwrap_or(color),
            false => color,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(me: u64, replica: u16, color: u8, doing: Doing) -> Presence {
        Presence {
            me,
            replica,
            color,
            hello: false,
            doing,
        }
    }

    #[test]
    fn people_come_and_go() {
        let mut people = People::default();
        let cell = CellId::random();
        people.hear(said(2, 11, 1, Doing::Reading(None)), 0);
        people.hear(said(1, 10, 0, Doing::Reading(None)), 0);
        people.hear(said(2, 11, 1, Doing::Reading(Some(cell))), 30_000);
        let all: Vec<u64> = people.iter().map(|person| person.me).collect();
        assert_eq!(all, [1, 2]);
        assert_eq!(people.iter().nth(1).unwrap().doing.cell(), Some(cell));
        assert_eq!(people.iter().nth(1).unwrap().before, Doing::Reading(None));

        assert!(!people.forget_silent(SILENT - 1));
        assert!(people.forget_silent(SILENT));
        assert_eq!(people.iter().count(), 1);
        people.hear(said(2, 11, 1, Doing::Away), SILENT);
        assert_eq!(people.iter().count(), 0);
        // Someone who was never here can't leave.
        people.hear(said(3, 12, 1, Doing::Away), SILENT);
        assert_eq!(people.iter().count(), 0);
    }

    #[test]
    fn whoever_came_last_takes_another_color() {
        let mut people = People::default();
        people.hear(said(1, 10, 0, Doing::Reading(None)), 0);
        people.hear(said(2, 12, 1, Doing::Reading(None)), 0);
        assert_eq!(people.color(11, 0), 2);
        assert_eq!(people.color(11, 1), 1);
        assert_eq!(people.color(9, 0), 0);
        for color in 2..COLORS {
            let other = u16::from(color) + 20;
            people.hear(said(other.into(), other, color, Doing::Reading(None)), 0);
        }
        assert_eq!(people.color(40, 3), 3);
    }

    #[test]
    fn a_caret_is_small() {
        let anchor = Anchor {
            insertion: metor_text::Lamport {
                value: 20_000,
                replica: 40,
            },
            ..Anchor::START
        };
        let doing = Doing::Typing {
            cell: CellId::random(),
            tail: anchor,
            head: anchor,
        };
        let bytes = crate::log::write(&said(u64::MAX, 40, 7, doing));
        assert!(bytes.len() <= 40, "{}", bytes.len());
    }

    #[test]
    fn names_and_logs_are_their_own() {
        assert_eq!(name(0), "Able Badger");
        assert_eq!(name(u64::MAX), "Witty Wren");
        assert_eq!(name(AGENT), "Able Badger (agent)");
        assert!(is_agent(agent()) && !is_agent(visitor()));
        let id = crate::log::new_log();
        assert_ne!(log_of(id), id);
        assert_eq!(log_of(id)[0], id[0]);
    }
}
