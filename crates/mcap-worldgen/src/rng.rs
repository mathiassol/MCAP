//! Bit-exact ports of Minecraft's random sources (identical in 1.18 .. 26.x).
//!
//! Java semantics notes: all arithmetic is wrapping two's complement; `>>>` is a logical
//! shift on the unsigned reinterpretation.

use md5::{Digest, Md5};

pub const GOLDEN_RATIO_64: i64 = -7046029254386353131;
pub const SILVER_RATIO_64: i64 = 7640891576956012809;

#[inline]
pub fn mix_stafford13(mut z: i64) -> i64 {
    z = (z ^ ((z as u64) >> 30) as i64).wrapping_mul(-4658895280553007687);
    z = (z ^ ((z as u64) >> 27) as i64).wrapping_mul(-7723592293110705685);
    z ^ ((z as u64) >> 31) as i64
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Seed128 {
    pub lo: i64,
    pub hi: i64,
}

impl Seed128 {
    pub fn xor(self, lo: i64, hi: i64) -> Seed128 {
        Seed128 { lo: self.lo ^ lo, hi: self.hi ^ hi }
    }
    pub fn mixed(self) -> Seed128 {
        Seed128 { lo: mix_stafford13(self.lo), hi: mix_stafford13(self.hi) }
    }
}

pub fn upgrade_seed_to_128bit_unmixed(seed: i64) -> Seed128 {
    let lo = seed ^ SILVER_RATIO_64;
    let hi = lo.wrapping_add(GOLDEN_RATIO_64);
    Seed128 { lo, hi }
}

pub fn upgrade_seed_to_128bit(seed: i64) -> Seed128 {
    upgrade_seed_to_128bit_unmixed(seed).mixed()
}

/// `RandomSupport.seedFromHashOf`: MD5 of the UTF-8 string, big-endian halves.
pub fn seed_from_hash_of(s: &str) -> Seed128 {
    let h = Md5::digest(s.as_bytes());
    let lo = i64::from_be_bytes(h[0..8].try_into().unwrap());
    let hi = i64::from_be_bytes(h[8..16].try_into().unwrap());
    Seed128 { lo, hi }
}

/// `Mth.getSeed(x, y, z)`; note `x * 3129871` is an *int* multiply.
#[inline]
pub fn mth_get_seed(x: i32, y: i32, z: i32) -> i64 {
    let mut s = (x.wrapping_mul(3129871) as i64) ^ (z as i64).wrapping_mul(116129781) ^ (y as i64);
    s = s.wrapping_mul(s).wrapping_mul(42317861).wrapping_add(s.wrapping_mul(11));
    s >> 16
}

/// Java `String.hashCode()`.
pub fn java_hash(s: &str) -> i32 {
    mcap_core::java_string_hash(s)
}

// ---------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct Xoroshiro128PlusPlus {
    lo: i64,
    hi: i64,
}

impl Xoroshiro128PlusPlus {
    pub fn new(lo: i64, hi: i64) -> Self {
        if lo == 0 && hi == 0 {
            Self { lo: GOLDEN_RATIO_64, hi: SILVER_RATIO_64 }
        } else {
            Self { lo, hi }
        }
    }
    #[inline]
    pub fn next_long(&mut self) -> i64 {
        let l = self.lo;
        let mut m = self.hi;
        let n = l.wrapping_add(m).rotate_left(17).wrapping_add(l);
        m ^= l;
        self.lo = l.rotate_left(49) ^ m ^ (m << 21);
        self.hi = m.rotate_left(28);
        n
    }
}

/// Marsaglia polar gaussian with cached second value (per random instance).
#[derive(Clone, Debug, Default)]
struct Gaussian {
    next: f64,
    have_next: bool,
}

// ---------------------------------------------------------------------------------------

/// Common interface (`RandomSource`).
pub trait Random {
    fn next_int(&mut self) -> i32;
    fn next_int_bound(&mut self, bound: i32) -> i32;
    fn next_long(&mut self) -> i64;
    fn next_bool(&mut self) -> bool;
    fn next_float(&mut self) -> f32;
    fn next_double(&mut self) -> f64;
    fn next_gaussian(&mut self) -> f64;
    fn consume_count(&mut self, n: i32);
    fn set_seed(&mut self, seed: i64);

    /// `nextInt(origin, bound)` = origin + nextInt(bound - origin)
    fn next_int_between_exclusive(&mut self, origin: i32, bound: i32) -> i32 {
        origin + self.next_int_bound(bound - origin)
    }
    /// `nextIntBetweenInclusive(min, max)` = nextInt(max - min + 1) + min
    fn next_int_between_inclusive(&mut self, min: i32, max: i32) -> i32 {
        self.next_int_bound(max - min + 1) + min
    }
    /// `triangle(mode, deviation)`
    fn triangle(&mut self, mode: f64, deviation: f64) -> f64 {
        mode + deviation * (self.next_double() - self.next_double())
    }
}

#[derive(Clone, Debug)]
pub struct XoroshiroRandom {
    rng: Xoroshiro128PlusPlus,
    gauss: Gaussian,
}

impl XoroshiroRandom {
    pub fn new(seed: i64) -> Self {
        let s = upgrade_seed_to_128bit(seed);
        Self::from_128(s)
    }
    pub fn from_128(s: Seed128) -> Self {
        Self { rng: Xoroshiro128PlusPlus::new(s.lo, s.hi), gauss: Gaussian::default() }
    }
    pub fn from_lo_hi(lo: i64, hi: i64) -> Self {
        Self { rng: Xoroshiro128PlusPlus::new(lo, hi), gauss: Gaussian::default() }
    }
    pub fn fork(&mut self) -> XoroshiroRandom {
        let lo = self.rng.next_long();
        let hi = self.rng.next_long();
        XoroshiroRandom::from_lo_hi(lo, hi)
    }
    pub fn fork_positional(&mut self) -> XoroshiroPositional {
        let lo = self.rng.next_long();
        let hi = self.rng.next_long();
        XoroshiroPositional { lo, hi }
    }
    #[inline]
    fn next_bits(&mut self, bits: u32) -> i64 {
        ((self.rng.next_long() as u64) >> (64 - bits)) as i64
    }
}

impl Random for XoroshiroRandom {
    #[inline]
    fn next_int(&mut self) -> i32 {
        self.rng.next_long() as i32
    }
    fn next_int_bound(&mut self, bound: i32) -> i32 {
        assert!(bound > 0, "Bound must be positive");
        let bound64 = bound as i64;
        let mut r = (self.next_int() as u32) as i64;
        let mut m = r.wrapping_mul(bound64);
        let mut frac = m & 0xFFFF_FFFF;
        if frac < bound64 {
            let start = ((bound.wrapping_neg()) as u32 % bound as u32) as i64;
            while frac < start {
                r = (self.next_int() as u32) as i64;
                m = r.wrapping_mul(bound64);
                frac = m & 0xFFFF_FFFF;
            }
        }
        (m >> 32) as i32
    }
    #[inline]
    fn next_long(&mut self) -> i64 {
        self.rng.next_long()
    }
    fn next_bool(&mut self) -> bool {
        (self.rng.next_long() & 1) != 0
    }
    fn next_float(&mut self) -> f32 {
        self.next_bits(24) as f32 * 5.9604645E-8f32
    }
    #[inline]
    fn next_double(&mut self) -> f64 {
        // Java: nextBits(53) * 1.110223E-16F  (a float literal widened to double)
        self.next_bits(53) as f64 * (1.110223E-16f32 as f64)
    }
    fn next_gaussian(&mut self) -> f64 {
        gaussian(self)
    }
    fn consume_count(&mut self, n: i32) {
        for _ in 0..n {
            self.rng.next_long();
        }
    }
    fn set_seed(&mut self, seed: i64) {
        let s = upgrade_seed_to_128bit(seed);
        self.rng = Xoroshiro128PlusPlus::new(s.lo, s.hi);
        self.gauss = Gaussian::default();
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct XoroshiroPositional {
    pub lo: i64,
    pub hi: i64,
}

impl XoroshiroPositional {
    pub fn at(&self, x: i32, y: i32, z: i32) -> XoroshiroRandom {
        XoroshiroRandom::from_lo_hi(mth_get_seed(x, y, z) ^ self.lo, self.hi)
    }
    pub fn from_hash_of(&self, name: &str) -> XoroshiroRandom {
        XoroshiroRandom::from_128(seed_from_hash_of(name).xor(self.lo, self.hi))
    }
    pub fn from_seed(&self, seed: i64) -> XoroshiroRandom {
        XoroshiroRandom::from_lo_hi(seed ^ self.lo, seed ^ self.hi)
    }
}

// ---------------------------------------------------------------------------------------

const LCG_MUL: i64 = 0x5DEECE66D;
const LCG_ADD: i64 = 0xB;
const LCG_MASK: i64 = (1 << 48) - 1;

/// `LegacyRandomSource` (java.util.Random algorithm).
#[derive(Clone, Debug)]
pub struct LegacyRandom {
    seed: i64,
    gauss: Gaussian,
}

impl LegacyRandom {
    pub fn new(seed: i64) -> Self {
        Self { seed: (seed ^ LCG_MUL) & LCG_MASK, gauss: Gaussian::default() }
    }
    #[inline]
    pub fn next(&mut self, bits: u32) -> i32 {
        self.seed = self.seed.wrapping_mul(LCG_MUL).wrapping_add(LCG_ADD) & LCG_MASK;
        (self.seed >> (48 - bits)) as i32
    }
    pub fn fork(&mut self) -> LegacyRandom {
        LegacyRandom::new(self.next_long())
    }
    pub fn fork_positional(&mut self) -> LegacyPositional {
        LegacyPositional { seed: self.next_long() }
    }
}

impl Random for LegacyRandom {
    fn next_int(&mut self) -> i32 {
        self.next(32)
    }
    fn next_int_bound(&mut self, bound: i32) -> i32 {
        assert!(bound > 0, "Bound must be positive");
        if bound & (bound - 1) == 0 {
            return ((bound as i64).wrapping_mul(self.next(31) as i64) >> 31) as i32;
        }
        loop {
            let bits = self.next(31);
            let val = bits % bound;
            if bits.wrapping_sub(val).wrapping_add(bound - 1) >= 0 {
                return val;
            }
        }
    }
    fn next_long(&mut self) -> i64 {
        let hi = self.next(32) as i64;
        let lo = self.next(32) as i64;
        (hi << 32).wrapping_add(lo)
    }
    fn next_bool(&mut self) -> bool {
        self.next(1) != 0
    }
    fn next_float(&mut self) -> f32 {
        self.next(24) as f32 * 5.9604645E-8f32
    }
    fn next_double(&mut self) -> f64 {
        let a = self.next(26) as i64;
        let b = self.next(27) as i64;
        ((a << 27) + b) as f64 * 1.110223E-16f32 as f64
    }
    fn next_gaussian(&mut self) -> f64 {
        gaussian(self)
    }
    fn consume_count(&mut self, n: i32) {
        for _ in 0..n {
            self.next_int();
        }
    }
    fn set_seed(&mut self, seed: i64) {
        self.seed = (seed ^ LCG_MUL) & LCG_MASK;
        self.gauss = Gaussian::default();
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct LegacyPositional {
    pub seed: i64,
}

impl LegacyPositional {
    pub fn at(&self, x: i32, y: i32, z: i32) -> LegacyRandom {
        LegacyRandom::new(mth_get_seed(x, y, z) ^ self.seed)
    }
    pub fn from_hash_of(&self, name: &str) -> LegacyRandom {
        LegacyRandom::new((java_hash(name) as i64) ^ self.seed)
    }
    pub fn from_seed(&self, seed: i64) -> LegacyRandom {
        LegacyRandom::new(seed)
    }
}

trait GaussState {
    fn gauss(&mut self) -> &mut Gaussian;
}
impl GaussState for XoroshiroRandom {
    fn gauss(&mut self) -> &mut Gaussian {
        &mut self.gauss
    }
}
impl GaussState for LegacyRandom {
    fn gauss(&mut self) -> &mut Gaussian {
        &mut self.gauss
    }
}

fn gaussian<R: Random + GaussState>(r: &mut R) -> f64 {
    if r.gauss().have_next {
        r.gauss().have_next = false;
        return r.gauss().next;
    }
    loop {
        let a = 2.0 * r.next_double() - 1.0;
        let b = 2.0 * r.next_double() - 1.0;
        let s = a * a + b * b;
        if s < 1.0 && s != 0.0 {
            let m = (-2.0 * s.ln() / s).sqrt();
            let g = r.gauss();
            g.next = b * m;
            g.have_next = true;
            return a * m;
        }
    }
}

// ---------------------------------------------------------------------------------------

/// Either random kind, for code that is generic over `legacy_random_source`.
#[derive(Clone, Debug)]
pub enum AnyRandom {
    Xoroshiro(XoroshiroRandom),
    Legacy(LegacyRandom),
}

impl AnyRandom {
    pub fn fork_positional(&mut self) -> AnyPositional {
        match self {
            AnyRandom::Xoroshiro(r) => AnyPositional::Xoroshiro(r.fork_positional()),
            AnyRandom::Legacy(r) => AnyPositional::Legacy(r.fork_positional()),
        }
    }
    pub fn fork(&mut self) -> AnyRandom {
        match self {
            AnyRandom::Xoroshiro(r) => AnyRandom::Xoroshiro(r.fork()),
            AnyRandom::Legacy(r) => AnyRandom::Legacy(r.fork()),
        }
    }
}

macro_rules! delegate {
    ($s:ident, $r:ident => $e:expr) => {
        match $s {
            AnyRandom::Xoroshiro($r) => $e,
            AnyRandom::Legacy($r) => $e,
        }
    };
}

impl Random for AnyRandom {
    fn next_int(&mut self) -> i32 {
        delegate!(self, r => r.next_int())
    }
    fn next_int_bound(&mut self, b: i32) -> i32 {
        delegate!(self, r => r.next_int_bound(b))
    }
    fn next_long(&mut self) -> i64 {
        delegate!(self, r => r.next_long())
    }
    fn next_bool(&mut self) -> bool {
        delegate!(self, r => r.next_bool())
    }
    fn next_float(&mut self) -> f32 {
        delegate!(self, r => r.next_float())
    }
    fn next_double(&mut self) -> f64 {
        delegate!(self, r => r.next_double())
    }
    fn next_gaussian(&mut self) -> f64 {
        delegate!(self, r => r.next_gaussian())
    }
    fn consume_count(&mut self, n: i32) {
        delegate!(self, r => r.consume_count(n))
    }
    fn set_seed(&mut self, s: i64) {
        delegate!(self, r => r.set_seed(s))
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AnyPositional {
    Xoroshiro(XoroshiroPositional),
    Legacy(LegacyPositional),
}

impl AnyPositional {
    pub fn at(&self, x: i32, y: i32, z: i32) -> AnyRandom {
        match self {
            AnyPositional::Xoroshiro(p) => AnyRandom::Xoroshiro(p.at(x, y, z)),
            AnyPositional::Legacy(p) => AnyRandom::Legacy(p.at(x, y, z)),
        }
    }
    pub fn from_hash_of(&self, name: &str) -> AnyRandom {
        match self {
            AnyPositional::Xoroshiro(p) => AnyRandom::Xoroshiro(p.from_hash_of(name)),
            AnyPositional::Legacy(p) => AnyRandom::Legacy(p.from_hash_of(name)),
        }
    }
    pub fn from_seed(&self, seed: i64) -> AnyRandom {
        match self {
            AnyPositional::Xoroshiro(p) => AnyRandom::Xoroshiro(p.from_seed(seed)),
            AnyPositional::Legacy(p) => AnyRandom::Legacy(p.from_seed(seed)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_matches_java_util_random() {
        // new java.util.Random(42).nextInt() == -1170105035, nextInt(10) next == 0? (verified values)
        let mut r = LegacyRandom::new(42);
        assert_eq!(r.next_int(), -1170105035);
        assert_eq!(r.next_int(), 234785527);
        let mut r = LegacyRandom::new(42);
        assert_eq!(r.next_int_bound(100), 30);
        assert_eq!(r.next_int_bound(100), 63);
        assert_eq!(r.next_long(), -5843495416241995736);
        assert_eq!(r.next_double(), 0.30871945533265976);
        assert_eq!(r.next_gaussian(), -1.2314225495957323);
    }

    #[test]
    fn md5_seed() {
        let s = seed_from_hash_of("");
        // md5("") = d41d8cd98f00b204 e9800998ecf8427e
        assert_eq!(s.lo, 0xd41d8cd98f00b204u64 as i64);
        assert_eq!(s.hi, 0xe9800998ecf8427eu64 as i64);
    }
}
