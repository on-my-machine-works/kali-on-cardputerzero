//! Dynamic `librtlsdr.so.0` loader and async multi-URB IQ capture session.

use std::collections::VecDeque;
use std::ffi::{c_char, c_int, c_uchar, c_uint, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::audio::TunerGain;

const ASYNC_BUF_NUM: u32 = 12;
const ASYNC_BUF_LEN: u32 = 65_536;
const IQ_QUEUE_CAP: usize = 16;

type AsyncCb = unsafe extern "C" fn(*mut c_uchar, u32, *mut c_void);

#[derive(Copy, Clone)]
struct RtlApi {
    open: unsafe extern "C" fn(*mut *mut c_void, u32) -> c_int,
    close: unsafe extern "C" fn(*mut c_void) -> c_int,
    set_sample_rate: unsafe extern "C" fn(*mut c_void, u32) -> c_int,
    set_center_freq: unsafe extern "C" fn(*mut c_void, u32) -> c_int,
    set_tuner_bandwidth: Option<unsafe extern "C" fn(*mut c_void, u32) -> c_int>,
    set_tuner_gain_mode: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    set_tuner_gain: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    get_tuner_gains: unsafe extern "C" fn(*mut c_void, *mut c_int) -> c_int,
    set_agc_mode: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    reset_buffer: unsafe extern "C" fn(*mut c_void) -> c_int,
    read_async: unsafe extern "C" fn(*mut c_void, AsyncCb, *mut c_void, u32, u32) -> c_int,
    cancel_async: unsafe extern "C" fn(*mut c_void) -> c_int,
}

unsafe fn load_sym<T: Copy>(handle: *mut c_void, name: &[u8]) -> Option<T> {
    let ptr = unsafe { libc::dlsym(handle, name.as_ptr().cast::<c_char>()) };
    if ptr.is_null() {
        None
    } else {
        Some(unsafe { std::mem::transmute_copy(&ptr) })
    }
}

fn api() -> Option<&'static RtlApi> {
    static API: OnceLock<Option<RtlApi>> = OnceLock::new();
    API.get_or_init(|| {
        for soname in [
            b"librtlsdr.so.0\0".as_slice(),
            b"librtlsdr.so.2\0".as_slice(),
            b"librtlsdr.so\0".as_slice(),
        ] {
            // SAFETY: null-terminated SONAME; library stays loaded for process lifetime.
            let h = unsafe {
                libc::dlopen(
                    soname.as_ptr().cast::<c_char>(),
                    libc::RTLD_NOW | libc::RTLD_LOCAL,
                )
            };
            if h.is_null() {
                continue;
            }
            // SAFETY: symbol signatures match `rtl-sdr.h` C ABI.
            unsafe {
                let Some(open) = load_sym(h, b"rtlsdr_open\0") else {
                    continue;
                };
                let Some(close) = load_sym(h, b"rtlsdr_close\0") else {
                    continue;
                };
                let Some(set_sample_rate) = load_sym(h, b"rtlsdr_set_sample_rate\0") else {
                    continue;
                };
                let Some(set_center_freq) = load_sym(h, b"rtlsdr_set_center_freq\0") else {
                    continue;
                };
                let set_tuner_bandwidth = load_sym(h, b"rtlsdr_set_tuner_bandwidth\0");
                let Some(set_tuner_gain_mode) = load_sym(h, b"rtlsdr_set_tuner_gain_mode\0") else {
                    continue;
                };
                let Some(set_tuner_gain) = load_sym(h, b"rtlsdr_set_tuner_gain\0") else {
                    continue;
                };
                let Some(get_tuner_gains) = load_sym(h, b"rtlsdr_get_tuner_gains\0") else {
                    continue;
                };
                let Some(set_agc_mode) = load_sym(h, b"rtlsdr_set_agc_mode\0") else {
                    continue;
                };
                let Some(reset_buffer) = load_sym(h, b"rtlsdr_reset_buffer\0") else {
                    continue;
                };
                let Some(read_async) = load_sym(h, b"rtlsdr_read_async\0") else {
                    continue;
                };
                let Some(cancel_async) = load_sym(h, b"rtlsdr_cancel_async\0") else {
                    continue;
                };
                return Some(RtlApi {
                    open,
                    close,
                    set_sample_rate,
                    set_center_freq,
                    set_tuner_bandwidth,
                    set_tuner_gain_mode,
                    set_tuner_gain,
                    get_tuner_gains,
                    set_agc_mode,
                    reset_buffer,
                    read_async,
                    cancel_async,
                });
            }
        }
        None
    })
    .as_ref()
}

pub fn is_available() -> bool {
    api().is_some()
}

struct IqQueue {
    ready: VecDeque<Vec<u8>>,
    free: Vec<Vec<u8>>,
    closed: bool,
}

struct IqShared {
    lock: Mutex<IqQueue>,
    cv: Condvar,
}

impl IqShared {
    fn new() -> Arc<Self> {
        let mut free = Vec::with_capacity(IQ_QUEUE_CAP + 2);
        for _ in 0..(IQ_QUEUE_CAP + 2) {
            free.push(Vec::with_capacity(ASYNC_BUF_LEN as usize));
        }
        Arc::new(Self {
            lock: Mutex::new(IqQueue {
                ready: VecDeque::with_capacity(IQ_QUEUE_CAP),
                free,
                closed: false,
            }),
            cv: Condvar::new(),
        })
    }

    fn push_from_usb(&self, bytes: &[u8]) {
        let Ok(mut q) = self.lock.lock() else {
            return;
        };
        if q.closed {
            return;
        }
        let mut buf = if q.ready.len() >= IQ_QUEUE_CAP {
            q.ready.pop_front().unwrap_or_default()
        } else {
            q.free
                .pop()
                .unwrap_or_else(|| Vec::with_capacity(bytes.len()))
        };
        buf.clear();
        buf.extend_from_slice(bytes);
        q.ready.push_back(buf);
        self.cv.notify_one();
    }

    fn pop_timeout(&self, timeout: Duration) -> Result<Option<Vec<u8>>, IqClosed> {
        let Ok(mut q) = self.lock.lock() else {
            return Err(IqClosed);
        };
        if q.ready.is_empty() && !q.closed {
            let Ok((next, _)) = self.cv.wait_timeout(q, timeout) else {
                return Err(IqClosed);
            };
            q = next;
        }
        if let Some(buf) = q.ready.pop_front() {
            Ok(Some(buf))
        } else if q.closed {
            Err(IqClosed)
        } else {
            Ok(None)
        }
    }

    fn recycle(&self, mut buf: Vec<u8>) {
        buf.clear();
        if let Ok(mut q) = self.lock.lock() {
            if q.free.len() < IQ_QUEUE_CAP + 4 {
                q.free.push(buf);
            }
        }
    }

    fn flush(&self) {
        if let Ok(mut q) = self.lock.lock() {
            while let Some(mut buf) = q.ready.pop_front() {
                buf.clear();
                if q.free.len() < IQ_QUEUE_CAP + 4 {
                    q.free.push(buf);
                }
            }
        }
    }

    fn close(&self) {
        if let Ok(mut q) = self.lock.lock() {
            q.closed = true;
            self.cv.notify_all();
        }
    }
}

struct DevHandle {
    api: &'static RtlApi,
    /// Access serialized so control transfers never race `rtlsdr_close`.
    dev: Mutex<Option<usize>>,
    gains: Vec<i32>,
}

impl DevHandle {
    fn nearest_gain(&self, tenth_db: i32) -> i32 {
        self.gains
            .iter()
            .copied()
            .min_by_key(|&g| (g - tenth_db).abs())
            .unwrap_or(tenth_db)
    }

    fn configure_rf(&self, freq_hz: u64, bw_hz: u32, gain: TunerGain) -> Result<(), String> {
        let Ok(guard) = self.dev.lock() else {
            return Err("RTL-SDR mutex poisoned".into());
        };
        let Some(addr) = *guard else {
            return Err("RTL-SDR closed".into());
        };
        let dev = addr as *mut c_void;
        // SAFETY: `dev` is open while `Some(addr)` is held under `self.dev`.
        unsafe {
            if let Some(set_bw) = self.api.set_tuner_bandwidth {
                let _ = set_bw(dev, bw_hz);
            }
            match gain.tenth_db() {
                None => {
                    let _ = (self.api.set_tuner_gain_mode)(dev, 0);
                    let _ = (self.api.set_agc_mode)(dev, 1);
                }
                Some(want) => {
                    let snapped = self.nearest_gain(want);
                    let _ = (self.api.set_agc_mode)(dev, 0);
                    let _ = (self.api.set_tuner_gain_mode)(dev, 1);
                    let _ = (self.api.set_tuner_gain)(dev, snapped);
                }
            }
            let rc = (self.api.set_center_freq)(dev, freq_hz.min(u32::MAX as u64) as u32);
            if rc < 0 {
                return Err(format!("rtlsdr_set_center_freq({freq_hz}) failed ({rc})"));
            }
        }
        Ok(())
    }

    fn cancel(&self) {
        if let Ok(guard) = self.dev.lock() {
            if let Some(addr) = *guard {
                // SAFETY: `dev` remains valid until `close_after_join`.
                unsafe {
                    let _ = (self.api.cancel_async)(addr as *mut c_void);
                }
            }
        }
    }

    fn close_after_join(&self) {
        if let Ok(mut guard) = self.dev.lock() {
            if let Some(addr) = guard.take() {
                // SAFETY: async thread has returned; exclusive teardown.
                unsafe {
                    let _ = (self.api.close)(addr as *mut c_void);
                }
            }
        }
    }
}

struct CallbackCtx {
    iq: Arc<IqShared>,
    stop: Arc<AtomicBool>,
    dev_addr: usize,
    cancel_async: unsafe extern "C" fn(*mut c_void) -> c_int,
}

unsafe extern "C" fn usb_async_cb(buf: *mut c_uchar, len: u32, ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    // SAFETY: `ctx` points to `CallbackCtx` alive across `rtlsdr_read_async`.
    let cb = unsafe { &*(ctx as *const CallbackCtx) };
    if cb.stop.load(Ordering::Acquire) {
        unsafe {
            let _ = (cb.cancel_async)(cb.dev_addr as *mut c_void);
        }
        return;
    }
    if !buf.is_null() && len > 0 {
        let slice = unsafe { std::slice::from_raw_parts(buf, len as usize) };
        cb.iq.push_from_usb(slice);
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct IqClosed;

pub struct RtlSession {
    handle: Arc<DevHandle>,
    iq: Arc<IqShared>,
    stop: Arc<AtomicBool>,
    usb_thread: Option<JoinHandle<c_int>>,
}

impl RtlSession {
    pub fn open(
        dev_idx: usize,
        sample_rate_hz: u32,
        freq_hz: u64,
        bw_hz: u32,
        gain: TunerGain,
        stop: Arc<AtomicBool>,
    ) -> Result<Self, String> {
        let api = api().ok_or_else(|| "librtlsdr.so.0 not available".to_string())?;
        let mut raw_dev: *mut c_void = std::ptr::null_mut();
        // SAFETY: `raw_dev` receives the newly opened `rtlsdr_dev_t*` on `rc == 0`.
        let rc = unsafe { (api.open)(&mut raw_dev, dev_idx as c_uint) };
        if rc < 0 || raw_dev.is_null() {
            return Err(format!("usb_open failed ({rc}); check tuner/14P USB"));
        }

        let gains = unsafe {
            let count = (api.get_tuner_gains)(raw_dev, std::ptr::null_mut());
            if count > 0 && count <= 64 {
                let mut list = vec![0i32; count as usize];
                let got = (api.get_tuner_gains)(raw_dev, list.as_mut_ptr());
                if got > 0 {
                    list.truncate(got as usize);
                    list
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            }
        };

        let sr_rc = unsafe { (api.set_sample_rate)(raw_dev, sample_rate_hz) };
        if sr_rc < 0 {
            unsafe {
                let _ = (api.close)(raw_dev);
            }
            return Err(format!("rtlsdr_set_sample_rate failed ({sr_rc})"));
        }

        let handle = Arc::new(DevHandle {
            api,
            dev: Mutex::new(Some(raw_dev as usize)),
            gains,
        });
        if let Err(e) = handle.configure_rf(freq_hz, bw_hz, gain) {
            handle.close_after_join();
            return Err(e);
        }
        unsafe {
            let _ = (api.reset_buffer)(raw_dev);
        }

        let iq = IqShared::new();
        let iq_usb = iq.clone();
        let stop_usb = stop.clone();
        let dev_addr = raw_dev as usize;
        let usb_thread = thread::spawn(move || {
            let mut ctx = CallbackCtx {
                iq: iq_usb.clone(),
                stop: stop_usb,
                dev_addr,
                cancel_async: api.cancel_async,
            };
            // SAFETY: `dev_addr` stays open until `usb_thread.join()` completes in `Drop`.
            let rc = unsafe {
                (api.read_async)(
                    dev_addr as *mut c_void,
                    usb_async_cb,
                    (&mut ctx as *mut CallbackCtx).cast::<c_void>(),
                    ASYNC_BUF_NUM,
                    ASYNC_BUF_LEN,
                )
            };
            iq_usb.close();
            rc
        });

        Ok(Self {
            handle,
            iq,
            stop,
            usb_thread: Some(usb_thread),
        })
    }

    pub fn retune(&self, freq_hz: u64, bw_hz: u32, gain: TunerGain) -> Result<(), String> {
        self.handle.configure_rf(freq_hz, bw_hz, gain)?;
        self.iq.flush();
        Ok(())
    }

    pub fn recv_iq(&self, timeout: Duration) -> Result<Option<Vec<u8>>, IqClosed> {
        self.iq.pop_timeout(timeout)
    }

    pub fn recycle_iq(&self, buf: Vec<u8>) {
        self.iq.recycle(buf);
    }

    pub fn cancel(&self) {
        self.stop.store(true, Ordering::Release);
        self.iq.close();
        self.handle.cancel();
    }
}

impl Drop for RtlSession {
    fn drop(&mut self) {
        self.cancel();
        if let Some(h) = self.usb_thread.take() {
            let _ = h.join();
        }
        self.handle.close_after_join();
    }
}
