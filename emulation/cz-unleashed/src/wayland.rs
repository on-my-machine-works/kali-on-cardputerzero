// SPDX-License-Identifier: MIT
// Pure-Rust Wayland xdg-shell + wl_shm + wl_keyboard client (zero SDL2/SDL3/xkbcommon).

use std::collections::VecDeque;
use std::ffi::CString;
use std::fs;
use std::io;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd};

use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_keyboard, wl_registry, wl_seat, wl_shm, wl_shm_pool,
    wl_surface,
};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, QueueHandle, WEnum};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

use crate::draw::{PANEL_H, PANEL_W};

const SLOTS: usize = 3;
const FRAME_BYTES: usize = PANEL_W * PANEL_H * 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputAction {
    Dpad(usize), // 0 up, 1 down, 2 left, 3 right, 4 ok, 5 back
    Softkey(usize), // 0..4 (physical keys 4..8)
}

#[derive(Clone, Copy, Debug)]
pub enum WlEvent {
    Key { action: InputAction, down: bool },
    FocusGained,
    FocusLost,
    Closed,
}

/// Map Linux evdev keycodes (as delivered directly by `wl_keyboard::Event::Key`)
/// to Flipper D-pad buttons or CardputerZero 5-slot softkeys (4..8 / Z..B / F4..F8 / Q,T,P,M,I).
pub fn map_evdev_key(code: u32) -> Option<InputAction> {
    match code {
        // Softkeys 0..4 (physical keys 4..8, czctl Z..B, F4..F8, desktop Q/T/P/M/I + F1)
        5 | 62 | 44 | 16 => Some(InputAction::Softkey(0)), // 4, F4, Z, Q -> Exit
        6 | 63 | 45 | 20 => Some(InputAction::Softkey(1)), // 5, F5, X, T -> LCD palette
        7 | 64 | 46 | 25 => Some(InputAction::Softkey(2)), // 6, F6, C, P -> Pause
        8 | 65 | 47 | 50 => Some(InputAction::Softkey(3)), // 7, F7, V, M -> Mute
        9 | 66 | 48 | 23 | 59 => Some(InputAction::Softkey(4)), // 8, F8, B, I, F1 -> Info

        // D-pad & OK / Back
        103 | 17 => Some(InputAction::Dpad(0)),      // Up, W
        108 | 31 => Some(InputAction::Dpad(1)),      // Down, S
        105 | 30 => Some(InputAction::Dpad(2)),      // Left, A
        106 | 32 => Some(InputAction::Dpad(3)),      // Right, D
        28 | 57 | 96 => Some(InputAction::Dpad(4)),  // Enter, Space, KP_Enter -> OK
        14 | 1 => Some(InputAction::Dpad(5)),        // Backspace, Esc -> Back
        _ => None,
    }
}

struct ShmSlot {
    buffer: wl_buffer::WlBuffer,
}

#[derive(Default)]
struct State {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    seat: Option<wl_seat::WlSeat>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    configured: bool,
    closed: bool,
    busy: [bool; SLOTS],
    ack_pending: bool,
    confirmed: bool,
    events: VecDeque<WlEvent>,
}

pub struct WaylandWindow {
    conn: Connection,
    queue: EventQueue<State>,
    state: State,
    surface: wl_surface::WlSurface,
    _xdg_surface: xdg_surface::XdgSurface,
    _toplevel: xdg_toplevel::XdgToplevel,
    slots: Vec<ShmSlot>,
    map: *mut u8,
    map_len: usize,
    next_slot: usize,
}

impl WaylandWindow {
    pub fn connect() -> io::Result<Self> {
        let conn = Connection::connect_to_env().map_err(io::Error::other)?;
        let (globals, queue) =
            wayland_client::globals::registry_queue_init::<State>(&conn).map_err(io::Error::other)?;
        let qh = queue.handle();

        let mut state = State::default();
        for g in globals.contents().clone_list() {
            match g.interface.as_str() {
                "wl_compositor" => {
                    state.compositor =
                        Some(globals.registry().bind(g.name, 4.min(g.version), &qh, ()));
                }
                "wl_shm" => {
                    state.shm = Some(globals.registry().bind(g.name, 1, &qh, ()));
                }
                "xdg_wm_base" => {
                    state.wm_base =
                        Some(globals.registry().bind(g.name, 2.min(g.version), &qh, ()));
                }
                "wl_seat" => {
                    state.seat = Some(globals.registry().bind(g.name, 5.min(g.version), &qh, ()));
                }
                _ => {}
            }
        }

        let missing = |n: &str| io::Error::other(format!("Wayland compositor missing {n}"));
        let compositor = state.compositor.clone().ok_or_else(|| missing("wl_compositor"))?;
        let shm = state.shm.clone().ok_or_else(|| missing("wl_shm"))?;
        let wm_base = state.wm_base.clone().ok_or_else(|| missing("xdg_wm_base"))?;

        let surface = compositor.create_surface(&qh, ());
        let xdg_surf = wm_base.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surf.get_toplevel(&qh, ());
        toplevel.set_app_id("org.kali.cz-unleashed".into());
        toplevel.set_title("Flipper Zero Unleashed".into());
        toplevel.set_min_size(PANEL_W as i32, PANEL_H as i32);
        toplevel.set_max_size(PANEL_W as i32, PANEL_H as i32);
        toplevel.set_fullscreen(None);
        surface.commit();

        let map_len = SLOTS * FRAME_BYTES;
        let mem_name = CString::new("cz-unleashed-shm").unwrap();
        let mut raw = unsafe { libc::memfd_create(mem_name.as_ptr(), libc::MFD_CLOEXEC) };
        if raw < 0 {
            let tmpl = CString::new("/dev/shm/cz-unleashed-XXXXXX").unwrap();
            let mut buf = tmpl.into_bytes_with_nul();
            raw = unsafe { libc::mkstemp(buf.as_mut_ptr() as *mut libc::c_char) };
            if raw < 0 {
                return Err(io::Error::last_os_error());
            }
            unsafe {
                let _ = libc::unlink(buf.as_ptr() as *const libc::c_char);
            }
        }
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        if unsafe { libc::ftruncate(fd.as_raw_fd(), map_len as libc::off_t) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let map = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                map_len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if map == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }

        let pool = shm.create_pool(fd.as_fd(), map_len as i32, &qh, ());
        let mut slots = Vec::with_capacity(SLOTS);
        for i in 0..SLOTS {
            let buffer = pool.create_buffer(
                (i * FRAME_BYTES) as i32,
                PANEL_W as i32,
                PANEL_H as i32,
                (PANEL_W * 4) as i32,
                wl_shm::Format::Xrgb8888,
                &qh,
                i,
            );
            slots.push(ShmSlot { buffer });
        }
        pool.destroy();

        let mut win = Self {
            conn,
            queue,
            state,
            surface,
            _xdg_surface: xdg_surf,
            _toplevel: toplevel,
            slots,
            map: map.cast(),
            map_len,
            next_slot: 0,
        };

        for _ in 0..60 {
            win.pump()?;
            if win.state.configured {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        eprintln!("cz-unleashed: Wayland wl_shm ready, pid={}", unsafe {
            libc::getpid()
        });
        Ok(win)
    }

    pub fn poll_fd(&self) -> RawFd {
        self.conn.as_fd().as_raw_fd()
    }

    pub fn pump(&mut self) -> io::Result<()> {
        self.conn.flush().map_err(io::Error::other)?;
        self.queue
            .dispatch_pending(&mut self.state)
            .map_err(io::Error::other)?;
        if let Some(guard) = self.conn.prepare_read() {
            match guard.read() {
                Ok(_) => {}
                Err(wayland_client::backend::WaylandError::Io(e))
                    if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(io::Error::other(e)),
            }
            self.queue
                .dispatch_pending(&mut self.state)
                .map_err(io::Error::other)?;
        }
        Ok(())
    }

    pub fn next_event(&mut self) -> Option<WlEvent> {
        if self.state.closed {
            self.state.closed = false;
            return Some(WlEvent::Closed);
        }
        self.state.events.pop_front()
    }

    /// Present a 320x170 XRGB8888 frame. Returns `Ok(true)` if deferred because all 3
    /// buffers are currently held by the compositor, or `Ok(false)` if committed.
    pub fn present(&mut self, pixels_bytes: &[u8], guest_ready: bool) -> io::Result<bool> {
        self.pump()?;
        let Some(slot_idx) = (0..SLOTS)
            .map(|i| (self.next_slot + i) % SLOTS)
            .find(|&i| !self.state.busy[i])
        else {
            return Ok(true);
        };
        self.next_slot = (slot_idx + 1) % SLOTS;

        unsafe {
            let dst =
                std::slice::from_raw_parts_mut(self.map.add(slot_idx * FRAME_BYTES), FRAME_BYTES);
            dst.copy_from_slice(pixels_bytes);
        }

        self.state.busy[slot_idx] = true;
        self.surface
            .attach(Some(&self.slots[slot_idx].buffer), 0, 0);
        self.surface
            .damage(0, 0, PANEL_W as i32, PANEL_H as i32);

        if guest_ready && !self.state.confirmed && !self.state.ack_pending {
            let qh = self.queue.handle();
            let _cb = self.surface.frame(&qh, ());
            self.state.ack_pending = true;
        }
        self.surface.commit();
        self.conn.flush().map_err(io::Error::other)?;
        Ok(false)
    }
}

impl Drop for WaylandWindow {
    fn drop(&mut self) {
        for slot in &self.slots {
            slot.buffer.destroy();
        }
        if !self.map.is_null() && self.map_len > 0 {
            unsafe {
                libc::munmap(self.map.cast(), self.map_len);
            }
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for State {
    fn event(
        _: &mut Self,
        base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            base.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for State {
    fn event(
        state: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
            state.configured = true;
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for State {
    fn event(
        state: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Close = event {
            state.closed = true;
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, usize> for State {
    fn event(
        state: &mut Self,
        _: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            if let Some(b) = state.busy.get_mut(*index) {
                *b = false;
            }
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            state.ack_pending = false;
            if !state.confirmed {
                state.confirmed = true;
                let pid = unsafe { libc::getpid() };
                eprintln!("cz-unleashed: compositor acknowledged guest frame pid={pid}");
                if fs::write("display.ready.tmp", format!("{pid} wl_shm 320x170\n")).is_ok() {
                    let _ = fs::rename("display.ready.tmp", "display.ready");
                }
            }
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            let has = caps.contains(wl_seat::Capability::Keyboard);
            match (has, state.keyboard.take()) {
                (true, None) => state.keyboard = Some(seat.get_keyboard(qh, ())),
                (true, Some(k)) => state.keyboard = Some(k),
                (false, Some(k)) => k.release(),
                (false, None) => {}
            }
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Enter { .. } => {
                state.events.push_back(WlEvent::FocusGained);
            }
            wl_keyboard::Event::Leave { .. } => {
                state.events.push_back(WlEvent::FocusLost);
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(ks),
                ..
            } => {
                let down = match ks {
                    wl_keyboard::KeyState::Pressed => true,
                    wl_keyboard::KeyState::Released => false,
                    _ => return,
                };
                if let Some(action) = map_evdev_key(key) {
                    state.events.push_back(WlEvent::Key { action, down });
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, wayland_client::globals::GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &wayland_client::globals::GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(State: ignore wl_compositor::WlCompositor);
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: ignore wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore wl_surface::WlSurface);
