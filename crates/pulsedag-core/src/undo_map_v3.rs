//! Ordered map that remembers what its recent changes replaced.
//!
//! The monetary state grows with the chain, while one block changes a handful of rows.
//! Keeping the replaced rows lets a caller go back to an earlier state, and forward
//! again, at the cost of those rows only.

use std::{collections::BTreeMap, ops::Deref};

/// Rows as they were before each change, oldest change first.
pub(crate) type UndoRows<K, V> = Vec<(K, Option<V>)>;

/// Reads go straight to the map. Every write is remembered until [`Self::take`].
#[derive(Debug, Clone)]
pub(crate) struct UndoMap<K, V> {
    map: BTreeMap<K, V>,
    replaced: UndoRows<K, V>,
}

impl<K: Ord + Clone, V: Clone> UndoMap<K, V> {
    pub fn new(map: BTreeMap<K, V>) -> Self {
        Self {
            map,
            replaced: Vec::new(),
        }
    }

    /// Whether there was a row before.
    pub fn insert(&mut self, key: K, value: V) -> bool {
        let before = self.map.insert(key.clone(), value);
        let existed = before.is_some();
        self.replaced.push((key, before));
        existed
    }

    pub fn remove(&mut self, key: &K) {
        if let Some(before) = self.map.remove(key) {
            self.replaced.push((key.clone(), Some(before)));
        }
    }

    /// The bare map, for code that knows nothing about undoing. It may only change rows
    /// that are listed in `keys`.
    pub fn changing(&mut self, keys: impl IntoIterator<Item = K>) -> &mut BTreeMap<K, V> {
        for key in keys {
            let before = self.map.get(&key).cloned();
            self.replaced.push((key, before));
        }
        &mut self.map
    }

    /// Changes remembered so far, to go back to with [`Self::rewind`].
    pub fn mark(&self) -> usize {
        self.replaced.len()
    }

    pub fn rewind(&mut self, mark: usize) {
        while self.replaced.len() > mark {
            if let Some((key, before)) = self.replaced.pop() {
                self.put(key, before);
            }
        }
    }

    /// The changes since the last call.
    pub fn take(&mut self) -> UndoRows<K, V> {
        std::mem::take(&mut self.replaced)
    }

    /// Undo `rows`, which must be the newest changes, and return the rows that do them
    /// again in the same way.
    pub fn swap(&mut self, rows: UndoRows<K, V>) -> UndoRows<K, V> {
        rows.into_iter()
            .rev()
            .map(|(key, value)| {
                let before = self.put(key.clone(), value);
                (key, before)
            })
            .collect()
    }

    fn put(&mut self, key: K, value: Option<V>) -> Option<V> {
        match value {
            Some(value) => self.map.insert(key, value),
            None => self.map.remove(&key),
        }
    }
}

impl<K, V> Deref for UndoMap<K, V> {
    type Target = BTreeMap<K, V>;

    fn deref(&self) -> &Self::Target {
        &self.map
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_can_be_undone_and_done_again_in_groups() {
        let mut random = 7_u64;
        let mut next = |below: u64| {
            random = random
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            (random >> 33) % below
        };
        let mut map = UndoMap::new((0..5).map(|key| (key, 0)).collect());
        let (mut states, mut groups) = (vec![(*map).clone()], Vec::new());
        for value in 1..200 {
            for _ in 0..next(4) {
                let key = next(12);
                match next(3) {
                    0 => map.remove(&key),
                    1 => assert_eq!(map.contains_key(&key), map.insert(key, value)),
                    _ => drop(map.changing([key]).insert(key, value)),
                }
            }
            // An abandoned change leaves no trace.
            let mark = map.mark();
            map.insert(next(12), 999);
            map.remove(&next(12));
            map.rewind(mark);
            groups.push(map.take());
            states.push((*map).clone());
        }
        for _ in 0..3 {
            for (group, state) in groups.iter_mut().zip(&states).rev() {
                *group = map.swap(std::mem::take(group));
                assert_eq!(*map, *state);
            }
            for (group, state) in groups.iter_mut().zip(&states[1..]) {
                *group = map.swap(std::mem::take(group));
                assert_eq!(*map, *state);
            }
        }
        assert_eq!(map.mark(), 0);
    }
}
