//! The browser backend: no syscalls and no blocking.
//!
//! A page can't park a thread waiting for IO, so the thread's default
//! executor is turned by the page's event loop instead of [`crate::run`]: any
//! wake, spawn or sleep asks for a turn, which runs as a macrotask (a
//! `MessageChannel` message, so the browser can paint between turns and
//! there's no `setTimeout` clamping), and a turn that leaves only timers
//! pending arms one `setTimeout` for the nearest deadline. Only the default
//! executor is driven this way; one made with [`crate::Executor::new`] is
//! still turned by hand.
//!
//! IO completes in JavaScript callbacks (see [`net`]), which wake their task
//! directly, so the reactor itself has nothing to poll.

use std::{
    cell::{Cell, RefCell},
    task::Waker,
    time::Duration,
};

use maitake::{scheduler::ExternalWaker, time::Timer};
use wasm_bindgen::{JsCast, JsValue, closure::Closure, prelude::wasm_bindgen};

use crate::{Error, Executor, Reactor};

pub mod net;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_name = setTimeout)]
    fn set_timeout(callback: &js_sys::Function, millis: i32) -> JsValue;
    #[wasm_bindgen(js_name = clearTimeout)]
    fn clear_timeout(id: &JsValue);
    #[wasm_bindgen(js_namespace = performance, js_name = now)]
    fn performance_now() -> f64;
}

/// The executor clock: the page's monotonic `performance.now()`, in
/// microseconds.
pub(crate) fn os_clock() -> maitake::time::Clock {
    maitake::time::Clock::new(Duration::from_micros(1), || {
        (performance_now() * 1000.0) as u64
    })
    .named("performance.now")
}

pub struct WebReactor;

#[derive(Debug)]
struct WebWaker;

impl ExternalWaker for WebWaker {
    fn wake(&self) {
        request_turn();
    }
}

impl Reactor for WebReactor {
    fn wait_for_io(&mut self, _timeout: Option<Duration>) -> Result<(), Error> {
        Err(Error::Io(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "a blocking stellarator::run can't wait in the browser; spawn onto the page-driven executor instead",
        )))
    }

    fn process_io(&mut self) -> Result<(), Error> {
        Ok(())
    }

    type RemainingIo = ();

    fn drain_io(&mut self) -> Self::RemainingIo {}

    fn waker(&self) -> Waker {
        waker_fn::waker_fn(request_turn)
    }

    fn external_waker(&self) -> impl ExternalWaker {
        WebWaker
    }
}

impl Default for Executor {
    fn default() -> Self {
        Self::try_new().unwrap()
    }
}

impl Executor {
    pub fn try_new() -> Result<Self, Error> {
        let reactor = WebReactor;
        let scheduler =
            maitake::scheduler::LocalScheduler::with_external_waker(reactor.external_waker());
        Ok(Executor {
            reactor: RefCell::new(reactor),
            scheduler,
            tasks: RefCell::new(Vec::new()),
            timer: Timer::new(os_clock()),
        })
    }
}

/// Turns the thread's default executor from the page's event loop.
struct Driver {
    /// Whether a turn is already queued, so a burst of wakes queues one.
    queued: Cell<bool>,
    /// Whether `turn()` is currently executing on this stack.
    in_turn: Cell<bool>,
    channel: web_sys::MessageChannel,
    _on_message: Closure<dyn FnMut()>,
    /// The armed deadline timeout and when it fires, in `performance.now()`
    /// milliseconds.
    timeout: Cell<Option<(f64, JsValue)>>,
    on_timeout: Closure<dyn FnMut()>,
}

thread_local! {
    static DRIVER: Driver = Driver::new();
}

impl Driver {
    fn new() -> Self {
        let channel = web_sys::MessageChannel::new().expect("MessageChannel");
        let on_message = Closure::<dyn FnMut()>::new(turn);
        channel
            .port1()
            .set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        let on_timeout = Closure::<dyn FnMut()>::new(|| {
            DRIVER.with(|d| d.timeout.set(None));
            turn();
        });
        Driver {
            queued: Cell::new(false),
            in_turn: Cell::new(false),
            channel,
            _on_message: on_message,
            timeout: Cell::new(None),
            on_timeout,
        }
    }

    fn queue(&self) {
        if !self.queued.replace(true) {
            let _ = self.channel.port2().post_message(&JsValue::NULL);
        }
    }

    /// Arms the deadline timeout unless one fires sooner already.
    fn arm(&self, after: Duration) {
        let at = performance_now() + after.as_secs_f64() * 1000.0;
        let current = self.timeout.take();
        if let Some((current_at, id)) = current {
            if current_at <= at {
                self.timeout.set(Some((current_at, id)));
                return;
            }
            clear_timeout(&id);
        }
        // Round up so sub-millisecond remainders don't arm `setTimeout(0)`
        // before the microsecond-precision maitake deadline elapses.
        let millis = after.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128) as i32;
        let id = set_timeout(self.on_timeout.as_ref().unchecked_ref(), millis);
        self.timeout.set(Some((at, id)));
    }
}

/// Asks for a turn of the thread's default executor soon. Cheap to call
/// often: wakes between two turns queue one.
pub fn request_turn() {
    // Ignore wakes while the thread-local is being torn down.
    let _ = DRIVER.try_with(Driver::queue);
}

/// Like [`request_turn`], but a no-op when already inside a turn (which will
/// inspect timer deadlines when it finishes).
pub(crate) fn request_turn_if_idle() {
    let _ = DRIVER.try_with(|d| {
        if !d.in_turn.get() {
            d.queue();
        }
    });
}

/// Turns the thread's default executor now, until nothing is ready to run or it has had many
/// turns. For a page that is about to close, which gets no turn from the event loop any more.
pub fn turn_now() {
    const TURNS: usize = 32;
    if DRIVER.with(|d| d.in_turn.get()) {
        return;
    }
    for _ in 0..TURNS {
        turn();
        if !DRIVER.with(|d| d.queued.get()) {
            break;
        }
    }
}

fn turn() {
    DRIVER.with(|d| {
        d.queued.set(false);
        d.in_turn.set(true);
    });
    let exec = Executor::own();
    let turned = exec.turn();
    DRIVER.with(|d| {
        d.in_turn.set(false);
        if turned.runnable {
            d.queue();
        } else if let Some(after) = turned.next_deadline {
            d.arm(after);
        }
    });
}
