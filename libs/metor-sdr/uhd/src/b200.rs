//! The B200 as a radio.

use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use metor_sdr::radio::{Heard, Monitor, RadioError, RadioEvent, Receiver, Transmitter};
use metor_sdr::timebase::RadioTime;
use metor_sdr::{Iq16, SAMPLE_RATE};

use crate::ffi::{EventCode, Part, ReadCode, RxStreamer, Streamer, Time, UhdError, Usrp};

/// How far (Hz) the radio's own carrier is from the signal, so that what
/// leaks of it is out of band.
const CARRIER_OFFSET: f64 = 5e6;
/// Wide enough (Hz) for the signal, off to one side of the carrier.
const BANDWIDTH: f64 = 20e6;
/// How long (ns) after it is started a stream begins: long enough for a
/// target to make its first samples.
const LEAD: i64 = 100_000_000;
/// How long (s) a full queue may take to make room. It must outlast the lead.
const SEND_WAIT: f64 = 0.2;
/// Events that may wait to be heard.
const EVENTS: usize = 16;
/// How long (s) to wait for samples.
const READ_WAIT: f64 = 0.5;
const SECOND: i64 = 1_000_000_000;

#[derive(Clone, Debug)]
pub struct Options {
    /// UHD's library.
    pub library: PathBuf,
    /// The radio's serial number, or none for any.
    pub serial: Option<String>,
    /// The signal's centre (Hz).
    pub frequency: f64,
}

impl Options {
    /// Any radio, tuned to `frequency` (Hz), with the library in
    /// `METOR_UHD_LIB` or else the system's.
    pub fn new(frequency: f64) -> Self {
        let library = std::env::var_os("METOR_UHD_LIB").unwrap_or("libuhd.so".into());
        Self {
            library: library.into(),
            serial: None,
            frequency,
        }
    }

    /// The radio to open, and how, as UHD writes it.
    fn args(&self) -> String {
        let args = "type=b200,master_clock_rate=32e6,num_send_frames=128";
        match &self.serial {
            Some(serial) => format!("{args},serial={serial}"),
            None => args.into(),
        }
    }
}

/// The controls, which both halves use.
type Controls = Arc<Mutex<Usrp>>;

/// Opens a radio with no gain.
pub fn open(options: &Options) -> Result<(B200, B200Monitor), UhdError> {
    let usrp = silent(options)?;
    split(usrp)
}

/// Opens a radio that also hears what comes back to its `RX2` port, with this
/// gain (dB).
pub fn open_loopback(
    options: &Options,
    gain: f64,
) -> Result<(B200, B200Monitor, B200Receiver), UhdError> {
    let mut usrp = silent(options)?;
    usrp.set_up_rx(SAMPLE_RATE as f64, BANDWIDTH, gain)?;
    usrp.tune_rx(options.frequency, CARRIER_OFFSET)?;
    let streamer = usrp.rx_streamer()?;
    let (radio, monitor) = split(usrp)?;
    let receiver = B200Receiver {
        streamer,
        _controls: monitor.controls.clone(),
    };
    Ok((radio, monitor, receiver))
}

/// Opens a radio with no gain.
fn silent(options: &Options) -> Result<Usrp, UhdError> {
    let mut usrp = Usrp::open(&options.library, &options.args())?;
    usrp.set_gain(0.0)?;
    usrp.set_rate(SAMPLE_RATE as f64)?;
    usrp.set_bandwidth(BANDWIDTH)?;
    usrp.tune(options.frequency, CARRIER_OFFSET)?;
    Ok(usrp)
}

fn split(mut usrp: Usrp) -> Result<(B200, B200Monitor), UhdError> {
    let streamer = usrp.streamer()?;
    let controls = Arc::new(Mutex::new(usrp));
    let (heard, events) = sync_channel(EVENTS);
    let radio = B200 {
        streamer,
        heard,
        controls: controls.clone(),
        next: None,
    };
    Ok((radio, B200Monitor { events, controls }))
}

/// The half that sends.
pub struct B200 {
    // Dropped before the controls, as it must go before its radio.
    streamer: Streamer,
    heard: SyncSender<RadioEvent>,
    controls: Controls,
    /// What the next samples are, or none before a stream.
    next: Option<Part>,
}

impl B200 {
    /// Ends the stream, so that the radio does not call that an underrun.
    fn end(&mut self) -> Result<(), RadioError> {
        if let Some(Part::Middle) = self.next {
            self.streamer
                .send(&[], Part::End, SEND_WAIT)
                .map_err(radio_error)?;
        }
        self.next = None;
        Ok(())
    }

    /// Drops what the radio said of earlier streams, lest it be taken as
    /// news of the next.
    fn forget(&mut self) -> Result<(), RadioError> {
        while self.streamer.event().map_err(radio_error)?.is_some() {}
        Ok(())
    }

    /// Passes on what the radio has said.
    fn listen(&mut self) -> Result<(), RadioError> {
        while let Some(code) = self.streamer.event().map_err(radio_error)? {
            if let Some(event) = event(code) {
                let _ = self.heard.try_send(event);
            }
        }
        Ok(())
    }
}

impl Transmitter for B200 {
    fn start(&mut self) -> Result<RadioTime, RadioError> {
        self.end()?;
        self.forget()?;
        let now = nanos(lock(&self.controls).now().map_err(radio_error)?);
        let start = RadioTime(now.0 + LEAD);
        self.next = Some(Part::First(time(start)));
        Ok(start)
    }

    fn stop(&mut self) -> Result<(), RadioError> {
        self.end()
    }

    fn send(&mut self, iq: &[Iq16]) -> Result<(), RadioError> {
        let part = self.next.unwrap_or(Part::Middle);
        let sent = self.streamer.send(iq, part, SEND_WAIT);
        if sent.is_ok() {
            self.next = Some(Part::Middle);
        }
        self.listen()?;
        if sent.map_err(radio_error)? < iq.len() {
            return Err(RadioError::Timeout);
        }
        Ok(())
    }

    fn set_gain(&mut self, db: f64) -> Result<(), RadioError> {
        lock(&self.controls).set_gain(db).map_err(radio_error)
    }
}

impl Drop for B200 {
    fn drop(&mut self) {
        let _ = self.set_gain(0.0);
        let _ = self.end();
    }
}

/// The half that watches.
pub struct B200Monitor {
    events: mpsc::Receiver<RadioEvent>,
    controls: Controls,
}

impl B200Monitor {
    /// The gain (dB) the radio says it has.
    pub fn gain(&mut self) -> Result<f64, RadioError> {
        lock(&self.controls).gain().map_err(radio_error)
    }
}

impl Monitor for B200Monitor {
    fn now(&mut self) -> Result<RadioTime, RadioError> {
        let now = lock(&self.controls).now().map_err(radio_error)?;
        Ok(nanos(now))
    }

    fn event(&mut self, timeout: Duration) -> Result<Option<RadioEvent>, RadioError> {
        match self.events.recv_timeout(timeout) {
            Ok(event) => Ok(Some(event)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => {
                thread::sleep(timeout);
                Ok(None)
            }
        }
    }
}

/// Hears what comes to the radio's `RX2` port.
pub struct B200Receiver {
    // Dropped before the controls, as it must go before its radio.
    streamer: RxStreamer,
    _controls: Controls,
}

impl Receiver for B200Receiver {
    fn start(&mut self) -> Result<(), RadioError> {
        self.streamer.start().map_err(radio_error)
    }

    fn read(&mut self, iq: &mut [Iq16]) -> Result<Heard, RadioError> {
        match self.streamer.read(iq, READ_WAIT).map_err(radio_error)? {
            (0, ReadCode::OK, _) | (_, ReadCode::TIMEOUT, _) => Ok(Heard::Nothing),
            (count, ReadCode::OK, at) => Ok(Heard::Samples {
                count,
                at: nanos(at),
            }),
            (_, ReadCode::OVERFLOW, _) => Ok(Heard::Lost),
            (_, ReadCode(code), _) => Err(RadioError::Driver(code)),
        }
    }
}

impl Drop for B200Receiver {
    fn drop(&mut self) {
        let _ = self.streamer.stop();
    }
}

/// A panic elsewhere must not keep the gain from being cut.
fn lock(controls: &Controls) -> MutexGuard<'_, Usrp> {
    controls.lock().unwrap_or_else(PoisonError::into_inner)
}

fn event(code: EventCode) -> Option<RadioEvent> {
    if code.is_late() {
        Some(RadioEvent::Late)
    } else {
        code.is_gap().then_some(RadioEvent::Underrun)
    }
}

fn radio_error(error: UhdError) -> RadioError {
    match error {
        UhdError::Call { code, .. } => RadioError::Driver(code),
        UhdError::Load(_) | UhdError::Setting { .. } => RadioError::Driver(-1),
    }
}

fn nanos(time: Time) -> RadioTime {
    RadioTime(time.seconds * SECOND + (time.fraction * SECOND as f64).round() as i64)
}

fn time(RadioTime(nanos): RadioTime) -> Time {
    Time {
        seconds: nanos.div_euclid(SECOND),
        fraction: nanos.rem_euclid(SECOND) as f64 / SECOND as f64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_times_round_trip() {
        for t in [0, 1, 999_999_999, SECOND, 123_456_789_012_345_678] {
            assert_eq!(nanos(time(RadioTime(t))), RadioTime(t));
            assert!((0.0..1.0).contains(&time(RadioTime(t)).fraction));
        }
    }

    #[test]
    fn test_a_serial_number_picks_the_radio() {
        let mut options = Options::new(1e9);
        assert!(!options.args().contains("serial"));
        options.serial = Some("30ABC".into());
        assert!(options.args().ends_with(",serial=30ABC"));
    }
}
