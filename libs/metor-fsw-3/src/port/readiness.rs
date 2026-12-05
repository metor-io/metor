//! Waits for an async input to have a record.
//!
//! Each input allocates its wait slots when it is created and reuses them, so
//! waiting does not allocate. The slots are cleared whenever a wait ends or is
//! dropped.

use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll};

use maitake_sync::wait_queue::WaitOwned;
use metor_fsw_3_ring::{NoWake, Notifier, ReadError, View, WakeSink};

use super::{DynInputs, Input};
use crate::record::Payload;

/// The wake sink of an [`Input`]'s views. Only a [`Notifier`] input carries
/// waiter slots.
pub trait InputWake: WakeSink + Clone + 'static {
    /// What the input keeps to wait on its views.
    type Waiters;

    #[doc(hidden)]
    fn waiters(views: &[View<Self>]) -> Self::Waiters;
}

impl InputWake for NoWake {
    type Waiters = ();

    fn waiters(_views: &[View<Self>]) {}
}

impl InputWake for Notifier {
    type Waiters = Waiters;

    fn waiters(views: &[View<Self>]) -> Waiters {
        Waiters::new(views)
    }
}

/// One wait slot per producer, each beside the [`Notifier`] that re-arms it.
pub struct Waiters {
    slots: Vec<(Notifier, Pin<Box<Option<WaitOwned>>>)>,
}

impl core::fmt::Debug for Waiters {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Waiters")
            .field("len", &self.slots.len())
            .finish()
    }
}

impl Waiters {
    /// Clones each view's notifier.
    fn new(views: &[View<Notifier>]) -> Self {
        let slots = views
            .iter()
            .map(|view| {
                let notifier = view.wake();
                (notifier.clone(), Box::pin(Some(notifier.wait_owned())))
            })
            .collect();
        Self { slots }
    }

    fn poll(&mut self, cx: &mut Context<'_>) {
        for (notifier, slot) in &mut self.slots {
            if slot.is_none() {
                slot.as_mut().set(Some(notifier.wait_owned()));
            }
            if let Some(wait) = slot.as_mut().as_pin_mut()
                && wait.poll(cx).is_ready()
            {
                slot.as_mut().set(None);
                // Rearm on the next poll, including after a wake without data.
                cx.waker().wake_by_ref();
            }
        }
    }

    fn clear(&mut self) {
        for (_, slot) in &mut self.slots {
            slot.as_mut().set(None);
        }
    }
}

pub(super) trait Readiness {
    type Output;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Self::Output>;
    fn clear_waiters(&mut self);
}

pub(super) async fn wait<R: Readiness>(source: &mut R) -> R::Output {
    let waiting = Waiting(source);
    core::future::poll_fn(|cx| waiting.0.poll_ready(cx)).await
}

struct Waiting<'a, R: Readiness>(&'a mut R);

impl<R: Readiness> Drop for Waiting<'_, R> {
    fn drop(&mut self) {
        self.0.clear_waiters();
    }
}

impl<T: Payload + ?Sized> Input<T, Notifier> {
    fn arm_and_check(&mut self, cx: &mut Context<'_>) -> Poll<Result<usize, ReadError>> {
        self.waiters.poll(cx);
        // Writers may publish while notification waits are being armed.
        match self.ready() {
            Ok(Some(index)) => Poll::Ready(Ok(index)),
            Err(err) => Poll::Ready(Err(err)),
            Ok(None) => Poll::Pending,
        }
    }
}

impl<T: Payload + ?Sized> Readiness for Input<T, Notifier> {
    type Output = Result<usize, ReadError>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<usize, ReadError>> {
        match self.ready() {
            Ok(Some(index)) => Poll::Ready(Ok(index)),
            Err(err) => Poll::Ready(Err(err)),
            Ok(None) => self.arm_and_check(cx),
        }
    }

    fn clear_waiters(&mut self) {
        self.waiters.clear();
    }
}

impl Readiness for DynInputs<Notifier> {
    type Output = ();

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<()> {
        for (_, input) in &mut self.ports {
            if !matches!(input.ready(), Ok(None)) {
                return Poll::Ready(());
            }
        }
        for (_, input) in &mut self.ports {
            if input.arm_and_check(cx).is_ready() {
                return Poll::Ready(());
            }
        }
        Poll::Pending
    }

    fn clear_waiters(&mut self) {
        for (_, input) in &mut self.ports {
            input.clear_waiters();
        }
    }
}
