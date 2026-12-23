//! The OBS source: settings, properties and lifetime. All capture work lives in
//! [`crate::engine`].

use std::ffi::{c_char, c_void, CStr, CString};
use std::ptr;
use std::sync::{Arc, Mutex};

use obs_sys::*;

use crate::draw::negotiate_color_space;
use crate::engine::{lock, Engine};
use crate::log::{guard, info};
use crate::{locale, platform};

/// The setting value `win-capture` uses for "nothing selected yet".
const NO_DISPLAY: &CStr = c"DUMMY";

// Setting keys match `monitor_capture`, so its settings can be pasted across.
const MONITOR_ID: &CStr = c"monitor_id";
const CAPTURE_CURSOR: &CStr = c"capture_cursor";
const FORCE_SDR: &CStr = c"force_sdr";

#[derive(Debug, Clone, PartialEq, Eq)]
struct Settings {
    monitor_id: String,
    capture_cursor: bool,
    force_sdr: bool,
}

struct DisplayCapture {
    source: *mut obs_source_t,
    settings: Mutex<Settings>,
    engine: Mutex<Option<Arc<Engine>>>,
}

impl DisplayCapture {
    fn engine(&self) -> Option<Arc<Engine>> {
        lock(&self.engine).clone()
    }

    /// Swaps the engine. The old one is dropped after the lock is released,
    /// because dropping it enters the graphics context.
    fn set_engine(&self, engine: Option<Arc<Engine>>) {
        let old = std::mem::replace(&mut *lock(&self.engine), engine);
        drop(old);
    }

    fn update(&self, new: Settings) {
        let display_changed = {
            let mut settings = lock(&self.settings);
            let changed = settings.monitor_id != new.monitor_id;
            *settings = new;
            changed
        };
        self.log_settings();
        if display_changed {
            self.set_engine(None);
        }
    }

    fn log_settings(&self) {
        // SAFETY: the source outlives its private data.
        let name = unsafe { text(obs_source_get_name(self.source)) };
        info!("'{name}' settings: {:?}", lock(&self.settings));
    }

    fn tick(&self) {
        // Duplication costs the system something even when nobody is looking,
        // so it only runs while the source is on screen.
        // SAFETY: the source outlives its private data.
        if !unsafe { obs_source_showing(self.source) } {
            self.set_engine(None);
            return;
        }
        if self.engine().is_none() {
            let monitor_id = lock(&self.settings).monitor_id.clone();
            if !monitor_id.is_empty() && monitor_id.as_bytes() != NO_DISPLAY.to_bytes() {
                self.set_engine(Engine::acquire(&monitor_id));
            }
        }
        if let Some(engine) = self.engine() {
            engine.poll();
        }
    }

    fn render(&self) {
        let (capture_cursor, force_sdr) = {
            let settings = lock(&self.settings);
            (settings.capture_cursor, settings.force_sdr)
        };
        if let Some(engine) = self.engine() {
            engine.render(capture_cursor, force_sdr);
        }
    }

    fn size(&self) -> (u32, u32) {
        self.engine().map_or((0, 0), |engine| engine.size())
    }

    fn color_space(&self) -> gs_color_space {
        match self.engine() {
            Some(engine) if !lock(&self.settings).force_sdr => engine.color_space(),
            _ => GS_CS_SRGB,
        }
    }
}

/// Copies a C string. Null reads as empty.
///
/// # Safety
/// `s` must be null or NUL-terminated.
unsafe fn text(s: *const c_char) -> String {
    if s.is_null() {
        return String::new();
    }
    // SAFETY: non-null and NUL-terminated per the contract.
    unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned()
}

/// # Safety
/// `settings` must be a live `obs_data_t`.
unsafe fn read_settings(settings: *mut obs_data_t) -> Settings {
    // SAFETY: per the contract; keys are NUL-terminated literals.
    unsafe {
        Settings {
            monitor_id: text(obs_data_get_string(settings, MONITOR_ID.as_ptr())),
            capture_cursor: obs_data_get_bool(settings, CAPTURE_CURSOR.as_ptr()),
            force_sdr: obs_data_get_bool(settings, FORCE_SDR.as_ptr()),
        }
    }
}

/// # Safety
/// `data` must be null or a pointer `create` returned that has not been
/// destroyed.
unsafe fn instance<'a>(data: *mut c_void) -> Option<&'a DisplayCapture> {
    // SAFETY: per the contract. Only shared references are ever created.
    unsafe { data.cast::<DisplayCapture>().as_ref() }
}

unsafe extern "C" fn get_name(_type_data: *mut c_void) -> *const c_char {
    locale::text(c"RustDisplayCapture")
}

unsafe extern "C" fn create(settings: *mut obs_data_t, source: *mut obs_source_t) -> *mut c_void {
    guard("create", ptr::null_mut(), || {
        let capture = Box::new(DisplayCapture {
            source,
            // SAFETY: libobs passes live settings.
            settings: Mutex::new(unsafe { read_settings(settings) }),
            engine: Mutex::new(None),
        });
        capture.log_settings();
        Box::into_raw(capture).cast()
    })
}

unsafe extern "C" fn destroy(data: *mut c_void) {
    if !data.is_null() {
        guard("destroy", (), || {
            // SAFETY: `data` came from `create`, and libobs destroys it exactly
            // once, after all other callbacks have returned.
            drop(unsafe { Box::from_raw(data.cast::<DisplayCapture>()) })
        });
    }
}

unsafe extern "C" fn update(data: *mut c_void, settings: *mut obs_data_t) {
    // SAFETY: libobs passes this source's data and live settings.
    guard("update", (), || unsafe {
        if let Some(capture) = instance(data) {
            capture.update(read_settings(settings));
        }
    });
}

unsafe extern "C" fn get_defaults(settings: *mut obs_data_t) {
    // SAFETY: libobs passes live settings; all strings are literals.
    unsafe {
        obs_data_set_default_string(settings, MONITOR_ID.as_ptr(), NO_DISPLAY.as_ptr());
        obs_data_set_default_bool(settings, CAPTURE_CURSOR.as_ptr(), true);
        obs_data_set_default_bool(settings, FORCE_SDR.as_ptr(), false);
    }
}

unsafe extern "C" fn get_properties(data: *mut c_void) -> *mut obs_properties_t {
    // SAFETY: libobs passes this source's data, or null for a bare type query.
    // libobs copies every string, so temporaries are fine.
    guard("get_properties", ptr::null_mut(), || unsafe {
        let props = obs_properties_create();
        let list = obs_properties_add_list(
            props,
            MONITOR_ID.as_ptr(),
            locale::text(c"Monitor"),
            OBS_COMBO_TYPE_LIST,
            OBS_COMBO_FORMAT_STRING,
        );
        let unselected =
            instance(data).is_some_and(|c| lock(&c.settings).monitor_id.as_bytes() == NO_DISPLAY.to_bytes());
        if unselected {
            obs_property_list_add_string(list, locale::text(c"SelectADisplay"), NO_DISPLAY.as_ptr());
            obs_property_list_item_disable(list, 0, true);
        }
        for monitor in platform::list_monitors() {
            let mut label = format!(
                "{}: {}x{} @ {},{}",
                monitor.name, monitor.width, monitor.height, monitor.x, monitor.y
            );
            if monitor.primary {
                label += &format!(" ({})", text(locale::text(c"PrimaryMonitor")));
            }
            if let (Ok(label), Ok(id)) = (CString::new(label), CString::new(monitor.id)) {
                obs_property_list_add_string(list, label.as_ptr(), id.as_ptr());
            }
        }
        obs_properties_add_bool(props, CAPTURE_CURSOR.as_ptr(), locale::text(c"CaptureCursor"));
        obs_properties_add_bool(props, FORCE_SDR.as_ptr(), locale::text(c"ForceSdr"));
        props
    })
}

unsafe extern "C" fn video_tick(data: *mut c_void, _seconds: f32) {
    guard("video_tick", (), || {
        // SAFETY: libobs passes this source's data.
        if let Some(capture) = unsafe { instance(data) } {
            capture.tick();
        }
    });
}

unsafe extern "C" fn video_render(data: *mut c_void, _effect: *mut gs_effect_t) {
    guard("video_render", (), || {
        // SAFETY: libobs passes this source's data.
        if let Some(capture) = unsafe { instance(data) } {
            capture.render();
        }
    });
}

unsafe extern "C" fn get_width(data: *mut c_void) -> u32 {
    // SAFETY: libobs passes this source's data.
    guard("get_width", 0, || unsafe { instance(data) }.map_or(0, |c| c.size().0))
}

unsafe extern "C" fn get_height(data: *mut c_void) -> u32 {
    // SAFETY: libobs passes this source's data.
    guard("get_height", 0, || unsafe { instance(data) }.map_or(0, |c| c.size().1))
}

unsafe extern "C" fn get_color_space(
    data: *mut c_void,
    count: usize,
    preferred: *const gs_color_space,
) -> gs_color_space {
    guard("video_get_color_space", GS_CS_SRGB, || {
        let preferred = if preferred.is_null() || count == 0 {
            &[][..]
        } else {
            // SAFETY: libobs passes `count` readable elements.
            unsafe { std::slice::from_raw_parts(preferred, count) }
        };
        // SAFETY: libobs passes this source's data.
        let captured = unsafe { instance(data) }.map_or(GS_CS_SRGB, DisplayCapture::color_space);
        negotiate_color_space(captured, preferred)
    })
}

pub fn register() {
    // SAFETY: every field is an integer, a pointer or an optional function
    // pointer, for all of which zero is a valid "absent" value.
    let mut info: obs_source_info = unsafe { std::mem::zeroed() };
    info.id = c"rust_monitor_capture".as_ptr();
    info.type_ = OBS_SOURCE_TYPE_INPUT;
    info.output_flags = OBS_SOURCE_VIDEO | OBS_SOURCE_CUSTOM_DRAW | OBS_SOURCE_DO_NOT_DUPLICATE | OBS_SOURCE_SRGB;
    info.icon_type = OBS_ICON_TYPE_DESKTOP_CAPTURE;
    info.get_name = Some(get_name);
    info.create = Some(create);
    info.destroy = Some(destroy);
    info.update = Some(update);
    info.get_defaults = Some(get_defaults);
    info.get_properties = Some(get_properties);
    info.video_tick = Some(video_tick);
    info.video_render = Some(video_render);
    info.get_width = Some(get_width);
    info.get_height = Some(get_height);
    info.video_get_color_space = Some(get_color_space);

    // libobs rejects structures larger than its own but accepts smaller ones, so
    // stop after the last field in use to stay loadable by older versions.
    let size = std::mem::offset_of!(obs_source_info, filter_add);
    // SAFETY: `info` is initialised, `size` does not exceed it, and libobs copies
    // it. The id is a static literal.
    unsafe { obs_register_source_s(&info, size) };
}
