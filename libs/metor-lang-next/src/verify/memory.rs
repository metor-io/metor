//! Memory that knows who may use it.
//!
//! This is the model that Miri has for Rust, "stacked borrows", without what
//! metor-lang has no need of. Each byte has a stack of the pointers that may use
//! it. A new one goes on top of the one it came from. Using a pointer ends all
//! that are above it, though reading leaves those that only read. So using one
//! that has ended is a mistake that the borrow checker let through.

use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Pointer {
    /// Which value it points into, and how far.
    value: u64,
    offset: u32,
    tag: u64,
}

impl Pointer {
    pub(super) fn skip(self, bytes: u32) -> Pointer {
        Pointer {
            offset: self.offset + bytes,
            ..self
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Access {
    Read,
    Change,
}

struct Byte {
    /// Nothing, if it is not set yet.
    value: Option<u8>,
    /// The tags of the pointers that may use it, and for what.
    stack: Vec<(u64, Access)>,
}

#[derive(Default)]
pub(super) struct Memory {
    values: HashMap<u64, Vec<Byte>>,
    /// How many values and tags there were.
    last: u64,
}

impl Memory {
    fn next(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    /// Makes room for a value.
    pub(super) fn add(&mut self, size: u32) -> Pointer {
        let (value, tag) = (self.next(), self.next());
        let bytes = (0..size).map(|_| Byte {
            value: None,
            stack: vec![(tag, Access::Change)],
        });
        self.values.insert(value, bytes.collect());
        Pointer {
            value,
            offset: 0,
            tag,
        }
    }

    pub(super) fn remove(&mut self, at: Pointer) {
        self.values.remove(&at.value);
    }

    /// The bytes that a pointer is used for, after ending what that ends.
    fn access(&mut self, at: Pointer, size: u32, access: Access) -> &mut [Byte] {
        let bytes = self.values.get_mut(&at.value);
        let bytes = bytes.expect("the value is there for as long as what points to it");
        let bytes = &mut bytes[at.offset as usize..(at.offset + size) as usize];
        for byte in &mut *bytes {
            let found = byte.stack.iter().position(|(tag, _)| *tag == at.tag);
            let found = found.expect("nothing used this in another way since it was borrowed");
            if access == Access::Change {
                assert_eq!(byte.stack[found].1, Access::Change, "this is only read");
                byte.stack.truncate(found + 1);
            } else {
                let mut i = 0;
                byte.stack.retain(|(_, access)| {
                    i += 1;
                    i <= found + 1 || *access == Access::Read
                });
            }
        }
        bytes
    }

    pub(super) fn read(&mut self, at: Pointer, size: u32) -> Vec<Option<u8>> {
        let bytes = self.access(at, size, Access::Read);
        bytes.iter().map(|byte| byte.value).collect()
    }

    pub(super) fn write(&mut self, at: Pointer, values: &[Option<u8>]) {
        let bytes = self.access(at, values.len() as u32, Access::Change);
        for (byte, value) in bytes.iter_mut().zip(values) {
            byte.value = *value;
        }
    }

    /// Makes what is there unset.
    pub(super) fn forget(&mut self, at: Pointer, size: u32) {
        for byte in self.access(at, size, Access::Change) {
            byte.value = None;
        }
    }

    /// Makes a new pointer from another, for part of what that points to.
    pub(super) fn borrow(&mut self, from: Pointer, size: u32, access: Access) -> Pointer {
        let tag = self.next();
        for byte in self.access(from, size, access) {
            byte.stack.push((tag, access));
        }
        Pointer { tag, ..from }
    }
}
