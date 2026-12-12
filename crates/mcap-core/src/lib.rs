//! Shared types for MCAP: interned block/biome ids, chunk columns, layered datapacks.
//!
//! Everything that crosses crate boundaries (worldgen -> renderer, anvil -> renderer,
//! profiles -> worldgen) lives here so the crates stay decoupled.

pub mod chunk;
pub mod datapack;
pub mod registry;

pub use chunk::{ChunkColumn, GenLevel, Section, SECTION_VOLUME};
pub use datapack::{DataPack, Dialect, McVersion};
pub use registry::{BiomeId, BlockId, biome, block};

/// Seed parsing exactly like Minecraft's world creation screen:
/// numeric strings are parsed as i64, anything else uses Java's `String.hashCode`.
/// An empty string yields `None` (random seed).
pub fn parse_seed(text: &str) -> Option<i64> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    match t.parse::<i64>() {
        Ok(v) => Some(v),
        Err(_) => Some(java_string_hash(t) as i64),
    }
}

/// Java `String.hashCode()` (UTF-16 code units).
pub fn java_string_hash(s: &str) -> i32 {
    let mut h: i32 = 0;
    for u in s.encode_utf16() {
        h = h.wrapping_mul(31).wrapping_add(u as i32);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn seeds() {
        assert_eq!(parse_seed("12345"), Some(12345));
        assert_eq!(parse_seed("hello"), Some(99162322));
        assert_eq!(parse_seed(" "), None);
    }
}
