//! NV12 scaling through I420, from `apps/desktop/src/common/nv12_scaler.cpp`.
//!
//! Splitting the interleaved chroma plane before filtering avoids libyuv's
//! downward chroma rounding bias; the symbol calls go to the same bundled
//! libyuv the C++ build links.

use std::os::raw::c_int;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum FilterMode {
    None = 0,
    Linear = 1,
    Bilinear = 2,
    Box = 3,
}

#[derive(Clone, Copy)]
pub struct Nv12View<'a> {
    pub y: &'a [u8],
    pub uv: &'a [u8],
    pub stride_y: usize,
    pub stride_uv: usize,
    pub width: usize,
    pub height: usize,
}

pub struct Nv12ViewMut<'a> {
    pub y: &'a mut [u8],
    pub uv: &'a mut [u8],
    pub stride_y: usize,
    pub stride_uv: usize,
    pub width: usize,
    pub height: usize,
}

extern "C" {
    fn SplitUVPlane(
        src_uv: *const u8,
        src_stride_uv: c_int,
        dst_u: *mut u8,
        dst_stride_u: c_int,
        dst_v: *mut u8,
        dst_stride_v: c_int,
        width: c_int,
        height: c_int,
    );
    fn I420Scale(
        src_y: *const u8,
        src_stride_y: c_int,
        src_u: *const u8,
        src_stride_u: c_int,
        src_v: *const u8,
        src_stride_v: c_int,
        src_width: c_int,
        src_height: c_int,
        dst_y: *mut u8,
        dst_stride_y: c_int,
        dst_u: *mut u8,
        dst_stride_u: c_int,
        dst_v: *mut u8,
        dst_stride_v: c_int,
        dst_width: c_int,
        dst_height: c_int,
        filtering: c_int,
    ) -> c_int;
    fn MergeUVPlane(
        src_u: *const u8,
        src_stride_u: c_int,
        src_v: *const u8,
        src_stride_v: c_int,
        dst_uv: *mut u8,
        dst_stride_uv: c_int,
        width: c_int,
        height: c_int,
    );
}

fn view_is_valid(view: &Nv12View<'_>) -> bool {
    if view.width == 0 || view.height == 0 || view.width & 1 != 0 || view.height & 1 != 0 {
        return false;
    }
    if view.stride_y < view.width || view.stride_uv < view.width {
        return false;
    }
    view.y.len() >= view.stride_y * view.height
        && view.uv.len() >= view.stride_uv * (view.height / 2)
}

fn view_mut_is_valid(view: &Nv12ViewMut<'_>) -> bool {
    if view.width == 0 || view.height == 0 || view.width & 1 != 0 || view.height & 1 != 0 {
        return false;
    }
    if view.stride_y < view.width || view.stride_uv < view.width {
        return false;
    }
    view.y.len() >= view.stride_y * view.height
        && view.uv.len() >= view.stride_uv * (view.height / 2)
}

/// `ScaleNv12ViaI420`; returns `-1` for invalid geometry, otherwise libyuv's
/// result code (`0` on success).
pub fn scale_nv12_via_i420(
    source: &Nv12View<'_>,
    destination: &mut Nv12ViewMut<'_>,
    filtering: FilterMode,
    scratch: &mut Vec<u8>,
) -> i32 {
    if !view_is_valid(source) || !view_mut_is_valid(destination) {
        return -1;
    }
    let Some(src_chroma) = (source.width / 2).checked_mul(source.height / 2) else {
        return -1;
    };
    let Some(dst_chroma) = (destination.width / 2).checked_mul(destination.height / 2) else {
        return -1;
    };
    let Some(total) = src_chroma.checked_mul(2).and_then(|size| {
        dst_chroma
            .checked_mul(2)
            .and_then(|other| size.checked_add(other))
    }) else {
        return -1;
    };
    scratch.clear();
    scratch.resize(total, 0);
    let (src_u, rest) = scratch.split_at_mut(src_chroma);
    let (src_v, rest) = rest.split_at_mut(src_chroma);
    let (dst_u, dst_v) = rest.split_at_mut(dst_chroma);

    let src_chroma_width = (source.width / 2) as c_int;
    let src_chroma_height = (source.height / 2) as c_int;
    let dst_chroma_width = (destination.width / 2) as c_int;
    let dst_chroma_height = (destination.height / 2) as c_int;

    // SAFETY: every plane slice was length-checked against its stride above,
    // and the scratch halves are disjoint, correctly sized allocations.
    unsafe {
        SplitUVPlane(
            source.uv.as_ptr(),
            source.stride_uv as c_int,
            src_u.as_mut_ptr(),
            src_chroma_width,
            src_v.as_mut_ptr(),
            src_chroma_width,
            src_chroma_width,
            src_chroma_height,
        );
        let result = I420Scale(
            source.y.as_ptr(),
            source.stride_y as c_int,
            src_u.as_ptr(),
            src_chroma_width,
            src_v.as_ptr(),
            src_chroma_width,
            source.width as c_int,
            source.height as c_int,
            destination.y.as_mut_ptr(),
            destination.stride_y as c_int,
            dst_u.as_mut_ptr(),
            dst_chroma_width,
            dst_v.as_mut_ptr(),
            dst_chroma_width,
            destination.width as c_int,
            destination.height as c_int,
            filtering as c_int,
        );
        if result != 0 {
            return result;
        }
        MergeUVPlane(
            dst_u.as_ptr(),
            dst_chroma_width,
            dst_v.as_ptr(),
            dst_chroma_width,
            destination.uv.as_mut_ptr(),
            destination.stride_uv as c_int,
            dst_chroma_width,
            dst_chroma_height,
        );
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plane(width: usize, height: usize) -> Vec<u8> {
        (0..width * height)
            .map(|value| (value * 3 + 11) as u8)
            .collect()
    }

    #[test]
    fn identity_scale_preserves_every_plane() {
        let source_y = plane(4, 4);
        let source_uv = plane(2, 4);
        let destination_y = plane(4, 4);
        let destination_uv = plane(2, 4);
        let mut scratch = Vec::new();
        let source = Nv12View {
            y: &source_y,
            uv: &source_uv,
            stride_y: 4,
            stride_uv: 4,
            width: 4,
            height: 4,
        };
        let mut output_y = destination_y.clone();
        let mut output_uv = destination_uv.clone();
        let mut destination = Nv12ViewMut {
            y: &mut output_y,
            uv: &mut output_uv,
            stride_y: 4,
            stride_uv: 4,
            width: 4,
            height: 4,
        };
        assert_eq!(
            scale_nv12_via_i420(&source, &mut destination, FilterMode::None, &mut scratch),
            0
        );
        assert_eq!(output_y, source_y);
        assert_eq!(output_uv, source_uv);
    }

    #[test]
    fn scales_both_directions() {
        let source_y = plane(8, 6);
        let source_uv = plane(8, 3);
        let mut output_y = vec![0u8; 4 * 4];
        let mut output_uv = vec![0u8; 4 * 2];
        let mut scratch = Vec::new();
        let source = Nv12View {
            y: &source_y,
            uv: &source_uv,
            stride_y: 8,
            stride_uv: 8,
            width: 8,
            height: 6,
        };
        let mut destination = Nv12ViewMut {
            y: &mut output_y,
            uv: &mut output_uv,
            stride_y: 2,
            stride_uv: 2,
            width: 2,
            height: 2,
        };
        assert_eq!(
            scale_nv12_via_i420(&source, &mut destination, FilterMode::Box, &mut scratch),
            0
        );
        assert_eq!(scratch.len(), 2 * (8 / 2 * 6 / 2) + 2);
    }

    #[test]
    fn rejects_invalid_geometry_and_short_buffers() {
        let y = vec![0u8; 16];
        let uv = vec![0u8; 8];
        let mut out_y = vec![0u8; 16];
        let mut out_uv = vec![0u8; 8];
        let mut scratch = Vec::new();
        let source = Nv12View {
            y: &y,
            uv: &uv,
            stride_y: 4,
            stride_uv: 4,
            width: 4,
            height: 4,
        };
        for (width, height, stride_y, stride_uv) in [
            (3, 4, 4, 4),
            (4, 3, 4, 4),
            (0, 4, 4, 4),
            (4, 4, 3, 4),
            (4, 4, 4, 3),
        ] {
            let bad = Nv12View {
                width,
                height,
                stride_y,
                stride_uv,
                ..source
            };
            let mut destination = Nv12ViewMut {
                y: &mut out_y,
                uv: &mut out_uv,
                stride_y: 4,
                stride_uv: 4,
                width: 4,
                height: 4,
            };
            assert_eq!(
                scale_nv12_via_i420(&bad, &mut destination, FilterMode::None, &mut scratch),
                -1
            );
        }
        let short_y = vec![0u8; 15];
        let short = Nv12View {
            y: &short_y,
            ..source
        };
        let mut destination = Nv12ViewMut {
            y: &mut out_y,
            uv: &mut out_uv,
            stride_y: 4,
            stride_uv: 4,
            width: 4,
            height: 4,
        };
        assert_eq!(
            scale_nv12_via_i420(&short, &mut destination, FilterMode::None, &mut scratch),
            -1
        );
    }
}
