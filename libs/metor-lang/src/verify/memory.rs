//! Memory model that tracks borrows and byte-level initialization.
//!
//! Every address carries an allocation and borrow tag. Accessing memory
//! outside the allocation, reading uninitialized bytes, or violating borrow
//! aliasing rules returns a [`Fault`]. Borrow rules follow a minimal subset of
//! Tree Borrows: borrows form a tree, and conflicting accesses invalidate
//! sibling borrows unless a live call holds a protector on them.

use std::collections::{BTreeMap, HashMap};

/// What a sound program never does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fault(pub String);

pub(super) fn fault<T>(message: impl Into<String>) -> Result<T, Fault> {
    Err(Fault(message.into()))
}

/// Which value an address points into, and the borrow it came through. Borrow
/// 0 is the value's owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Origin {
    value: u32,
    borrow: u32,
}

/// An address. Without an origin nothing can be read there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Address {
    pub at: u64,
    pub origin: Option<Origin>,
}

impl Address {
    pub(super) const NULL: Address = Address {
        at: 0,
        origin: None,
    };

    pub(super) fn offset(self, by: u64) -> Address {
        Address {
            at: self.at.wrapping_add(by),
            ..self
        }
    }
}

/// What a borrow allows until something conflicts with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Access {
    /// Reading, while nothing writes.
    Shared,
    /// Anything, while nothing else reads or writes.
    Exclusive,
}

struct Borrow {
    id: u32,
    parent: u32,
    start: u64,
    end: u64,
    access: Access,
    /// A running call relies on it, so nothing may end it.
    held: bool,
}

struct Value {
    name: String,
    base: u64,
    bytes: Vec<u8>,
    /// Whether each byte has been written.
    written: Vec<bool>,
    /// The origin of each address in it, by where that is.
    origins: BTreeMap<u64, Origin>,
    borrows: Vec<Borrow>,
    live: bool,
    /// Nothing can change it.
    constant: bool,
}

/// Every value there is or was.
#[derive(Default)]
pub(super) struct Memory {
    values: Vec<Value>,
    borrows: u32,
    /// Where the next value goes.
    next: u64,
    /// Values that nothing can change, by what they hold.
    constants: HashMap<Vec<u8>, Address>,
}

/// The bytes around a value that belong to nothing.
const GAP: u64 = 64;
const FIRST: u64 = 1 << 32;

impl Memory {
    /// Makes a value of `size` bytes, which nothing has written yet.
    pub(super) fn make(&mut self, name: impl Into<String>, size: u32) -> Address {
        let base = self.next.max(FIRST);
        self.next = (base + u64::from(size) + GAP).next_multiple_of(GAP);
        self.values.push(Value {
            name: name.into(),
            base,
            bytes: vec![0xAA; size as usize],
            written: vec![false; size as usize],
            origins: BTreeMap::new(),
            borrows: Vec::new(),
            live: true,
            constant: false,
        });
        Address {
            at: base,
            origin: Some(Origin {
                value: self.values.len() as u32 - 1,
                borrow: 0,
            }),
        }
    }

    /// Ends a value, and with it every address into it.
    pub(super) fn end(&mut self, address: Address) {
        if let Some(origin) = address.origin {
            let value = &mut self.values[origin.value as usize];
            value.live = false;
            value.bytes = Vec::new();
            value.written = Vec::new();
            value.origins = BTreeMap::new();
            value.borrows = Vec::new();
        }
    }

    /// Checks an access, and ends the borrows that it conflicts with. Returns
    /// the value and where in it this is.
    fn access(
        &mut self,
        address: Address,
        size: u64,
        kind: Access,
    ) -> Result<(&mut Value, usize), Fault> {
        let Some(origin) = address.origin else {
            return fault(format!("{:#x} is not an address", address.at));
        };
        let value = &mut self.values[origin.value as usize];
        let name = &value.name;
        if !value.live {
            return fault(format!("{name} is used after its call ended"));
        }
        if value.constant && kind == Access::Exclusive {
            return fault(format!("{name} is changed"));
        }
        let start = address.at.wrapping_sub(value.base);
        let end = start.checked_add(size);
        let Some(end) = end.filter(|end| *end <= value.bytes.len() as u64) else {
            let len = value.bytes.len();
            return fault(format!(
                "{size} bytes at {start} are outside {name}, which has {len}"
            ));
        };
        // Everything this came through has to allow it.
        let mut through = vec![origin.borrow];
        while let Some(id) = through.last().copied().filter(|id| *id != 0) {
            let Some(borrow) = value.borrows.iter().find(|borrow| borrow.id == id) else {
                return fault(format!(
                    "a borrow of {name} is used after {name} was changed or lent out"
                ));
            };
            if size > 0 && (start < borrow.start || end > borrow.end) {
                let borrowed = borrow.start..borrow.end;
                return fault(format!(
                    "{size} bytes at {start} of {name} are outside the borrow of {borrowed:?}"
                ));
            }
            if kind == Access::Exclusive && borrow.access == Access::Shared {
                return fault(format!("{name} is changed through a read-only borrow"));
            }
            through.push(borrow.parent);
        }
        if size > 0 {
            let conflicts = |borrow: &Borrow| {
                let overlap = borrow.start < end && start < borrow.end;
                let clash = kind == Access::Exclusive || borrow.access == Access::Exclusive;
                overlap && clash && !through.contains(&borrow.id)
            };
            if value.borrows.iter().any(|b| b.held && conflicts(b)) {
                let did = match kind {
                    Access::Shared => "read",
                    Access::Exclusive => "changed",
                };
                return fault(format!(
                    "{name} is {did} while a call borrows it through another parameter"
                ));
            }
            value.borrows.retain(|borrow| !conflicts(borrow));
        }
        Ok((value, start as usize))
    }

    /// Borrows `size` bytes for a call, or until something conflicts.
    pub(super) fn borrow(
        &mut self,
        address: Address,
        size: u64,
        access: Access,
        held: bool,
    ) -> Result<Address, Fault> {
        self.borrows += 1;
        let id = self.borrows;
        let (value, start) = self.access(address, size, access)?;
        let parent = address.origin.map_or(0, |origin| origin.borrow);
        value.borrows.push(Borrow {
            id,
            parent,
            start: start as u64,
            end: start as u64 + size,
            access,
            held,
        });
        let origin = address.origin.map(|origin| Origin {
            borrow: id,
            ..origin
        });
        Ok(Address { origin, ..address })
    }

    /// Lets other accesses end a borrow, once its call has returned.
    pub(super) fn release(&mut self, address: Address) {
        let Some(origin) = address.origin else { return };
        let mut borrows = self.values[origin.value as usize].borrows.iter_mut();
        if let Some(borrow) = borrows.find(|borrow| borrow.id == origin.borrow) {
            borrow.held = false;
        }
    }

    /// Counts bytes as changed.
    pub(super) fn change(&mut self, address: Address, size: u64) -> Result<(), Fault> {
        self.access(address, size, Access::Exclusive).map(|_| ())
    }

    /// Makes bytes unwritten again.
    pub(super) fn forget(&mut self, address: Address, size: u64) -> Result<(), Fault> {
        let (value, at) = self.access(address, size, Access::Exclusive)?;
        value.written[at..at + size as usize].fill(false);
        value.drop_origins(at as u64, size);
        Ok(())
    }

    /// Reads up to 8 bytes, and the origin if they are an address.
    pub(super) fn read(&mut self, address: Address, size: u32) -> Result<Address, Fault> {
        let (value, at) = self.access(address, size.into(), Access::Shared)?;
        let range = at..at + size as usize;
        if !value.written[range.clone()].iter().all(|written| *written) {
            let name = &value.name;
            return fault(format!(
                "{size} bytes at {at} of {name} are read, but nothing wrote them"
            ));
        }
        let mut bytes = [0; 8];
        bytes[..size as usize].copy_from_slice(&value.bytes[range]);
        let origin = (size == 8).then(|| value.origins.get(&(at as u64)).copied());
        Ok(Address {
            at: u64::from_le_bytes(bytes),
            origin: origin.flatten(),
        })
    }

    pub(super) fn write(&mut self, address: Address, size: u32, new: Address) -> Result<(), Fault> {
        let (value, at) = self.access(address, size.into(), Access::Exclusive)?;
        let range = at..at + size as usize;
        value.bytes[range.clone()].copy_from_slice(&new.at.to_le_bytes()[..size as usize]);
        value.written[range].fill(true);
        value.drop_origins(at as u64, size.into());
        if let Some(origin) = new.origin.filter(|_| size == 8) {
            value.origins.insert(at as u64, origin);
        }
        Ok(())
    }

    /// Copies bytes, which may overlap, and what is known about them.
    pub(super) fn copy(&mut self, to: Address, from: Address, size: u64) -> Result<(), Fault> {
        let len = size as usize;
        let (value, at) = self.access(from, size, Access::Shared)?;
        let bytes = value.bytes[at..at + len].to_vec();
        let written = value.written[at..at + len].to_vec();
        let start = at as u64;
        let inside = value.origins.range(start..start + size);
        let whole = inside.filter(|(at, _)| **at + 8 <= start + size);
        let origins: Vec<_> = whole.map(|(at, origin)| (at - start, *origin)).collect();
        let (value, at) = self.access(to, size, Access::Exclusive)?;
        value.bytes[at..at + len].copy_from_slice(&bytes);
        value.written[at..at + len].copy_from_slice(&written);
        value.drop_origins(at as u64, size);
        let moved = origins.into_iter().map(|(by, o)| (at as u64 + by, o));
        value.origins.extend(moved);
        Ok(())
    }

    pub(super) fn fill(&mut self, address: Address, bytes: &[u8]) -> Result<(), Fault> {
        let size = bytes.len() as u64;
        let (value, at) = self.access(address, size, Access::Exclusive)?;
        value.bytes[at..at + bytes.len()].copy_from_slice(bytes);
        value.written[at..at + bytes.len()].fill(true);
        value.drop_origins(at as u64, size);
        Ok(())
    }

    /// Where a value that holds `bytes` and never changes is.
    pub(super) fn constant(&mut self, bytes: &[u8]) -> Address {
        if let Some(address) = self.constants.get(bytes) {
            return *address;
        }
        let address = self.make("a constant", bytes.len() as u32);
        self.fill(address, bytes).expect("newly allocated block");
        if let Some(origin) = address.origin {
            self.values[origin.value as usize].constant = true;
        }
        self.constants.insert(bytes.into(), address);
        address
    }

    /// Bytes as a host sees them, or `None` for each byte that was never written.
    pub(super) fn look(&self, address: Address, size: usize) -> Vec<Option<u8>> {
        let Some(origin) = address.origin else {
            return Vec::new();
        };
        let Some(value) = self.values.get(origin.value as usize) else {
            return Vec::new();
        };
        let Some(offset) = address.at.checked_sub(value.base) else {
            return Vec::new();
        };
        let Ok(start) = usize::try_from(offset) else {
            return Vec::new();
        };
        let Some(end) = start.checked_add(size) else {
            return Vec::new();
        };
        let (Some(bytes), Some(written)) =
            (value.bytes.get(start..end), value.written.get(start..end))
        else {
            return Vec::new();
        };
        bytes
            .iter()
            .zip(written.iter())
            .map(|(byte, written)| written.then_some(*byte))
            .collect()
    }

    /// Drops borrows that no live register or stored pointer can reach.
    pub(super) fn sweep(&mut self, held: impl Iterator<Item = Address>) {
        let inside = self.values.iter().flat_map(|value| value.origins.values());
        let all = held.filter_map(|address| address.origin);
        let mut used: std::collections::HashSet<u32> =
            all.chain(inside.copied()).map(|o| o.borrow).collect();
        for value in &mut self.values {
            // Parents precede children, so a reverse scan marks all live ancestors in O(n).
            let mut keep = vec![false; value.borrows.len()];
            for (i, borrow) in value.borrows.iter().enumerate().rev() {
                if borrow.held || used.contains(&borrow.id) {
                    keep[i] = true;
                    used.insert(borrow.parent);
                }
            }
            let mut idx = 0;
            value.borrows.retain(|_| {
                let retain = keep[idx];
                idx += 1;
                retain
            });
        }
    }

    /// Ends every borrow, after a call that stopped before it could.
    pub(super) fn abandon(&mut self) {
        for value in &mut self.values {
            value.borrows.clear();
        }
    }

    /// How many borrows there are, for deciding when to [`sweep`](Self::sweep).
    pub(super) fn borrowed(&self) -> usize {
        self.values.iter().map(|value| value.borrows.len()).sum()
    }
}

impl Value {
    fn drop_origins(&mut self, at: u64, size: u64) {
        let overlap = self.origins.range(at.saturating_sub(7)..at + size);
        let gone: Vec<_> = overlap.map(|(at, _)| *at).collect();
        for at in gone {
            self.origins.remove(&at);
        }
    }
}
