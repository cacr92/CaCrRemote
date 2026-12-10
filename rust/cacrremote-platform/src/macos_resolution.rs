//! Mac display-mode selection, from `apps/desktop/src/platform/macos/screen_capturer/display_resolution_mac.h`.
//!
//! `Choices()` borrows live `CGDisplayModeRef`s; this port keeps the decision
//! over plain metadata so it can be verified without CoreGraphics.

pub const MAX_DISPLAY_RESOLUTION_MODES: usize = 256;
const MAX_DIMENSION: i32 = 32768;

/// The CoreGraphics mode fields the selection reads.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayModeInfo {
    pub width: i32,
    pub height: i32,
    pub pixel_width: i32,
    pub pixel_height: i32,
    pub refresh_rate: f64,
    pub io_mode_id: u32,
    pub usable_for_desktop_gui: bool,
    pub interlaced: bool,
    pub stretched: bool,
}

impl DisplayModeInfo {
    /// Desktop dimensions shown in the picker; `None` mirrors `{}`.
    fn resolution(&self) -> Option<(i32, i32)> {
        if self.width > 0
            && self.height > 0
            && self.width <= MAX_DIMENSION
            && self.height <= MAX_DIMENSION
        {
            Some((self.width, self.height))
        } else {
            None
        }
    }

    /// Retina backing size; `None` mirrors `std::nullopt`.
    fn pixel_size(&self) -> Option<(i32, i32)> {
        if self.pixel_width > 0
            && self.pixel_height > 0
            && self.pixel_width <= MAX_DIMENSION
            && self.pixel_height <= MAX_DIMENSION
        {
            Some((self.pixel_width, self.pixel_height))
        } else {
            None
        }
    }

    fn density(&self) -> f64 {
        if self.width <= 0 {
            0.0
        } else {
            self.pixel_width as f64 / self.width as f64
        }
    }
}

fn rank(mode: &DisplayModeInfo, current: &DisplayModeInfo) -> (f64, f64, bool) {
    (
        (mode.density() - current.density()).abs(),
        (mode.refresh_rate - current.refresh_rate).abs(),
        mode.io_mode_id != current.io_mode_id,
    )
}

/// `MacResolutionModes::Choices`: indices into `modes`, largest size first,
/// one mode per desktop resolution. `current` must be one of `modes`; the
/// active mode stays selectable when the list is truncated.
pub fn choose_display_modes(
    current: &DisplayModeInfo,
    modes: &[DisplayModeInfo],
    pixel_size: Option<(i32, i32)>,
) -> Vec<usize> {
    let Some(current_size) = current.resolution() else {
        return Vec::new();
    };
    let current_index = modes.iter().position(|mode| mode == current);
    let include_current =
        current_index.is_some() && (pixel_size.is_none() || current.pixel_size() == pixel_size);

    let mut unique: std::collections::BTreeMap<(i32, i32), usize> = Default::default();
    if include_current {
        unique.insert(current_size, current_index.expect("checked above"));
    }

    for (index, mode) in modes.iter().enumerate() {
        if pixel_size.is_some() && mode.pixel_size() != pixel_size {
            continue;
        }
        let Some(size) = mode.resolution() else {
            continue;
        };
        if !mode.usable_for_desktop_gui || mode.interlaced || mode.stretched {
            continue;
        }
        match unique.get(&size) {
            Some(&found) if rank(mode, current) >= rank(&modes[found], current) => {}
            Some(_) | None => {
                unique.insert(size, index);
            }
        }
    }

    let mut result = Vec::new();
    for (key, index) in unique.iter().rev() {
        result.push(*index);
        if result.len() == MAX_DISPLAY_RESOLUTION_MODES {
            if include_current && *key > current_size {
                // The active mode is smaller than every kept size.
                if let Some(last) = result.last_mut() {
                    *last = current_index.expect("include_current");
                }
            }
            break;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(width: i32, height: i32, refresh: f64) -> DisplayModeInfo {
        DisplayModeInfo {
            width,
            height,
            pixel_width: width,
            pixel_height: height,
            refresh_rate: refresh,
            io_mode_id: 1,
            usable_for_desktop_gui: true,
            interlaced: false,
            stretched: false,
        }
    }

    #[test]
    fn prefers_the_current_density_and_refresh_then_the_active_mode() {
        let current = mode(1920, 1080, 60.0);
        let mut other_io = mode(1920, 1080, 60.0);
        other_io.io_mode_id = 2;
        let mut faster = mode(1920, 1080, 120.0);
        faster.io_mode_id = 1;
        let modes = [mode(2560, 1440, 60.0), other_io, faster, current];
        let chosen = choose_display_modes(&current, &modes, None);
        let sizes: Vec<(i32, i32)> = chosen
            .iter()
            .map(|index| (modes[*index].width, modes[*index].height))
            .collect();
        assert_eq!(sizes, vec![(2560, 1440), (1920, 1080)]);
        // Of the 1920x1080 candidates the current mode wins: same density,
        // same refresh and same IO mode.
        assert_eq!(chosen[1], 3);
    }

    #[test]
    fn skips_unusable_interlaced_and_stretched_modes() {
        let current = mode(1280, 720, 60.0);
        let mut unusable = mode(1920, 1080, 60.0);
        unusable.usable_for_desktop_gui = false;
        let mut interlaced = mode(1600, 900, 60.0);
        interlaced.interlaced = true;
        let mut stretched = mode(1366, 768, 60.0);
        stretched.stretched = true;
        let modes = [unusable, interlaced, stretched, current];
        assert_eq!(choose_display_modes(&current, &modes, None), vec![3]);
    }

    #[test]
    fn pixel_size_filters_retina_modes_and_the_active_entry() {
        let mut current = mode(960, 540, 60.0);
        current.pixel_width = 1920;
        current.pixel_height = 1080;
        let mut retina = mode(960, 540, 60.0);
        retina.pixel_width = 1920;
        retina.pixel_height = 1080;
        retina.io_mode_id = 3;
        let modes = [retina, current];
        // With the matching backing size the active mode stays selectable.
        assert_eq!(
            choose_display_modes(&current, &modes, Some((1920, 1080))),
            vec![1]
        );
        // Asking for another backing size excludes the current mode entirely.
        assert!(choose_display_modes(&current, &modes, Some((3840, 2160))).is_empty());
    }

    #[test]
    fn invalid_current_mode_yields_no_choices() {
        let mut current = mode(0, 1080, 60.0);
        current.width = 0;
        assert!(choose_display_modes(&current, &[mode(1920, 1080, 60.0)], None).is_empty());
        let mut huge = mode(1920, 1080, 60.0);
        huge.width = 32769;
        assert!(choose_display_modes(&huge, &[mode(1920, 1080, 60.0)], None).is_empty());
    }

    #[test]
    fn truncation_keeps_the_active_mode_selectable() {
        let mut current = mode(10, 10, 60.0);
        current.pixel_width = 10;
        current.pixel_height = 10;
        let mut modes: Vec<DisplayModeInfo> = (0..300)
            .map(|index| mode(100 + index, 100 + index, 60.0))
            .collect();
        modes.push(current);
        let chosen = choose_display_modes(&current, &modes, None);
        assert_eq!(chosen.len(), MAX_DISPLAY_RESOLUTION_MODES);
        assert_eq!(chosen.last(), Some(&300));
    }
}
