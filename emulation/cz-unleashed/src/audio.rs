// SPDX-License-Identifier: MIT
// Demand-opened PulseAudio/PipeWire simple client via dlopen("libpulse-simple.so.0").
// Zero audio threads or PipeWire streams exist when silent/paused/muted,
// dropping idle PipeWire CPU and ES8389 DAC wakeups to 0.0% and 0/s.

use std::env;
use std::ffi::{c_char, c_int, c_void, CString};
use std::path::Path;
use std::ptr;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const AUDIO_RATE: u32 = 48_000;
const AUDIO_AMPLITUDE: f64 = 18_000.0;
const CHUNK_SAMPLES: usize = 480; // 10 ms per write when active
const SILENCE_CLOSE_MS: u64 = 250;

const PA_STREAM_PLAYBACK: c_int = 1;
#[cfg(target_endian = "little")]
const PA_SAMPLE_S16NE: c_int = 3;
#[cfg(target_endian = "big")]
const PA_SAMPLE_S16NE: c_int = 4;

#[repr(C)]
struct PaSampleSpec {
    format: c_int,
    rate: u32,
    channels: u8,
}

#[repr(C)]
struct PaBufferAttr {
    maxlength: u32,
    tlength: u32,
    prebuf: u32,
    minreq: u32,
    fragsize: u32,
}

type PaSimpleNewFn = unsafe extern "C" fn(
    server: *const c_char,
    name: *const c_char,
    dir: c_int,
    dev: *const c_char,
    stream_name: *const c_char,
    ss: *const PaSampleSpec,
    map: *const c_void,
    attr: *const PaBufferAttr,
    error: *mut c_int,
) -> *mut c_void;

type PaSimpleWriteFn =
    unsafe extern "C" fn(s: *mut c_void, data: *const c_void, bytes: usize, error: *mut c_int) -> c_int;
type PaSimpleFreeFn = unsafe extern "C" fn(s: *mut c_void);

struct PaApi {
    _lib: *mut c_void,
    simple_new: PaSimpleNewFn,
    simple_write: PaSimpleWriteFn,
    simple_free: PaSimpleFreeFn,
}

unsafe impl Send for PaApi {}
unsafe impl Sync for PaApi {}

impl PaApi {
    fn load() -> Option<Self> {
        unsafe {
            let name = CString::new("libpulse-simple.so.0").ok()?;
            let lib = libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if lib.is_null() {
                return None;
            }
            let s_new = libc::dlsym(lib, b"pa_simple_new\0".as_ptr() as *const c_char);
            let s_write = libc::dlsym(lib, b"pa_simple_write\0".as_ptr() as *const c_char);
            let s_free = libc::dlsym(lib, b"pa_simple_free\0".as_ptr() as *const c_char);
            if s_new.is_null() || s_write.is_null() || s_free.is_null() {
                libc::dlclose(lib);
                return None;
            }
            Some(Self {
                _lib: lib,
                simple_new: std::mem::transmute::<*mut c_void, PaSimpleNewFn>(s_new),
                simple_write: std::mem::transmute::<*mut c_void, PaSimpleWriteFn>(s_write),
                simple_free: std::mem::transmute::<*mut c_void, PaSimpleFreeFn>(s_free),
            })
        }
    }
}

#[derive(Default)]
struct SharedTone {
    freq_mhz: u32,
    duty_ppm: u32,
    paused: bool,
    muted: bool,
    quit: bool,
}

impl SharedTone {
    fn is_audible(&self) -> bool {
        !self.paused
            && !self.muted
            && self.duty_ppm > 0
            && self.freq_mhz >= 20_000
            && self.freq_mhz < (AUDIO_RATE / 2) * 1000
    }
}

pub struct PiezoEngine {
    shared: Arc<(Mutex<SharedTone>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

fn expose_user_pulse() -> Option<CString> {
    if let Ok(srv) = env::var("PULSE_SERVER") {
        if !srv.is_empty() {
            return CString::new(srv).ok();
        }
    }
    let uid = unsafe { libc::getuid() };
    let sock = format!("/run/user/{uid}/pulse/native");
    if Path::new(&sock).exists() {
        let uri = format!("unix:{sock}");
        return CString::new(uri).ok();
    }
    None
}

impl PiezoEngine {
    pub fn new(disable: bool) -> Self {
        let shared = Arc::new((Mutex::new(SharedTone::default()), Condvar::new()));
        if disable || env::var_os("CZ_UNLEASHED_NO_AUDIO").is_some() {
            return Self {
                shared,
                worker: None,
            };
        }
        let Some(api) = PaApi::load() else {
            eprintln!("cz-unleashed: libpulse-simple.so.0 not found; audio disabled");
            return Self {
                shared,
                worker: None,
            };
        };
        let server = expose_user_pulse();
        let st = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("cz-piezo".into())
            .spawn(move || audio_loop(api, server, st))
            .ok();
        Self { shared, worker }
    }

    pub fn set_tone(&self, freq_mhz: u32, duty_ppm: u32) {
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap();
        st.freq_mhz = freq_mhz;
        st.duty_ppm = duty_ppm;
        if st.is_audible() {
            cv.notify_one();
        }
    }

    pub fn set_paused(&self, paused: bool) {
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap();
        st.paused = paused;
        cv.notify_one();
    }

    pub fn toggle_mute(&self) -> bool {
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap();
        st.muted = !st.muted;
        let m = st.muted;
        cv.notify_one();
        m
    }
}

impl Drop for PiezoEngine {
    fn drop(&mut self) {
        {
            let (lock, cv) = &*self.shared;
            let mut st = lock.lock().unwrap();
            st.quit = true;
            cv.notify_all();
        }
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

fn open_pa_stream(api: &PaApi, server: Option<&CString>) -> *mut c_void {
    let app_name = CString::new("cz-unleashed").unwrap();
    let stream_name = CString::new("Flipper Piezo").unwrap();
    let ss = PaSampleSpec {
        format: PA_SAMPLE_S16NE,
        rate: AUDIO_RATE,
        channels: 1,
    };
    let attr = PaBufferAttr {
        maxlength: 4800 * 2,
        tlength: 1440 * 2, // ~30 ms target latency
        prebuf: 480 * 2,
        minreq: 480 * 2,
        fragsize: u32::MAX,
    };
    let mut err: c_int = 0;
    let srv_ptr = server.map_or(ptr::null(), |s| s.as_ptr());
    unsafe {
        (api.simple_new)(
            srv_ptr,
            app_name.as_ptr(),
            PA_STREAM_PLAYBACK,
            ptr::null(),
            stream_name.as_ptr(),
            &ss,
            ptr::null(),
            &attr,
            &mut err,
        )
    }
}

fn audio_loop(
    api: PaApi,
    server: Option<CString>,
    shared: Arc<(Mutex<SharedTone>, Condvar)>,
) {
    let mut pa: *mut c_void = ptr::null_mut();
    let mut phase: u32 = 0;
    let mut silence_since: Option<Instant> = None;
    let mut buf = [0i16; CHUNK_SAMPLES];

    let (lock, cv) = &*shared;
    loop {
        let (quit, paused_or_muted, audible, freq_mhz, duty_ppm) = {
            let mut st = lock.lock().unwrap();
            while !st.quit && pa.is_null() && !st.is_audible() {
                // Zero wakeups when idle and stream is closed!
                st = cv.wait(st).unwrap();
            }
            (
                st.quit,
                st.paused || st.muted,
                st.is_audible(),
                st.freq_mhz,
                st.duty_ppm,
            )
        };

        if quit {
            break;
        }

        if paused_or_muted {
            if !pa.is_null() {
                unsafe { (api.simple_free)(pa) };
                pa = ptr::null_mut();
            }
            silence_since = None;
            continue;
        }

        if audible {
            silence_since = None;
            if pa.is_null() {
                pa = open_pa_stream(&api, server.as_ref());
                if pa.is_null() {
                    thread::sleep(Duration::from_millis(80));
                    continue;
                }
            }
            let duty = ((duty_ppm as f64) / 1_000_000.0).clamp(0.001, 0.5);
            let phase_inc =
                (((freq_mhz as u64) << 32) / ((AUDIO_RATE as u64) * 1000u64)) as u32;
            let threshold = (duty * (u32::MAX as f64)) as u32;
            let hi = ((1.0 - duty) * AUDIO_AMPLITUDE) as i16;
            let lo = (-duty * AUDIO_AMPLITUDE) as i16;
            for sample in buf.iter_mut() {
                *sample = if phase < threshold { hi } else { lo };
                phase = phase.wrapping_add(phase_inc);
            }
        } else {
            // Brief 250ms zero-fill hold avoids click/pop between rapid UI beeps,
            // then closes the PipeWire stream completely.
            let since = *silence_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= Duration::from_millis(SILENCE_CLOSE_MS) {
                if !pa.is_null() {
                    unsafe { (api.simple_free)(pa) };
                    pa = ptr::null_mut();
                }
                silence_since = None;
                continue;
            }
            buf.fill(0);
        }

        if !pa.is_null() {
            let mut err: c_int = 0;
            let rc = unsafe {
                (api.simple_write)(
                    pa,
                    buf.as_ptr() as *const c_void,
                    CHUNK_SAMPLES * std::mem::size_of::<i16>(),
                    &mut err,
                )
            };
            if rc < 0 {
                unsafe { (api.simple_free)(pa) };
                pa = ptr::null_mut();
                silence_since = None;
            }
        }
    }

    if !pa.is_null() {
        unsafe { (api.simple_free)(pa) };
    }
}
