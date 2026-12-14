//! Выбор варианта фразы: случайный, без повторов последних и с редкими
//! («с шуткой») вариантами, которые звучат примерно раз из [`RARE_ONE_IN`].
//!
//! Варианты одной фразы — общий список: сначала `common` обычных, затем
//! `rare` редких; [`Picker::pick`] возвращает индекс в нём.

use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasher, Hash};

/// Редкий вариант — примерно один раз из стольких.
pub const RARE_ONE_IN: u64 = 6;
/// Сколько последних вариантов не повторять (если вариантов хватает).
pub const RECENT: usize = 2;

pub struct Picker<K> {
    recent: HashMap<K, VecDeque<usize>>,
    rng: u64,
}

impl<K: Hash + Eq> Picker<K> {
    /// `seed` — любое число, кроме нуля (ноль заменяется).
    pub fn new(seed: u64) -> Self {
        Self {
            recent: HashMap::new(),
            rng: seed.max(1),
        }
    }

    /// Случайное начало (своё в каждом запуске).
    pub fn random() -> Self {
        Self::new(std::collections::hash_map::RandomState::new().hash_one(0x4a41_5256u32))
    }

    /// Индекс варианта для `key`: `0..common` — обычные, `common..common + rare` — редкие.
    pub fn pick(&mut self, key: K, common: usize, rare: usize) -> usize {
        let total = common + rare;
        if total <= 1 {
            return 0;
        }
        let use_rare = rare > 0 && (common == 0 || self.next().is_multiple_of(RARE_ONE_IN));
        let random = self.next();
        let pool = if use_rare { common..total } else { 0..common };
        let recent = self.recent.entry(key).or_default();
        let fresh: Vec<usize> = pool.clone().filter(|i| !recent.contains(i)).collect();
        // Все недавние — хотя бы не последний.
        let candidates = if fresh.is_empty() {
            let last = recent.back().copied();
            let not_last: Vec<usize> = pool.clone().filter(|&i| Some(i) != last).collect();
            if not_last.is_empty() {
                pool.collect()
            } else {
                not_last
            }
        } else {
            fresh
        };
        let index = candidates[(random % candidates.len() as u64) as usize];
        recent.push_back(index);
        while recent.len() > RECENT.min(total - 1) {
            recent.pop_front();
        }
        index
    }

    fn next(&mut self) -> u64 {
        self.rng = xorshift(self.rng);
        self.rng
    }
}

fn xorshift(mut x: u64) -> u64 {
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    x
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_repeats_recent_when_there_is_choice() {
        let mut picker = Picker::new(7);
        let mut seen = Vec::new();
        for _ in 0..300 {
            seen.push(picker.pick("ok", 4, 0));
        }
        for w in seen.windows(3) {
            assert!(w[0] != w[1] && w[0] != w[2] && w[1] != w[2], "{w:?}");
        }
        // Все варианты звучат.
        for i in 0..4 {
            assert!(seen.contains(&i));
        }
    }

    #[test]
    fn two_variants_alternate_and_single_is_stable() {
        let mut picker = Picker::new(3);
        let picks: Vec<usize> = (0..10).map(|_| picker.pick(1u8, 2, 0)).collect();
        assert!(picks.windows(2).all(|w| w[0] != w[1]), "{picks:?}");
        assert_eq!(picker.pick(2u8, 1, 0), 0);
        assert_eq!(picker.pick(3u8, 0, 1), 0);
        assert_eq!(picker.pick(4u8, 0, 0), 0);
    }

    #[test]
    fn rare_variants_are_rare_but_heard() {
        let mut picker = Picker::new(11);
        let n = 6000;
        let rare = (0..n).filter(|_| picker.pick("ok", 5, 3) >= 5).count();
        let expected = n / RARE_ONE_IN as usize;
        assert!(rare > expected / 2 && rare < expected * 2, "{rare} из {n}");
        // Только редкие — звучат они.
        assert!(picker.pick("joke", 0, 2) < 2);
    }

    #[test]
    fn keys_are_independent() {
        let mut picker = Picker::new(5);
        let a = picker.pick("a", 2, 0);
        let b = picker.pick("b", 2, 0);
        assert!(a < 2 && b < 2);
        assert_ne!(picker.pick("a", 2, 0), a);
    }
}
