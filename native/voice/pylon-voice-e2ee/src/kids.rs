// Kids for native encoders, which seal this client's frames with its own sender key, as the
// Electron client's engineKids.js hands them out. Kid 0 is the worker's own transforms there. Keys
// are known here only by `sending_key_hash`, never by their bytes.
//
// What is guaranteed: `take` never hands out a kid already used under the key it is taken
// under, released kids included, so an encoder that restarts under the same key never repeats a
// (key, kid, counter) triple. When the key changes, the registered engines carry their kids onto
// the new key without looking at what that key already used: two engines could only end up with
// one kid under one key if a key came back after other engines had taken kids under it. A key
// never comes back. It is this client's sender key derived from one epoch's exporter secret, the
// member sends under an epoch only from its Execute until the next one, the node only ever moves
// a group forward, and a new group (a move, a refounding) has secrets of its own. So every change
// is to a key never used before, and its used set holds nothing yet.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::output::{EngineId, SendingKey};

pub const ENGINE_KID_MIN: u8 = 1;
pub const ENGINE_KID_MAX: u8 = 255;

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// 64 bit FNV-1a of `bytes`.
fn fnv1a64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(FNV_OFFSET, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(FNV_PRIME)
    })
}

/// The hash of the format and epoch (each as 4 bytes, little endian) and the key bytes: what
/// sending keys are compared and indexed by.
pub(crate) fn sending_key_hash(key: &SendingKey) -> u64 {
    let mut bytes = [0u8; 8 + crate::KEY_LEN];
    bytes[..4].copy_from_slice(&u32::from(key.format).to_le_bytes());
    bytes[4..8].copy_from_slice(&u32::from(key.epoch).to_le_bytes());
    bytes[8..].copy_from_slice(&key.key);
    let hash = fnv1a64(&bytes);
    bytes.fill(0);
    hash
}

#[derive(Default)]
pub(crate) struct EngineKids {
    registered: BTreeMap<EngineId, u8>,
    /// Kids handed out under each key hash, released ones included, for the member's life.
    used_by_key: HashMap<u64, HashSet<u8>>,
}

impl EngineKids {
    /// The kid for a new engine under the key `key_hash`, or `None` when every kid is used under
    /// it.
    pub fn take(&mut self, engine: EngineId, key_hash: u64) -> Option<u8> {
        if let Some(kid) = self.registered.get(&engine) {
            return Some(*kid);
        }
        let used = self.used_by_key.entry(key_hash).or_default();
        let kid = (ENGINE_KID_MIN..=ENGINE_KID_MAX).find(|kid| !used.contains(kid))?;
        used.insert(kid);
        self.registered.insert(engine, kid);
        Some(kid)
    }

    /// The engine is gone. Its kid stays used under every key it was used under.
    pub fn release(&mut self, engine: EngineId) {
        self.registered.remove(&engine);
    }

    /// The sending key is now `key_hash`: the registered engines carry on with their kids under
    /// it.
    pub fn key_changed(&mut self, key_hash: Option<u64>) {
        let Some(key_hash) = key_hash else { return };
        if self.registered.is_empty() {
            return;
        }
        let used = self.used_by_key.entry(key_hash).or_default();
        used.extend(self.registered.values().copied());
    }

    pub fn kid_of(&self, engine: EngineId) -> Option<u8> {
        self.registered.get(&engine).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv_matches_the_worker() {
        // engineKids.js's fnv1a64 of these bytes, as its hex digits.
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a64(b"foobar"), 0x8594_4171_f739_67e8);
    }

    #[test]
    fn a_kid_is_never_reused_under_one_key() {
        let mut kids = EngineKids::default();
        assert_eq!(kids.take(EngineId(1), 7), Some(1));
        assert_eq!(kids.take(EngineId(1), 7), Some(1));
        kids.release(EngineId(1));
        assert_eq!(kids.take(EngineId(2), 7), Some(2));
        // Another key starts over, except for the kids of engines carried onto it.
        kids.key_changed(Some(8));
        assert_eq!(kids.take(EngineId(3), 8), Some(1));
        assert_eq!(kids.kid_of(EngineId(2)), Some(2));
        assert_eq!(kids.take(EngineId(4), 8), Some(3));
        assert_eq!(kids.kid_of(EngineId(1)), None);
    }

    #[test]
    fn kids_run_out() {
        let mut kids = EngineKids::default();
        for engine in 0..255 {
            assert!(kids.take(EngineId(engine), 1).is_some());
        }
        assert_eq!(kids.take(EngineId(999), 1), None);
        assert_eq!(kids.take(EngineId(999), 2), Some(1));
    }
}
