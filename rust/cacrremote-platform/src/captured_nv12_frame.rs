//! NV12 capture-buffer ownership, from `apps/desktop/src/screen_capturer/captured_nv12_frame.cpp`.
//!
//! MiniRTC may retain a descriptor after the capture callback returns, so the
//! pixels live in an `Arc` whose strong count the descriptor's retain/release
//! callbacks drive. Released buffers return to a small pool.

use std::ffi::c_void;
use std::os::raw::c_int;
use std::sync::{Arc, Mutex};

use cacrremote_minirtc_sys::{
    MiniRtcCpuNv12Frame, MiniRtcNativeVideoFrame, MiniRtcNativeVideoFramePayload,
    MiniRtcNativeVideoFrameType_MiniRtcNativeVideoFrameCpuNv12,
};

const DEFAULT_CACHED_BUFFERS: usize = 4;

fn nv12_size(width: u32, height: u32) -> Option<usize> {
    if width == 0 || height == 0 || width & 1 != 0 || height & 1 != 0 {
        return None;
    }
    (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(3))
        .map(|bytes| bytes / 2)
}

/// Recycles released capture buffers so ownership transfer stays inexpensive.
pub struct FramePool {
    max_cached: usize,
    free: Mutex<Vec<Vec<u8>>>,
}

impl FramePool {
    pub fn new() -> Arc<Self> {
        Self::with_capacity(DEFAULT_CACHED_BUFFERS)
    }

    pub fn with_capacity(max_cached: usize) -> Arc<Self> {
        Arc::new(Self {
            max_cached,
            free: Mutex::new(Vec::new()),
        })
    }

    /// Copies one packed NV12 picture, or returns `None` for invalid geometry
    /// or a short source buffer.
    pub fn copy_from(
        self: &Arc<Self>,
        data: &[u8],
        width: u32,
        height: u32,
    ) -> Option<CapturedFrame> {
        let required = nv12_size(width, height)?;
        if data.len() < required {
            return None;
        }
        let mut storage = {
            let mut free = self.free.lock().ok()?;
            let best = free
                .iter()
                .enumerate()
                .filter(|(_, buffer)| buffer.capacity() >= required)
                .min_by_key(|(_, buffer)| buffer.capacity())
                .map(|(index, _)| index)
                .or_else(|| {
                    if free.is_empty() {
                        None
                    } else {
                        Some(
                            free.iter()
                                .enumerate()
                                .max_by_key(|(_, buffer)| buffer.capacity())
                                .map(|(index, _)| index)?,
                        )
                    }
                });
            best.map(|index| free.remove(index)).unwrap_or_default()
        };
        storage.clear();
        storage.extend_from_slice(&data[..required]);
        Some(CapturedFrame::new(self.clone(), storage, width, height))
    }

    fn recycle(&self, storage: Vec<u8>) {
        if self.max_cached == 0 || storage.is_empty() {
            return;
        }
        let Ok(mut free) = self.free.lock() else {
            return;
        };
        if free.len() < self.max_cached {
            free.push(storage);
            return;
        }
        if let Some(smallest) = free.iter_mut().min_by_key(|buffer| buffer.capacity()) {
            if smallest.capacity() < storage.capacity() {
                *smallest = storage;
            }
        }
    }
}

struct FrameData {
    storage: Vec<u8>,
    pool: Arc<FramePool>,
    descriptor: MiniRtcNativeVideoFrame,
}

// SAFETY: `storage` is immutable after construction, the descriptor is only
// read, and `pool` is already `Send + Sync`. MiniRTC retains this allocation
// from its worker threads through the descriptor callbacks.
unsafe impl Send for FrameData {}
// SAFETY: shared access exposes only immutable bytes and the pool's mutex.
unsafe impl Sync for FrameData {}

impl Drop for FrameData {
    fn drop(&mut self) {
        let storage = std::mem::take(&mut self.storage);
        self.pool.recycle(storage);
    }
}

/// One owned NV12 picture whose descriptor MiniRTC may retain.
pub struct CapturedFrame {
    data: Arc<FrameData>,
}

impl CapturedFrame {
    fn new(pool: Arc<FramePool>, storage: Vec<u8>, width: u32, height: u32) -> Self {
        let mut frame = Self {
            data: Arc::new(FrameData {
                storage,
                pool,
                // SAFETY: every field is a pointer, integer or `Option<fn>`,
                // all of which accept their all-zero representation.
                descriptor: unsafe { std::mem::zeroed() },
            }),
        };
        let owner = Arc::as_ptr(&frame.data).cast_mut().cast::<c_void>();
        // SAFETY: the Arc was just created and is uniquely owned here.
        let data = Arc::get_mut(&mut frame.data).expect("fresh frame is unique");
        let y_plane = data.storage.as_ptr();
        // SAFETY: the buffer holds exactly width * height luma bytes.
        let uv_plane = unsafe { y_plane.add(width as usize * height as usize) };
        data.descriptor = MiniRtcNativeVideoFrame {
            struct_size: std::mem::size_of::<MiniRtcNativeVideoFrame>() as u32,
            type_: MiniRtcNativeVideoFrameType_MiniRtcNativeVideoFrameCpuNv12,
            width,
            height,
            payload: MiniRtcNativeVideoFramePayload {
                cpu_nv12: MiniRtcCpuNv12Frame {
                    y_plane,
                    uv_plane,
                    y_stride: width,
                    uv_stride: width,
                },
            },
            owner,
            retain: Some(retain_owner),
            release: Some(release_owner),
            copy_to_nv12: Some(copy_to_nv12),
        };
        frame
    }

    /// Borrowed descriptor; pass it only for the duration of the MiniRTC call
    /// or copy it and call `retain` through the descriptor first.
    pub fn descriptor(&self) -> &MiniRtcNativeVideoFrame {
        &self.data.descriptor
    }

    pub fn size(&self) -> usize {
        self.data.storage.len()
    }

    pub fn width(&self) -> u32 {
        self.data.descriptor.width
    }

    pub fn height(&self) -> u32 {
        self.data.descriptor.height
    }
}

unsafe extern "C" fn retain_owner(owner: *mut c_void) {
    if !owner.is_null() {
        // SAFETY: the owner pointer comes from `CapturedFrame::new`.
        unsafe { Arc::increment_strong_count(owner.cast::<FrameData>()) };
    }
}

unsafe extern "C" fn release_owner(owner: *mut c_void) {
    if !owner.is_null() {
        // SAFETY: balances one `retain_owner` call.
        unsafe { Arc::decrement_strong_count(owner.cast::<FrameData>()) };
    }
}

unsafe extern "C" fn copy_to_nv12(
    owner: *mut c_void,
    destination: *mut u8,
    destination_size: usize,
) -> c_int {
    if owner.is_null() || destination.is_null() {
        return -1;
    }
    // SAFETY: a retained descriptor keeps this allocation alive.
    let frame = unsafe { &*owner.cast::<FrameData>() };
    if destination_size < frame.storage.len() {
        return -1;
    }
    // SAFETY: the caller supplied at least `storage.len()` writable bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(frame.storage.as_ptr(), destination, frame.storage.len());
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(width: u32, height: u32) -> Vec<u8> {
        (0..width * height * 3 / 2)
            .map(|value| value as u8)
            .collect()
    }

    #[test]
    fn nv12_geometry_rejects_odd_or_overflowing_sizes() {
        assert_eq!(nv12_size(2, 2), Some(6));
        assert_eq!(nv12_size(0, 2), None);
        assert_eq!(nv12_size(3, 2), None);
        assert_eq!(nv12_size(2, 3), None);
        assert_eq!(nv12_size(u32::MAX, u32::MAX), None);
    }

    #[test]
    fn copies_require_a_complete_source_buffer() {
        let pool = FramePool::new();
        let pixels = picture(4, 2);
        assert!(pool.copy_from(&pixels[..pixels.len() - 1], 4, 2).is_none());
        assert!(pool.copy_from(&pixels, 3, 2).is_none());
        let frame = pool.copy_from(&pixels, 4, 2).expect("frame");
        assert_eq!(frame.size(), 12);
        assert_eq!(frame.width(), 4);
        assert_eq!(frame.height(), 2);
    }

    #[test]
    fn descriptors_describe_packed_nv12() {
        let pool = FramePool::new();
        let pixels = picture(4, 2);
        let frame = pool.copy_from(&pixels, 4, 2).expect("frame");
        let descriptor = frame.descriptor();
        assert_eq!(
            descriptor.struct_size,
            std::mem::size_of::<MiniRtcNativeVideoFrame>() as u32
        );
        assert_eq!(
            descriptor.type_,
            MiniRtcNativeVideoFrameType_MiniRtcNativeVideoFrameCpuNv12
        );
        assert!(!descriptor.owner.is_null());
        assert!(descriptor.retain.is_some());
        assert!(descriptor.release.is_some());
        assert!(descriptor.copy_to_nv12.is_some());
        // SAFETY: the union member selected by `type_` is `cpu_nv12`.
        let cpu = unsafe { descriptor.payload.cpu_nv12 };
        assert_eq!(cpu.y_stride, 4);
        assert_eq!(cpu.uv_stride, 4);
        assert!(!cpu.y_plane.is_null());
        assert!(!cpu.uv_plane.is_null());
    }

    #[test]
    fn retained_descriptors_outlive_the_frame() {
        let pool = FramePool::new();
        let pixels = picture(4, 2);
        let frame = pool.copy_from(&pixels, 4, 2).expect("frame");
        let descriptor = *frame.descriptor();
        let retain = descriptor.retain.expect("retain");
        let release = descriptor.release.expect("release");
        let copy = descriptor.copy_to_nv12.expect("copy");
        // SAFETY: descriptor callbacks own one extra reference from here on.
        unsafe { retain(descriptor.owner) };
        drop(frame);
        let mut destination = vec![0u8; 12];
        // SAFETY: the retained owner keeps the storage alive.
        assert_eq!(
            unsafe {
                copy(
                    descriptor.owner,
                    destination.as_mut_ptr(),
                    destination.len(),
                )
            },
            0
        );
        assert_eq!(destination, pixels);
        let mut short = vec![0u8; 11];
        // SAFETY: the destination is simply too small; the call must refuse it.
        assert_eq!(
            unsafe { copy(descriptor.owner, short.as_mut_ptr(), short.len()) },
            -1
        );
        // SAFETY: balances the retained reference above.
        unsafe { release(descriptor.owner) };
    }
}
