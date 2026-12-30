//! Shared aggregate reservations and caches across all service documents.
use super::{Error, StorageLimits, cache::Cache, folder::Folder};
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicUsize, Ordering},
};

/// Shared reservations for all owned buffers/windows in a storage service.
pub(super) struct Budget {
    used: AtomicUsize,
    peak: AtomicUsize,
    limit: usize,
    /// What a refused reservation says ran out.
    name: &'static str,
}
impl Budget {
    /// Create an empty bounded pool, named in the error when it is full.
    fn new(limit: usize, name: &'static str) -> Arc<Self> {
        Arc::new(Self {
            used: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            limit,
            name,
        })
    }
    /// Admission precedes allocation; a failed reservation has no side effects.
    pub fn acquire(self: &Arc<Self>, bytes: usize) -> Result<Permit, Error> {
        let previous = self
            .used
            .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                used.checked_add(bytes).filter(|n| *n <= self.limit)
            })
            .map_err(|_| Error::ResourceLimit(self.name))?;
        self.peak.fetch_max(previous + bytes, Ordering::AcqRel);
        Ok(Permit {
            budget: self.clone(),
            bytes,
        })
    }
    /// Bytes that can still be reserved.
    #[cfg(test)]
    pub fn available(&self) -> usize {
        self.limit - self.used.load(Ordering::Acquire)
    }
    /// Highest admitted aggregate buffer charge, including active and queued jobs.
    pub fn high_water(&self) -> usize {
        self.peak.load(Ordering::Acquire)
    }
}
/// RAII aggregate buffer charge, released only when the owning result is dropped.
pub(crate) struct Permit {
    budget: Arc<Budget>,
    bytes: usize,
}
impl Permit {
    /// Release temporary workspace while retaining the published result's charge.
    pub(crate) fn shrink(&mut self, bytes: usize) {
        assert!(bytes <= self.bytes);
        self.budget
            .used
            .fetch_sub(self.bytes - bytes, Ordering::AcqRel);
        self.bytes = bytes;
    }
    /// How much is reserved.
    #[cfg(test)]
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }
    /// Reserve more, up to `bytes` in all. Nothing changes when there is no
    /// room for it.
    pub(crate) fn grow(&mut self, bytes: usize) -> Result<(), Error> {
        let mut more = self.budget.acquire(bytes.saturating_sub(self.bytes))?;
        self.bytes += std::mem::take(&mut more.bytes);
        Ok(())
    }
}
impl Drop for Permit {
    /// Release exactly the successfully admitted allocation charge.
    fn drop(&mut self) {
        self.budget.used.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}
/// Shared cache/buffer budgets across every document belonging to a service.
pub(super) struct Resources {
    pub cleanup: Arc<super::cleanup::Cleanup>,
    pub text: Arc<Mutex<Cache>>,
    pub nodes: Arc<Mutex<Cache>>,
    pub buffers: Arc<Budget>,
    pub tabs: Arc<Budget>,
    /// Requests that needed the files of a sleeping document (see
    /// [`Error::Asleep`]).
    pub asleep: AtomicUsize,
    /// The folders of working files that a worker is done with, and how much of
    /// them the disk may not have yet (see [`super::source::Store::leave`]).
    pub left: Mutex<Vec<(Weak<Folder>, u64)>>,
    /// The storage worker ends and leaves all files as they are.
    #[cfg(test)]
    pub abandoned: std::sync::atomic::AtomicBool,
}
impl Resources {
    /// Validate all limits before exposing a resource pool.
    pub fn new(limits: &StorageLimits) -> Result<Arc<Self>, Error> {
        limits.validate()?;
        let buffers = Budget::new(limits.buffer_bytes, "aggregate buffer budget");
        let capacity = limits.buffer_bytes / (32 << 10);
        let bytes = capacity
            .checked_mul(std::mem::size_of::<super::source::StoreData>() + 64)
            .and_then(|bytes| bytes.checked_add(4096))
            .ok_or(Error::ResourceLimit("cleanup queue size"))?;
        let cleanup = super::cleanup::Cleanup::new(capacity, buffers.acquire(bytes)?)?;
        Ok(Arc::new(Self {
            text: Arc::new(Mutex::new(Cache::new(limits.text_cache_bytes))),
            nodes: Arc::new(Mutex::new(Cache::new(limits.node_cache_bytes))),
            buffers,
            tabs: Budget::new(limits.tab_bytes, "memory for open tabs"),
            cleanup,
            asleep: AtomicUsize::new(0),
            left: Mutex::new(Vec::new()),
            #[cfg(test)]
            abandoned: Default::default(),
        }))
    }
}
