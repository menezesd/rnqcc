//! Growable dense bitset used by the dataflow passes.
//!
//! Dataflow facts are keyed by interned `u32` ids, so set operations become
//! word-wide loops instead of hashing owned strings.

/// Equality compares members only; spare capacity does not matter.
#[derive(Debug, Clone, Default)]
pub(crate) struct BitSet {
    words: Vec<u64>,
}

impl PartialEq for BitSet {
    fn eq(&self, other: &Self) -> bool {
        self.occupied() == other.occupied()
    }
}

impl FromIterator<u32> for BitSet {
    fn from_iter<I: IntoIterator<Item = u32>>(ids: I) -> Self {
        let mut bits = Self::default();
        for id in ids {
            bits.insert(id);
        }
        bits
    }
}

impl BitSet {
    /// An empty set with room for ids `0..bits`.
    pub(crate) fn with_capacity(bits: usize) -> Self {
        Self {
            words: vec![0; bits.div_ceil(64)],
        }
    }

    #[inline]
    fn locate(id: u32) -> (usize, u64) {
        ((id / 64) as usize, 1u64 << (id % 64))
    }

    /// Adds `id`, growing the set if needed. Returns true if it was absent.
    #[inline]
    pub(crate) fn insert(&mut self, id: u32) -> bool {
        let (word, mask) = Self::locate(id);
        if word >= self.words.len() {
            self.words.resize(word + 1, 0);
        }
        let absent = self.words[word] & mask == 0;
        self.words[word] |= mask;
        absent
    }

    #[inline]
    pub(crate) fn remove(&mut self, id: u32) {
        let (word, mask) = Self::locate(id);
        if let Some(w) = self.words.get_mut(word) {
            *w &= !mask;
        }
    }

    #[inline]
    pub(crate) fn contains(&self, id: u32) -> bool {
        let (word, mask) = Self::locate(id);
        self.words.get(word).is_some_and(|w| w & mask != 0)
    }

    pub(crate) fn clear(&mut self) {
        self.words.clear();
    }

    /// The words up to and including the last nonzero one.
    fn occupied(&self) -> &[u64] {
        let len = self.words.iter().rposition(|&w| w != 0);
        &self.words[..len.map_or(0, |last| last + 1)]
    }

    /// Overwrites this set with `other`, reusing the allocation. Only the
    /// occupied prefix is stored, so sets of low ids stay small.
    pub(crate) fn copy_from(&mut self, other: &Self) {
        self.words.clear();
        self.words.extend_from_slice(other.occupied());
    }

    pub(crate) fn union_with(&mut self, other: &Self) {
        if self.words.len() < other.words.len() {
            self.words.resize(other.words.len(), 0);
        }
        for (a, b) in self.words.iter_mut().zip(&other.words) {
            *a |= b;
        }
    }

    pub(crate) fn intersect_with(&mut self, other: &Self) {
        let shared = self.words.len().min(other.words.len());
        for (a, b) in self.words.iter_mut().zip(&other.words) {
            *a &= b;
        }
        self.words[shared..].fill(0);
    }

    pub(crate) fn subtract(&mut self, other: &Self) {
        for (a, b) in self.words.iter_mut().zip(&other.words) {
            *a &= !b;
        }
    }

    /// Adds everything in `other` except `skip`, calling `added` for each id
    /// that was not already present.
    pub(crate) fn absorb(
        &mut self,
        other: &Self,
        skip: [Option<u32>; 2],
        mut added: impl FnMut(u32),
    ) {
        if self.words.len() < other.words.len() {
            self.words.resize(other.words.len(), 0);
        }
        let skip = skip.map(|id| id.map_or((usize::MAX, 0), Self::locate));
        for (index, (word, &incoming)) in self.words.iter_mut().zip(&other.words).enumerate() {
            let mut new = incoming & !*word;
            for (skip_word, mask) in skip {
                if skip_word == index {
                    new &= !mask;
                }
            }
            *word |= new;
            while new != 0 {
                added(index as u32 * 64 + new.trailing_zeros());
                new &= new - 1;
            }
        }
    }

    /// Number of ids in the set.
    pub(crate) fn len(&self) -> usize {
        self.words.iter().map(|w| w.count_ones() as usize).sum()
    }

    fn word(&self, index: usize) -> u64 {
        self.words.get(index).copied().unwrap_or(0)
    }

    /// Size of `(self | other) & filter`.
    pub(crate) fn count_union_within(&self, other: &Self, filter: &Self) -> u32 {
        let words = filter.words.iter().enumerate();
        words
            .map(|(i, f)| ((self.word(i) | other.word(i)) & f).count_ones())
            .sum()
    }

    /// Whether every id in this set is in `allowed` or not in `restricted`.
    pub(crate) fn all_in_or_outside(&self, allowed: &Self, restricted: &Self) -> bool {
        let mut words = self.words.iter().enumerate();
        words.all(|(i, w)| w & !allowed.word(i) & restricted.word(i) == 0)
    }

    /// Calls `f` for every id in ascending order.
    #[inline]
    pub(crate) fn for_each(&self, mut f: impl FnMut(u32)) {
        for (index, &word) in self.words.iter().enumerate() {
            let mut word = word;
            while word != 0 {
                f(index as u32 * 64 + word.trailing_zeros());
                word &= word - 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(ids: &[u32]) -> BitSet {
        ids.iter().copied().collect()
    }

    fn ids(bits: &BitSet) -> Vec<u32> {
        let mut out = Vec::new();
        bits.for_each(|id| out.push(id));
        out
    }

    #[test]
    fn operations_handle_sets_of_different_lengths() {
        let short = set(&[1, 63]);
        let long = set(&[1, 64, 200]);

        let mut union = short.clone();
        union.union_with(&long);
        assert_eq!(ids(&union), vec![1, 63, 64, 200]);

        let mut intersection = long.clone();
        intersection.intersect_with(&short);
        assert_eq!(ids(&intersection), vec![1]);

        let mut difference = long.clone();
        difference.subtract(&short);
        assert_eq!(ids(&difference), vec![64, 200]);
    }

    #[test]
    fn absorb_reports_only_new_ids_and_honors_skips() {
        let mut bits = set(&[3, 70]);
        let mut added = Vec::new();
        bits.absorb(&set(&[3, 5, 64, 70, 130]), [Some(64), None], |id| {
            added.push(id)
        });
        assert_eq!(added, vec![5, 130]);
        assert_eq!(ids(&bits), vec![3, 5, 70, 130]);
    }

    #[test]
    fn filtered_queries_treat_missing_words_as_empty() {
        let short = set(&[1, 2]);
        let long = set(&[2, 300]);
        assert_eq!(short.count_union_within(&long, &set(&[1, 300, 900])), 2);
        assert!(long.all_in_or_outside(&short, &set(&[2, 5])));
        assert!(!long.all_in_or_outside(&short, &set(&[300])));
    }

    #[test]
    fn equality_ignores_capacity() {
        let mut bits = set(&[1, 900]);
        bits.remove(900);
        assert_eq!(bits, set(&[1]));
        assert_ne!(bits, set(&[2]));
        assert_eq!(BitSet::with_capacity(500), BitSet::default());
    }

    #[test]
    fn insert_reports_new_ids_and_remove_ignores_missing_ones() {
        let mut bits = BitSet::with_capacity(10);
        assert!(bits.insert(500));
        assert!(!bits.insert(500));
        bits.remove(100_000);
        bits.remove(500);
        assert!(!bits.contains(500));
        assert!(!bits.contains(100_000));
    }
}
