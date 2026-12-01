//! Typed ports that systems read and write.
//!
//! A port wraps ring handles and encodes or decodes records of one type. An
//! [`Output`] writes to one ring. An [`Input`] reads from every ring that feeds
//! it, one per producer.

use core::borrow::Borrow;
use core::marker::PhantomData;
use core::ops::Deref;
use core::sync::atomic::{AtomicU32, Ordering};
use std::borrow::Cow;
use std::sync::Arc;

use crate::coordinator::MakeError;
use crate::def::{DefCx, DefError};
use crate::frame::Frame;
use crate::frame_map::{FrameWriteError, FrameWriter, build_frame};
use crate::record::{Bytes, DecodeError, EncodeError, Payload, Record};
use crate::system::{BindCx, InputBinding, OutputBinding, PortDef, Ports};
use metor_fsw_3_ring::{
    NoWake, Notifier, PAYLOAD_ALIGNMENT, ReadError, View, WakeSource, WriteError, Writer, frame_len,
};
use metor_proto::types::Timestamp;

mod readiness;
mod sample;

pub use readiness::InputWake;
pub use sample::Sample;
pub(crate) use sample::SampledInput;

/// Returns the ring capacity needed to hold `depth` records.
///
/// Each record is at most `max_len` bytes. The capacity is a power of two and
/// always fits at least two records. Returns `None` on overflow.
pub fn ring_capacity(max_len: usize, depth: usize) -> Option<usize> {
    // The ring refuses a payload longer than `u32::MAX`.
    u32::try_from(max_len).ok()?;
    checked_frame_len(max_len)?
        .checked_mul(depth.max(2))?
        .checked_next_power_of_two()
}

/// Returns the ring bytes one record of `max_len` bytes takes, or `None` on
/// overflow.
pub(crate) fn checked_frame_len(max_len: usize) -> Option<usize> {
    // `frame_len` overflows for a payload over `usize::MAX - 31`.
    max_len.checked_add(2 * PAYLOAD_ALIGNMENT - 1)?;
    Some(frame_len(max_len))
}

/// An error from writing to an [`Output`].
///
/// When a write returns an error, no record was published.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SendError {
    #[error("record of {len} bytes exceeds the port's {max}")]
    Oversize { len: usize, max: usize },
    #[error(transparent)]
    Encode(EncodeError),
    #[error(transparent)]
    Frame(FrameWriteError),
    #[error(transparent)]
    Ring(WriteError),
}

/// An error from reading an [`Input`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RecvError {
    #[error(transparent)]
    Ring(ReadError),
    #[error(transparent)]
    Decode(DecodeError),
}

/// Rejects a record longer than `max` before it reaches the ring.
fn bounded(bytes: &[u8], max: usize) -> Result<&[u8], SendError> {
    if bytes.len() > max {
        return Err(SendError::Oversize {
            len: bytes.len(),
            max,
        });
    }
    Ok(bytes)
}

/// Publishes records of type `T` to one ring.
///
/// `W` is notified after each write. System outputs use [`NoWake`]. Adapters
/// that feed async inputs use [`Notifier`], so the async system wakes up.
pub struct Output<T: ?Sized, W: WakeSource = NoWake> {
    writer: Writer<W>,
    /// The encode buffer.
    scratch: Box<[u8]>,
    /// The longest record this port accepts.
    ///
    /// For a typed port this is `T::MAX_LEN`. A dynamic port does not know its
    /// record type, so its binding sets the limit.
    max_len: usize,
    /// The count of failed writes, shared with the system's other outputs.
    dropped: Arc<AtomicU32>,
    _t: PhantomData<T>,
}

impl<T: ?Sized, W: WakeSource> core::fmt::Debug for Output<T, W> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Output")
            .field("writer", &self.writer)
            .field("max_len", &self.max_len)
            .field("dropped", &self.dropped.load(Ordering::Relaxed))
            .finish()
    }
}

impl<T: Payload + ?Sized, W: WakeSource> Output<T, W> {
    /// Encodes `value` and publishes it as one record.
    ///
    /// A failure is counted as well as returned.
    pub fn write(&mut self, value: &T) -> Result<(), SendError> {
        let written = self.encode_write(value);
        self.counted(written)
    }

    fn encode_write(&mut self, value: &T) -> Result<(), SendError> {
        let bytes = value.encode(&mut self.scratch).map_err(SendError::Encode)?;
        let bytes = bounded(bytes, self.max_len)?;
        self.writer.try_write(bytes).map_err(SendError::Ring)
    }

    /// Counts a failed write and returns `result` unchanged.
    ///
    /// The count saturates instead of wrapping.
    fn counted(&self, result: Result<(), SendError>) -> Result<(), SendError> {
        if result.is_err() {
            let _ = self
                .dropped
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1));
        }
        result
    }
}

impl<T: Frame, W: WakeSource> Output<T, W> {
    /// Publishes `fixed` with the `FrameMap` entries `build` writes.
    ///
    /// A failure is counted as well as returned.
    pub fn write_with(
        &mut self,
        fixed: &T,
        build: impl FnOnce(&mut FrameWriter<'_, T>) -> Result<(), FrameWriteError>,
    ) -> Result<(), SendError> {
        const {
            assert!(
                <T as metor_component::AsVTable>::DYNAMIC,
                "write_with is only for dynamic frames with `#[frame(max_len = ...)]`"
            );
        }
        let written = self.build_write(fixed, build);
        self.counted(written)
    }

    fn build_write(
        &mut self,
        fixed: &T,
        build: impl FnOnce(&mut FrameWriter<'_, T>) -> Result<(), FrameWriteError>,
    ) -> Result<(), SendError> {
        let len = build_frame(fixed, &mut self.scratch, build).map_err(SendError::Frame)?;
        let bytes = bounded(&self.scratch[..len], self.max_len)?;
        self.writer.try_write(bytes).map_err(SendError::Ring)
    }
}

impl<T: Record + ?Sized, W: WakeSource> Output<T, W> {
    /// Creates an output that writes through `writer`.
    ///
    /// A record type that needs more alignment than the ring provides fails to
    /// compile.
    pub fn new(writer: Writer<W>) -> Self {
        Self::counting(writer, Arc::default())
    }

    /// Creates an output that counts its failed writes in `dropped`.
    pub fn counting(writer: Writer<W>, dropped: Arc<AtomicU32>) -> Self {
        const {
            assert!(
                T::ALIGN <= PAYLOAD_ALIGNMENT,
                "record aligned above ring payloads"
            )
        };
        Self {
            writer,
            scratch: vec![0; T::SCRATCH_LEN].into_boxed_slice(),
            max_len: T::MAX_LEN,
            dropped,
            _t: PhantomData,
        }
    }

    /// Returns the definition of an output port called `name`.
    ///
    /// The record's schema is rooted at `cx.port_path(name)`.
    pub fn def(cx: &DefCx<'_>, name: impl Into<Cow<'static, str>>) -> PortDef {
        let name = name.into();
        PortDef {
            schema: T::schema_with_root(&cx.port_path(&name)),
            name,
            record: T::NAME.into(),
            id: T::ID,
            max_len: T::MAX_LEN,
            alignment: T::ALIGN,
            depth: T::DEPTH,
            layout: T::layout(),
        }
    }
}

impl<W: WakeSource> Output<Bytes, W> {
    /// Creates a dynamic output that writes raw bytes.
    ///
    /// Records longer than `max_len` are rejected.
    pub fn with_max_len(writer: Writer<W>, max_len: usize) -> Self {
        Self::with_dropped_counter(writer, max_len, Arc::default())
    }

    /// Creates a dynamic output that counts its failed writes in `dropped`.
    pub fn with_dropped_counter(
        writer: Writer<W>,
        max_len: usize,
        dropped: Arc<AtomicU32>,
    ) -> Self {
        Self {
            writer,
            scratch: Box::default(),
            max_len,
            dropped,
            _t: PhantomData,
        }
    }
}

/// Reads records of type `T` from every producer feeding one port.
///
/// Each producer writes its own ring, and the input holds one view per ring.
/// `W` is what those views wait on. An async input wakes when any producer
/// writes, whether the producers share one [`Notifier`] or each have their own.
pub struct Input<T: ?Sized, W: InputWake = NoWake> {
    views: Vec<View<W>>,
    waiters: W::Waiters,
    _t: PhantomData<T>,
}

impl<T: ?Sized, W: InputWake> core::fmt::Debug for Input<T, W> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Input")
            .field("views", &self.views)
            .finish()
    }
}

impl<T: Payload + ?Sized, W: InputWake> Input<T, W> {
    /// Creates an input that reads from `views`, one per producer.
    ///
    /// A record type that needs more alignment than the ring provides fails to
    /// compile.
    pub fn new(views: Vec<View<W>>) -> Self {
        const {
            assert!(
                T::ALIGN <= PAYLOAD_ALIGNMENT,
                "record aligned above ring payloads"
            )
        };
        Self {
            waiters: W::waiters(&views),
            views,
            _t: PhantomData,
        }
    }

    /// Reads every unread record.
    ///
    /// Producers are read one at a time, in the order they were bound.
    pub fn drain(&mut self) -> impl Iterator<Item = Result<T::Read<'_>, RecvError>> + '_ {
        self.views.iter_mut().flat_map(|view| {
            view.drain().map(|record| {
                let bytes = record.map_err(RecvError::Ring)?;
                T::decode(bytes).map_err(RecvError::Decode)
            })
        })
    }

    /// Returns the newest unread record across all producers.
    ///
    /// Records are compared by timestamp. On a tie, or when records have no
    /// timestamp, the earliest-bound producer wins. Older records are skipped.
    /// The returned record stays unread, so the next call returns it again
    /// until a newer one arrives.
    pub fn latest(&mut self) -> Result<Option<Latest<'_, T>>, RecvError> {
        let mut best: Option<(Option<Timestamp>, T::Read<'_>)> = None;
        for view in self.views.iter_mut() {
            let Some(bytes) = view.try_latest().map_err(RecvError::Ring)? else {
                continue;
            };
            let value = T::decode(bytes).map_err(RecvError::Decode)?;
            let stamp = value.borrow().timestamp();
            if best.as_ref().is_none_or(|(b, _)| stamp > *b) {
                best = Some((stamp, value));
            }
        }
        Ok(best.map(|(_, decoded)| Latest { decoded }))
    }

    /// Whether any producer has an unread record.
    #[cfg(feature = "host")]
    pub(crate) fn has_record(&mut self) -> bool {
        self.ready().is_ok_and(|ready| ready.is_some())
    }

    /// Returns the index of the first producer with an unread record, or
    /// `ReadError` if any producer ring is corrupt.
    ///
    /// Deferred drain consumption is applied first.
    fn ready(&mut self) -> Result<Option<usize>, ReadError> {
        for (index, view) in self.views.iter_mut().enumerate() {
            if view.try_has_record()? {
                return Ok(Some(index));
            }
        }
        Ok(None)
    }
}

impl<T: Record + ?Sized, W: InputWake> Input<T, W> {
    /// Returns the definition of an input port called `name`.
    pub fn def(cx: &DefCx<'_>, name: impl Into<Cow<'static, str>>) -> PortDef {
        Output::<T>::def(cx, name)
    }
}

impl<T: Payload + ?Sized> Input<T, Notifier> {
    /// Waits for the next record and reads it.
    ///
    /// If several producers have records, the earliest-bound one is read first.
    /// Never resolves on a port with no producer.
    pub async fn next(&mut self) -> Result<T::Read<'_>, RecvError> {
        let index = readiness::wait(self).await.map_err(RecvError::Ring)?;
        // PANIC Safety: `ready` located a record on this view and nothing
        // consumed it since; the view is this port's alone.
        let bytes = self.views[index]
            .drain()
            .next()
            .expect("a located record")
            .map_err(RecvError::Ring)?;
        T::decode(bytes).map_err(RecvError::Decode)
    }
}

/// Inputs for a system whose ports are listed in config instead of code.
///
/// Records arrive as raw bytes, undecoded. Each port comes with the definition
/// computed from the config, so the system can tell what it carries.
#[derive(Debug)]
pub struct DynInputs<W: InputWake = NoWake> {
    ports: Vec<(PortDef, Input<Bytes, W>)>,
}

impl<W: InputWake> DynInputs<W> {
    /// Creates one input per binding, each with its port's definition.
    pub fn new(inputs: Vec<InputBinding<W>>) -> Self {
        let ports = inputs
            .into_iter()
            .map(|b| (b.def, Input::new(b.views)))
            .collect();
        Self { ports }
    }

    /// Returns each port's definition alongside its input.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&PortDef, &mut Input<Bytes, W>)> {
        self.ports.iter_mut().map(|(def, input)| (&*def, input))
    }

    /// Returns port `index`'s definition and input.
    pub fn get_mut(&mut self, index: usize) -> Option<(&PortDef, &mut Input<Bytes, W>)> {
        self.ports.get_mut(index).map(|(def, input)| (&*def, input))
    }

    /// Returns each port's index, definition, and input, from port `start`
    /// to the last and then from the first.
    #[cfg(feature = "host")]
    pub(crate) fn iter_mut_from(
        &mut self,
        start: usize,
    ) -> impl Iterator<Item = (usize, &PortDef, &mut Input<Bytes, W>)> {
        let start = start.min(self.ports.len());
        let (head, tail) = self.ports.split_at_mut(start);
        let tail = tail
            .iter_mut()
            .enumerate()
            .map(move |(i, p)| (start + i, p));
        tail.chain(head.iter_mut().enumerate())
            .map(|(index, (def, input))| (index, &*def, input))
    }
}

impl DynInputs<Notifier> {
    /// Waits until any port has a record.
    ///
    /// Never resolves while no port has a producer.
    pub async fn any_ready(&mut self) {
        readiness::wait(self).await;
    }
}

impl<W: InputWake> Ports<InputBinding<W>> for DynInputs<W> {
    fn defs(cx: &DefCx<'_>) -> Result<Vec<PortDef>, DefError> {
        cx.dyn_input_defs(&[])
    }

    fn bind(inputs: Vec<InputBinding<W>>, _cx: &BindCx) -> Result<Self, MakeError> {
        Ok(Self::new(inputs))
    }

    fn takes_config_ports() -> bool {
        true
    }
}

/// Outputs for a system whose ports are listed in config instead of code.
#[derive(Debug)]
pub struct DynOutputs<W: WakeSource = NoWake> {
    ports: Vec<(PortDef, Output<Bytes, W>)>,
}

impl<W: WakeSource> DynOutputs<W> {
    /// Creates the outputs, counting their failed writes in `dropped`.
    pub fn new(outputs: Vec<OutputBinding<W>>, dropped: &Arc<AtomicU32>) -> Self {
        let ports = outputs
            .into_iter()
            .map(|b| {
                let output = Output::with_dropped_counter(b.writer, b.def.max_len, dropped.clone());
                (b.def, output)
            })
            .collect();
        Self { ports }
    }

    /// Returns each port's definition alongside its output.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&PortDef, &mut Output<Bytes, W>)> {
        self.ports.iter_mut().map(|(def, output)| (&*def, output))
    }

    /// Returns port `index`'s definition and output.
    pub fn get_mut(&mut self, index: usize) -> Option<(&PortDef, &mut Output<Bytes, W>)> {
        self.ports
            .get_mut(index)
            .map(|(def, output)| (&*def, output))
    }
}

impl<W: WakeSource> Ports<OutputBinding<W>> for DynOutputs<W> {
    fn defs(cx: &DefCx<'_>) -> Result<Vec<PortDef>, DefError> {
        cx.dyn_output_defs(&[])
    }

    fn bind(outputs: Vec<OutputBinding<W>>, _cx: &BindCx) -> Result<Self, MakeError> {
        Ok(Self::new(outputs, &Arc::default()))
    }

    fn takes_config_ports() -> bool {
        true
    }
}

/// The newest record, returned by [`Input::latest`].
///
/// It derefs to the decoded record.
pub struct Latest<'a, T: Payload + ?Sized + 'a> {
    decoded: T::Read<'a>,
}

impl<T: Payload + core::fmt::Debug + ?Sized> core::fmt::Debug for Latest<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("Latest").field(&&**self).finish()
    }
}

impl<'a, T: Payload + ?Sized> Latest<'a, T> {
    /// Returns the decoded record.
    ///
    /// A frame is borrowed from the ring. A message is decoded into an owned value.
    pub fn into_inner(self) -> T::Read<'a> {
        self.decoded
    }
}

impl<T: Payload + ?Sized> Deref for Latest<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.decoded.borrow()
    }
}

#[cfg(kani)]
mod proofs {
    use super::{SendError, bounded, ring_capacity};

    /// A bounded slice is never longer than the bound.
    #[kani::proof]
    fn test_bounded_slice_length() {
        let len: usize = kani::any();
        let max: usize = kani::any();
        kani::assume(len <= 64);
        let bytes = [0u8; 64];
        match bounded(&bytes[..len], max) {
            Ok(slice) => assert!(slice.len() <= max),
            Err(SendError::Oversize { len: l, max: m }) => assert!(l > m),
            Err(_) => unreachable!(),
        }
    }

    /// A capacity always holds two records of the largest size the ring's
    /// 32-bit length field can address.
    #[kani::proof]
    fn test_capacity_fits_two_records() {
        let max_size: u32 = kani::any();
        let depth: usize = kani::any();
        let max_size = max_size as usize;
        if let Some(capacity) = ring_capacity(max_size, depth) {
            assert!(capacity.is_power_of_two());
            assert!(capacity >= 2 * metor_fsw_3_ring::frame_len(max_size));
        }
    }
}

#[cfg(test)]
mod tests {
    use metor_fsw_3_ring::{Config, NoWake, RingBuffer, WriteError};
    use metor_proto::types::Timestamp;
    use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

    use super::*;
    use crate::record::{DecodeError, EncodeError};
    use crate::tests::utils::{Fixed, Imu, Note, Stamped, input, output, pair, ring};
    use crate::{Frame, Record};

    #[derive(Frame, IntoBytes, Immutable, KnownLayout, FromBytes, Debug)]
    #[repr(C, align(16))]
    struct Aligned {
        #[frame(timestamp)]
        timestamp: Timestamp,
        value: u64,
    }

    #[test]
    fn test_aligned_frames_wrap() {
        let ring = RingBuffer::create_in_memory(Config {
            capacity: 128,
            max_readers: 1,
        })
        .expect("a valid ring config");
        let mut output = output::<Aligned>(&ring);
        let mut input = input::<Aligned>(&ring);
        for value in 0..20 {
            output
                .write(&Aligned {
                    timestamp: Timestamp(value as i64),
                    value,
                })
                .expect("ring has room");
            let frame = input.latest().expect("aligned record").expect("record");
            assert_eq!(frame.value, value);
        }
    }

    /// Two one-reader rings of `depth` `T` records feeding one input.
    fn fan_in<T: Record + ?Sized>(
        depth: usize,
    ) -> (RingBuffer, RingBuffer, Output<T>, Output<T>, Input<T>) {
        let (left, right) = (ring::<T>(depth, 1), ring::<T>(depth, 1));
        let (a, b) = (output(&left), output(&right));
        let views = [&left, &right].map(|ring| ring.view(NoWake).expect("free slot"));
        (left, right, a, b, Input::new(views.into()))
    }

    #[test]
    fn test_ring_capacity() {
        let capacity = ring_capacity(64, 1).expect("valid capacity");
        assert!(capacity.is_power_of_two());
        assert!(capacity >= 2 * frame_len(64));
        assert!(ring_capacity(usize::MAX, 4).is_none());
        if let Ok(size) = usize::try_from(1u64 << 40) {
            assert!(ring_capacity(size, 4).is_none());
        }
        #[cfg(target_pointer_width = "32")]
        assert!(ring_capacity(u32::MAX as usize, 4).is_none());
        assert!(ring_capacity(1 << 30, usize::MAX).is_none());
    }

    #[test]
    fn test_only_messages_hold_scratch() {
        let (_frames, frame, _) = pair::<Imu>(4);
        assert!(frame.scratch.is_empty());
        let (_notes, note, _) = pair::<Note>(4);
        assert_eq!(note.scratch.len(), Note::MAX_LEN);
    }

    #[test]
    fn test_write_then_latest() {
        let (_ring, mut out, mut input) = pair::<Imu>(4);
        out.write(&Imu::new(7, 42.0)).expect("ring has room");
        let got = input.latest().expect("valid record").expect("one record");
        assert_eq!(got.sample, 42.0);
        assert_eq!(got.timestamp, Timestamp(7));
    }

    #[test]
    fn test_latest_repeats_pinned_record() {
        let (_ring, mut out, mut input) = pair::<Imu>(4);
        out.write(&Imu::new(1, 1.0)).expect("ring has room");
        assert_eq!(input.latest().expect("valid").expect("record").sample, 1.0);
        assert_eq!(input.latest().expect("valid").expect("record").sample, 1.0);
    }

    #[test]
    fn test_drain_record_order() {
        let (_ring, mut out, mut input) = pair::<Imu>(8);
        for i in 0..3 {
            out.write(&Imu::new(i, i as f64)).expect("ring has room");
        }
        let seen = input
            .drain()
            .flat_map(|r| r.ok())
            .map(|r| r.sample)
            .collect::<Vec<_>>();
        assert_eq!(seen, vec![0.0, 1.0, 2.0]);
        let seen = input.drain().collect::<Vec<_>>();
        assert!(seen.is_empty());
    }

    #[test]
    fn test_latest_selects_newest_producer() {
        let (_l, _r, mut a, mut b, mut input) = fan_in::<Imu>(4);
        a.write(&Imu::new(9, 1.0)).expect("ring has room");
        b.write(&Imu::new(3, 2.0)).expect("ring has room");
        assert_eq!(input.latest().expect("valid").expect("record").sample, 1.0);

        b.write(&Imu::new(11, 3.0)).expect("ring has room");
        assert_eq!(input.latest().expect("valid").expect("record").sample, 3.0);
    }

    #[test]
    fn test_latest_timestamp_tie() {
        let (_l, _r, mut a, mut b, mut input) = fan_in::<Imu>(4);
        a.write(&Imu::new(5, 1.0)).expect("ring has room");
        b.write(&Imu::new(5, 2.0)).expect("ring has room");
        assert_eq!(input.latest().expect("valid").expect("record").sample, 1.0);
    }

    #[test]
    fn test_drain_producer_order() {
        let (_l, _r, mut a, mut b, mut input) = fan_in::<Imu>(8);
        b.write(&Imu::new(0, 10.0)).expect("ring has room");
        a.write(&Imu::new(1, 1.0)).expect("ring has room");
        a.write(&Imu::new(2, 2.0)).expect("ring has room");
        let seen = input
            .drain()
            .flat_map(|r| r.ok())
            .map(|r| r.sample)
            .collect::<Vec<_>>();
        assert_eq!(seen, vec![1.0, 2.0, 10.0]);
    }

    #[test]
    fn test_unconnected_input() {
        let mut input = Input::<Imu>::new(Vec::new());
        assert!(input.latest().expect("valid").is_none());
        assert_eq!(input.drain().count(), 0);
    }

    #[test]
    fn test_full_ring_blocks() {
        let ring = RingBuffer::create_in_memory(Config {
            capacity: 64,
            max_readers: 1,
        })
        .expect("a valid ring config");
        let mut out = output(&ring);
        let mut input = input::<Imu>(&ring);
        out.write(&Imu::new(0, 0.0)).expect("ring has room");
        let pinned = input.latest().expect("valid").expect("record");
        assert_eq!(pinned.sample, 0.0);
        // Two 32-byte records fill the ring.
        out.write(&Imu::new(1, 1.0)).expect("ring has room");
        assert_eq!(
            out.write(&Imu::new(2, 2.0)),
            Err(SendError::Ring(WriteError::WouldBlock))
        );
    }

    #[test]
    fn test_full_ring_write_counts() {
        let ring = RingBuffer::create_in_memory(Config {
            capacity: 64,
            max_readers: 1,
        })
        .expect("a valid ring config");
        let dropped = Arc::new(AtomicU32::new(0));
        let writer = ring.writer(NoWake).expect("free writer");
        let mut out = Output::<Imu>::counting(writer, dropped.clone());
        let _input = input::<Imu>(&ring);
        out.write(&Imu::new(0, 0.0)).expect("ring has room");
        out.write(&Imu::new(1, 1.0)).expect("ring has room");
        assert_eq!(dropped.load(Ordering::Relaxed), 0);
        assert_eq!(
            out.write(&Imu::new(2, 2.0)),
            Err(SendError::Ring(WriteError::WouldBlock))
        );
        assert_eq!(dropped.load(Ordering::Relaxed), 1);
        dropped.store(u32::MAX, Ordering::Relaxed);
        assert!(out.write(&Imu::new(3, 3.0)).is_err());
        assert_eq!(dropped.load(Ordering::Relaxed), u32::MAX, "saturates");
    }

    #[test]
    fn test_oversize_write_counts() {
        let ring = ring::<Imu>(8, 1);
        let dropped = Arc::new(AtomicU32::new(0));
        let writer = ring.writer(NoWake).expect("free writer");
        let mut out = Output::with_dropped_counter(writer, 4, dropped.clone());
        assert_eq!(
            out.write(&[0; 5]),
            Err(SendError::Oversize { len: 5, max: 4 })
        );
        assert_eq!(dropped.load(Ordering::Relaxed), 1);
        out.write(&[0; 4]).expect("fits");
        assert_eq!(dropped.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn test_reject_short_record() {
        let ring = ring::<Imu>(4, 1);
        let mut writer = ring.writer(NoWake).expect("free writer");
        let mut input = input::<Imu>(&ring);
        writer.try_write(&[0u8; 4]).expect("ring has room");
        assert_eq!(
            input.latest().err(),
            Some(RecvError::Decode(DecodeError::Truncated))
        );
        assert_eq!(
            input.drain().next().unwrap().err(),
            Some(RecvError::Decode(DecodeError::Truncated))
        );
    }

    thread_local! {
        static DECODES: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
    }

    struct Counted(Stamped);

    impl Payload for Counted {
        type Read<'a> = Self;

        fn encode<'a>(&'a self, buf: &'a mut [u8]) -> Result<&'a [u8], EncodeError> {
            self.0.encode(buf)
        }

        fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
            DECODES.set(DECODES.get() + 1);
            Stamped::decode(bytes).map(Self)
        }

        fn timestamp(&self) -> Option<Timestamp> {
            self.0.timestamp()
        }
    }

    impl Record for Counted {
        const NAME: &'static str = "counted";
        const MAX_LEN: usize = Stamped::MAX_LEN;

        fn schema_with_root(_root: &str) -> crate::record::RecordSchema {
            Stamped::schema()
        }
    }

    #[test]
    fn test_latest_decodes_once() {
        let (_l, _r, mut a, mut b, mut input) = fan_in::<Counted>(4);
        DECODES.set(0);
        assert!(input.latest().expect("empty input").is_none());
        assert_eq!(DECODES.get(), 0);
        for (out, at) in [(&mut a, 1), (&mut b, 2)] {
            out.write(&Counted(Stamped {
                at: Timestamp(at),
                text: "sample".into(),
            }))
            .expect("fits");
        }
        let latest = input.latest().expect("valid").expect("record");
        assert_eq!(DECODES.get(), 2);
        assert_eq!(latest.0.at, Timestamp(2));
        assert!(core::ptr::eq(&*latest, &*latest));
        let owned: Counted = latest.into_inner();
        assert_eq!(owned.0.text, "sample");
        assert_eq!(DECODES.get(), 2);
    }

    #[test]
    fn test_latest_into_inner_borrows_frame() {
        let (_ring, mut out, mut input) = pair::<Imu>(4);
        out.write(&Imu::new(1, 2.0)).expect("fits");
        let frame: &Imu = input.latest().expect("valid").expect("record").into_inner();
        assert_eq!(frame.sample, 2.0);
        out.write(&Imu::new(2, 3.0)).expect("fits");
        assert_eq!(frame.sample, 2.0);
    }

    #[test]
    fn test_latest_stamped_message_order() {
        let (_l, _r, mut a, mut b, mut input) = fan_in::<Stamped>(4);
        a.write(&Stamped {
            at: Timestamp(9),
            text: "a".into(),
        })
        .expect("fits");
        b.write(&Stamped {
            at: Timestamp(3),
            text: "b".into(),
        })
        .expect("fits");
        assert_eq!(input.latest().unwrap().unwrap().text, "a");
        b.write(&Stamped {
            at: Timestamp(11),
            text: "b2".into(),
        })
        .expect("fits");
        let newest = input.latest().unwrap().unwrap();
        assert_eq!(newest.text, "b2");
        assert_eq!(newest.at, Timestamp(11));
    }

    #[test]
    fn test_latest_unstamped_message_order() {
        let (_l, _r, mut a, mut b, mut input) = fan_in::<Fixed>(4);
        b.write(&Fixed { a: 2, b: 0.0 }).expect("fits");
        a.write(&Fixed { a: 1, b: 0.0 }).expect("fits");
        assert_eq!(input.latest().unwrap().unwrap().a, 1);
    }

    #[derive(Frame, IntoBytes, Immutable, KnownLayout, FromBytes)]
    #[frame(name = "procs", max_len = 256)]
    #[repr(C)]
    struct Procs {
        #[frame(timestamp)]
        timestamp: Timestamp,
        cpu: crate::FrameMap<u32, u64>,
    }

    const PROCS: Procs = Procs {
        timestamp: Timestamp(1),
        cpu: crate::FrameMap::EMPTY,
    };

    fn write_procs(out: &mut Output<Procs>, n: u32) -> Result<(), SendError> {
        out.write_with(&PROCS, |w| {
            w.map(
                |f| &f.cpu,
                n as usize,
                |m| {
                    for pid in 0..n {
                        m.insert(pid, &u64::from(pid * 10))?;
                    }
                    Ok(())
                },
            )
        })
    }

    #[test]
    fn test_write_with_round_trip() {
        let (_ring, mut out, mut input) = pair::<Procs>(4);
        write_procs(&mut out, 3).expect("fits");
        let latest = input
            .latest()
            .expect("reads")
            .expect("a record")
            .into_inner();
        let cpu: Vec<_> = latest
            .map(|f| &f.cpu)
            .iter()
            .map(|(k, v)| (k, *v))
            .collect();
        assert_eq!(cpu, vec![(0, 0), (1, 10), (2, 20)]);
    }

    #[test]
    fn test_write_with_oversize_counts() {
        let (_ring, mut out, mut input) = pair::<Procs>(4);
        assert_eq!(
            write_procs(&mut out, 100),
            Err(SendError::Frame(FrameWriteError::Oversize { max: 256 }))
        );
        assert_eq!(out.dropped.load(Ordering::Relaxed), 1);
        assert_eq!(input.drain().count(), 0);
    }

    #[test]
    fn test_message_round_trip() {
        let (_ring, mut out, mut input) = pair::<Note>(4);
        out.write(&Note { text: "hi".into() }).expect("fits");
        out.write(&Note {
            text: "there".into(),
        })
        .expect("fits");
        let seen: Vec<Note> = input.drain().map(|r| r.expect("decodes")).collect();
        assert_eq!(seen[0].text, "hi");
        assert_eq!(seen[1].text, "there");
        assert_eq!(input.drain().count(), 0);
    }

    #[test]
    fn test_oversize_message_preserves_ring() {
        let (_ring, mut out, mut input) = pair::<Note>(4);
        let long = Note {
            text: "x".repeat(100),
        };
        assert_eq!(
            out.write(&long),
            Err(SendError::Encode(EncodeError::Oversize {
                len: 101,
                max: 64
            }))
        );
        assert_eq!(input.drain().count(), 0);
    }

    #[test]
    fn test_drain_skips_corrupt_record() {
        let ring = ring::<Fixed>(4, 1);
        let mut writer = ring.writer(NoWake).expect("free writer");
        let mut input = input::<Fixed>(&ring);
        let mut buf = [0u8; 16];
        let good = Fixed { a: 1, b: 2.0 };
        writer.try_write(&[0xff; 3]).expect("ring has room");
        writer
            .try_write(good.encode(&mut buf).expect("fits"))
            .expect("ring has room");
        let seen: Vec<_> = input.drain().collect();
        assert_eq!(
            seen,
            vec![Err(RecvError::Decode(DecodeError::Codec)), Ok(good)]
        );
    }

    #[test]
    fn test_drain_frames_and_messages() {
        let (_ring, mut out, mut input) = pair::<Imu>(4);
        out.write(&Imu::new(1, 1.0)).expect("ring has room");
        let borrowed: Option<&Imu> = input.drain().next().map(|r| r.expect("decodes"));
        assert_eq!(borrowed.map(|f| f.sample), Some(1.0));

        let (_ring, mut out, mut input) = pair::<Fixed>(4);
        out.write(&Fixed { a: 3, b: 0.5 }).expect("fits");
        let owned: Option<Fixed> = input.drain().next().map(|r| r.expect("decodes"));
        assert_eq!(owned, Some(Fixed { a: 3, b: 0.5 }));
    }

    #[test]
    fn test_failed_encode_returns_scratch() {
        let (_ring, mut out, mut input) = pair::<Note>(4);
        let long = Note {
            text: "x".repeat(100),
        };
        assert!(matches!(out.write(&long), Err(SendError::Encode(_))));
        out.write(&Note { text: "ok".into() })
            .expect("scratch is back");
        assert_eq!(input.drain().count(), 1);
    }

    /// A postcard record whose `encode` can panic.
    struct Hostile {
        text: String,
        panics: bool,
    }

    impl Hostile {
        fn new(text: &str) -> Self {
            Self {
                text: text.into(),
                panics: false,
            }
        }
    }

    impl Payload for Hostile {
        type Read<'a> = Self;

        fn encode<'a>(&'a self, buf: &'a mut [u8]) -> Result<&'a [u8], EncodeError> {
            if self.panics {
                panic!("encode failed");
            }
            crate::record::postcard::encode(&self.text, buf)
        }

        fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
            let text: String = crate::record::postcard::decode(bytes)?;
            Ok(Self::new(&text))
        }
    }

    impl Record for Hostile {
        const NAME: &'static str = "hostile";
        const MAX_LEN: usize = 64;

        fn schema_with_root(_root: &str) -> crate::record::RecordSchema {
            Note::schema()
        }
    }

    fn texts(input: &mut Input<Hostile>) -> Vec<String> {
        input.drain().map(|r| r.expect("decodes").text).collect()
    }

    #[test]
    fn test_panicking_encode_returns_scratch() {
        let (_ring, mut out, mut input) = pair::<Hostile>(4);
        let bad = Hostile {
            panics: true,
            ..Hostile::new("bad")
        };
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| out.write(&bad)));
        assert!(caught.is_err());
        out.write(&Hostile::new("after")).expect("scratch is back");
        assert_eq!(texts(&mut input), ["after"]);
    }
}

#[cfg(all(test, feature = "host"))]
mod async_tests {
    use core::future::Future;
    use core::task::{Context, Poll};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Wake, Waker};

    use futures_lite::future::poll_once;
    use metor_fsw_3_ring::{Notifier, RingBuffer};

    use super::*;
    use crate::system::InputBinding;
    use crate::tests::utils::{Imu, ring};

    #[derive(Default)]
    struct Woken(AtomicBool);

    impl Wake for Woken {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    /// A waker that records being woken in the flag beside it.
    fn waker() -> (Arc<Woken>, Waker) {
        let woken = Arc::new(Woken::default());
        (woken.clone(), Waker::from(woken))
    }

    type WokenInputs = (
        [RingBuffer; 2],
        [Output<Imu, Notifier>; 2],
        Input<Imu, Notifier>,
    );

    fn independently_woken() -> WokenInputs {
        let (left, a, first) = woken(&Notifier::default());
        let (right, b, second) = woken(&Notifier::default());
        let views = first.views.into_iter().chain(second.views).collect();
        let input = Input::new(views);
        ([left, right], [a, b], input)
    }

    /// One ring holding four `Imu` records, woken through `wake`.
    fn woken(wake: &Notifier) -> (RingBuffer, Output<Imu, Notifier>, Input<Imu, Notifier>) {
        let ring = ring::<Imu>(4, 1);
        let out = Output::new(ring.writer(wake.clone()).expect("free writer"));
        let input = Input::new(vec![ring.view(wake.clone()).expect("free slot")]);
        (ring, out, input)
    }

    #[stellarator::test]
    async fn test_next_waits_for_record() {
        let wake = Notifier::default();
        let (_ring, mut out, mut input) = woken(&wake);
        assert!(poll_once(input.next()).await.is_none());
        out.write(&Imu::new(1, 1.0)).expect("ring has room");
        out.write(&Imu::new(2, 2.0)).expect("ring has room");
        assert_eq!(input.next().await.expect("record").sample, 1.0);
        assert_eq!(input.next().await.expect("record").sample, 2.0);
        assert!(poll_once(input.next()).await.is_none());
    }

    #[stellarator::test]
    async fn test_next_without_producer() {
        let mut input = Input::<Imu, Notifier>::new(Vec::new());
        assert!(poll_once(input.next()).await.is_none());
    }

    #[test]
    fn test_next_wakes_per_producer() {
        let (_rings, mut outputs, mut input) = independently_woken();
        let (woken, waker) = waker();
        let mut cx = Context::from_waker(&waker);

        for at in [1, 0, 1, 0] {
            let mut next = core::pin::pin!(input.next());
            assert!(next.as_mut().poll(&mut cx).is_pending());
            woken.0.store(false, Ordering::SeqCst);
            outputs[at].write(&Imu::new(1, at as f64)).expect("room");
            assert!(woken.0.load(Ordering::SeqCst));
            let Poll::Ready(Ok(record)) = next.as_mut().poll(&mut cx) else {
                panic!("the notified producer has a record")
            };
            assert_eq!(record.sample, at as f64);
        }
    }

    #[test]
    fn test_next_cancel_and_retry() {
        let (_rings, mut outputs, mut input) = independently_woken();
        let wakes: Vec<_> = input.views.iter().map(|view| view.wake().clone()).collect();
        let (woken, waker) = waker();
        let mut cx = Context::from_waker(&waker);
        {
            let mut next = core::pin::pin!(input.next());
            assert!(next.as_mut().poll(&mut cx).is_pending());
        }
        for wake in &wakes {
            wake.notify();
        }
        assert!(!woken.0.load(Ordering::SeqCst));

        let mut next = core::pin::pin!(input.next());
        assert!(next.as_mut().poll(&mut cx).is_pending());
        outputs[1].write(&Imu::new(1, 7.0)).expect("room");
        assert!(woken.0.load(Ordering::SeqCst));
        assert!(matches!(next.as_mut().poll(&mut cx), Poll::Ready(Ok(_))));
    }

    #[test]
    fn test_empty_notification_rearms_waiter() {
        let wake = Notifier::default();
        let (_ring, mut output, mut input) = woken(&wake);
        let (woken, waker) = waker();
        let mut cx = Context::from_waker(&waker);
        let mut next = core::pin::pin!(input.next());
        assert!(next.as_mut().poll(&mut cx).is_pending());
        wake.notify();
        woken.0.store(false, Ordering::SeqCst);
        assert!(next.as_mut().poll(&mut cx).is_pending());
        assert!(
            woken.0.load(Ordering::SeqCst),
            "rearming schedules another poll"
        );
        assert!(next.as_mut().poll(&mut cx).is_pending());
        woken.0.store(false, Ordering::SeqCst);
        output.write(&Imu::new(1, 7.0)).expect("room");
        assert!(woken.0.load(Ordering::SeqCst));
        assert!(matches!(next.as_mut().poll(&mut cx), Poll::Ready(Ok(_))));
    }

    #[stellarator::test]
    async fn test_next_consumes_corrupt_record() {
        let (_ring, mut output, mut input) = woken(&Notifier::default());
        output.writer.try_write(&[0]).expect("room");
        assert!(matches!(input.next().await, Err(RecvError::Decode(_))));
        output.write(&Imu::new(2, 7.0)).expect("room");
        assert_eq!(input.next().await.expect("valid record").sample, 7.0);
    }

    #[stellarator::test]
    async fn test_write_wakes_port_across_threads() {
        let wake = Notifier::default();
        let (ring, out, mut input) = woken(&wake);
        drop(out);
        let writer = std::thread::spawn(move || {
            std::thread::sleep(core::time::Duration::from_millis(20));
            let mut out = Output::<Imu, _>::new(ring.writer(wake).expect("free writer"));
            out.write(&Imu::new(7, 7.0)).expect("ring has room");
            ring
        });
        assert_eq!(input.next().await.expect("record").sample, 7.0);
        let _ring = writer.join().expect("the writer thread finished");
    }

    #[stellarator::test]
    async fn test_any_ready_waits_for_record() {
        let wake = Notifier::default();
        let (_left, mut a, _) = woken(&wake);
        let (right, _, _) = woken(&wake);
        let mut inputs = DynInputs::<Notifier>::new(vec![
            InputBinding {
                def: Input::<Imu>::def(&DefCx::empty(), "a.imu"),
                views: Vec::new(),
            },
            InputBinding {
                def: Input::<Imu>::def(&DefCx::empty(), "b.imu"),
                views: vec![right.view(wake.clone()).expect("free slot")],
            },
        ]);
        assert!(poll_once(inputs.any_ready()).await.is_none());
        a.write(&Imu::new(1, 1.0)).expect("ring has room");
        // The record was written to a ring that no port reads, so nothing is ready.
        assert!(poll_once(inputs.any_ready()).await.is_none());
        let mut out = Output::<Imu, _>::new(right.writer(wake).expect("free writer"));
        out.write(&Imu::new(2, 2.0)).expect("ring has room");
        inputs.any_ready().await;
        let seen: Vec<_> = inputs
            .iter_mut()
            .flat_map(|(def, input)| input.drain().map(move |r| (def.name.to_string(), r)))
            .map(|(name, bytes)| (name, bytes.expect("bytes").len()))
            .collect();
        assert_eq!(seen, vec![("b.imu".to_string(), Imu::MAX_LEN)]);
    }

    #[stellarator::test]
    async fn test_any_ready_without_producers() {
        let mut empty = DynInputs::<Notifier>::new(Vec::new());
        assert!(poll_once(empty.any_ready()).await.is_none());
        let mut unbound = DynInputs::<Notifier>::new(vec![InputBinding {
            def: Input::<Imu>::def(&DefCx::empty(), "unbound"),
            views: Vec::new(),
        }]);
        assert!(poll_once(unbound.any_ready()).await.is_none());
    }
}
