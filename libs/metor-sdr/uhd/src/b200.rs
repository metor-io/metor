//! USRP B200 implementation of [`Transmitter`], [`Monitor`], and [`Receiver`].

use std::fmt;
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender, sync_channel};
use std::thread;
use std::time::Duration;

use metor_sdr::radio::{Monitor, RadioError, RadioEvent, Receiver, RxRead, Transmitter};
use metor_sdr::timebase::RadioTime;
use metor_sdr::{Iq16, SAMPLE_RATE_HZ};

use crate::ffi::{
    EventCode, Part, RawRxRead, ReadCode, RxConfig, RxStreamer, Streamer, Time, UhdError, Usrp,
};

/// Local oscillator offset (Hz) so DC/LO leakage falls outside the baseband signal.
const CARRIER_OFFSET_HZ: f64 = 5e6;
/// Analog baseband filter bandwidth (Hz), wide enough for the shifted signal.
const BANDWIDTH_HZ: f64 = 20e6;
/// Lead time (ns) after start when the first sample leaves the antenna.
const START_LEAD_NANOS: i64 = 100_000_000;
/// Timeout while waiting for space in the hardware TX queue (must outlast `START_LEAD_NANOS`).
const SEND_TIMEOUT: Duration = Duration::from_millis(200);
/// Asynchronous TX event channel capacity.
const EVENT_CHANNEL_LEN: usize = 16;
/// Timeout while waiting for RX samples.
const READ_TIMEOUT: Duration = Duration::from_millis(500);
const NANOS_PER_SECOND: i64 = 1_000_000_000;

/// Configuration for opening a USRP B200 radio via [`B200::open`] or [`B200::open_loopback`].
#[derive(Clone, Debug, PartialEq)]
pub struct B200Options {
    /// Path to `libuhd.so`.
    pub library: PathBuf,
    /// Optional device serial number; `None` selects the first available B200.
    pub serial: Option<String>,
    /// Center frequency in Hz.
    pub frequency_hz: f64,
}

impl B200Options {
    /// Creates options targeting any B200 tuned to `frequency_hz`, using `METOR_UHD_LIB`
    /// if set or falling back to `libuhd.so`.
    #[must_use]
    pub fn new(frequency_hz: f64) -> Self {
        let library = std::env::var_os("METOR_UHD_LIB").unwrap_or_else(|| "libuhd.so".into());
        Self {
            library: library.into(),
            serial: None,
            frequency_hz,
        }
    }

    /// Restricts device discovery to the B200 with the given `serial` number.
    #[must_use]
    pub fn with_serial(mut self, serial: impl Into<String>) -> Self {
        self.serial = Some(serial.into());
        self
    }

    /// Overrides the path to `libuhd.so`.
    #[must_use]
    pub fn with_library(mut self, library: impl Into<PathBuf>) -> Self {
        self.library = library.into();
        self
    }

    /// Builds and validates the UHD device-args string.
    fn device_args(&self) -> Result<String, UhdError> {
        let base = "type=b200,master_clock_rate=32e6,num_send_frames=128";
        let Some(serial) = &self.serial else {
            return Ok(base.into());
        };
        if serial.is_empty()
            || !serial
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(UhdError::InvalidArgs(format!(
                "invalid B200 serial {serial:?}: must be non-empty ASCII alphanumeric, '-' or '_'"
            )));
        }
        Ok(format!("{base},serial={serial}"))
    }
}

/// Transmit half of an opened USRP B200.
pub struct B200 {
    streamer: Streamer,
    events: SyncSender<RadioEvent>,
    usrp: Usrp,
    /// Metadata kind for the next `send` call, or `None` when not streaming.
    next: Option<Part>,
}

impl fmt::Debug for B200 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("B200")
            .field("streaming", &self.next.is_some())
            .finish_non_exhaustive()
    }
}

impl B200 {
    /// Opens a USRP B200 configured for TX with gain initialized to `0.0` dB.
    ///
    /// # Errors
    ///
    /// Returns [`UhdError`] if `libuhd` cannot be loaded, `options` are invalid, or
    /// hardware configuration fails.
    pub fn open(options: &B200Options) -> Result<(Self, B200Monitor), UhdError> {
        let usrp = open_silent(options)?;
        split_tx_monitor(usrp)
    }

    /// Opens a USRP B200 configured for both TX (at `0.0` dB) and RX on `RX2` at `receive_gain_db`.
    ///
    /// # Errors
    ///
    /// Returns [`UhdError`] if `libuhd` cannot be loaded, `options` are invalid, or
    /// TX/RX hardware configuration fails.
    pub fn open_loopback(
        options: &B200Options,
        receive_gain_db: f64,
    ) -> Result<(Self, B200Monitor, B200Receiver), UhdError> {
        let usrp = open_silent(options)?;
        usrp.set_up_rx(RxConfig {
            sample_rate_hz: SAMPLE_RATE_HZ as f64,
            bandwidth_hz: BANDWIDTH_HZ,
            gain_db: receive_gain_db,
        })?;
        usrp.tune_rx(options.frequency_hz, CARRIER_OFFSET_HZ)?;
        let rx_streamer = usrp.rx_streamer()?;
        let (radio, monitor) = split_tx_monitor(usrp)?;
        let receiver = B200Receiver {
            streamer: rx_streamer,
        };
        Ok((radio, monitor, receiver))
    }

    /// Sends an end-of-burst marker so the hardware does not flag a stopped stream as an underrun.
    fn end_stream(&mut self) -> Result<(), RadioError> {
        if let Some(Part::Middle) = self.next {
            self.streamer.send(&[], Part::End, SEND_TIMEOUT)?;
        }
        self.next = None;
        Ok(())
    }

    /// Drains stale asynchronous events from prior streams.
    fn drain_stale_events(&mut self) -> Result<(), RadioError> {
        while self.streamer.poll_event()?.is_some() {}
        Ok(())
    }

    /// Forwards pending asynchronous TX events to [`B200Monitor`].
    fn forward_events(&mut self) -> Result<(), RadioError> {
        while let Some(code) = self.streamer.poll_event()? {
            if let Some(event) = code.to_radio_event() {
                let _ = self.events.try_send(event);
            }
        }
        Ok(())
    }
}

fn open_silent(options: &B200Options) -> Result<Usrp, UhdError> {
    let args = options.device_args()?;
    let usrp = Usrp::open(&options.library, &args)?;
    usrp.set_gain(0.0)?;
    usrp.set_rate(SAMPLE_RATE_HZ as f64)?;
    usrp.set_bandwidth(BANDWIDTH_HZ)?;
    usrp.tune(options.frequency_hz, CARRIER_OFFSET_HZ)?;
    Ok(usrp)
}

fn split_tx_monitor(usrp: Usrp) -> Result<(B200, B200Monitor), UhdError> {
    let streamer = usrp.tx_streamer()?;
    let (events_tx, events_rx) = sync_channel(EVENT_CHANNEL_LEN);
    let radio = B200 {
        streamer,
        events: events_tx,
        usrp: usrp.clone(),
        next: None,
    };
    let monitor = B200Monitor {
        events: events_rx,
        usrp,
    };
    Ok((radio, monitor))
}

impl Transmitter for B200 {
    fn start(&mut self) -> Result<RadioTime, RadioError> {
        self.end_stream()?;
        self.drain_stale_events()?;
        let now: RadioTime = self.usrp.now()?.into();
        let start = now.saturating_add_nanos(START_LEAD_NANOS);
        self.next = Some(Part::First(start.into()));
        Ok(start)
    }

    fn stop(&mut self) -> Result<(), RadioError> {
        self.end_stream()
    }

    fn send(&mut self, samples: &[Iq16]) -> Result<(), RadioError> {
        let part = self.next.unwrap_or(Part::Middle);
        let sent = self.streamer.send(samples, part, SEND_TIMEOUT);
        if sent.is_ok() {
            self.next = Some(Part::Middle);
        }
        self.forward_events()?;
        if sent? < samples.len() {
            return Err(RadioError::Timeout);
        }
        Ok(())
    }

    fn set_gain(&mut self, gain_db: f64) -> Result<(), RadioError> {
        Ok(self.usrp.set_gain(gain_db)?)
    }
}

impl Drop for B200 {
    fn drop(&mut self) {
        let _ = self.set_gain(0.0);
        let _ = self.end_stream();
    }
}

/// Monitoring half of an opened USRP B200, safe to move onto a watch thread.
pub struct B200Monitor {
    events: mpsc::Receiver<RadioEvent>,
    usrp: Usrp,
}

impl fmt::Debug for B200Monitor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("B200Monitor").finish_non_exhaustive()
    }
}

impl B200Monitor {
    /// Reads the current TX gain reported by the radio, in dB.
    ///
    /// # Errors
    ///
    /// Returns [`RadioError`] if querying the hardware fails.
    pub fn gain_db(&mut self) -> Result<f64, RadioError> {
        Ok(self.usrp.gain()?)
    }
}

impl Monitor for B200Monitor {
    fn radio_time(&mut self) -> Result<RadioTime, RadioError> {
        Ok(self.usrp.now()?.into())
    }

    fn recv_event(&mut self, timeout: Duration) -> Result<Option<RadioEvent>, RadioError> {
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

/// Receive half of an opened USRP B200 reading from the `RX2` port.
pub struct B200Receiver {
    streamer: RxStreamer,
}

impl fmt::Debug for B200Receiver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("B200Receiver").finish_non_exhaustive()
    }
}

impl Receiver for B200Receiver {
    fn start(&mut self) -> Result<(), RadioError> {
        Ok(self.streamer.start()?)
    }

    fn read(&mut self, samples: &mut [Iq16]) -> Result<RxRead, RadioError> {
        let RawRxRead {
            samples: count,
            code,
            time,
        } = self.streamer.read(samples, READ_TIMEOUT)?;
        match (count, code) {
            (0, ReadCode::OK) | (_, ReadCode::TIMEOUT) => Ok(RxRead::Nothing),
            (count, ReadCode::OK) => Ok(RxRead::Samples {
                count,
                start_time: time.into(),
            }),
            (_, ReadCode::OVERFLOW) => Ok(RxRead::Lost),
            (_, ReadCode(raw)) => Err(RadioError::Driver(raw)),
        }
    }
}

impl Drop for B200Receiver {
    fn drop(&mut self) {
        let _ = self.streamer.stop();
    }
}

impl EventCode {
    fn to_radio_event(self) -> Option<RadioEvent> {
        if self.is_late() {
            Some(RadioEvent::Late)
        } else {
            self.is_gap().then_some(RadioEvent::Underrun)
        }
    }
}

impl From<UhdError> for RadioError {
    fn from(error: UhdError) -> Self {
        match error {
            UhdError::Call { code, .. } => Self::Driver(code),
            UhdError::Load(_) | UhdError::InvalidArgs(_) | UhdError::Setting { .. } => {
                Self::Driver(-1)
            }
        }
    }
}

impl From<Time> for RadioTime {
    fn from(time: Time) -> Self {
        let whole_ns = i128::from(time.seconds).saturating_mul(i128::from(NANOS_PER_SECOND));
        let frac_ns = if time.fraction.is_finite() {
            (time.fraction * NANOS_PER_SECOND as f64).round() as i128
        } else {
            0
        };
        let total = whole_ns
            .saturating_add(frac_ns)
            .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
        Self::from_nanos(total)
    }
}

impl From<RadioTime> for Time {
    fn from(radio: RadioTime) -> Self {
        let nanos = radio.as_nanos();
        let seconds =
            libc::time_t::try_from(nanos.div_euclid(NANOS_PER_SECOND)).unwrap_or(libc::time_t::MAX);
        let fraction = nanos.rem_euclid(NANOS_PER_SECOND) as f64 / NANOS_PER_SECOND as f64;
        Self { seconds, fraction }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_times_round_trip() {
        for t in [
            0,
            1,
            999_999_999,
            NANOS_PER_SECOND,
            123_456_789_012_345_678,
            -1,
            -999_999_999,
            -NANOS_PER_SECOND,
        ] {
            let radio = RadioTime::from_nanos(t);
            let uhd_time: Time = radio.into();
            assert_eq!(RadioTime::from(uhd_time), radio);
            assert!((0.0..1.0).contains(&uhd_time.fraction));
        }
    }

    #[test]
    fn test_a_serial_number_picks_the_radio() {
        let options = B200Options::new(1e9);
        assert!(!options.device_args().unwrap().contains("serial"));
        let options = options.with_serial("30ABC");
        assert!(options.device_args().unwrap().ends_with(",serial=30ABC"));
    }

    #[test]
    fn test_invalid_serial_injection_is_refused() {
        for bad in ["", "30ABC,type=x300", "30=ABC", "30\0ABC"] {
            let err = B200Options::new(1e9)
                .with_serial(bad)
                .device_args()
                .unwrap_err();
            assert!(matches!(err, UhdError::InvalidArgs(_)), "{bad:?}: {err}");
        }
    }
}
