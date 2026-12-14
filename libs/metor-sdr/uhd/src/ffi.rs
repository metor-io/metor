//! UHD's C API. All of this crate's unsafe code is here.
//!
//! UHD writes to a handle on every call, even to note that there was no
//! error, so a handle must not be used by two threads at once. Every call
//! takes `&mut self`, and a streamer may be used while its radio is.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::Path;
use std::ptr::{null, null_mut};

use libloading::Library;
use metor_sdr::Iq16;

type Handle = *mut c_void;
type Code = c_int;

const NO_ERROR: Code = 0;
/// Everything here uses the radio's first channel and motherboard.
const FIRST: usize = 0;

#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum UhdError {
    #[error("UHD could not be loaded: {0}")]
    Load(String),
    #[error("UHD's `{call}` gave error {code}: {message}")]
    Call {
        call: &'static str,
        code: i32,
        message: String,
    },
    #[error("UHD set the {what} to {got}, not {wanted}")]
    Setting {
        what: &'static str,
        wanted: f64,
        got: f64,
    },
}

#[repr(C)]
struct StreamArgs {
    cpu_format: *const c_char,
    otw_format: *const c_char,
    args: *const c_char,
    channel_list: *mut usize,
    n_channels: c_int,
}

#[repr(C)]
struct TuneRequest {
    target_freq: f64,
    rf_freq_policy: c_int,
    rf_freq: f64,
    dsp_freq_policy: c_int,
    dsp_freq: f64,
    args: *const c_char,
}

const POLICY_AUTO: c_int = b'A' as c_int;
const POLICY_MANUAL: c_int = b'M' as c_int;

#[repr(C)]
#[derive(Default)]
struct TuneResult {
    clipped_rf_freq: f64,
    target_rf_freq: f64,
    actual_rf_freq: f64,
    target_dsp_freq: f64,
    actual_dsp_freq: f64,
}

#[repr(C)]
struct StreamCommand {
    mode: c_int,
    samples: usize,
    now: bool,
    seconds: i64,
    fraction: f64,
}

const START: c_int = b'a' as c_int;
const STOP: c_int = b'o' as c_int;

/// Declares the functions to load, each named for its symbol less `uhd_`.
macro_rules! api {
    ($($name:ident($($arg:ty),* $(,)?);)*) => {
        struct Api {
            $($name: unsafe extern "C" fn($($arg),*) -> Code,)*
        }

        impl Api {
            /// # Safety
            ///
            /// `library` must be UHD, and must never be closed.
            unsafe fn from(library: &Library) -> Result<Self, libloading::Error> {
                Ok(Self {
                    // SAFETY: the types are those of UHD's headers.
                    $($name: unsafe {
                        *library.get(concat!("uhd_", stringify!($name), "\0").as_bytes())?
                    },)*
                })
            }
        }
    };
}

api! {
    get_last_error(*mut c_char, usize);
    usrp_make(*mut Handle, *const c_char);
    usrp_free(*mut Handle);
    usrp_set_tx_rate(Handle, f64, usize);
    usrp_get_tx_rate(Handle, usize, *mut f64);
    usrp_set_tx_freq(Handle, *mut TuneRequest, usize, *mut TuneResult);
    usrp_get_tx_freq(Handle, usize, *mut f64);
    usrp_set_tx_gain(Handle, f64, usize, *const c_char);
    usrp_get_tx_gain(Handle, usize, *const c_char, *mut f64);
    usrp_set_tx_bandwidth(Handle, f64, usize);
    usrp_set_rx_rate(Handle, f64, usize);
    usrp_get_rx_rate(Handle, usize, *mut f64);
    usrp_set_rx_freq(Handle, *mut TuneRequest, usize, *mut TuneResult);
    usrp_get_rx_freq(Handle, usize, *mut f64);
    usrp_set_rx_gain(Handle, f64, usize, *const c_char);
    usrp_set_rx_bandwidth(Handle, f64, usize);
    usrp_set_rx_antenna(Handle, *const c_char, usize);
    usrp_get_rx_stream(Handle, *mut StreamArgs, Handle);
    rx_streamer_make(*mut Handle);
    rx_streamer_free(*mut Handle);
    rx_streamer_recv(Handle, *mut *mut c_void, usize, *mut Handle, f64, bool, *mut usize);
    rx_streamer_issue_stream_cmd(Handle, *const StreamCommand);
    rx_metadata_make(*mut Handle);
    rx_metadata_free(*mut Handle);
    rx_metadata_error_code(Handle, *mut c_int);
    rx_metadata_time_spec(Handle, *mut i64, *mut f64);
    usrp_get_time_now(Handle, usize, *mut i64, *mut f64);
    usrp_get_tx_stream(Handle, *mut StreamArgs, Handle);
    tx_streamer_make(*mut Handle);
    tx_streamer_free(*mut Handle);
    tx_streamer_send(Handle, *mut *const c_void, usize, *mut Handle, f64, *mut usize);
    tx_streamer_recv_async_msg(Handle, *mut Handle, f64, *mut bool);
    tx_metadata_make(*mut Handle, bool, i64, f64, bool, bool);
    tx_metadata_free(*mut Handle);
    async_metadata_make(*mut Handle);
    async_metadata_free(*mut Handle);
    async_metadata_event_code(Handle, *mut c_int);
}

impl Api {
    /// Loads UHD for as long as the process runs.
    fn load(path: &Path) -> Result<Self, UhdError> {
        let error = |error: libloading::Error| UhdError::Load(error.to_string());
        // SAFETY: UHD may be loaded into any process.
        let library = unsafe { Library::new(path) }.map_err(error)?;
        // SAFETY: `library` is forgotten below if loading succeeds, so its
        // symbols remain valid for the life of the process (UHD keeps threads
        // running in it). On error, `library` drops cleanly without leaking.
        let api = unsafe { Self::from(&library) }.map_err(error)?;
        std::mem::forget(library);
        Ok(api)
    }

    fn check(&self, call: &'static str, code: Code) -> Result<(), UhdError> {
        if code == NO_ERROR {
            return Ok(());
        }
        Err(UhdError::Call {
            call,
            code,
            message: self.last_error(),
        })
    }

    fn last_error(&self) -> String {
        let mut text = [0u8; 512];
        // The last byte is left as the terminator.
        // SAFETY: UHD writes at most the length it is given.
        unsafe { (self.get_last_error)(text.as_mut_ptr().cast(), text.len() - 1) };
        let text = CStr::from_bytes_until_nul(&text).unwrap_or_default();
        text.to_string_lossy().trim().to_owned()
    }
}

/// Calls one of UHD's functions and checks what it returns.
macro_rules! call {
    ($api:expr, $name:ident($($arg:expr),* $(,)?)) => {{
        // SAFETY: handles are live, and pointers are to locals that outlive
        // the call.
        let code = unsafe { ($api.$name)($($arg),*) };
        $api.check(stringify!($name), code)
    }};
}

/// Time on the radio's clock.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Time {
    pub seconds: i64,
    /// From 0 to 1.
    pub fraction: f64,
}

/// A radio.
pub(crate) struct Usrp {
    api: std::sync::Arc<Api>,
    handle: Handle,
}

// SAFETY: UHD lets a radio move between threads.
unsafe impl Send for Usrp {}

impl Usrp {
    pub fn open(library: &Path, args: &str) -> Result<Self, UhdError> {
        let api = std::sync::Arc::new(Api::load(library)?);
        let args = text(args)?;
        let mut usrp = Self {
            api,
            handle: null_mut(),
        };
        call!(usrp.api, usrp_make(&mut usrp.handle, args.as_ptr()))?;
        Ok(usrp)
    }

    pub fn set_rate(&mut self, hz: f64) -> Result<(), UhdError> {
        call!(self.api, usrp_set_tx_rate(self.handle, hz, FIRST))?;
        let mut got = 0.0;
        call!(self.api, usrp_get_tx_rate(self.handle, FIRST, &mut got))?;
        close("sample rate", hz, got, 1e-3)
    }

    /// Tunes to `hz`, with the radio's own carrier `offset` from it.
    pub fn tune(&mut self, hz: f64, offset: f64) -> Result<(), UhdError> {
        let mut request = TuneRequest::new(hz, offset);
        let mut result = TuneResult::default();
        call!(
            self.api,
            usrp_set_tx_freq(self.handle, &mut request, FIRST, &mut result)
        )?;
        let mut got = 0.0;
        call!(self.api, usrp_get_tx_freq(self.handle, FIRST, &mut got))?;
        close("frequency", hz, got, 1.0)?;
        close("carrier", hz + offset, result.actual_rf_freq, 1e3)
    }

    pub fn set_bandwidth(&mut self, hz: f64) -> Result<(), UhdError> {
        call!(self.api, usrp_set_tx_bandwidth(self.handle, hz, FIRST))
    }

    /// Sets the gain, which may be changed at any time.
    pub fn set_gain(&mut self, db: f64) -> Result<(), UhdError> {
        let all = c"".as_ptr();
        call!(self.api, usrp_set_tx_gain(self.handle, db, FIRST, all))
    }

    pub fn gain(&mut self) -> Result<f64, UhdError> {
        let mut got = 0.0;
        let all = c"".as_ptr();
        call!(
            self.api,
            usrp_get_tx_gain(self.handle, FIRST, all, &mut got)
        )?;
        Ok(got)
    }

    pub fn now(&mut self) -> Result<Time, UhdError> {
        let (mut seconds, mut fraction) = (0, 0.0);
        call!(
            self.api,
            usrp_get_time_now(self.handle, FIRST, &mut seconds, &mut fraction)
        )?;
        Ok(Time { seconds, fraction })
    }

    pub fn streamer(&mut self) -> Result<Streamer, UhdError> {
        let mut streamer = Streamer {
            api: self.api.clone(),
            handle: null_mut(),
            event: null_mut(),
            middle: null_mut(),
            end: null_mut(),
        };
        call!(self.api, tx_streamer_make(&mut streamer.handle))?;
        call!(self.api, async_metadata_make(&mut streamer.event))?;
        call!(
            self.api,
            tx_metadata_make(&mut streamer.middle, false, 0, 0.0, false, false)
        )?;
        call!(
            self.api,
            tx_metadata_make(&mut streamer.end, false, 0, 0.0, false, true)
        )?;
        let mut channel = FIRST;
        let mut args = stream_args(&mut channel);
        call!(
            self.api,
            usrp_get_tx_stream(self.handle, &mut args, streamer.handle)
        )?;
        Ok(streamer)
    }
}

/// What only receiving needs.
impl Usrp {
    /// Receives from the `RX2` port.
    pub fn set_up_rx(&mut self, rate: f64, bandwidth: f64, gain: f64) -> Result<(), UhdError> {
        let all = c"".as_ptr();
        let port = c"RX2".as_ptr();
        call!(self.api, usrp_set_rx_antenna(self.handle, port, FIRST))?;
        call!(self.api, usrp_set_rx_gain(self.handle, gain, FIRST, all))?;
        call!(
            self.api,
            usrp_set_rx_bandwidth(self.handle, bandwidth, FIRST)
        )?;
        call!(self.api, usrp_set_rx_rate(self.handle, rate, FIRST))?;
        let mut got = 0.0;
        call!(self.api, usrp_get_rx_rate(self.handle, FIRST, &mut got))?;
        close("receive rate", rate, got, 1e-3)
    }

    /// Tunes to `hz`, with the radio's own carrier `offset` from it.
    pub fn tune_rx(&mut self, hz: f64, offset: f64) -> Result<(), UhdError> {
        let mut request = TuneRequest::new(hz, offset);
        let mut result = TuneResult::default();
        call!(
            self.api,
            usrp_set_rx_freq(self.handle, &mut request, FIRST, &mut result)
        )?;
        let mut got = 0.0;
        call!(self.api, usrp_get_rx_freq(self.handle, FIRST, &mut got))?;
        close("receive frequency", hz, got, 1.0)
    }

    pub fn rx_streamer(&mut self) -> Result<RxStreamer, UhdError> {
        let mut streamer = RxStreamer {
            api: self.api.clone(),
            handle: null_mut(),
            about: null_mut(),
        };
        call!(self.api, rx_streamer_make(&mut streamer.handle))?;
        call!(self.api, rx_metadata_make(&mut streamer.about))?;
        let mut channel = FIRST;
        let mut args = stream_args(&mut channel);
        call!(
            self.api,
            usrp_get_rx_stream(self.handle, &mut args, streamer.handle)
        )?;
        Ok(streamer)
    }
}

/// Streams 16-bit samples on one channel.
fn stream_args(channel: &mut usize) -> StreamArgs {
    StreamArgs {
        cpu_format: c"sc16".as_ptr(),
        otw_format: c"sc16".as_ptr(),
        args: c"".as_ptr(),
        channel_list: channel,
        n_channels: 1,
    }
}

impl TuneRequest {
    fn new(hz: f64, offset: f64) -> Self {
        Self {
            target_freq: hz,
            rf_freq_policy: POLICY_MANUAL,
            rf_freq: hz + offset,
            dsp_freq_policy: POLICY_AUTO,
            dsp_freq: 0.0,
            args: c"".as_ptr(),
        }
    }
}

impl Drop for Usrp {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            let _ = call!(self.api, usrp_free(&mut self.handle));
        }
    }
}

/// Where in a stream some samples are.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Part {
    /// The first, which leave at this time.
    First(Time),
    Middle,
    /// After the last.
    End,
}

/// An event's kind, as bits.
#[derive(Clone, Copy, Debug)]
pub(crate) struct EventCode(c_int);

impl EventCode {
    const UNDERFLOW: c_int = 0x2 | 0x10;
    const LOST: c_int = 0x4 | 0x20;
    const LATE: c_int = 0x8;

    /// The radio ran out of samples, or lost some on the way.
    pub fn is_gap(self) -> bool {
        self.0 & (Self::UNDERFLOW | Self::LOST) != 0
    }

    pub fn is_late(self) -> bool {
        self.0 & Self::LATE != 0
    }
}

/// A stream of samples to a radio.
pub(crate) struct Streamer {
    api: std::sync::Arc<Api>,
    handle: Handle,
    event: Handle,
    /// Reusable metadata handles for middle and end-of-burst packets, avoiding
    /// per-block allocations inside UHD.
    middle: Handle,
    end: Handle,
}

// SAFETY: UHD lets a streamer move between threads.
unsafe impl Send for Streamer {}

impl Streamer {
    /// Queues samples, and returns how many were taken before `timeout` (s).
    pub fn send(&mut self, iq: &[Iq16], part: Part, timeout: f64) -> Result<usize, UhdError> {
        let (mut about, owned) = match part {
            Part::First(time) => (self.describe_first(time)?, true),
            Part::Middle => (self.middle, false),
            Part::End => (self.end, false),
        };
        let mut samples: *const c_void = if iq.is_empty() {
            null()
        } else {
            iq.as_ptr().cast()
        };
        let mut sent = 0;
        let result = call!(
            self.api,
            tx_streamer_send(
                self.handle,
                &mut samples,
                iq.len(),
                &mut about,
                timeout,
                &mut sent
            )
        );
        if owned {
            let _ = call!(self.api, tx_metadata_free(&mut about));
        }
        result.map(|()| sent)
    }

    /// The next event, if one is waiting.
    pub fn event(&mut self) -> Result<Option<EventCode>, UhdError> {
        let mut valid = false;
        call!(
            self.api,
            tx_streamer_recv_async_msg(self.handle, &mut self.event, 0.0, &mut valid)
        )?;
        if !valid {
            return Ok(None);
        }
        let mut code = 0;
        call!(self.api, async_metadata_event_code(self.event, &mut code))?;
        Ok(Some(EventCode(code)))
    }

    fn describe_first(&self, time: Time) -> Result<Handle, UhdError> {
        let mut about = null_mut();
        call!(
            self.api,
            tx_metadata_make(&mut about, true, time.seconds, time.fraction, true, false)
        )?;
        Ok(about)
    }
}

impl Drop for Streamer {
    fn drop(&mut self) {
        if !self.end.is_null() {
            let _ = call!(self.api, tx_metadata_free(&mut self.end));
        }
        if !self.middle.is_null() {
            let _ = call!(self.api, tx_metadata_free(&mut self.middle));
        }
        if !self.event.is_null() {
            let _ = call!(self.api, async_metadata_free(&mut self.event));
        }
        if !self.handle.is_null() {
            let _ = call!(self.api, tx_streamer_free(&mut self.handle));
        }
    }
}

/// A stream of samples from a radio.
pub(crate) struct RxStreamer {
    api: std::sync::Arc<Api>,
    handle: Handle,
    about: Handle,
}

// SAFETY: UHD lets a streamer move between threads.
unsafe impl Send for RxStreamer {}

/// What became of a read, as a code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReadCode(pub c_int);

impl ReadCode {
    pub const OK: Self = Self(0);
    pub const TIMEOUT: Self = Self(1);
    pub const OVERFLOW: Self = Self(8);
}

impl RxStreamer {
    pub fn start(&mut self) -> Result<(), UhdError> {
        self.command(START)
    }

    pub fn stop(&mut self) -> Result<(), UhdError> {
        self.command(STOP)
    }

    /// Reads samples, and returns how many came before `timeout` (s), and
    /// when the first of them was heard.
    pub fn read(
        &mut self,
        iq: &mut [Iq16],
        timeout: f64,
    ) -> Result<(usize, ReadCode, Time), UhdError> {
        let mut samples: *mut c_void = iq.as_mut_ptr().cast();
        let mut read = 0;
        call!(
            self.api,
            rx_streamer_recv(
                self.handle,
                &mut samples,
                iq.len(),
                &mut self.about,
                timeout,
                false,
                &mut read
            )
        )?;
        let mut code = 0;
        call!(self.api, rx_metadata_error_code(self.about, &mut code))?;
        let (mut seconds, mut fraction) = (0, 0.0);
        call!(
            self.api,
            rx_metadata_time_spec(self.about, &mut seconds, &mut fraction)
        )?;
        Ok((read, ReadCode(code), Time { seconds, fraction }))
    }

    fn command(&mut self, mode: c_int) -> Result<(), UhdError> {
        let command = StreamCommand {
            mode,
            samples: 0,
            now: true,
            seconds: 0,
            fraction: 0.0,
        };
        call!(
            self.api,
            rx_streamer_issue_stream_cmd(self.handle, &command)
        )
    }
}

impl Drop for RxStreamer {
    fn drop(&mut self) {
        if !self.about.is_null() {
            let _ = call!(self.api, rx_metadata_free(&mut self.about));
        }
        if !self.handle.is_null() {
            let _ = call!(self.api, rx_streamer_free(&mut self.handle));
        }
    }
}

fn text(text: &str) -> Result<CString, UhdError> {
    CString::new(text).map_err(|error| UhdError::Load(error.to_string()))
}

fn close(what: &'static str, wanted: f64, got: f64, within: f64) -> Result<(), UhdError> {
    if (wanted - got).abs() <= within {
        return Ok(());
    }
    Err(UhdError::Setting { what, wanted, got })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_a_missing_library_says_so() {
        let error = Usrp::open(Path::new("/no/such/libuhd.so"), "")
            .err()
            .unwrap();
        assert!(matches!(&error, UhdError::Load(why) if why.contains("libuhd")));
    }

    #[test]
    fn test_a_library_that_is_not_uhd_says_so() {
        let error = Usrp::open(Path::new("libc.so.6"), "").err().unwrap();
        assert!(matches!(&error, UhdError::Load(why) if why.contains("uhd_")));
    }

    #[test]
    fn test_settings_are_checked() {
        assert!(close("gain", 1.0, 1.1, 0.2).is_ok());
        for got in [1.3, f64::NAN] {
            assert!(close("gain", 1.0, got, 0.2).is_err());
        }
    }

    #[test]
    fn test_events_are_told_apart() {
        for code in [0x2, 0x10, 0x4, 0x20] {
            assert!(EventCode(code).is_gap() && !EventCode(code).is_late());
        }
        assert!(EventCode(0x8).is_late() && !EventCode(0x8).is_gap());
        assert!(!EventCode(0x1).is_late() && !EventCode(0x1).is_gap());
    }
}
