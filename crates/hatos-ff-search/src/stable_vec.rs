// HATOS: Keep this bounded vector uniquely owned. Snapshots copy elements so
// mutation never aliases an off-lock reader.
#[derive(Debug)]
pub(crate) struct StableVec<T> {
    inner: Vec<T>,
}

// HATOS: Deep clones preserve spare capacity without sharing element storage.
impl<T: Clone> Clone for StableVec<T> {
    fn clone(&self) -> Self {
        let mut inner = Vec::with_capacity(self.inner.capacity());
        inner.extend_from_slice(&self.inner);
        Self { inner }
    }
}

impl<T> StableVec<T> {
    pub fn from_vec_with_reserve(mut vec: Vec<T>, extra: usize) -> Self {
        vec.reserve(extra);
        Self { inner: vec }
    }

    pub fn push(&mut self, item: T) -> bool {
        if self.inner.len() == self.inner.capacity() {
            tracing::error!("StableVec: capacity exhausted; dropping item");
            return false;
        }
        self.inner.push(item);
        true
    }
}

impl<T> std::ops::Deref for StableVec<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        &self.inner
    }
}

impl<T> std::ops::DerefMut for StableVec<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        &mut self.inner
    }
}

#[cfg(test)]
mod tests {
    use super::StableVec;
    // HATOS: Bounded insertion cannot relocate existing elements.
    #[test]
    fn bounded_push_keeps_allocation_and_mutation_is_exclusive() {
        let mut v = StableVec::from_vec_with_reserve(vec![1], 1);
        let ptr = v.as_ptr();
        assert!(v.push(2));
        assert_eq!(v.as_ptr(), ptr);
        while v.len() < v.inner.capacity() {
            assert!(v.push(3));
        }
        assert!(!v.push(9));
        assert_eq!(v.as_ptr(), ptr);
        v[0] = 4;
        assert_eq!(v[0], 4);
    }
}
