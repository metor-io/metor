//! Memory model that tracks borrows and byte-level initialization.
//!
//! Every address carries an allocation and borrow tag. Accessing memory
//! outside the allocation, reading uninitialized bytes, or violating borrow
//! aliasing rules returns a [`Fault`]. Borrow rules follow a minimal subset of
//! Tree Borrows: borrows form a tree, and conflicting accesses invalidate
//! sibling borrows unless a live call holds a protector on them.

use std::collections::{BTreeMap, HashMap, HashSet};

/// Error returned when interpreted MIR violates memory or aliasing rules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Fault(pub(super) String);

pub(super) fn fault<T>(message: impl Into<String>) -> Result<T, Fault> {
    Err(Fault(message.into()))
}

/// Identifies the allocation and borrow tag that an [`Address`] derives from.
/// Borrow `0` is the allocation's owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Provenance {
    alloc: u32,
    borrow: u64,
}

/// A 64-bit byte address with optional allocation provenance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Address {
    pub addr: u64,
    pub provenance: Option<Provenance>,
}

impl Address {
    pub(super) const NULL: Address = Address {
        addr: 0,
        provenance: None,
    };

    pub(super) fn offset(self, by: u64) -> Address {
        Address {
            addr: self.addr.wrapping_add(by),
            ..self
        }
    }
}

/// Access mode permitted by a borrow until a conflicting access invalidates it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Access {
    /// Read-only access while no conflicting write occurs.
    Shared,
    /// Read/write access while no other borrow accesses the same bytes.
    Exclusive,
}

struct Borrow {
    id: u64,
    parent: u64,
    start: u64,
    end: u64,
    access: Access,
    /// Protected by an active call frame so conflicting accesses fault instead
    /// of silently invalidating this borrow.
    held: bool,
}

struct Allocation {
    name: String,
    base: u64,
    bytes: Vec<u8>,
    /// Whether each byte has been initialized.
    written: Vec<bool>,
    /// Provenance of 8-byte pointers stored at each byte offset.
    provenances: BTreeMap<u64, Provenance>,
    borrows: Vec<Borrow>,
    live: bool,
    /// Immutable static constant allocation.
    constant: bool,
}

/// Simulated byte-addressed memory tracking every allocation, borrow, and
/// initialized byte.
#[derive(Default)]
pub(super) struct Memory {
    allocations: Vec<Allocation>,
    next_borrow_id: u64,
    next_addr: u64,
    constants: HashMap<Vec<u8>, Address>,
}

/// Guard gap between allocations to catch out-of-bounds pointer arithmetic.
const GUARD_GAP: u64 = 64;
const FIRST_ADDR: u64 = 1 << 32;
const UNINIT_BYTE: u8 = 0xAA;
const PTR_BYTES: u64 = 8;

impl Memory {
    /// Allocates `size` uninitialized bytes and returns its base address.
    pub(super) fn allocate(&mut self, name: impl Into<String>, size: u32) -> Address {
        let base = self.next_addr.max(FIRST_ADDR);
        self.next_addr = (base + u64::from(size) + GUARD_GAP).next_multiple_of(GUARD_GAP);
        self.allocations.push(Allocation {
            name: name.into(),
            base,
            bytes: vec![UNINIT_BYTE; size as usize],
            written: vec![false; size as usize],
            provenances: BTreeMap::new(),
            borrows: Vec::new(),
            live: true,
            constant: false,
        });
        Address {
            addr: base,
            provenance: Some(Provenance {
                alloc: self.allocations.len() as u32 - 1,
                borrow: 0,
            }),
        }
    }

    /// Ends an allocation, invalidating all addresses derived from it.
    pub(super) fn deallocate(&mut self, address: Address) {
        if let Some(provenance) = address.provenance {
            let alloc = &mut self.allocations[provenance.alloc as usize];
            alloc.live = false;
            alloc.bytes = Vec::new();
            alloc.written = Vec::new();
            alloc.provenances = BTreeMap::new();
            alloc.borrows = Vec::new();
        }
    }

    /// Validates a memory access, invalidates conflicting unprotected borrows,
    /// and returns the target allocation and byte offset.
    fn access(
        &mut self,
        address: Address,
        size: u64,
        kind: Access,
    ) -> Result<(&mut Allocation, usize), Fault> {
        let Some(provenance) = address.provenance else {
            return fault(format!("{:#x} is not an address", address.addr));
        };
        let alloc = &mut self.allocations[provenance.alloc as usize];
        let name = &alloc.name;
        if !alloc.live {
            return fault(format!("{name} is used after its call ended"));
        }
        if alloc.constant && kind == Access::Exclusive {
            return fault(format!("{name} is changed"));
        }
        let start = address.addr.wrapping_sub(alloc.base);
        let end = start.checked_add(size);
        let Some(end) = end.filter(|end| *end <= alloc.bytes.len() as u64) else {
            let len = alloc.bytes.len();
            return fault(format!(
                "{size} bytes at {start} are outside {name}, which has {len}"
            ));
        };
        // Fast path for direct owner accesses (no borrow chain to walk).
        let mut ancestors = Vec::new();
        if provenance.borrow != 0 {
            ancestors.push(provenance.borrow);
            while let Some(id) = ancestors.last().copied().filter(|id| *id != 0) {
                let Some(borrow) = alloc.borrows.iter().find(|borrow| borrow.id == id) else {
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
                ancestors.push(borrow.parent);
            }
        }
        if size > 0 {
            let conflicts = |borrow: &Borrow| {
                let overlap = borrow.start < end && start < borrow.end;
                let clash = kind == Access::Exclusive || borrow.access == Access::Exclusive;
                overlap && clash && !ancestors.contains(&borrow.id)
            };
            if alloc.borrows.iter().any(|b| b.held && conflicts(b)) {
                let action = match kind {
                    Access::Shared => "read",
                    Access::Exclusive => "changed",
                };
                return fault(format!(
                    "{name} is {action} while a call borrows it through another parameter"
                ));
            }
            alloc.borrows.retain(|borrow| !conflicts(borrow));
        }
        Ok((alloc, start as usize))
    }

    /// Creates a child borrow of `size` bytes at `address`.
    pub(super) fn borrow(
        &mut self,
        address: Address,
        size: u64,
        access: Access,
        held: bool,
    ) -> Result<Address, Fault> {
        self.next_borrow_id += 1;
        let id = self.next_borrow_id;
        let (alloc, start) = self.access(address, size, access)?;
        let parent = address.provenance.map_or(0, |p| p.borrow);
        alloc.borrows.push(Borrow {
            id,
            parent,
            start: start as u64,
            end: start as u64 + size,
            access,
            held,
        });
        let provenance = address.provenance.map(|p| Provenance { borrow: id, ..p });
        Ok(Address {
            provenance,
            ..address
        })
    }

    /// Releases the call protector on a borrow when its call frame returns.
    pub(super) fn release(&mut self, address: Address) {
        let Some(provenance) = address.provenance else {
            return;
        };
        if let Some(borrow) = self.allocations[provenance.alloc as usize]
            .borrows
            .iter_mut()
            .find(|borrow| borrow.id == provenance.borrow)
        {
            borrow.held = false;
        }
    }

    /// Records an exclusive access over `size` bytes without modifying contents.
    pub(super) fn mark_mutated(&mut self, address: Address, size: u64) -> Result<(), Fault> {
        self.access(address, size, Access::Exclusive).map(|_| ())
    }

    /// Marks `size` bytes at `address` as uninitialized (e.g., after a move).
    pub(super) fn deinit(&mut self, address: Address, size: u64) -> Result<(), Fault> {
        let (alloc, at) = self.access(address, size, Access::Exclusive)?;
        alloc.written[at..at + size as usize].fill(false);
        alloc.drop_provenances(at as u64, size);
        Ok(())
    }

    /// Reads up to 8 initialized bytes and preserves pointer provenance on
    /// 8-byte reads.
    pub(super) fn read(&mut self, address: Address, size: u32) -> Result<Address, Fault> {
        let (alloc, at) = self.access(address, size.into(), Access::Shared)?;
        let range = at..at + size as usize;
        if !alloc.written[range.clone()].iter().all(|written| *written) {
            let name = &alloc.name;
            return fault(format!(
                "{size} bytes at {at} of {name} are read, but nothing wrote them"
            ));
        }
        let mut bytes = [0; 8];
        bytes[..size as usize].copy_from_slice(&alloc.bytes[range]);
        let provenance = (u64::from(size) == PTR_BYTES)
            .then(|| alloc.provenances.get(&(at as u64)).copied())
            .flatten();
        Ok(Address {
            addr: u64::from_le_bytes(bytes),
            provenance,
        })
    }

    /// Reads `len` initialized bytes in a single borrow check.
    pub(super) fn read_bytes(&mut self, address: Address, len: usize) -> Result<Vec<u8>, Fault> {
        let (alloc, at) = self.access(address, len as u64, Access::Shared)?;
        let range = at..at + len;
        if !alloc.written[range.clone()].iter().all(|written| *written) {
            let name = &alloc.name;
            return fault(format!(
                "{len} bytes at {at} of {name} are read, but nothing wrote them"
            ));
        }
        Ok(alloc.bytes[range].to_vec())
    }

    pub(super) fn write(&mut self, address: Address, size: u32, new: Address) -> Result<(), Fault> {
        let (alloc, at) = self.access(address, size.into(), Access::Exclusive)?;
        let range = at..at + size as usize;
        alloc.bytes[range.clone()].copy_from_slice(&new.addr.to_le_bytes()[..size as usize]);
        alloc.written[range].fill(true);
        alloc.drop_provenances(at as u64, size.into());
        if let Some(provenance) = new.provenance.filter(|_| u64::from(size) == PTR_BYTES) {
            alloc.provenances.insert(at as u64, provenance);
        }
        Ok(())
    }

    /// Copies `size` bytes (allowing overlap) along with initialization flags
    /// and embedded pointer provenance.
    pub(super) fn copy(&mut self, to: Address, from: Address, size: u64) -> Result<(), Fault> {
        let len = size as usize;
        let (alloc, at) = self.access(from, size, Access::Shared)?;
        let bytes = alloc.bytes[at..at + len].to_vec();
        let written = alloc.written[at..at + len].to_vec();
        let start = at as u64;
        let provenances: Vec<_> = alloc
            .provenances
            .range(start..start + size)
            .filter(|(offset, _)| **offset + PTR_BYTES <= start + size)
            .map(|(offset, provenance)| (offset - start, *provenance))
            .collect();
        let (alloc, at) = self.access(to, size, Access::Exclusive)?;
        alloc.bytes[at..at + len].copy_from_slice(&bytes);
        alloc.written[at..at + len].copy_from_slice(&written);
        alloc.drop_provenances(at as u64, size);
        let moved = provenances.into_iter().map(|(by, p)| (at as u64 + by, p));
        alloc.provenances.extend(moved);
        Ok(())
    }

    /// Writes `bytes` into `address`, marking them initialized.
    pub(super) fn fill(&mut self, address: Address, bytes: &[u8]) -> Result<(), Fault> {
        let size = bytes.len() as u64;
        let (alloc, at) = self.access(address, size, Access::Exclusive)?;
        alloc.bytes[at..at + bytes.len()].copy_from_slice(bytes);
        alloc.written[at..at + bytes.len()].fill(true);
        alloc.drop_provenances(at as u64, size);
        Ok(())
    }

    /// Zero-initializes `size` bytes at `address`.
    pub(super) fn zero(&mut self, address: Address, size: u32) -> Result<(), Fault> {
        let len = size as usize;
        let (alloc, at) = self.access(address, size.into(), Access::Exclusive)?;
        alloc.bytes[at..at + len].fill(0);
        alloc.written[at..at + len].fill(true);
        alloc.drop_provenances(at as u64, size.into());
        Ok(())
    }

    /// Interns an immutable static byte slice and returns its address.
    pub(super) fn constant(&mut self, bytes: &[u8]) -> Address {
        if let Some(address) = self.constants.get(bytes) {
            return *address;
        }
        let address = self.allocate("a constant", bytes.len() as u32);
        self.fill(address, bytes).expect("newly allocated block");
        if let Some(provenance) = address.provenance {
            self.allocations[provenance.alloc as usize].constant = true;
        }
        self.constants.insert(bytes.into(), address);
        address
    }

    /// Inspects `size` bytes at `address` without checking borrows, returning
    /// `None` for uninitialized bytes or an empty `Vec` if out of bounds.
    pub(super) fn inspect(&self, address: Address, size: usize) -> Vec<Option<u8>> {
        let Some(provenance) = address.provenance else {
            return Vec::new();
        };
        let Some(alloc) = self.allocations.get(provenance.alloc as usize) else {
            return Vec::new();
        };
        let Some(offset) = address.addr.checked_sub(alloc.base) else {
            return Vec::new();
        };
        let Ok(start) = usize::try_from(offset) else {
            return Vec::new();
        };
        let Some(end) = start.checked_add(size) else {
            return Vec::new();
        };
        let (Some(bytes), Some(written)) =
            (alloc.bytes.get(start..end), alloc.written.get(start..end))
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
    pub(super) fn sweep(&mut self, live_addrs: impl Iterator<Item = Address>) {
        let stored = self
            .allocations
            .iter()
            .flat_map(|alloc| alloc.provenances.values().copied());
        let mut used: HashSet<u64> = live_addrs
            .filter_map(|address| address.provenance)
            .chain(stored)
            .map(|p| p.borrow)
            .collect();
        for alloc in &mut self.allocations {
            // Parents precede children, so a reverse scan marks all live ancestors in O(n).
            let mut keep = vec![false; alloc.borrows.len()];
            for (i, borrow) in alloc.borrows.iter().enumerate().rev() {
                if borrow.held || used.contains(&borrow.id) {
                    keep[i] = true;
                    used.insert(borrow.parent);
                }
            }
            let mut idx = 0;
            alloc.borrows.retain(|_| {
                let retain = keep[idx];
                idx += 1;
                retain
            });
        }
    }

    /// Clears all active borrows after a call halts abnormally.
    pub(super) fn clear_borrows(&mut self) {
        for alloc in &mut self.allocations {
            alloc.borrows.clear();
        }
    }

    /// Returns the total number of active borrows across all allocations.
    pub(super) fn borrow_count(&self) -> usize {
        self.allocations
            .iter()
            .map(|alloc| alloc.borrows.len())
            .sum()
    }
}

impl Allocation {
    fn drop_provenances(&mut self, at: u64, size: u64) {
        let gone: Vec<_> = self
            .provenances
            .range(at.saturating_sub(PTR_BYTES - 1)..at + size)
            .map(|(offset, _)| *offset)
            .collect();
        for offset in gone {
            self.provenances.remove(&offset);
        }
    }
}
