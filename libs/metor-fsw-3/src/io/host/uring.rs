//! `UringOs`: ops on its own io_uring instance.
//!
//! Reads, writes, sends, receives, accepts, dials, a connect's open, and
//! fsyncs go to the kernel. Tty and GPIO ioctls and opens under a directory
//! run inline in `push`, since io_uring has no generic ioctl op, and their
//! results come back from the next `reap`.

use core::net::SocketAddr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use io_uring::squeue::Entry;
use io_uring::types::{CancelBuilder, Fd};
use io_uring::{IoUring, opcode};

use super::{Class, Make, OpId, Os, OsDone, OsOp, Out, sys};
use crate::io::{CURRENT_POSITION, Errno, IoError, Op};

/// Set in the `user_data` of a cancel, whose completion is dropped.
const CANCEL: u64 = 1 << 40;

/// What the kernel reads or writes for an op after `push` returns: a
/// `SendTo`'s message, an accept's peer, or a dial's address.
struct Msg {
    addr: libc::sockaddr_storage,
    addr_len: libc::socklen_t,
    iov: libc::iovec,
    hdr: libc::msghdr,
}

/// An op whose success is a new descriptor.
#[derive(Default)]
enum NewFd {
    #[default]
    None,
    Accept,
    /// The socket a dial runs on, and where it connects.
    Dial(OwnedFd, SocketAddr),
    /// An open, and the class of its descriptor.
    Open(Class),
}

/// The `Os` for Linux targets.
pub struct UringOs {
    ring: IoUring,
    /// One per op table entry.
    msgs: Box<[Msg]>,
    /// Each op table entry's new descriptor op, if it is one. A cancel names the op by
    /// its id alone, so the kind is kept here rather than in `user_data`.
    opens: Box<[NewFd]>,
    /// Ops the kernel holds, whose entries may still write into `msgs`.
    in_flight: usize,
    /// Closed descriptors kept open until all in-flight ops drain so the OS
    /// cannot reuse their numeric fd while kernel ops or cancels are pending.
    closing: Vec<OwnedFd>,
    done: Vec<OsDone>,
}

impl UringOs {
    /// A backend for at most `ops` ops in flight.
    pub fn new(ops: usize) -> std::io::Result<Self> {
        let ops = ops.max(1);
        let entries = ops
            .checked_mul(2)
            .and_then(|n| u32::try_from(n).ok())
            .and_then(u32::checked_next_power_of_two)
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "too many io_uring ops"))?;
        // SAFETY: all-zero is a valid `Msg`; `push` fills it before use.
        let zeroed = || unsafe { core::mem::zeroed::<Msg>() };
        Ok(Self {
            ring: IoUring::new(entries)?,
            msgs: (0..ops).map(|_| zeroed()).collect(),
            opens: (0..ops).map(|_| NewFd::None).collect(),
            in_flight: 0,
            closing: Vec::new(),
            done: Vec::with_capacity(2 * ops),
        })
    }

    /// The kernel entry for `op`, or `None` for one `sys::run` runs inline.
    fn entry(&mut self, op: &OsOp) -> Result<Option<Entry>, IoError> {
        let index = usize::from(op.id.index());
        let (Some(msg), Some(new_fd)) = (self.msgs.get_mut(index), self.opens.get_mut(index))
        else {
            return Ok(None);
        };
        *new_fd = NewFd::None;
        let fd = Fd(op.fd);
        let buf = op.bytes();
        let (ptr, len) = (buf.cast::<u8>().as_ptr(), buf.len() as u32);
        let at = |offset: Option<u64>| offset.unwrap_or(CURRENT_POSITION);
        let entry = match (op.op, op.class, op.make) {
            (Op::Read { offset }, ..) => opcode::Read::new(fd, ptr, len).offset(at(offset)).build(),
            (Op::Write { offset }, ..) => {
                opcode::Write::new(fd, ptr, len).offset(at(offset)).build()
            }
            (Op::Recv, ..) => opcode::Recv::new(fd, ptr, len).build(),
            (Op::Send, ..) => opcode::Send::new(fd, ptr, len)
                .flags(sys::SEND_FLAGS)
                .build(),
            (Op::SendTo(addr), ..) => {
                let (ss, sl) = sys::sockaddr(addr);
                msg.addr = ss;
                msg.iov = libc::iovec {
                    iov_base: ptr.cast(),
                    iov_len: len as usize,
                };
                msg.hdr.msg_name = (&raw mut msg.addr).cast();
                msg.hdr.msg_namelen = sl;
                msg.hdr.msg_iov = &raw mut msg.iov;
                msg.hdr.msg_iovlen = 1;
                opcode::SendMsg::new(fd, &raw const msg.hdr)
                    .flags(sys::SEND_FLAGS as u32)
                    .build()
            }
            (Op::Accept, Class::Listener, _) => {
                let flags = libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC;
                // SAFETY: an all-zero `sockaddr_storage` is valid.
                msg.addr = unsafe { core::mem::zeroed() };
                msg.addr_len = size_of::<libc::sockaddr_storage>() as libc::socklen_t;
                let addr = (&raw mut msg.addr).cast();
                *new_fd = NewFd::Accept;
                opcode::Accept::new(fd, addr, &raw mut msg.addr_len)
                    .flags(flags)
                    .build()
            }
            (Op::Connect, _, Some(Make::Dial(to))) => {
                let socket = sys::stream_socket(to)?;
                (msg.addr, msg.addr_len) = sys::sockaddr(to);
                let fd = Fd(socket.as_raw_fd());
                *new_fd = NewFd::Dial(socket, to);
                opcode::Connect::new(fd, (&raw const msg.addr).cast(), msg.addr_len).build()
            }
            // The kernel copies the path when it takes the entry.
            (Op::Connect, class, Some(Make::Open { path, flags })) => {
                *new_fd = NewFd::Open(class);
                opcode::OpenAt::new(Fd(libc::AT_FDCWD), path.as_ptr())
                    .flags(flags)
                    .mode(sys::CREATE_MODE)
                    .build()
            }
            (Op::Fsync, ..) => opcode::Fsync::new(fd).build(),
            _ => return Ok(None),
        };
        Ok(Some(entry.user_data(u64::from(op.id.get()))))
    }

    /// Queues `entry`, submitting first if the queue is full. False if the
    /// kernel still has no room.
    fn queue(&mut self, entry: &Entry) -> bool {
        // SAFETY: every pointer in `entry` stays valid until its completion:
        // arenas never move, and `msgs` lives as long as the ring.
        let pushed = |ring: &mut IoUring| unsafe { ring.submission().push(entry).is_ok() };
        pushed(&mut self.ring) || (self.ring.submit().is_ok() && pushed(&mut self.ring))
    }
}

impl Os for UringOs {
    fn push(&mut self, op: OsOp) {
        let entry = match self.entry(&op) {
            Ok(Some(entry)) => entry,
            Ok(None) => {
                let result = sys::run(&op);
                return self.done.push(OsDone { id: op.id, result });
            }
            Err(e) => {
                return self.done.push(OsDone {
                    id: op.id,
                    result: Err(e),
                });
            }
        };
        if self.queue(&entry) {
            self.in_flight += 1;
        } else {
            drop(
                self.opens
                    .get_mut(usize::from(op.id.index()))
                    .map(core::mem::take),
            );
            self.done.push(OsDone {
                id: op.id,
                result: Err(IoError::QueueFull),
            });
        }
    }

    fn cancel(&mut self, id: OpId) {
        let target = u64::from(id.get());
        let entry = opcode::AsyncCancel::new(target)
            .build()
            .user_data(CANCEL | target);
        // If the SQ is full the cancel is dropped and the operation completes normally.
        self.queue(&entry);
    }

    fn submit(&mut self) {
        let _ = self.ring.submit();
    }

    fn reap(&mut self, done: &mut Vec<OsDone>) {
        done.append(&mut self.done);
        let Self {
            ring,
            opens,
            msgs,
            in_flight,
            closing,
            ..
        } = self;
        for cqe in ring.completion() {
            let data = cqe.user_data();
            if data & CANCEL != 0 {
                continue;
            }
            *in_flight = in_flight.saturating_sub(1);
            let id = OpId::from_raw(data as u32);
            let result = finished(opens, msgs, id, cqe.result());
            done.push(OsDone { id, result });
        }
        if *in_flight == 0 {
            closing.clear();
        }
    }

    fn close(&mut self, fd: OwnedFd) {
        let every = CancelBuilder::fd(Fd(fd.as_raw_fd())).all();
        let entry = opcode::AsyncCancel2::new(every).build().user_data(CANCEL);
        self.queue(&entry);
        let _ = self.ring.submit();
        if self.in_flight > 0 {
            self.closing.push(fd);
        }
    }
}

/// The kernel may still write a peer address into `msgs` or hold descriptors
/// in `opens`/`closing` after the ring closes, so with ops in flight they
/// outlive this.
impl Drop for UringOs {
    fn drop(&mut self) {
        if self.in_flight > 0 {
            core::mem::forget(core::mem::take(&mut self.msgs));
            core::mem::forget(core::mem::take(&mut self.opens));
            core::mem::forget(core::mem::take(&mut self.closing));
        }
    }
}

/// What finished op `id` gives back, from the kernel's result `res`.
fn finished(opens: &mut [NewFd], msgs: &[Msg], id: OpId, res: i32) -> Result<Out, IoError> {
    let index = usize::from(id.index());
    let new_fd = opens.get_mut(index).map(core::mem::take);
    match (res, new_fd) {
        (..0, _) if res == -libc::ECANCELED => Err(IoError::Canceled),
        (..0, _) => {
            let errno = i32::try_from(res.unsigned_abs())
                .ok()
                .and_then(sys::linux)
                .unwrap_or(Errno::EIO);
            Err(IoError::Os(errno))
        }
        (_, Some(NewFd::Accept)) => Ok(Out::Opened {
            // SAFETY: an accept's result is a new descriptor, now owned here.
            fd: unsafe { OwnedFd::from_raw_fd(res) },
            class: Class::Stream,
            peer: msgs
                .get(index)
                .and_then(|m| sys::socket_addr(&m.addr, m.addr_len)),
        }),
        (_, Some(NewFd::Dial(fd, to))) => Ok(Out::Opened {
            fd,
            class: Class::Stream,
            peer: Some(to),
        }),
        (_, Some(NewFd::Open(class))) => Ok(Out::Opened {
            // SAFETY: an open's result is a new descriptor, now owned here.
            fd: unsafe { OwnedFd::from_raw_fd(res) },
            class,
            peer: None,
        }),
        _ => Ok(Out::Len(res as u32)),
    }
}
