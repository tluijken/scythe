//! Process-wide caches of values that are slow to build (transformed impulse responses, parsed
//! NAM models, compiled JSFX), so reopening a project or moving it to another audio device
//! copies them instead of building them again.

use std::sync::{Arc, Mutex, MutexGuard};

/// The last few values built, by the key they were built from. Every copy handed out comes
/// with a [`Lease`]; [`Recent::trim`] lets go of the values no lease holds any more.
pub(crate) struct Recent<K, V> {
    kept: usize,
    entries: Mutex<Vec<Entry<K, V>>>,
}

struct Entry<K, V> {
    key: K,
    value: V,
    users: Arc<()>,
}

/// Held by whatever runs a copy of a cached value, so [`Recent::trim`] keeps the value.
#[derive(Clone)]
pub(crate) struct Lease(#[allow(dead_code)] Arc<()>);

impl<K: PartialEq, V> Recent<K, V> {
    pub(crate) const fn new(kept: usize) -> Self {
        Self { kept, entries: Mutex::new(Vec::new()) }
    }

    fn entries(&self) -> MutexGuard<'_, Vec<Entry<K, V>>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A copy of the value kept for `key`, or the one `build` makes, which is then kept (the
    /// oldest making room). `build` runs without the cache locked.
    pub(crate) fn get_or_build<E>(
        &self,
        key: K,
        copy: impl Fn(&V) -> V,
        build: impl FnOnce(&K) -> Result<V, E>,
    ) -> Result<(V, Lease), E> {
        if let Some(e) = self.entries().iter().find(|e| e.key == key) {
            return Ok((copy(&e.value), Lease(e.users.clone())));
        }
        let value = build(&key)?;
        let users = Arc::new(());
        let lease = Lease(users.clone());
        let built = copy(&value);
        let mut entries = self.entries();
        entries.retain(|e| e.key != key);
        if entries.len() >= self.kept {
            entries.remove(0);
        }
        entries.push(Entry { key, value, users });
        Ok((built, lease))
    }

    /// Drops the values nothing running holds a lease on.
    pub(crate) fn trim(&self) {
        self.entries().retain(|e| Arc::strong_count(&e.users) > 1);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries().len()
    }

    #[cfg(test)]
    pub(crate) fn holds(&self, key: &K) -> bool {
        self.entries().iter().any(|e| e.key == *key)
    }
}

/// Lets go of the cached impulse responses, NAM models and JSFX programs no effect runs: for
/// when a project closes, after the next one's effects have taken what they share with it.
pub fn trim_caches() {
    crate::reaverb::trim_cache();
    crate::nam::trim_cache();
    crate::jsfx::trim_cache();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_values_while_leased_and_the_newest_few() {
        let cache: Recent<u32, String> = Recent::new(2);
        let builds = std::cell::Cell::new(0);
        let get = |k: u32| {
            cache
                .get_or_build(k, String::clone, |k| {
                    builds.set(builds.get() + 1);
                    Ok::<_, ()>(k.to_string())
                })
                .unwrap()
        };
        let (a, lease) = get(1);
        assert_eq!(a, "1");
        let (_, other) = get(2);
        get(1);
        assert_eq!(builds.get(), 2);
        drop(other);
        cache.trim();
        assert_eq!(cache.len(), 1, "only the leased value stays");
        get(1);
        get(2);
        assert_eq!(builds.get(), 3);
        get(3);
        get(1);
        assert_eq!(builds.get(), 5, "the oldest made room");
        drop(lease);
        cache.trim();
        assert_eq!(cache.len(), 0);
    }
}
