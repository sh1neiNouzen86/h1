//! Open-addressing key index storing only row ids, never keys.
//!
//! A slot holds chunk * 1024 + row. The key for an id is read back from
//! the chunks through the closure each lookup takes, so the table costs
//! four bytes per slot and nothing per key.

const EMPTY: u32 = u32::MAX;
const REMOVED: u32 = u32::MAX - 1;

#[derive(Clone, Default)]
pub(crate) struct KeyIndex {
    slots: Vec<u32>,
    live: usize,
    removed: usize,
}

fn hash(key: u64) -> u64 {
    let mut z = key.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

fn home(key: u64, cap: usize) -> usize {
    ((hash(key) as u128 * cap as u128) >> 64) as usize
}

fn step(i: usize, cap: usize) -> usize {
    if i + 1 == cap { 0 } else { i + 1 }
}

impl KeyIndex {
    pub(crate) fn capacity(&self) -> usize {
        self.slots.len()
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.live
    }

    pub(crate) fn get(&self, key: u64, key_of: impl Fn(u32) -> u64) -> Option<u32> {
        let cap = self.slots.len();
        if cap == 0 {
            return None;
        }
        let mut i = home(key, cap);
        loop {
            let id = self.slots[i];
            if id == EMPTY {
                return None;
            }
            if id != REMOVED && key_of(id) == key {
                return Some(id);
            }
            i = step(i, cap);
        }
    }

    pub(crate) fn insert(&mut self, key: u64, id: u32, key_of: impl Fn(u32) -> u64) -> Option<u32> {
        debug_assert!(id != EMPTY && id != REMOVED);
        if self.slots.is_empty() || (self.live + self.removed) * 5 > self.slots.len() * 4 {
            self.rebuild(&key_of);
        }
        let cap = self.slots.len();
        let mut i = home(key, cap);
        let mut first_removed = None;
        loop {
            let slot = self.slots[i];
            if slot == EMPTY {
                let at = first_removed.unwrap_or(i);
                if first_removed.is_some() {
                    self.removed -= 1;
                }
                self.slots[at] = id;
                self.live += 1;
                return None;
            }
            if slot == REMOVED {
                if first_removed.is_none() {
                    first_removed = Some(i);
                }
            } else if key_of(slot) == key {
                self.slots[i] = id;
                return Some(slot);
            }
            i = step(i, cap);
        }
    }

    pub(crate) fn remove(&mut self, key: u64, key_of: impl Fn(u32) -> u64) -> Option<u32> {
        let cap = self.slots.len();
        if cap == 0 {
            return None;
        }
        let mut i = home(key, cap);
        loop {
            let id = self.slots[i];
            if id == EMPTY {
                return None;
            }
            if id != REMOVED && key_of(id) == key {
                self.slots[i] = REMOVED;
                self.live -= 1;
                self.removed += 1;
                return Some(id);
            }
            i = step(i, cap);
        }
    }

    pub(crate) fn clear(&mut self) {
        self.slots = Vec::new();
        self.live = 0;
        self.removed = 0;
    }

    fn rebuild(&mut self, key_of: &impl Fn(u32) -> u64) {
        let cap = (self.live * 25 / 16).max(16);
        let old = std::mem::replace(&mut self.slots, vec![EMPTY; cap]);
        self.removed = 0;
        for id in old {
            if id == EMPTY || id == REMOVED {
                continue;
            }
            let mut i = home(key_of(id), cap);
            while self.slots[i] != EMPTY {
                i = step(i, cap);
            }
            self.slots[i] = id;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn random_against_hash_map() {
        let mut state = 0x1234_5678_9abc_def0u64;
        let mut next = move || {
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            hash(state)
        };
        let mut index = KeyIndex::default();
        let mut map: HashMap<u64, u32> = HashMap::new();
        let mut keys: Vec<u64> = Vec::new();
        for step_no in 0..100_000u32 {
            let key = next() % 20_000;
            match next() % 10 {
                0..=6 => {
                    let id = keys.len() as u32;
                    keys.push(key);
                    let old = index.insert(key, id, |i| keys[i as usize]);
                    assert_eq!(old, map.insert(key, id));
                }
                7 | 8 => {
                    let old = index.remove(key, |i| keys[i as usize]);
                    assert_eq!(old, map.remove(&key));
                }
                _ => {
                    let got = index.get(key, |i| keys[i as usize]);
                    assert_eq!(got, map.get(&key).copied());
                }
            }
            if step_no % 10_000 == 9_999 {
                assert_eq!(index.len(), map.len());
                for (&k, &id) in &map {
                    assert_eq!(index.get(k, |i| keys[i as usize]), Some(id));
                }
            }
        }
        assert_eq!(index.len(), map.len());
        for key in 20_000..20_100u64 {
            assert_eq!(index.get(key, |i| keys[i as usize]), None);
        }
        index.clear();
        assert_eq!(index.len(), 0);
        assert_eq!(index.capacity(), 0);
        for &k in map.keys() {
            assert_eq!(index.get(k, |i| keys[i as usize]), None);
        }
    }
}
