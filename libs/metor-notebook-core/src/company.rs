//! Who else is in a notebook, and what they know of this one.

use std::collections::HashMap;

use metor_text::FIRST_USER;

use crate::document::CellId;
use crate::feed::{Feed, Record};
use crate::log::{self, LogId};
use crate::presence::{COLORS, Doing, People, Presence, REPEAT};

/// How often, at most, to say what is done here, in milliseconds.
const EVERY: u64 = 100;

pub struct Company {
    /// The number of this visit, which its name comes from.
    me: u64,
    color: Option<u8>,
    /// The log it is said in.
    log: Option<LogId>,
    people: People,
    /// What was last said, and when.
    said: Option<(Presence, u64)>,
    /// Whether the others were asked who they are on this connection.
    greeted: bool,
    /// Whether that came back, so that their answers do too.
    answered: bool,
    /// Whether someone asked.
    asked: bool,
    /// The cell something was last done in.
    pub last: Option<CellId>,
    /// When each replica last typed.
    pub typed: HashMap<u16, u64>,
}

impl Company {
    /// Of the visitor `me`; see [`crate::presence::visitor`].
    pub fn new(me: u64) -> Self {
        Self {
            me,
            color: None,
            log: None,
            people: People::default(),
            said: None,
            greeted: false,
            answered: false,
            asked: false,
            last: None,
            typed: HashMap::new(),
        }
    }

    pub fn me(&self) -> u64 {
        self.me
    }

    pub fn color(&self) -> Option<u8> {
        self.color
    }

    pub fn people(&self) -> &People {
        &self.people
    }

    pub fn people_mut(&mut self) -> &mut People {
        &mut self.people
    }

    /// Takes a message, if it is about people.
    pub fn hear(&mut self, log: LogId, record: &Record, now: u64) {
        if self.log != Some(log) {
            return;
        }
        if let Some(said) = log::parse::<Presence>(&record.body)
            && said.me != self.me
        {
            self.asked |= said.hello;
            self.people.hear(said, now);
        }
    }

    /// Notes that the connection is gone, and with it what is known of others.
    pub fn lose(&mut self) {
        self.people = People::default();
        self.said = None;
        (self.greeted, self.answered) = (false, false);
    }

    /// Notes that `log` is heard from now on.
    pub fn caught(&mut self, log: LogId) {
        self.answered |= self.log == Some(log);
    }

    /// Tells the others that this one left.
    pub fn leave(&mut self, feed: &Feed) {
        if let Some(log) = self.log {
            if let Some((said, _)) = self.said.take() {
                let doing = Doing::Away;
                feed.push(log, log::write(&Presence { doing, ..said }));
            }
            feed.leave(log);
        }
        // It is the same visit in another notebook.
        *self = Self::new(self.me);
    }

    /// Tells the others in `log` what is done here, if it is new to them or they may think that
    /// this one left. Returns how long to wait before saying it, if it was too soon.
    pub fn say(
        &mut self,
        feed: &Feed,
        log: LogId,
        replica: u16,
        doing: Doing,
        now: u64,
    ) -> Option<u64> {
        self.last = doing.cell().or(self.last);
        let away = doing == Doing::Away;
        if away && !self.greeted {
            return None;
        }
        let first = || (replica.saturating_sub(FIRST_USER) % u16::from(COLORS)) as u8;
        let color = self.color.unwrap_or_else(first);
        let color = self.people.color(replica, color);
        self.color = Some(color);
        let mut presence = Presence {
            me: self.me,
            replica,
            color,
            hello: false,
            doing,
        };
        if let Some((said, at)) = &self.said
            && self.greeted
        {
            let since = now.saturating_sub(*at);
            let stale = self.asked || since >= REPEAT;
            if *said == presence && (away || !stale) {
                return None;
            }
            if since < EVERY && !away {
                return Some(EVERY - since);
            }
        }
        if self.log != Some(log) {
            feed.listen(log);
            self.log = Some(log);
        }
        presence.hello = !self.greeted;
        feed.push(log, log::write(&presence));
        presence.hello = false;
        self.said = Some((presence, now));
        (self.greeted, self.asked) = (true, false);
        None
    }

    /// Has the others greeted again until that came back. It is lost if the log refuses it, or if
    /// someone else wrote to a new log just then.
    pub fn greet_again(&mut self) {
        self.greeted &= self.answered;
    }

    /// Forgets those who went without saying so. Returns whether there were any.
    pub fn forget_silent(&mut self, now: u64) -> bool {
        self.people.forget_silent(now)
    }
}
