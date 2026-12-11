//! Copies IO buffer bytes between a wasm guest's arena and the host's mirror
//! of it.
//!
//! The mirror has the guest arena's length, and every op names a span of
//! both. The dispatch and the kernel use the mirror. A write's bytes go to
//! the mirror before its op reaches the real ring; a read's bytes come back
//! before the guest polls it.

use core::ptr::NonNull;
use std::rc::Rc;

use crate::io::{Arena, Cqe, Op, RawAddr, Span, Sqe, Token};
use crate::mirror::Corrupt;
use crate::port::Input;

/// Keeps a guest's IO arena and the host's mirror of it in step.
pub(super) struct IoCopy {
    /// The guest's arena, seen from the host.
    guest: NonNull<[u8]>,
    mirror: Rc<Arena>,
    /// A second reader on the guest's copy of `io_sq`.
    sq: Input<Sqe>,
    /// A second reader on the guest's copy of `io_cq`.
    cq: Input<Cqe>,
    /// Each read in flight, by its token's slot.
    reads: Box<[Option<Read>]>,
}

/// An op in flight that fills its buffer.
#[derive(Clone, Copy)]
struct Read {
    token: Token,
    span: Span,
    /// Whether a success fills a `RawAddr`, as a stream's peer does,
    /// rather than the length the completion reports.
    peer: bool,
}

impl IoCopy {
    /// Creates a copy between the guest arena `guest` and `mirror`, that reads
    /// the guest's IO rings through `sq` and `cq`, for a guest with `ops` op
    /// slots.
    ///
    /// # Safety
    /// `guest` stays live and unmoved while the copy lives.
    pub(super) unsafe fn new(
        guest: NonNull<[u8]>,
        mirror: Rc<Arena>,
        sq: Input<Sqe>,
        cq: Input<Cqe>,
        ops: u16,
    ) -> Self {
        Self {
            guest,
            mirror,
            sq,
            cq,
            reads: (0..ops).map(|_| None).collect(),
        }
    }

    /// Copies each finished read's bytes from the mirror into the guest.
    pub(super) fn completions(&mut self) -> Result<(), Corrupt> {
        for cqe in self.cq.drain() {
            let cqe = cqe.map_err(|_| Corrupt)?;
            let read = self.reads.get_mut(usize::from(cqe.token.index()));
            let Some(Read { span, peer, .. }) =
                read.and_then(|r| r.take_if(|r| r.token == cqe.token))
            else {
                continue;
            };
            let n = match (cqe.result(), peer) {
                (Ok(_), true) => span.len().min(RawAddr::LEN as u32),
                (Ok(n), false) => n.min(span.len()),
                (Err(_), _) => 0,
            };
            if let Some((base, len)) = self.mirror.region() {
                let mirror = NonNull::slice_from_raw_parts(base, len);
                copy(mirror, self.guest, Span::new(span.off(), n));
            }
        }
        Ok(())
    }

    /// Notes each new read, and copies each new write's bytes from the guest
    /// into the mirror.
    pub(super) fn submissions(&mut self) -> Result<(), Corrupt> {
        for sqe in self.sq.drain() {
            let sqe = sqe.map_err(|_| Corrupt)?;
            let Ok(op) = sqe.op() else { continue };
            if op.fills()
                && let Some(read) = self.reads.get_mut(usize::from(sqe.token.index()))
            {
                *read = Some(Read {
                    token: sqe.token,
                    span: sqe.buf,
                    peer: matches!(op, Op::Accept | Op::Connect),
                });
            }
            if op.drains()
                && !self
                    .reads
                    .iter()
                    .flatten()
                    .any(|r| overlaps(r.span, sqe.buf))
                && let Some((base, len)) = self.mirror.region()
            {
                copy(
                    self.guest,
                    NonNull::slice_from_raw_parts(base, len),
                    sqe.buf,
                );
            }
        }
        Ok(())
    }
}

fn overlaps(a: Span, b: Span) -> bool {
    let (Some(a_end), Some(b_end)) = (a.end(), b.end()) else {
        return true;
    };
    !a.is_empty() && !b.is_empty() && a.off() < b_end && b.off() < a_end
}

/// Copies `span` from `from` to `to`. A span outside either is left for the
/// dispatch to refuse.
fn copy(from: NonNull<[u8]>, to: NonNull<[u8]>, span: Span) {
    let Some(end) = span.end() else { return };
    if end as usize > from.len() || end as usize > to.len() {
        return;
    }
    let off = span.off() as usize;
    // SAFETY: the span lies in both regions, which are distinct, and only
    // this step touches them between guest calls.
    unsafe {
        let (src, dst) = (from.cast::<u8>().add(off), to.cast::<u8>().add(off));
        core::ptr::copy_nonoverlapping(src.as_ptr(), dst.as_ptr(), span.len() as usize);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::{Cqe, IoError, Op, RawHandle};
    use crate::port::Output;
    use crate::tests::utils::pair;

    /// A guest arena holding `cmd` then 8 free bytes, the host's mirror of
    /// it, and the guest's IO rings, which the test writes as both sides.
    struct Rig {
        copy: IoCopy,
        guest: Box<[u8]>,
        mirror: Rc<Arena>,
        sq: Output<Sqe>,
        cq: Output<Cqe>,
        _rings: [metor_fsw_3_ring::RingBuffer; 2],
    }

    fn rig() -> Rig {
        let mut guest: Box<[u8]> = vec![0; 11].into();
        guest[..3].copy_from_slice(b"cmd");
        let mirror = Rc::new(crate::io::tests::arena(11));
        let (sq_ring, sq, sq_in) = pair::<Sqe>(16);
        let (cq_ring, cq, cq_in) = pair::<Cqe>(16);
        let region = NonNull::from(&mut guest[..]);
        // SAFETY: the boxed guest bytes never move and outlive the copy.
        let copy = unsafe { IoCopy::new(region, mirror.clone(), sq_in, cq_in, 40) };
        Rig {
            copy,
            guest,
            mirror,
            sq,
            cq,
            _rings: [sq_ring, cq_ring],
        }
    }

    impl Rig {
        fn submit(&mut self, slot: u16, op: Op, span: Span) -> Token {
            let token = Token::new(slot, 1);
            self.sq
                .write(&Sqe::new(token, RawHandle::new(0, 0), &op, span))
                .unwrap();
            token
        }

        fn mirror(&self, span: Span) -> Vec<u8> {
            // SAFETY: nothing else touches the mirror during the test.
            unsafe { self.mirror.get_slice(span).unwrap().as_ref() }.to_vec()
        }
    }

    #[test]
    fn write_bytes_reach_the_mirror() {
        let mut rig = rig();
        rig.submit(0, Op::Write { offset: None }, Span::new(0, 3));
        rig.copy.submissions().unwrap();
        assert_eq!(rig.mirror(Span::new(0, 3)), b"cmd");
    }

    #[test]
    fn read_bytes_reach_the_guest_on_completion() {
        let mut rig = rig();
        let token = rig.submit(3, Op::Recv, Span::new(3, 8));
        rig.copy.submissions().unwrap();
        // SAFETY: nothing else touches the mirror during the test.
        unsafe { rig.mirror.get_slice(Span::new(3, 2)).unwrap().as_mut() }.copy_from_slice(b"ok");
        rig.cq.write(&Cqe::ok(token, 2)).unwrap();
        rig.copy.completions().unwrap();
        assert_eq!(&rig.guest[3..6], b"ok\0");
    }

    #[test]
    fn a_read_past_the_default_budget_is_copied() {
        let mut rig = rig();
        let token = rig.submit(39, Op::Recv, Span::new(3, 8));
        rig.copy.submissions().unwrap();
        // SAFETY: nothing else touches the mirror during the test.
        unsafe { rig.mirror.get_slice(Span::new(3, 2)).unwrap().as_mut() }.copy_from_slice(b"ok");
        rig.cq.write(&Cqe::ok(token, 2)).unwrap();
        rig.copy.completions().unwrap();
        assert_eq!(&rig.guest[3..5], b"ok");
    }

    #[test]
    fn a_stream_copies_its_whole_peer() {
        let mut rig = rig();
        let token = rig.submit(0, Op::Accept, Span::new(3, 8));
        rig.copy.submissions().unwrap();
        // SAFETY: nothing else touches the mirror during the test.
        unsafe { rig.mirror.get_slice(Span::new(3, 8)).unwrap().as_mut() }
            .copy_from_slice(b"peeraddr");
        rig.cq
            .write(&Cqe::ok(token, RawHandle::new(2, 1).get()))
            .unwrap();
        rig.copy.completions().unwrap();
        assert_eq!(&rig.guest[3..11], b"peeraddr");
    }

    #[test]
    fn empty_or_failed_read_copies_nothing() {
        let mut rig = rig();
        // SAFETY: nothing else touches the mirror during the test.
        unsafe { rig.mirror.get_slice(Span::new(3, 2)).unwrap().as_mut() }.copy_from_slice(b"ok");
        for (slot, ok) in [(4, true), (5, false)] {
            let token = rig.submit(slot, Op::Recv, Span::new(3, 8));
            rig.copy.submissions().unwrap();
            let cqe = match ok {
                true => Cqe::ok(token, 0),
                false => Cqe::err(token, IoError::Canceled),
            };
            rig.cq.write(&cqe).unwrap();
            rig.copy.completions().unwrap();
        }
        assert_eq!(&rig.guest[3..5], [0, 0]);
    }

    #[test]
    fn span_outside_the_arena_is_left_for_the_dispatch() {
        let mut rig = rig();
        rig.submit(0, Op::Write { offset: None }, Span::new(9, 8));
        assert_eq!(rig.copy.submissions(), Ok(()));
    }

    #[test]
    fn copying_allocates_nothing() {
        let mut rig = rig();
        let n = crate::io::tests::allocations(|| {
            for slot in 0..8 {
                let token = rig.submit(slot, Op::Recv, Span::new(3, 8));
                rig.copy.submissions().unwrap();
                rig.cq.write(&Cqe::ok(token, 1)).unwrap();
                rig.copy.completions().unwrap();
            }
        });
        assert_eq!(n, 0);
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    /// For any span, `copy` reads and writes only inside both regions.
    #[kani::proof]
    fn copy_stays_in_bounds() {
        let mut a = [0u8; 8];
        let mut b = [0u8; 6];
        let from = NonNull::from(&mut a[..]);
        let to = NonNull::from(&mut b[..]);
        copy(from, to, Span::new(kani::any(), kani::any()));
    }
}
