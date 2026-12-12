//! Global, thread-safe interning of block states and biomes.
//!
//! Ids are small integers so chunk storage and GPU upload stay compact. Interning is
//! process-wide; ids are stable for the lifetime of the process only (never persist them).

use parking_lot::RwLock;
use std::collections::HashMap;
use std::sync::OnceLock;

struct Interner {
    names: Vec<&'static str>,
    map: HashMap<&'static str, u16>,
}

impl Interner {
    fn new(seed: &[&'static str]) -> Self {
        let mut s = Interner { names: Vec::new(), map: HashMap::new() };
        for n in seed {
            s.insert(n);
        }
        s
    }
    fn insert(&mut self, name: &str) -> u16 {
        if let Some(&i) = self.map.get(name) {
            return i;
        }
        let leaked: &'static str = Box::leak(name.to_owned().into_boxed_str());
        let id = u16::try_from(self.names.len()).expect("registry overflow (>65535 entries)");
        self.names.push(leaked);
        self.map.insert(leaked, id);
        id
    }
}

fn intern(cell: &RwLock<Interner>, name: &str) -> u16 {
    if let Some(&i) = cell.read().map.get(name) {
        return i;
    }
    cell.write().insert(name)
}

/// An interned block state, e.g. `minecraft:stone` or `minecraft:oak_log[axis=y]`.
/// Properties, when present, are sorted by key in the canonical `[k=v,k=v]` form.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[repr(transparent)]
pub struct BlockId(pub u16);

/// An interned biome resource location, e.g. `minecraft:plains`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[repr(transparent)]
pub struct BiomeId(pub u16);

pub mod block {
    use super::*;

    pub const AIR: BlockId = BlockId(0);
    pub const STONE: BlockId = BlockId(1);
    pub const WATER: BlockId = BlockId(2);
    pub const LAVA: BlockId = BlockId(3);
    pub const BEDROCK: BlockId = BlockId(4);
    pub const DEEPSLATE: BlockId = BlockId(5);
    pub const CAVE_AIR: BlockId = BlockId(6);
    pub const VOID_AIR: BlockId = BlockId(7);

    const SEED: &[&str] = &[
        "minecraft:air",
        "minecraft:stone",
        "minecraft:water",
        "minecraft:lava",
        "minecraft:bedrock",
        "minecraft:deepslate",
        "minecraft:cave_air",
        "minecraft:void_air",
    ];

    fn cell() -> &'static RwLock<Interner> {
        static C: OnceLock<RwLock<Interner>> = OnceLock::new();
        C.get_or_init(|| RwLock::new(Interner::new(SEED)))
    }

    /// Intern a canonical block state string. A bare name without namespace gets `minecraft:`.
    pub fn id(state: &str) -> BlockId {
        if state.contains(':') {
            BlockId(intern(cell(), state))
        } else {
            BlockId(intern(cell(), &format!("minecraft:{state}")))
        }
    }

    /// Full canonical state string.
    pub fn name(id: BlockId) -> &'static str {
        cell().read().names.get(id.0 as usize).copied().unwrap_or("minecraft:air")
    }

    /// Block name without properties (`minecraft:oak_log[axis=y]` -> `minecraft:oak_log`).
    pub fn base_name(id: BlockId) -> &'static str {
        let n = name(id);
        match n.find('[') {
            Some(i) => &n[..i],
            None => n,
        }
    }

    /// Build a canonical state string from a name and (unsorted) properties.
    pub fn state_string(name: &str, props: &[(&str, &str)]) -> String {
        let name = if name.contains(':') { name.to_string() } else { format!("minecraft:{name}") };
        if props.is_empty() {
            return name;
        }
        let mut p: Vec<_> = props.to_vec();
        p.sort_by(|a, b| a.0.cmp(b.0));
        let inner: Vec<String> = p.iter().map(|(k, v)| format!("{k}={v}")).collect();
        format!("{name}[{}]", inner.join(","))
    }

    pub fn count() -> usize {
        cell().read().names.len()
    }

    #[inline]
    pub fn is_air(id: BlockId) -> bool {
        id == AIR || id == CAVE_AIR || id == VOID_AIR
    }
}

pub mod biome {
    use super::*;

    pub const UNKNOWN: BiomeId = BiomeId(0);
    pub const PLAINS: BiomeId = BiomeId(1);

    fn cell() -> &'static RwLock<Interner> {
        static C: OnceLock<RwLock<Interner>> = OnceLock::new();
        C.get_or_init(|| RwLock::new(Interner::new(&["mcap:unknown", "minecraft:plains"])))
    }

    pub fn id(name: &str) -> BiomeId {
        if name.contains(':') {
            BiomeId(intern(cell(), name))
        } else {
            BiomeId(intern(cell(), &format!("minecraft:{name}")))
        }
    }

    pub fn name(id: BiomeId) -> &'static str {
        cell().read().names.get(id.0 as usize).copied().unwrap_or("mcap:unknown")
    }

    pub fn count() -> usize {
        cell().read().names.len()
    }
}
