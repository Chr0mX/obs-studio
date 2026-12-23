//! Display enumeration, using the same identifiers as `win-capture`.

use std::mem::size_of;

use windows::core::{BOOL, PCSTR};
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::{ERROR_SUCCESS, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::{EDD_GET_DEVICE_INTERFACE_NAME, MONITORINFOF_PRIMARY};

use crate::platform::Monitor;

/// Windows' reference white for SDR content.
const DEFAULT_WHITE_NITS: f32 = 80.0;

fn monitor_handles() -> Vec<HMONITOR> {
    unsafe extern "system" fn collect(monitor: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> BOOL {
        // SAFETY: `out` is the vector below, borrowed exclusively for the call.
        unsafe { (*(out.0 as *mut Vec<HMONITOR>)).push(monitor) };
        true.into()
    }
    let mut handles = Vec::new();
    // SAFETY: the callback only runs during the call, with a valid vector.
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(collect), LPARAM(&raw mut handles as isize)) };
    handles
}

fn info_a(monitor: HMONITOR) -> Option<MONITORINFOEXA> {
    let mut info = MONITORINFOEXA::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXA>() as u32;
    // SAFETY: cbSize announces the extended structure that is passed.
    unsafe { GetMonitorInfoA(monitor, (&raw mut info).cast()) }
        .as_bool()
        .then_some(info)
}

fn ansi(chars: &[i8]) -> String {
    let bytes: Vec<u8> = chars.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The interface name of the active monitor on an adapter output. Unlike the
/// GDI name, it stays with the physical monitor across reboots.
fn interface_name(info: &MONITORINFOEXA) -> Option<String> {
    for index in 0.. {
        let mut device = DISPLAY_DEVICEA {
            cb: size_of::<DISPLAY_DEVICEA>() as u32,
            ..Default::default()
        };
        // SAFETY: szDevice is NUL-terminated and cb is set.
        let found = unsafe {
            EnumDisplayDevicesA(
                PCSTR(info.szDevice.as_ptr().cast()),
                index,
                &mut device,
                EDD_GET_DEVICE_INTERFACE_NAME,
            )
        };
        if !found.as_bool() {
            break;
        }
        if device.StateFlags.contains(DISPLAY_DEVICE_ATTACHED_TO_DESKTOP) {
            return Some(ansi(&device.DeviceID)).filter(|id| !id.is_empty());
        }
    }
    None
}

/// Finds a display by interface name, or by GDI name for the rare monitor
/// without one.
pub fn find_monitor(id: &str) -> Option<HMONITOR> {
    let monitors: Vec<_> = monitor_handles()
        .into_iter()
        .filter_map(|m| Some((m, info_a(m)?)))
        .collect();
    let by_interface = monitors
        .iter()
        .find(|(_, info)| interface_name(info).as_deref() == Some(id));
    by_interface
        .or_else(|| monitors.iter().find(|(_, info)| ansi(&info.szDevice) == id))
        .map(|(monitor, _)| *monitor)
}

pub fn list_monitors() -> Vec<Monitor> {
    let describe = |monitor| {
        let info = info_a(monitor)?;
        let rect = info.monitorInfo.rcMonitor;
        Some(Monitor {
            id: interface_name(&info).unwrap_or_else(|| ansi(&info.szDevice)),
            name: friendly_name(monitor).unwrap_or_else(|| "[OBS: Unknown]".into()),
            x: rect.left,
            y: rect.top,
            width: rect.right - rect.left,
            height: rect.bottom - rect.top,
            primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
        })
    };
    monitor_handles().into_iter().filter_map(describe).collect()
}

/// The active display path that drives a monitor.
fn display_path(monitor: HMONITOR) -> Option<DISPLAYCONFIG_PATH_INFO> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: cbSize announces the extended structure that is passed.
    if !unsafe { GetMonitorInfoW(monitor, (&raw mut info).cast()) }.as_bool() {
        return None;
    }

    let (mut path_count, mut mode_count) = (0u32, 0u32);
    // SAFETY: both counts are valid outputs.
    if unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count) } != ERROR_SUCCESS
    {
        return None;
    }
    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
    // SAFETY: the counts are the capacities of the buffers. If the topology grew
    // in between, the call fails without writing past them.
    let status = unsafe {
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut path_count,
            paths.as_mut_ptr(),
            &mut mode_count,
            modes.as_mut_ptr(),
            None,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    paths.truncate(path_count as usize);
    paths.into_iter().find(|path| {
        let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                adapterId: path.sourceInfo.adapterId,
                id: path.sourceInfo.id,
            },
            ..Default::default()
        };
        // SAFETY: the header describes the structure it is embedded in.
        let status = unsafe { DisplayConfigGetDeviceInfo((&raw mut source).cast()) };
        status == 0 && source.viewGdiDeviceName == info.szDevice
    })
}

fn friendly_name(monitor: HMONITOR) -> Option<String> {
    let path = display_path(monitor)?;
    let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            size: size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
            adapterId: path.targetInfo.adapterId,
            id: path.targetInfo.id,
        },
        ..Default::default()
    };
    // SAFETY: the header describes the structure it is embedded in.
    if unsafe { DisplayConfigGetDeviceInfo((&raw mut target).cast()) } != 0 {
        return None;
    }
    let name = target.monitorFriendlyDeviceName;
    let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    Some(String::from_utf16_lossy(&name[..end]))
}

/// The brightness Windows gives SDR white on this display, in nits.
pub fn sdr_white_nits(monitor: HMONITOR) -> f32 {
    let Some(path) = display_path(monitor) else {
        return DEFAULT_WHITE_NITS;
    };
    let mut level = DISPLAYCONFIG_SDR_WHITE_LEVEL {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
            size: size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
            adapterId: path.targetInfo.adapterId,
            id: path.targetInfo.id,
        },
        ..Default::default()
    };
    // SAFETY: the header describes the structure it is embedded in.
    let status = unsafe { DisplayConfigGetDeviceInfo((&raw mut level).cast()) };
    // The level is in thousandths of 80 nits. Zero would later divide by zero.
    if status == 0 && level.SDRWhiteLevel > 0 {
        level.SDRWhiteLevel as f32 * DEFAULT_WHITE_NITS / 1000.0
    } else {
        DEFAULT_WHITE_NITS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Exercises every structure size and pointer cast against real Win32 calls.
    #[test]
    fn listed_monitors_can_be_found_again() {
        for monitor in list_monitors() {
            println!("{monitor:?}");
            assert!(monitor.width > 0 && monitor.height > 0);
            let handle = find_monitor(&monitor.id).expect("listed monitor not found");
            assert!(sdr_white_nits(handle) > 0.0);
        }
        assert!(find_monitor("no such display").is_none());
    }
}
