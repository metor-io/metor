//! What machine code and whoever calls it share. This needs no LLVM.
//!
//! An export is a C function that takes a [`Context`], where its result goes if it has
//! one, and its arguments. It returns 0, or the number of a [`Trap`].

/// What every function gets from the host.
#[derive(Debug)]
#[repr(C)]
pub struct Context {
    /// The lowest address that the stack may reach.
    stack_limit: usize,
}

impl Context {
    /// Lets what is called from here use this many bytes of the stack. The host has to
    /// leave some more, for what a compiler adds and for externs.
    ///
    /// This is good until the function that made it returns, and on the same thread.
    #[inline(never)]
    #[must_use]
    pub fn new(stack: usize) -> Self {
        let here = 0_u8;
        let here = std::ptr::from_ref(&here).addr();
        Context {
            stack_limit: here.saturating_sub(stack),
        }
    }
}

/// Why a call did not finish. What it can change may be half changed then.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum Trap {
    /// An index or a length is out of range.
    OutOfRange = 1,
    DividedByZero,
    StackOverflow,
}

impl Trap {
    /// Reads what a function returned.
    ///
    /// # Errors
    ///
    /// Says why it stopped, if it did.
    ///
    /// # Panics
    ///
    /// If no function returns this.
    pub fn check(status: i32) -> Result<(), Trap> {
        match status {
            0 => Ok(()),
            1 => Err(Trap::OutOfRange),
            2 => Err(Trap::DividedByZero),
            3 => Err(Trap::StackOverflow),
            _ => panic!("no function returns {status}"),
        }
    }
}

impl std::fmt::Display for Trap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Trap::OutOfRange => "an index or a length is out of range",
            Trap::DividedByZero => "an integer is divided by zero",
            Trap::StackOverflow => "there is too little of the stack left",
        })
    }
}

impl std::error::Error for Trap {}
