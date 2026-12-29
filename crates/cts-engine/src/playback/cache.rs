//! The preview's cache of decoded pictures: back-and-forth scrubbing and stepping without decoding again
//! (ADR 0003, "Frame cache"). Least recently used pictures go first. Export doesn't use it.

use std::collections::{BTreeMap, HashMap};

use cts_core::id::MediaId;

use crate::render::Frame;

/// Which picture. Only originals exist so far; proxies will need a quality field here (phase 2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct CacheKey {
    pub media: MediaId,
    /// Position in the file's frame index. Unlike the timestamp it is unique, even in files that repeat one.
    pub number: usize,
    /// The size the decoder scaled to, `None` for the original size.
    pub output: Option<(u32, u32)>,
}

struct Entry {
    frame: Frame,
    last_use: u64,
}

pub(crate) struct FrameCache {
    budget: usize,
    bytes: usize,
    entries: HashMap<CacheKey, Entry>,
    /// Key by last use, oldest first.
    order: BTreeMap<u64, CacheKey>,
    uses: u64,
}

impl FrameCache {
    /// Holds at most `budget` bytes of pixels.
    pub fn new(budget: usize) -> FrameCache {
        FrameCache {
            budget,
            bytes: 0,
            entries: HashMap::new(),
            order: BTreeMap::new(),
            uses: 0,
        }
    }

    pub fn contains(&self, key: &CacheKey) -> bool {
        self.entries.contains_key(key)
    }

    pub fn get(&mut self, key: &CacheKey) -> Option<Frame> {
        let entry = self.entries.get_mut(key)?;
        self.order.remove(&entry.last_use);
        self.uses += 1;
        entry.last_use = self.uses;
        self.order.insert(self.uses, *key);
        Some(entry.frame.clone())
    }

    pub fn insert(&mut self, key: CacheKey, frame: Frame) {
        self.remove(&key);
        let size = frame.data().len();
        if size > self.budget {
            return;
        }
        while self.bytes + size > self.budget
            && let Some((_, oldest)) = self.order.first_key_value()
        {
            let oldest = *oldest;
            self.remove(&oldest);
        }
        self.uses += 1;
        self.bytes += size;
        self.order.insert(self.uses, key);
        let last_use = self.uses;
        self.entries.insert(key, Entry { frame, last_use });
    }

    /// Forgets the pictures of every media for which `keep` is false.
    pub fn retain_media(&mut self, keep: impl Fn(MediaId) -> bool) {
        let gone: Vec<CacheKey> = self
            .entries
            .keys()
            .filter(|key| !keep(key.media))
            .copied()
            .collect();
        for key in gone {
            self.remove(&key);
        }
    }

    fn remove(&mut self, key: &CacheKey) {
        if let Some(entry) = self.entries.remove(key) {
            self.order.remove(&entry.last_use);
            self.bytes -= entry.frame.data().len();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(media: u64, number: usize) -> CacheKey {
        CacheKey {
            media: MediaId::from_u64(media),
            number,
            output: None,
        }
    }

    /// 100 bytes.
    fn frame() -> Frame {
        Frame::test_rgba((5, 5))
    }

    #[test]
    fn evicts_the_least_recently_used_within_the_budget() {
        let mut cache = FrameCache::new(300);
        for number in 0..3 {
            cache.insert(key(1, number), frame());
        }
        assert!(cache.get(&key(1, 0)).is_some());
        cache.insert(key(1, 3), frame());
        let left: Vec<bool> = (0..4).map(|n| cache.contains(&key(1, n))).collect();
        assert_eq!(left, [true, false, true, true]);
        assert_eq!(cache.bytes, 300);
        // Replacing doesn't count twice.
        cache.insert(key(1, 3), frame());
        assert_eq!((cache.bytes, cache.order.len()), (300, 3));
    }

    #[test]
    fn too_large_frames_and_other_media() {
        let mut cache = FrameCache::new(250);
        cache.insert(key(1, 0), Frame::test_rgba((100, 100)));
        assert_eq!(cache.bytes, 0);
        cache.insert(key(1, 0), frame());
        cache.insert(key(2, 0), frame());
        cache.retain_media(|media| media == MediaId::from_u64(2));
        assert!(!cache.contains(&key(1, 0)) && cache.contains(&key(2, 0)));
        assert_eq!((cache.bytes, cache.order.len()), (100, 1));
    }
}
