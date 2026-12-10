//! Native clipboard file offers: the platform side of a remote file promise.
//!
//! A controller's file offer is published to the local clipboard as a
//! promise; the native backend calls [`FileOfferTarget::wait_files`] on its
//! own thread only when the local user pastes, and the returned batch keeps
//! the materialized paths alive.

/// One materialized batch; the paths stay readable while the batch is alive.
pub trait FileBatch: Send {
    fn paths(&self) -> Vec<String>;
}

/// The native side of one published offer.
pub trait FileOfferTarget: Send + Sync {
    /// Stable identity of the underlying promise, for ownership checks.
    fn fingerprint(&self) -> u64;
    fn valid(&self) -> bool;
    /// Starts the transfer. Idempotent; false when the offer is gone.
    fn request(&self) -> bool {
        true
    }
    /// The advertised entries as `(name, size)`, in stream index order.
    fn entries(&self) -> Vec<(String, u64)> {
        Vec::new()
    }
    /// Blocks until the paste batch is ready. Native transfer threads only.
    fn wait_files(&self) -> Option<Box<dyn FileBatch>>;
    fn fail(&self);
}
