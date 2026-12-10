//! HDR detection and the SDR white level, from
//! `screen_capturer/hdr_capture.cpp`.
//!
//! The DXGI and WGC backends request FP16 (`R16G16B16A16_FLOAT`) on an HDR
//! output and tone-map every row to BGRA8, matching the native shader's math.

use std::mem::size_of;

use windows::core::Interface;
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_DEVICE_INFO_TYPE, DISPLAYCONFIG_MODE_INFO,
    DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SDR_WHITE_LEVEL, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
    QDC_ONLY_ACTIVE_PATHS,
};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, LUID};
use windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIFactory1, IDXGIOutput, IDXGIOutput6,
};
use windows::Win32::Graphics::Gdi::HMONITOR;

/// `ReadHdrWhiteScale(HMONITOR)`: 0 for an SDR output, otherwise desktop SDR
/// white in multiples of 80 nits.
pub(crate) fn read_hdr_white_scale(monitor: usize) -> f32 {
    // SAFETY: factory creation has no preconditions.
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return 0.0;
    };
    for adapter_index in 0.. {
        // SAFETY: enumeration returns an error at the end of the list.
        let Ok(adapter) = (unsafe { factory.EnumAdapters(adapter_index) }) else {
            break;
        };
        for output_index in 0.. {
            // SAFETY: enumeration returns an error at the end of the list.
            let Ok(output) = (unsafe { adapter.EnumOutputs(output_index) }) else {
                break;
            };
            // SAFETY: the output is live and the descriptor is writable.
            let Ok(desc) = (unsafe { output.GetDesc() }) else {
                continue;
            };
            if desc.AttachedToDesktop.as_bool() && desc.Monitor == HMONITOR(monitor as *mut _) {
                return hdr_white_scale_for_output(&output);
            }
        }
    }
    0.0
}

fn hdr_white_scale_for_output(output: &IDXGIOutput) -> f32 {
    let Ok(output6) = output.cast::<IDXGIOutput6>() else {
        return 0.0;
    };
    // SAFETY: the output is live and the descriptor is writable.
    let Ok(desc) = (unsafe { output6.GetDesc1() }) else {
        return 0.0;
    };
    if desc.ColorSpace != DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 {
        return 0.0;
    }
    sdr_white_scale(&desc.DeviceName)
}

/// `ReadSdrWhiteScale`: the GDI device name identifies the same path.
fn sdr_white_scale(device_name: &[u16]) -> f32 {
    let name = device_name_text(device_name);
    for _attempt in 0..3 {
        let mut path_count = 0u32;
        let mut mode_count = 0u32;
        // SAFETY: both sizes are writable.
        if unsafe {
            GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
        } != ERROR_SUCCESS
        {
            break;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count.max(1) as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count.max(1) as usize];
        // SAFETY: the buffers have the sizes the previous call asked for.
        let result = unsafe {
            QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut path_count,
                paths.as_mut_ptr(),
                &mut mode_count,
                modes.as_mut_ptr(),
                None,
            )
        };
        // The topology can change between the two calls; size it again.
        if result == ERROR_INSUFFICIENT_BUFFER {
            continue;
        }
        if result != ERROR_SUCCESS {
            break;
        }
        for path in paths.iter().take(path_count as usize) {
            if !path.targetInfo.targetAvailable.as_bool() {
                continue;
            }
            let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: header(
                    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>(),
                    path.sourceInfo.adapterId,
                    path.sourceInfo.id,
                ),
                ..Default::default()
            };
            // SAFETY: the header describes this writable structure.
            if unsafe { DisplayConfigGetDeviceInfo(&mut source.header) } != 0 {
                continue;
            }
            if !device_name_text(&source.viewGdiDeviceName).eq_ignore_ascii_case(&name) {
                continue;
            }
            let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL {
                header: header(
                    DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                    size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>(),
                    path.targetInfo.adapterId,
                    path.targetInfo.id,
                ),
                ..Default::default()
            };
            // SAFETY: the header describes this writable structure.
            if unsafe { DisplayConfigGetDeviceInfo(&mut white.header) } == 0
                && white.SDRWhiteLevel != 0
            {
                return white.SDRWhiteLevel as f32 / 1000.0;
            }
        }
        break;
    }
    // Windows renders desktop SDR white at about 200 nits in HDR.
    200.0 / 80.0
}

/// A fixed-size UTF-16 device name, trimmed at its terminator.
fn device_name_text(units: &[u16]) -> String {
    let end = units
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

fn header(
    kind: DISPLAYCONFIG_DEVICE_INFO_TYPE,
    size: usize,
    adapter_id: LUID,
    id: u32,
) -> DISPLAYCONFIG_DEVICE_INFO_HEADER {
    DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type: kind,
        size: size as u32,
        adapterId: adapter_id,
        id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_names_stop_at_the_terminator() {
        let mut units: Vec<u16> = r"\\.\DISPLAY1".encode_utf16().collect();
        units.extend([0, u16::from(b'X')]);
        assert_eq!(device_name_text(&units), r"\\.\DISPLAY1");
        assert_eq!(device_name_text(&[]), "");
        assert_eq!(device_name_text(&[0, 65]), "");
    }
}
