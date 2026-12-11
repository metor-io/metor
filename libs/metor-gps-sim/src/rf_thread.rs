//! Runs a stream on threads of its own.

use std::fmt::Display;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use metor_sdr::power::PowerPlan;
use metor_sdr::radio::{Monitor, RadioError, Transmitter};
use metor_sdr::timebase::{HostTime, Reading};

use crate::stream::{Input, Status, Stream};
use crate::{Broadcast, Engine, EngineConfig, Epoch, Motion};

/// Inputs that may wait for the thread.
const INPUTS: usize = 256;
/// Reports that may wait to be read.
const REPORTS: usize = 4;
/// Steps between reports.
const REPORT_STEPS: usize = 100;
/// How often the radio's clock is read.
const CLOCK_PERIOD: Duration = Duration::from_secs(1);
/// How long the monitor waits for an event.
const EVENT_WAIT: Duration = Duration::from_millis(100);
/// How long to wait when there is nothing to do.
const IDLE: Duration = Duration::from_millis(10);

pub struct RfConfig {
    pub engine: EngineConfig,
    pub broadcast: Broadcast,
    /// GPS time when the stream begins.
    pub start: Epoch,
    pub power: PowerPlan,
}

/// A running stream. Dropping it mutes the radio and waits for its threads.
pub struct RfThread {
    inputs: SyncSender<Input>,
    reports: Receiver<Status>,
    /// None once its end has been reported.
    worker: Option<Worker<Result<(), String>>>,
}

impl RfThread {
    /// `open` finds the radio, on the new thread as it can take seconds.
    pub fn spawn<T, M, E>(
        config: RfConfig,
        open: impl FnOnce() -> Result<(T, M), E> + Send + 'static,
    ) -> io::Result<Self>
    where
        T: Transmitter,
        M: Monitor + 'static,
        E: Display,
    {
        let (inputs, received) = sync_channel(INPUTS);
        let (report, reports) = sync_channel(REPORTS);
        let to_self = inputs.clone();
        let worker = Worker::spawn("gps-rf", move |stop| {
            let (radio, monitor) = open().map_err(|error| error.to_string())?;
            let _watch = Worker::spawn("gps-rf-watch", move |stop| watch(monitor, &to_self, stop))
                .map_err(|error| error.to_string())?;
            transmit(config, radio, &received, &report, stop)
        })?;
        Ok(Self {
            inputs,
            reports,
            worker: Some(worker),
        })
    }

    /// Never waits. Returns false if the thread is too far behind to take it.
    pub fn send(&self, input: Input) -> bool {
        self.inputs.try_send(input).is_ok()
    }

    /// The newest report, if there is one, or why the thread ended. Its end
    /// is reported once.
    pub fn report(&mut self) -> Result<Option<Status>, String> {
        if let Some(worker) = self.worker.take_if(|worker| worker.is_finished()) {
            let ended = worker.join().ok_or("the RF thread panicked")?;
            ended?;
        }
        Ok(self.reports.try_iter().last())
    }
}

/// A thread that is stopped and waited for when dropped.
struct Worker<R> {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<R>>,
}

impl<R: Send + 'static> Worker<R> {
    fn spawn(name: &str, body: impl FnOnce(&AtomicBool) -> R + Send + 'static) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = thread::Builder::new()
            .name(name.into())
            .spawn(move || body(&stopped))?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl<R> Worker<R> {
    fn is_finished(&self) -> bool {
        self.thread.as_ref().is_some_and(JoinHandle::is_finished)
    }

    /// What the thread returned, or none if it panicked.
    fn join(mut self) -> Option<R> {
        self.thread.take()?.join().ok()
    }
}

impl<R> Drop for Worker<R> {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Sends the signal until stopped.
fn transmit<T: Transmitter>(
    config: RfConfig,
    radio: T,
    inputs: &Receiver<Input>,
    reports: &SyncSender<Status>,
    stop: &AtomicBool,
) -> Result<(), String> {
    let Some(motion) = first_motion(inputs, stop) else {
        return Ok(());
    };
    let RfConfig {
        engine,
        broadcast,
        start,
        power,
    } = config;
    let engine = Engine::new(&engine, &broadcast, start, &motion.state)
        .map_err(|error| error.to_string())?;
    let mut stream =
        Stream::new(radio, engine, &power, motion).map_err(|error| error.to_string())?;
    for step in 0usize.. {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        inputs.try_iter().take(INPUTS).for_each(|i| stream.apply(i));
        let now = HostTime::now();
        if !stream.step(now).map_err(|error| error.to_string())? {
            thread::sleep(IDLE);
        }
        if step % REPORT_STEPS == 0 {
            let _ = reports.try_send(stream.status(now));
        }
    }
    Ok(())
}

/// Waits for where the vehicle is, or none if stopped.
fn first_motion(inputs: &Receiver<Input>, stop: &AtomicBool) -> Option<Motion> {
    while !stop.load(Ordering::Relaxed) {
        match inputs.recv_timeout(IDLE) {
            Ok(Input::Motion(motion)) if motion.is_finite() => return Some(motion),
            Ok(_) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return None,
        }
    }
    None
}

/// Passes on what the radio says until stopped.
fn watch<M: Monitor>(mut radio: M, inputs: &SyncSender<Input>, stop: &AtomicBool) {
    let mut read: Option<Instant> = None;
    while !stop.load(Ordering::Relaxed) {
        let due = read.is_none_or(|at| at.elapsed() >= CLOCK_PERIOD);
        let heard = if due {
            read = Some(Instant::now());
            read_clock(&mut radio).map(Some)
        } else {
            radio.event(EVENT_WAIT).map(|event| event.map(Input::Event))
        };
        match heard {
            Ok(Some(input)) => pass_on(input, inputs, stop),
            Ok(None) => {}
            Err(error) => {
                pass_on(Input::MonitorFailed(error), inputs, stop);
                thread::sleep(EVENT_WAIT);
            }
        }
    }
}

fn read_clock<M: Monitor>(radio: &mut M) -> Result<Input, RadioError> {
    let before = HostTime::now();
    let radio = radio.now()?;
    let after = HostTime::now();
    Ok(Input::Clock(Reading {
        before,
        radio,
        after,
    }))
}

/// Waits for room, as no fault may be lost.
fn pass_on(input: Input, inputs: &SyncSender<Input>, stop: &AtomicBool) {
    while !stop.load(Ordering::Relaxed) {
        match inputs.try_send(input) {
            Err(TrySendError::Full(_)) => thread::sleep(IDLE),
            Ok(()) | Err(TrySendError::Disconnected(_)) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use super::*;
    use crate::reference;
    use crate::stream::{Fault, Muted, Session, tests};
    use metor_sdr::fake::Fake;
    use metor_sdr::radio::RadioEvent;

    fn config() -> RfConfig {
        RfConfig {
            engine: EngineConfig::default(),
            broadcast: reference::broadcast(),
            start: reference::load().time,
            power: tests::PLAN,
        }
    }

    fn spawn(radio: &Fake) -> RfThread {
        let halves = (radio.clone(), radio.clone());
        RfThread::spawn(config(), move || Ok::<_, Infallible>(halves)).unwrap()
    }

    /// Tells the thread where the vehicle is until `done`, arming if asked,
    /// and returns the last report.
    fn run_until(
        rf: &mut RfThread,
        arm: Option<Session>,
        mut done: impl FnMut(&Status) -> bool,
    ) -> Status {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(20) {
            let now = HostTime::now();
            rf.send(Input::Motion(tests::still(now.wall)));
            if let Some(session) = arm {
                rf.send(Input::Armed(session, now));
            }
            if let Some(status) = rf.report().unwrap()
                && done(&status)
            {
                return status;
            }
            thread::sleep(Duration::from_millis(2));
        }
        panic!("timed out");
    }

    #[test]
    fn test_it_arms_faults_and_mutes() {
        let radio = Fake::default();
        let mut rf = spawn(&radio);
        run_until(&mut rf, None, |s| s.radio.rf == Err(Muted::NotArmed));
        assert!(!radio.loud());
        run_until(&mut rf, Some(Session(1)), |s| s.radio.rf.is_ok());
        assert!(radio.loud());

        radio.log().event = Some(RadioEvent::Underrun);
        let fault = Muted::Fault(Fault::Underrun);
        run_until(&mut rf, Some(Session(1)), |s| s.radio.rf == Err(fault));
        assert!(!radio.loud());

        run_until(&mut rf, Some(Session(2)), |s| s.radio.rf.is_ok());
        assert!(radio.loud());
        drop(rf);
        assert_eq!(radio.log().gain, Some(0.0));
    }

    #[test]
    fn test_it_stops_before_the_vehicle_is_known() {
        drop(spawn(&Fake::default()));
    }

    #[test]
    fn test_why_it_ended_is_reported_once() {
        let open = || Err::<(Fake, Fake), _>("no such radio");
        let mut rf = RfThread::spawn(config(), open).unwrap();
        let start = Instant::now();
        let error = loop {
            match rf.report() {
                Err(error) => break error,
                Ok(_) => assert!(start.elapsed() < Duration::from_secs(5)),
            }
        };
        assert_eq!(error, "no such radio");
        assert!(rf.report().unwrap().is_none());
    }

    #[test]
    fn test_a_start_with_no_satellites_ends_it() {
        let mut config = config();
        config.broadcast.ephemerides.clear();
        let halves = (Fake::default(), Fake::default());
        let open = move || Ok::<_, Infallible>(halves);
        let mut rf = RfThread::spawn(config, open).unwrap();
        rf.send(Input::Motion(tests::still(HostTime::now().wall)));
        let start = Instant::now();
        while rf.report().is_ok() {
            assert!(start.elapsed() < Duration::from_secs(5));
        }
    }
}
