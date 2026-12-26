//! UHD's C API. All of this crate's `unsafe` code is confined to this module.
//!
//! UHD mutates internal handle state on every call (including error status), so a single
//! handle must not be used concurrently from two threads. Every method takes `&mut self`,
//! and [`Streamer`]/[`RxStreamer`] each hold an `Arc` to the parent [`UsrpHandle`] declared
//! *after* their own handles so Rust's drop order guarantees streamers are always freed
//! before their parent USRP device.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use libloading::Library;
use metor_sdr::Iq16;

const _: () = assert!(
    size_of::<Iq16>() == 4 && align_of::<Iq16>() == 2,
    "Iq16 must match UHD sc16 layout (interleaved i16 I and Q)"
);

type Handle = *mut c_void;
type Code = c_int;

const NO_ERROR: Code = 0;
/// All operations target channel 0 and motherboard 0.
const FIRST_CHANNEL: usize = 0;

/// Errors returned by UHD library loading, device configuration, or driver calls.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum UhdError {
    /// Failed to dynamically load `libuhd` or resolve required symbols.
    #[error("UHD could not be loaded: {0}")]
    Load(String),
    /// Invalid device or configuration argument string (e.g. NUL or delimiter injection).
    #[error("invalid UHD arguments: {0}")]
    InvalidArgs(String),
    /// A UHD C API call returned a non-zero error code.
    #[error("UHD's `{call}` gave error {code}: {message}")]
    Call {
        /// Name of the UHD function (without the `uhd_` prefix).
        call: &'static str,
        /// Raw UHD error code.
        code: i32,
        /// Driver error message retrieved from UHD.
        message: String,
    },
    /// The hardware coerced a setting outside the requested tolerance.
    #[error("UHD set the {what} to {got}, not {wanted}")]
    Setting {
        /// Human-readable name of the setting.
        what: &'static str,
        /// Requested value.
        wanted: f64,
        /// Actual value reported by the device.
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
    seconds: libc::time_t,
    fraction: f64,
}

const STREAM_CMD_START: c_int = b'a' as c_int;
const STREAM_CMD_STOP: c_int = b'o' as c_int;

/// Declares UHD C function pointers loaded dynamically from `libuhd` (each prefixed `uhd_`).
macro_rules! api {
    ($($name:ident($($arg:ty),* $(,)?);)*) => {
        struct Api {
            $($name: unsafe extern "C" fn($($arg),*) -> Code,)*
        }

        impl Api {
            /// Resolves all required `uhd_*` symbols from `library`.
            ///
            /// # Safety
            ///
            /// `library` must be a compatible `libuhd` shared library matching the C ABI
            /// signatures above, and must remain loaded for `'static` if the returned `Api`
            /// outlives `library`.
            unsafe fn load_symbols(library: &Library) -> Result<Self, libloading::Error> {
                Ok(Self {
                    $(
                        // SAFETY: Each symbol name and signature matches UHD's C header (`uhd.h`).
                        $name: unsafe {
                            *library.get(concat!("uhd_", stringify!($name), "\0").as_bytes())?
                        },
                    )*
                })
            }
        }
    };
}

api! {
    get_last_error(*mut c_char, usize);
    usrp_last_error(Handle, *mut c_char, usize);
    tx_streamer_last_error(Handle, *mut c_char, usize);
    rx_streamer_last_error(Handle, *mut c_char, usize);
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
    rx_metadata_time_spec(Handle, *mut libc::time_t, *mut f64);
    usrp_get_time_now(Handle, usize, *mut libc::time_t, *mut f64);
    usrp_get_tx_stream(Handle, *mut StreamArgs, Handle);
    tx_streamer_make(*mut Handle);
    tx_streamer_free(*mut Handle);
    tx_streamer_send(Handle, *mut *const c_void, usize, *mut Handle, f64, *mut usize);
    tx_streamer_recv_async_msg(Handle, *mut Handle, f64, *mut bool);
    tx_metadata_make(*mut Handle, bool, libc::time_t, f64, bool, bool);
    tx_metadata_free(*mut Handle);
    async_metadata_make(*mut Handle);
    async_metadata_free(*mut Handle);
    async_metadata_event_code(Handle, *mut c_int);
}

static LOADED_APIS: LazyLock<Mutex<HashMap<PathBuf, &'static Api>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

impl Api {
    /// Loads and caches UHD at `path` for the lifetime of the process (at most one `dlopen`
    /// per distinct path).
    fn load(path: &Path) -> Result<&'static Self, UhdError> {
        let mut cache = LOADED_APIS.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(&api) = cache.get(path) {
            return Ok(api);
        }
        let map_err = |error: libloading::Error| UhdError::Load(error.to_string());
        // SAFETY: Loading a shared library executes its ELF constructors; callers supply
        // the configured `libuhd.so` path (trusted system/deployment library).
        let library = unsafe { Library::new(path) }.map_err(map_err)?;
        // SAFETY: `library` is intentionally leaked below if symbol resolution succeeds,
        // keeping its code and UHD background threads mapped for `'static`. On error,
        // `library` drops cleanly without leaking.
        let api = unsafe { Self::load_symbols(&library) }.map_err(map_err)?;
        std::mem::forget(library);
        let leaked: &'static Self = Box::leak(Box::new(api));
        cache.insert(path.to_path_buf(), leaked);
        Ok(leaked)
    }

    fn check_global(&self, call: &'static str, code: Code) -> Result<(), UhdError> {
        if code == NO_ERROR {
            return Ok(());
        }
        Err(UhdError::Call {
            call,
            code,
            message: self.read_global_error(),
        })
    }

    fn check_usrp(&self, handle: Handle, call: &'static str, code: Code) -> Result<(), UhdError> {
        if code == NO_ERROR {
            return Ok(());
        }
        Err(UhdError::Call {
            call,
            code,
            message: self.read_handle_error(self.usrp_last_error, handle),
        })
    }

    fn check_tx(&self, handle: Handle, call: &'static str, code: Code) -> Result<(), UhdError> {
        if code == NO_ERROR {
            return Ok(());
        }
        Err(UhdError::Call {
            call,
            code,
            message: self.read_handle_error(self.tx_streamer_last_error, handle),
        })
    }

    fn check_rx(&self, handle: Handle, call: &'static str, code: Code) -> Result<(), UhdError> {
        if code == NO_ERROR {
            return Ok(());
        }
        Err(UhdError::Call {
            call,
            code,
            message: self.read_handle_error(self.rx_streamer_last_error, handle),
        })
    }

    fn read_global_error(&self) -> String {
        let mut buf = [0u8; 512];
        // SAFETY: `buf` is writable for `buf.len() - 1` bytes, preserving a trailing NUL.
        unsafe { (self.get_last_error)(buf.as_mut_ptr().cast(), buf.len() - 1) };
        c_buf_to_string(&buf)
    }

    fn read_handle_error(
        &self,
        getter: unsafe extern "C" fn(Handle, *mut c_char, usize) -> Code,
        handle: Handle,
    ) -> String {
        if handle.is_null() {
            return self.read_global_error();
        }
        let mut buf = [0u8; 512];
        // SAFETY: `handle` is live and non-null; `buf` is writable for `buf.len() - 1` bytes.
        let code = unsafe { getter(handle, buf.as_mut_ptr().cast(), buf.len() - 1) };
        if code != NO_ERROR {
            return self.read_global_error();
        }
        let text = c_buf_to_string(&buf);
        if text.is_empty() {
            self.read_global_error()
        } else {
            text
        }
    }
}

fn c_buf_to_string(buf: &[u8]) -> String {
    let text = CStr::from_bytes_until_nul(buf).unwrap_or_default();
    text.to_string_lossy().trim().to_owned()
}

/// Time on the radio's hardware clock as `(full_secs, frac_secs)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Time {
    pub seconds: libc::time_t,
    /// Fractional second in `[0.0, 1.0)`.
    pub fraction: f64,
}

/// RX channel setup parameters.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RxConfig {
    pub sample_rate_hz: f64,
    pub bandwidth_hz: f64,
    pub gain_db: f64,
}

/// Owned raw UHD USRP handle, freed on drop.
struct UsrpHandle {
    api: &'static Api,
    handle: Handle,
}

// SAFETY: UHD permits moving a USRP handle across threads; access is serialized via `Mutex`.
unsafe impl Send for UsrpHandle {}

impl Drop for UsrpHandle {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` was created by `usrp_make` and is freed exactly once here.
            // Every `Streamer` and `RxStreamer` holds an `Arc<Mutex<UsrpHandle>>` dropped after
            // its own streamer handle, so no streamer can outlive this USRP.
            let _ = unsafe { (self.api.usrp_free)(&mut self.handle) };
        }
    }
}

/// Thread-safe handle to a USRP device, shareable with TX/RX streamers and monitor.
#[derive(Clone)]
pub(crate) struct Usrp {
    inner: Arc<Mutex<UsrpHandle>>,
}

impl Usrp {
    pub(crate) fn open(library: &Path, args: &str) -> Result<Self, UhdError> {
        let api = Api::load(library)?;
        let c_args = to_c_string(args)?;
        let mut handle = null_mut();
        // SAFETY: `handle` is a valid out-pointer and `c_args` is NUL-terminated for the call.
        let code = unsafe { (api.usrp_make)(&mut handle, c_args.as_ptr()) };
        api.check_global("usrp_make", code)?;
        Ok(Self {
            inner: Arc::new(Mutex::new(UsrpHandle { api, handle })),
        })
    }

    fn lock(&self) -> MutexGuard<'_, UsrpHandle> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn set_rate(&self, rate_hz: f64) -> Result<(), UhdError> {
        let guard = self.lock();
        // SAFETY: `guard.handle` is a live USRP handle protected by the mutex.
        let code = unsafe { (guard.api.usrp_set_tx_rate)(guard.handle, rate_hz, FIRST_CHANNEL) };
        guard
            .api
            .check_usrp(guard.handle, "usrp_set_tx_rate", code)?;
        let mut got = 0.0;
        // SAFETY: `guard.handle` is live and `got` is a valid out-pointer.
        let code = unsafe { (guard.api.usrp_get_tx_rate)(guard.handle, FIRST_CHANNEL, &mut got) };
        guard
            .api
            .check_usrp(guard.handle, "usrp_get_tx_rate", code)?;
        ensure_within_tolerance("sample rate", rate_hz, got, 1e-3)
    }

    /// Tunes TX to `frequency_hz`, placing the local oscillator `lo_offset_hz` away.
    pub(crate) fn tune(&self, frequency_hz: f64, lo_offset_hz: f64) -> Result<(), UhdError> {
        let guard = self.lock();
        let mut request = TuneRequest::new(frequency_hz, lo_offset_hz);
        let mut result = TuneResult::default();
        // SAFETY: `guard.handle` is live; `request` and `result` are valid pointers for the call.
        let code = unsafe {
            (guard.api.usrp_set_tx_freq)(guard.handle, &mut request, FIRST_CHANNEL, &mut result)
        };
        guard
            .api
            .check_usrp(guard.handle, "usrp_set_tx_freq", code)?;
        let mut got = 0.0;
        // SAFETY: `guard.handle` is live and `got` is a valid out-pointer.
        let code = unsafe { (guard.api.usrp_get_tx_freq)(guard.handle, FIRST_CHANNEL, &mut got) };
        guard
            .api
            .check_usrp(guard.handle, "usrp_get_tx_freq", code)?;
        ensure_within_tolerance("frequency", frequency_hz, got, 1.0)?;
        ensure_within_tolerance(
            "carrier",
            frequency_hz + lo_offset_hz,
            result.actual_rf_freq,
            1e3,
        )
    }

    pub(crate) fn set_bandwidth(&self, bandwidth_hz: f64) -> Result<(), UhdError> {
        let guard = self.lock();
        // SAFETY: `guard.handle` is live.
        let code =
            unsafe { (guard.api.usrp_set_tx_bandwidth)(guard.handle, bandwidth_hz, FIRST_CHANNEL) };
        guard
            .api
            .check_usrp(guard.handle, "usrp_set_tx_bandwidth", code)
    }

    /// Sets TX gain in dB (may be changed dynamically while streaming).
    pub(crate) fn set_gain(&self, gain_db: f64) -> Result<(), UhdError> {
        let guard = self.lock();
        let all = c"".as_ptr();
        // SAFETY: `guard.handle` is live and `all` is a static NUL-terminated string.
        let code =
            unsafe { (guard.api.usrp_set_tx_gain)(guard.handle, gain_db, FIRST_CHANNEL, all) };
        guard.api.check_usrp(guard.handle, "usrp_set_tx_gain", code)
    }

    pub(crate) fn gain(&self) -> Result<f64, UhdError> {
        let guard = self.lock();
        let mut got = 0.0;
        let all = c"".as_ptr();
        // SAFETY: `guard.handle` is live, `all` is static NUL-terminated, and `got` is writable.
        let code =
            unsafe { (guard.api.usrp_get_tx_gain)(guard.handle, FIRST_CHANNEL, all, &mut got) };
        guard
            .api
            .check_usrp(guard.handle, "usrp_get_tx_gain", code)?;
        Ok(got)
    }

    pub(crate) fn now(&self) -> Result<Time, UhdError> {
        let guard = self.lock();
        let (mut seconds, mut fraction) = (0 as libc::time_t, 0.0);
        // SAFETY: `guard.handle` is live; `seconds` and `fraction` are valid out-pointers.
        let code = unsafe {
            (guard.api.usrp_get_time_now)(guard.handle, FIRST_CHANNEL, &mut seconds, &mut fraction)
        };
        guard
            .api
            .check_usrp(guard.handle, "usrp_get_time_now", code)?;
        Ok(Time { seconds, fraction })
    }

    pub(crate) fn tx_streamer(&self) -> Result<Streamer, UhdError> {
        let guard = self.lock();
        let api = guard.api;
        let mut handle = null_mut();
        // SAFETY: `handle` is a valid out-pointer.
        let code = unsafe { (api.tx_streamer_make)(&mut handle) };
        api.check_global("tx_streamer_make", code)?;

        let mut streamer = Streamer {
            api,
            handle,
            event: null_mut(),
            middle: null_mut(),
            end: null_mut(),
            _usrp: self.inner.clone(),
        };

        let mut event = null_mut();
        // SAFETY: `event` is a valid out-pointer.
        let code = unsafe { (api.async_metadata_make)(&mut event) };
        api.check_global("async_metadata_make", code)?;
        streamer.event = event;

        let mut middle = null_mut();
        let (has_time, start_of_burst, end_of_burst) = (false, false, false);
        // SAFETY: `middle` is a valid out-pointer.
        let code = unsafe {
            (api.tx_metadata_make)(&mut middle, has_time, 0, 0.0, start_of_burst, end_of_burst)
        };
        api.check_global("tx_metadata_make", code)?;
        streamer.middle = middle;

        let mut end = null_mut();
        let (has_time, start_of_burst, end_of_burst) = (false, false, true);
        // SAFETY: `end` is a valid out-pointer.
        let code = unsafe {
            (api.tx_metadata_make)(&mut end, has_time, 0, 0.0, start_of_burst, end_of_burst)
        };
        api.check_global("tx_metadata_make", code)?;
        streamer.end = end;

        let mut channel = FIRST_CHANNEL;
        let mut args = stream_args(&mut channel);
        // SAFETY: `guard.handle` and `streamer.handle` are live; `args` and `channel` outlive the call.
        let code = unsafe { (api.usrp_get_tx_stream)(guard.handle, &mut args, streamer.handle) };
        api.check_usrp(guard.handle, "usrp_get_tx_stream", code)?;
        Ok(streamer)
    }

    /// Configures RX on the `RX2` antenna port.
    pub(crate) fn set_up_rx(&self, config: RxConfig) -> Result<(), UhdError> {
        let guard = self.lock();
        let api = guard.api;
        let all = c"".as_ptr();
        let port = c"RX2".as_ptr();
        // SAFETY: `guard.handle` is live; `port` is a static NUL-terminated string.
        let code = unsafe { (api.usrp_set_rx_antenna)(guard.handle, port, FIRST_CHANNEL) };
        api.check_usrp(guard.handle, "usrp_set_rx_antenna", code)?;
        // SAFETY: `guard.handle` is live; `all` is a static NUL-terminated string.
        let code =
            unsafe { (api.usrp_set_rx_gain)(guard.handle, config.gain_db, FIRST_CHANNEL, all) };
        api.check_usrp(guard.handle, "usrp_set_rx_gain", code)?;
        // SAFETY: `guard.handle` is live.
        let code = unsafe {
            (api.usrp_set_rx_bandwidth)(guard.handle, config.bandwidth_hz, FIRST_CHANNEL)
        };
        api.check_usrp(guard.handle, "usrp_set_rx_bandwidth", code)?;
        // SAFETY: `guard.handle` is live.
        let code =
            unsafe { (api.usrp_set_rx_rate)(guard.handle, config.sample_rate_hz, FIRST_CHANNEL) };
        api.check_usrp(guard.handle, "usrp_set_rx_rate", code)?;
        let mut got = 0.0;
        // SAFETY: `guard.handle` is live and `got` is a valid out-pointer.
        let code = unsafe { (api.usrp_get_rx_rate)(guard.handle, FIRST_CHANNEL, &mut got) };
        api.check_usrp(guard.handle, "usrp_get_rx_rate", code)?;
        ensure_within_tolerance("receive rate", config.sample_rate_hz, got, 1e-3)
    }

    /// Tunes RX to `frequency_hz`, placing the local oscillator `lo_offset_hz` away.
    pub(crate) fn tune_rx(&self, frequency_hz: f64, lo_offset_hz: f64) -> Result<(), UhdError> {
        let guard = self.lock();
        let mut request = TuneRequest::new(frequency_hz, lo_offset_hz);
        let mut result = TuneResult::default();
        // SAFETY: `guard.handle` is live; `request` and `result` are valid pointers for the call.
        let code = unsafe {
            (guard.api.usrp_set_rx_freq)(guard.handle, &mut request, FIRST_CHANNEL, &mut result)
        };
        guard
            .api
            .check_usrp(guard.handle, "usrp_set_rx_freq", code)?;
        let mut got = 0.0;
        // SAFETY: `guard.handle` is live and `got` is a valid out-pointer.
        let code = unsafe { (guard.api.usrp_get_rx_freq)(guard.handle, FIRST_CHANNEL, &mut got) };
        guard
            .api
            .check_usrp(guard.handle, "usrp_get_rx_freq", code)?;
        ensure_within_tolerance("receive frequency", frequency_hz, got, 1.0)
    }

    pub(crate) fn rx_streamer(&self) -> Result<RxStreamer, UhdError> {
        let guard = self.lock();
        let api = guard.api;
        let mut handle = null_mut();
        // SAFETY: `handle` is a valid out-pointer.
        let code = unsafe { (api.rx_streamer_make)(&mut handle) };
        api.check_global("rx_streamer_make", code)?;

        let mut streamer = RxStreamer {
            api,
            handle,
            metadata: null_mut(),
            _usrp: self.inner.clone(),
        };

        let mut metadata = null_mut();
        // SAFETY: `metadata` is a valid out-pointer.
        let code = unsafe { (api.rx_metadata_make)(&mut metadata) };
        api.check_global("rx_metadata_make", code)?;
        streamer.metadata = metadata;

        let mut channel = FIRST_CHANNEL;
        let mut args = stream_args(&mut channel);
        // SAFETY: `guard.handle` and `streamer.handle` are live; `args` and `channel` outlive the call.
        let code = unsafe { (api.usrp_get_rx_stream)(guard.handle, &mut args, streamer.handle) };
        api.check_usrp(guard.handle, "usrp_get_rx_stream", code)?;
        Ok(streamer)
    }
}

/// Builds 1-channel `sc16` stream args pointing at `channel`.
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
    fn new(frequency_hz: f64, lo_offset_hz: f64) -> Self {
        Self {
            target_freq: frequency_hz,
            rf_freq_policy: POLICY_MANUAL,
            rf_freq: frequency_hz + lo_offset_hz,
            dsp_freq_policy: POLICY_AUTO,
            dsp_freq: 0.0,
            args: c"".as_ptr(),
        }
    }
}

/// Burst position for a TX send call.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Part {
    /// First packet of a timed burst departing at `Time`.
    First(Time),
    /// Interior packet of an ongoing burst.
    Middle,
    /// Zero-sample end-of-burst marker.
    End,
}

/// Bitmask of UHD async TX event codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EventCode(c_int);

impl EventCode {
    const UNDERFLOW: c_int = 0x2 | 0x10;
    const LOST: c_int = 0x4 | 0x20;
    const LATE: c_int = 0x8;

    /// Returns `true` if the radio ran out of TX samples or lost packets in transit.
    pub(crate) fn is_gap(self) -> bool {
        self.0 & (Self::UNDERFLOW | Self::LOST) != 0
    }

    /// Returns `true` if TX samples arrived after their scheduled departure timestamp.
    pub(crate) fn is_late(self) -> bool {
        self.0 & Self::LATE != 0
    }
}

/// RAII wrapper for a transient UHD TX metadata handle.
struct OwnedTxMetadata {
    api: &'static Api,
    handle: Handle,
}

impl OwnedTxMetadata {
    fn new_first(api: &'static Api, time: Time) -> Result<Self, UhdError> {
        let mut handle = null_mut();
        let (has_time, start_of_burst, end_of_burst) = (true, true, false);
        // SAFETY: `handle` is a valid out-pointer.
        let code = unsafe {
            (api.tx_metadata_make)(
                &mut handle,
                has_time,
                time.seconds,
                time.fraction,
                start_of_burst,
                end_of_burst,
            )
        };
        api.check_global("tx_metadata_make", code)?;
        Ok(Self { api, handle })
    }
}

impl Drop for OwnedTxMetadata {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` was allocated by `tx_metadata_make` and is freed once here.
            let _ = unsafe { (self.api.tx_metadata_free)(&mut self.handle) };
        }
    }
}

/// A transmit streamer owned by a [`Usrp`].
pub(crate) struct Streamer {
    api: &'static Api,
    handle: Handle,
    event: Handle,
    /// Reusable metadata handles for middle and end-of-burst packets (avoids per-block allocs).
    middle: Handle,
    end: Handle,
    /// Declared last so `Streamer::drop` always frees the streamer before `UsrpHandle` drops.
    _usrp: Arc<Mutex<UsrpHandle>>,
}

// SAFETY: UHD permits moving a TX streamer to a dedicated thread while USRP controls are
// accessed from another thread.
unsafe impl Send for Streamer {}

impl Streamer {
    /// Queues `samples` and returns how many were accepted before `timeout` elapsed.
    pub(crate) fn send(
        &mut self,
        samples: &[Iq16],
        part: Part,
        timeout: Duration,
    ) -> Result<usize, UhdError> {
        let owned_first;
        let mut metadata = match part {
            Part::First(time) => {
                owned_first = OwnedTxMetadata::new_first(self.api, time)?;
                owned_first.handle
            }
            Part::Middle => self.middle,
            Part::End => self.end,
        };
        let mut sample_ptr: *const c_void = if samples.is_empty() {
            null()
        } else {
            samples.as_ptr().cast()
        };
        let timeout_secs = timeout.as_secs_f64();
        let mut sent = 0usize;
        // SAFETY: `self.handle` is a live 1-channel `sc16` TX streamer; `sample_ptr` points to
        // `samples.len()` `Iq16` elements (verified matching `sc16` layout) or is NULL when
        // `samples.len() == 0`; `metadata` and `sent` are valid for the duration of the call.
        let code = unsafe {
            (self.api.tx_streamer_send)(
                self.handle,
                &mut sample_ptr,
                samples.len(),
                &mut metadata,
                timeout_secs,
                &mut sent,
            )
        };
        self.api.check_tx(self.handle, "tx_streamer_send", code)?;
        Ok(sent)
    }

    /// Polls for the next asynchronous TX event without blocking.
    pub(crate) fn poll_event(&mut self) -> Result<Option<EventCode>, UhdError> {
        let mut valid = false;
        // SAFETY: `self.handle` and `self.event` are live handles; `valid` is a valid out-pointer.
        let code = unsafe {
            (self.api.tx_streamer_recv_async_msg)(self.handle, &mut self.event, 0.0, &mut valid)
        };
        self.api
            .check_tx(self.handle, "tx_streamer_recv_async_msg", code)?;
        if !valid {
            return Ok(None);
        }
        let mut event_code = 0;
        // SAFETY: `self.event` is a populated async metadata handle; `event_code` is writable.
        let code = unsafe { (self.api.async_metadata_event_code)(self.event, &mut event_code) };
        self.api.check_global("async_metadata_event_code", code)?;
        Ok(Some(EventCode(event_code)))
    }
}

impl Drop for Streamer {
    fn drop(&mut self) {
        if !self.end.is_null() {
            // SAFETY: `self.end` was created by `tx_metadata_make` and is freed once here.
            let _ = unsafe { (self.api.tx_metadata_free)(&mut self.end) };
        }
        if !self.middle.is_null() {
            // SAFETY: `self.middle` was created by `tx_metadata_make` and is freed once here.
            let _ = unsafe { (self.api.tx_metadata_free)(&mut self.middle) };
        }
        if !self.event.is_null() {
            // SAFETY: `self.event` was created by `async_metadata_make` and is freed once here.
            let _ = unsafe { (self.api.async_metadata_free)(&mut self.event) };
        }
        if !self.handle.is_null() {
            // SAFETY: `self.handle` was created by `tx_streamer_make` and is freed before `_usrp`.
            let _ = unsafe { (self.api.tx_streamer_free)(&mut self.handle) };
        }
    }
}

/// Raw outcome of a single UHD RX read call.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RawRxRead {
    pub samples: usize,
    pub code: ReadCode,
    pub time: Time,
}

/// UHD RX metadata error code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReadCode(pub c_int);

impl ReadCode {
    pub(crate) const OK: Self = Self(0);
    pub(crate) const TIMEOUT: Self = Self(1);
    pub(crate) const OVERFLOW: Self = Self(8);
}

/// A receive streamer owned by a [`Usrp`].
pub(crate) struct RxStreamer {
    api: &'static Api,
    handle: Handle,
    metadata: Handle,
    /// Declared last so `RxStreamer::drop` always frees the streamer before `UsrpHandle` drops.
    _usrp: Arc<Mutex<UsrpHandle>>,
}

// SAFETY: UHD permits moving an RX streamer to a dedicated thread while USRP controls and
// TX streamer are used on other threads.
unsafe impl Send for RxStreamer {}

impl RxStreamer {
    pub(crate) fn start(&mut self) -> Result<(), UhdError> {
        self.issue_command(STREAM_CMD_START)
    }

    pub(crate) fn stop(&mut self) -> Result<(), UhdError> {
        self.issue_command(STREAM_CMD_STOP)
    }

    /// Receives up to `samples.len()` samples before `timeout` elapses.
    pub(crate) fn read(
        &mut self,
        samples: &mut [Iq16],
        timeout: Duration,
    ) -> Result<RawRxRead, UhdError> {
        let mut sample_ptr: *mut c_void = if samples.is_empty() {
            null_mut()
        } else {
            samples.as_mut_ptr().cast()
        };
        let timeout_secs = timeout.as_secs_f64();
        let mut read = 0usize;
        // SAFETY: `self.handle` is a live 1-channel `sc16` RX streamer; `sample_ptr` points to
        // an exclusively borrowed writable buffer of `samples.len()` `Iq16` values (or is NULL
        // when empty); `self.metadata` and `read` are valid for the duration of the call.
        let code = unsafe {
            (self.api.rx_streamer_recv)(
                self.handle,
                &mut sample_ptr,
                samples.len(),
                &mut self.metadata,
                timeout_secs,
                false,
                &mut read,
            )
        };
        self.api.check_rx(self.handle, "rx_streamer_recv", code)?;
        let mut rx_code = 0;
        // SAFETY: `self.metadata` is a live RX metadata handle; `rx_code` is writable.
        let code = unsafe { (self.api.rx_metadata_error_code)(self.metadata, &mut rx_code) };
        self.api.check_global("rx_metadata_error_code", code)?;
        let (mut seconds, mut fraction) = (0 as libc::time_t, 0.0);
        // SAFETY: `self.metadata` is live; `seconds` and `fraction` are writable out-pointers.
        let code =
            unsafe { (self.api.rx_metadata_time_spec)(self.metadata, &mut seconds, &mut fraction) };
        self.api.check_global("rx_metadata_time_spec", code)?;
        Ok(RawRxRead {
            samples: read,
            code: ReadCode(rx_code),
            time: Time { seconds, fraction },
        })
    }

    fn issue_command(&mut self, mode: c_int) -> Result<(), UhdError> {
        let command = StreamCommand {
            mode,
            samples: 0,
            now: true,
            seconds: 0,
            fraction: 0.0,
        };
        // SAFETY: `self.handle` is live and `command` outlives the call.
        let code = unsafe { (self.api.rx_streamer_issue_stream_cmd)(self.handle, &command) };
        self.api
            .check_rx(self.handle, "rx_streamer_issue_stream_cmd", code)
    }
}

impl Drop for RxStreamer {
    fn drop(&mut self) {
        if !self.metadata.is_null() {
            // SAFETY: `self.metadata` was created by `rx_metadata_make` and is freed once here.
            let _ = unsafe { (self.api.rx_metadata_free)(&mut self.metadata) };
        }
        if !self.handle.is_null() {
            // SAFETY: `self.handle` was created by `rx_streamer_make` and is freed before `_usrp`.
            let _ = unsafe { (self.api.rx_streamer_free)(&mut self.handle) };
        }
    }
}

fn to_c_string(text: &str) -> Result<CString, UhdError> {
    CString::new(text).map_err(|error| UhdError::InvalidArgs(error.to_string()))
}

fn ensure_within_tolerance(
    what: &'static str,
    wanted: f64,
    got: f64,
    within: f64,
) -> Result<(), UhdError> {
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
        assert!(ensure_within_tolerance("gain", 1.0, 1.1, 0.2).is_ok());
        for got in [1.3, f64::NAN] {
            assert!(ensure_within_tolerance("gain", 1.0, got, 0.2).is_err());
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
