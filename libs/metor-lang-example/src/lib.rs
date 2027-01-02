//! Calls functions that are written in metor-lang, which `build.rs` compiles.
//!
//! The programs are in `programs`. [`programs::control`] is a small controller, and
//! [`programs::kinds`] has every kind of value that can cross.
#![cfg(feature = "native")]

/// A type that Rust had before, which the programs use as `frames.Imu`.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct Imu {
    pub time: i64,
    pub rate: [f64; 3],
    pub good: bool,
}

/// The same for `frames.Mode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Mode {
    Idle = 0,
    Detumble = 4,
}

pub mod programs {
    include!(concat!(env!("OUT_DIR"), "/programs.rs"));

    impl<const N: usize> std::fmt::Display for prelude::FixedStr<N> {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            let set = &self._items[..self._len as usize];
            // SAFETY: the class keeps to this, and nothing else changes its fields.
            let bytes = set.iter().map(|byte| unsafe { byte.assume_init() });
            f.write_str(&String::from_utf8_lossy(&bytes.collect::<Vec<_>>()))
        }
    }

    impl<T, const N: usize> prelude::FixedList<T, N> {
        #[must_use]
        pub fn empty() -> Self {
            prelude::FixedList {
                _items: [const { std::mem::MaybeUninit::uninit() }; N],
                _len: 0,
            }
        }
    }
}
