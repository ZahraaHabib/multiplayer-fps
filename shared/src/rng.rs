//! A tiny deterministic pseudo-random generator.
//!
//! The maze generator and the AI players both need randomness, but pulling in
//! the `rand` crate would add a dependency to the one crate the server, the
//! client and the tools all share. This is an `xorshift64*` generator: small,
//! dependency-free, and — most importantly — **reproducible**, so the same seed
//! always yields the same maze. That makes generated levels shareable between
//! server and client by seed alone, and makes the tests deterministic.
//!
//! It is emphatically *not* cryptographically secure; nothing here needs that.

pub struct Rng {
    state: u64,
}

impl Rng {
    /// Seed the generator. Any seed (including 0) produces a usable stream —
    /// the state is scrambled and forced odd so it can never reach the
    /// all-zero fixed point that would make xorshift emit only zeros.
    pub fn new(seed: u64) -> Rng {
        let scrambled = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        Rng {
            state: scrambled | 1,
        }
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn next_u32(&mut self) -> u32 {
        // Take the high bits: they mix better than the low ones.
        (self.next_u64() >> 32) as u32
    }

    /// Uniform integer in `[0, n)`. Returns 0 when `n` is 0 so callers can pass
    /// an empty collection's length without a special case.
    pub fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next_u64() % n as u64) as usize
        }
    }

    /// Uniform float in `[0, 1)`, built from 24 bits so every value is exactly
    /// representable in `f32`.
    pub fn next_f32(&mut self) -> f32 {
        (self.next_u32() >> 8) as f32 / (1u32 << 24) as f32
    }

    /// True with probability `p`. `p <= 0` is never, `p >= 1` is always.
    pub fn chance(&mut self, p: f32) -> bool {
        self.next_f32() < p
    }

    /// In-place Fisher-Yates shuffle.
    pub fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            let j = self.below(i + 1);
            items.swap(i, j);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_seed_gives_the_same_stream() {
        let mut a = Rng::new(12345);
        let mut b = Rng::new(12345);
        for _ in 0..64 {
            assert_eq!(a.next_u64(), b.next_u64());
        }
    }

    #[test]
    fn different_seeds_diverge() {
        let mut a = Rng::new(1);
        let mut b = Rng::new(2);
        assert_ne!(a.next_u64(), b.next_u64());
    }

    #[test]
    fn zero_seed_is_not_degenerate() {
        // A raw xorshift seeded with 0 emits only zeros; ours must not.
        let mut rng = Rng::new(0);
        assert!((0..16).any(|_| rng.next_u64() != 0));
    }

    #[test]
    fn floats_stay_in_range() {
        let mut rng = Rng::new(7);
        for _ in 0..1000 {
            let f = rng.next_f32();
            assert!((0.0..1.0).contains(&f), "out of range: {f}");
        }
    }

    #[test]
    fn below_respects_the_bound() {
        let mut rng = Rng::new(99);
        for _ in 0..1000 {
            assert!(rng.below(7) < 7);
        }
        assert_eq!(rng.below(0), 0);
    }

    #[test]
    fn shuffle_keeps_every_element() {
        let mut rng = Rng::new(3);
        let mut items: Vec<u32> = (0..32).collect();
        rng.shuffle(&mut items);
        items.sort_unstable();
        assert_eq!(items, (0..32).collect::<Vec<u32>>());
    }
}
