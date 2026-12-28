use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use super::state_machine::evdev_keys::{
    prune_stale_pressed_map, EvdevKeyMap, KEY_LEFTALT, KEY_LEFTCTRL, KEY_LEFTMETA, KEY_LEFTSHIFT,
    KEY_RIGHTALT, KEY_RIGHTCTRL, KEY_RIGHTMETA, KEY_RIGHTSHIFT,
};
use super::state_machine::{InputStateMachine, KeyMap};
use super::{is_hotkey_recording, InputAction, ListenerConfig, LISTENER_CFG_VER};

const EV_KEY: u16 = 0x01;
const EV_REL: u16 = 0x02;
const EV_ABS: u16 = 0x03;
const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_MT_POSITION_X: u16 = 0x35;
const ABS_MT_POSITION_Y: u16 = 0x36;
const KEY_RELEASE: i32 = 0;
const KEY_PRESS: i32 = 1;
const KEY_REPEAT: i32 = 2;

const BTN_LEFT: u16 = 0x110;
const BTN_RIGHT: u16 = 0x111;
const BTN_MIDDLE: u16 = 0x112;
const BTN_TOUCH: u16 = 0x14A;
const REL_X: u16 = 0x00;
const REL_Y: u16 = 0x01;
const REL_HWHEEL: u16 = 0x06;
const REL_WHEEL: u16 = 0x08;
const REL_WHEEL_HI_RES: u16 = 0x0b;
const REL_HWHEEL_HI_RES: u16 = 0x0c;

#[repr(C)]
#[derive(Clone, Copy)]
struct InputEvent {
    tv_sec: i64,
    tv_usec: i64,
    ev_type: u16,
    code: u16,
    value: i32,
}

// poll() returns devices in fd-list order. Merge their samples before dispatch:
// a Ctrl release can otherwise emit a tap before an earlier wheel sample.
fn order_samples(samples: &mut [(usize, InputEvent)]) {
    samples.sort_by_key(|(_, ev)| {
        let ctrl = ev.ev_type == EV_KEY && matches!(u32::from(ev.code), KEY_LEFTCTRL | KEY_RIGHTCTRL);
        let priority = match (ctrl, ev.value) {
            (true, KEY_PRESS) => 0,
            (true, KEY_RELEASE) => 2,
            _ => 1,
        };
        (ev.tv_sec, ev.tv_usec, priority)
    });
}

#[test]
fn wheel_precedes_ctrl_release_regardless_of_device_order() {
    for ctrl in [KEY_LEFTCTRL, KEY_RIGHTCTRL] {
        let up = InputEvent {
            tv_sec: 1, tv_usec: 3, ev_type: EV_KEY, code: ctrl as u16, value: KEY_RELEASE,
        };
        let down = InputEvent { tv_usec: 1, value: KEY_PRESS, ..up };
        for us in [1, 2, 3, 4] {
            let wheel = InputEvent {
                tv_usec: us, ev_type: EV_REL, code: REL_WHEEL_HI_RES, value: 30, ..up
            };
            for mut batch in [[(0, down), (0, up), (1, wheel)], [(1, wheel), (0, down), (0, up)]] {
                order_samples(&mut batch);
                assert_eq!(batch[0].1.value, KEY_PRESS);
                assert_eq!(batch[1].1.ev_type == EV_REL, us <= 3);
            }
        }
    }
}

/// Query real-time physically held modifier keys directly from the Linux kernel via `EVIOCGKEY`
/// so a missed `KEY_RELEASE` (e.g. lock screen, workspace switch, Bluetooth reconnect) can NEVER
/// leave a phantom modifier stuck and block global hotkeys like `Ctrl+Shift+Z`.
fn query_kernel_mods(devices: &[EvdevDevice]) -> Option<Vec<&'static str>> {
    // EVIOCGKEY(96) = _IOC(_IOC_READ=2, 'E'=0x45, 0x18, 96)
    const EVIOCGKEY_96: u64 = (2u64 << 30) | (96u64 << 16) | ((b'E' as u64) << 8) | 0x18;
    let mut any_ok = false;
    let mut alt = false;
    let mut ctrl = false;
    let mut shift = false;
    let mut sup = false;
    let bit_set = |buf: &[u8; 96], code: u32| -> bool {
        let idx = (code / 8) as usize;
        idx < buf.len() && (buf[idx] & (1u8 << (code % 8))) != 0
    };
    for dev in devices {
        let mut buf = [0u8; 96];
        let ret = unsafe {
            libc::ioctl(
                dev.file.as_raw_fd(),
                EVIOCGKEY_96 as libc::Ioctl,
                buf.as_mut_ptr(),
            )
        };
        if ret >= 0 {
            any_ok = true;
            if bit_set(&buf, KEY_LEFTALT) || bit_set(&buf, KEY_RIGHTALT) {
                alt = true;
            }
            if bit_set(&buf, KEY_LEFTCTRL) || bit_set(&buf, KEY_RIGHTCTRL) {
                ctrl = true;
            }
            if bit_set(&buf, KEY_LEFTSHIFT) || bit_set(&buf, KEY_RIGHTSHIFT) {
                shift = true;
            }
            if bit_set(&buf, KEY_LEFTMETA) || bit_set(&buf, KEY_RIGHTMETA) {
                sup = true;
            }
        }
    }
    if !any_ok {
        return None;
    }
    let mut mods = Vec::new();
    if alt {
        mods.push("alt");
    }
    if ctrl {
        mods.push("ctrl");
    }
    if shift {
        mods.push("shift");
    }
    if sup {
        mods.push("super");
    }
    Some(mods)
}

struct EvdevDevice {
    name: String,
    file: File,
    pressed: HashMap<u16, Instant>,
}

fn scan_evdev_devices(existing_names: &HashSet<String>) -> Vec<EvdevDevice> {
    let mut added = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/dev/input") {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("event") && !existing_names.contains(&name) {
                if let Ok(file) = std::fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(entry.path())
                {
                    added.push(EvdevDevice {
                        name,
                        file,
                        pressed: HashMap::new(),
                    });
                }
            }
        }
    }
    added
}

fn rebuild_pressed(devices: &[EvdevDevice]) -> HashSet<u32> {
    let mut all = HashSet::new();
    for d in devices {
        for &code in d.pressed.keys() {
            all.insert(code as u32);
        }
    }
    all
}

fn build_pollfds(devices: &[EvdevDevice]) -> Vec<libc::pollfd> {
    devices
        .iter()
        .map(|d| libc::pollfd {
            fd: d.file.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        })
        .collect()
}

/// Zero-privilege fallback when user is not in the `input` group:
/// poll PRIMARY selection changes so text selection popup still works out of the box.
fn run_primary_selection_fallback<F>(cfg: Arc<Mutex<ListenerConfig>>, on_event: F) -> !
where
    F: Fn(InputAction),
{
    let mut last_sel = crate::platform::selection::read_passive(None).unwrap_or_default();
    loop {
        std::thread::sleep(std::time::Duration::from_millis(220));
        let enabled = cfg
            .lock()
            .map(|c| c.enable_mouse_selection)
            .unwrap_or(true);
        if !enabled {
            continue;
        }
        let cur = crate::platform::selection::read_passive(None).unwrap_or_default();
        if !cur.is_empty() && cur != last_sel {
            last_sel = cur;
            on_event(InputAction::SelectionGesture {
                is_multi_click: false,
                started_on_text: true,
                drag_span: None,
                evdev_delta: None,
            });
        }
    }
}

/// Prune any stale keys (e.g. missed KEY_RELEASE across suspend/device reset)
/// so a stuck key never permanently breaks global hotkeys or hover triggers.
fn prune_stale_device_keys(devices: &mut [EvdevDevice], now: Instant) -> bool {
    let mut pruned = false;
    for dev in devices {
        if prune_stale_pressed_map(&mut dev.pressed, now) {
            pruned = true;
        }
    }
    pruned
}

/// Drop disconnected devices and periodically scan for hot-plugged keyboards & mice.
fn refresh_evdev_devices(
    devices: &mut Vec<EvdevDevice>,
    mut dead_indices: Vec<usize>,
    last_dev_scan: &mut Instant,
    now: Instant,
) -> bool {
    let mut devices_changed = false;
    if !dead_indices.is_empty() {
        dead_indices.sort_unstable();
        dead_indices.dedup();
        for idx in dead_indices.into_iter().rev() {
            if idx < devices.len() {
                devices.remove(idx);
                devices_changed = true;
            }
        }
    }
    if devices_changed || now.duration_since(*last_dev_scan).as_secs() >= 4 {
        *last_dev_scan = now;
        let existing: HashSet<String> = devices.iter().map(|d| d.name.clone()).collect();
        let added = scan_evdev_devices(&existing);
        if !added.is_empty() {
            devices.extend(added);
            devices_changed = true;
        }
    }
    devices_changed
}

pub fn start_input_listener<F>(cfg: Arc<Mutex<ListenerConfig>>, on_event: F)
where
    F: Fn(InputAction) + Send + 'static,
{
    std::thread::Builder::new()
        .name("hoverdict-evdev".into())
        .spawn(move || {
            let mut devices = scan_evdev_devices(&HashSet::new());
            if devices.is_empty() {
                run_primary_selection_fallback(cfg, on_event);
            }

            let snap = cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let mut local_ver = LISTENER_CFG_VER.load(Ordering::Acquire);
            let mut sm = InputStateMachine::new(snap, Instant::now());
            let mut last_abs_x: Option<i32> = None;
            let mut last_abs_y: Option<i32> = None;
            let mut drag_start_evdev: Option<(i64, i64)> = None;
            let mut drag_start_x11: Option<(i32, i32)> = None;
            let mut last_dev_scan = Instant::now();
            let mut was_recording = false;

            let ev_size = std::mem::size_of::<InputEvent>();
            let mut raw_buf = vec![0u8; ev_size * 32];
            let mut samples = Vec::with_capacity(64);
            let mut pollfds = build_pollfds(&devices);

            let emit_all = |acts: Vec<InputAction>| {
                for act in acts {
                    on_event(act);
                }
            };

            loop {
                for p in &mut pollfds {
                    p.revents = 0;
                }

                let ret = if pollfds.is_empty() {
                    std::thread::sleep(std::time::Duration::from_millis(80));
                    0
                } else {
                    unsafe { libc::poll(pollfds.as_mut_ptr(), pollfds.len() as libc::nfds_t, 40) }
                };
                if ret < 0 {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    continue;
                }

                let now = Instant::now();
                let cur_ver = LISTENER_CFG_VER.load(Ordering::Acquire);
                if cur_ver != local_ver {
                    let next = cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    sm.update_config(next);
                    local_ver = cur_ver;
                }

                if prune_stale_device_keys(&mut devices, now) {
                    sm.sync_pressed_codes(&rebuild_pressed(&devices));
                }

                let recording = is_hotkey_recording();
                if recording {
                    was_recording = true;
                } else if was_recording {
                    was_recording = false;
                    for dev in &mut devices {
                        dev.pressed.clear();
                    }
                    sm.sync_pressed_codes(&HashSet::new());
                }

                // Process wheel input before the hover deadline in the same poll.
                samples.clear();

                let mut dead_indices: Vec<usize> = Vec::new();
                for (idx, pfd) in pollfds.iter().enumerate() {
                    if (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
                        dead_indices.push(idx);
                        continue;
                    }
                    if (pfd.revents & libc::POLLIN) == 0 {
                        continue;
                    }
                    let n = match devices[idx].file.read(&mut raw_buf) {
                        Ok(n) if n >= ev_size => n,
                        Err(e) if e.raw_os_error() == Some(libc::ENODEV) => {
                            dead_indices.push(idx);
                            continue;
                        }
                        _ => continue,
                    };
                    let mut off = 0;
                    while off + ev_size <= n {
                        let ev: InputEvent = unsafe {
                            std::ptr::read_unaligned(raw_buf.as_ptr().add(off) as *const InputEvent)
                        };
                        off += ev_size;
                        samples.push((idx, ev));
                    }
                }

                order_samples(&mut samples);
                for &(idx, ev) in &samples {
                    if ev.ev_type == EV_ABS {
                        if ev.code == ABS_X || ev.code == ABS_MT_POSITION_X {
                            if let Some(prev) = last_abs_x {
                                let raw_d = ev.value - prev;
                                let d = raw_d.abs();
                                if d > 2 && d < 4000 {
                                    let scaled = (d / 4).max(1);
                                    crate::platform::cursor::record_evdev_motion(
                                        (raw_d / 4) as i64,
                                        0,
                                    );
                                    sm.on_relative_motion(scaled, true, now);
                                    if sm.is_gesture_active() {
                                        sm.on_evdev_gesture_motion(raw_d / 4, 0);
                                    }
                                }
                            }
                            last_abs_x = Some(ev.value);
                        } else if ev.code == ABS_Y || ev.code == ABS_MT_POSITION_Y {
                            if let Some(prev) = last_abs_y {
                                let raw_d = ev.value - prev;
                                let d = raw_d.abs();
                                if d > 2 && d < 4000 {
                                    let scaled = (d / 4).max(1);
                                    crate::platform::cursor::record_evdev_motion(
                                        0,
                                        (raw_d / 4) as i64,
                                    );
                                    sm.on_relative_motion(scaled, true, now);
                                    if sm.is_gesture_active() {
                                        sm.on_evdev_gesture_motion(0, raw_d / 4);
                                    }
                                }
                            }
                            last_abs_y = Some(ev.value);
                        }
                        continue;
                    }
                    if ev.ev_type == EV_REL {
                        if ev.code == REL_X || ev.code == REL_Y {
                            if ev.code == REL_X {
                                crate::platform::cursor::record_evdev_motion(
                                    ev.value as i64,
                                    0,
                                );
                                if sm.is_gesture_active() {
                                    sm.on_evdev_gesture_motion(ev.value, 0);
                                }
                            } else {
                                crate::platform::cursor::record_evdev_motion(
                                    0,
                                    ev.value as i64,
                                );
                                if sm.is_gesture_active() {
                                    sm.on_evdev_gesture_motion(0, ev.value);
                                }
                            }
                            sm.on_relative_motion(ev.value, ev.value.abs() > 1, now);
                        } else if ev.value != 0 && matches!(ev.code,
                            REL_WHEEL | REL_HWHEEL | REL_WHEEL_HI_RES | REL_HWHEEL_HI_RES)
                        {
                            if sm.ctrl_held::<EvdevKeyMap>() {
                                emit_all(sm.on_ctrl_scroll());
                            }
                            if ev.code == REL_WHEEL {
                                emit_all(sm.on_scroll_wheel(recording));
                            }
                        }
                        continue;
                    }
                    if ev.ev_type != EV_KEY {
                        continue;
                    }

                    if ev.code == BTN_LEFT {
                        if ev.value == KEY_PRESS {
                            last_abs_x = None;
                            last_abs_y = None;
                            drag_start_evdev =
                                Some(crate::platform::cursor::evdev_motion_snapshot());
                            drag_start_x11 = crate::platform::cursor::query_pointer_fast();
                            emit_all(sm.on_evdev_lbutton_down(now, recording));
                        } else if ev.value == KEY_RELEASE {
                            let x11_span = match (
                                drag_start_x11.take(),
                                crate::platform::cursor::query_pointer_fast(),
                            ) {
                                (Some((x0, y0)), Some((x1, y1)))
                                    if (x1 - x0).abs() + (y1 - y0).abs() >= 6 =>
                                {
                                    Some([x0, y0, x1, y1])
                                }
                                _ => None,
                            };
                            let evdev_delta = drag_start_evdev.take().and_then(|(sx, sy)| {
                                let (ex, ey) =
                                    crate::platform::cursor::evdev_motion_snapshot();
                                let dx = (ex - sx).clamp(-8000, 8000) as i32;
                                let dy = (ey - sy).clamp(-8000, 8000) as i32;
                                (dx.abs() + dy.abs() >= 6).then_some((dx, dy))
                            });
                            let mut acts = sm.on_evdev_lbutton_up(now, recording);
                            for act in &mut acts {
                                if let InputAction::SelectionGesture {
                                    is_multi_click,
                                    drag_span,
                                    evdev_delta: act_delta,
                                    ..
                                } = act
                                {
                                    if !*is_multi_click && drag_span.is_none() {
                                        if let Some(span) = x11_span {
                                            *drag_span = Some(span);
                                        } else {
                                            *act_delta = evdev_delta;
                                        }
                                    }
                                }
                            }
                            emit_all(acts);
                        }
                        continue;
                    }
                    if ev.code == BTN_TOUCH && ev.value == KEY_PRESS {
                        if !recording {
                            on_event(InputAction::OutsideClick);
                        }
                        continue;
                    }
                    if ev.code == BTN_RIGHT && (ev.value == KEY_PRESS || ev.value == KEY_RELEASE) {
                        if sm.gesture_button_is("right") || sm.is_gesture_active() {
                            emit_all(sm.on_evdev_gesture_button(
                                "right",
                                ev.value == KEY_PRESS,
                                recording,
                            ));
                        } else if ev.value == KEY_PRESS && !recording {
                            on_event(InputAction::Dismiss);
                        }
                        continue;
                    }
                    if ev.code == BTN_MIDDLE && (ev.value == KEY_PRESS || ev.value == KEY_RELEASE) {
                        if sm.gesture_button_is("middle") || sm.is_gesture_active() {
                            emit_all(sm.on_evdev_gesture_button(
                                "middle",
                                ev.value == KEY_PRESS,
                                recording,
                            ));
                        }
                        continue;
                    }

                    if ev.value == KEY_REPEAT {
                        if let Some(ts) = devices[idx].pressed.get_mut(&ev.code) {
                            *ts = now;
                        }
                        continue;
                    }

                    if ev.value == KEY_PRESS || ev.value == KEY_RELEASE {
                        let is_down = ev.value == KEY_PRESS;
                        if is_down {
                            devices[idx].pressed.insert(ev.code, now);
                        } else {
                            devices[idx].pressed.remove(&ev.code);
                        }
                        let pressed = rebuild_pressed(&devices);
                        let mods_override = if EvdevKeyMap::is_modifier(ev.code as u32) {
                            None
                        } else {
                            query_kernel_mods(&devices)
                        };
                        let acts = sm.on_key::<EvdevKeyMap>(
                            ev.code as u32,
                            is_down,
                            now,
                            recording,
                            |k| pressed.contains(&k),
                            mods_override,
                            true,
                        );
                        emit_all(acts);
                    }
                }

                emit_all(sm.on_timer::<EvdevKeyMap>(now, recording));
                if refresh_evdev_devices(&mut devices, dead_indices, &mut last_dev_scan, now) {
                    sm.sync_pressed_codes(&rebuild_pressed(&devices));
                    pollfds = build_pollfds(&devices);
                }
            }
        })
        .ok();
}
