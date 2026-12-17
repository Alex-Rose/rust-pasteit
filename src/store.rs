//! In-memory paste storage.
//!
//! Every user (anonymous pastes go to [`PUBLIC_USER`]) keeps only their last
//! [`SLOTS`] pastes; adding one more evicts the oldest. Paste ids are 4 chars
//! from `[A-Z0-9]` and are never reused, so an old link can't start pointing
//! at someone else's newer paste. Issued ids are tracked in a fixed bitset
//! (36^4 bits, about 205 KiB) instead of a map that grows forever.

use bytes::Bytes;
use std::collections::HashMap;
use std::fmt;
use std::hash::{BuildHasher, RandomState};

pub const SLOTS: usize = 10;
pub const PUBLIC_USER: &str = "public";

const ID_LEN: usize = 4;
const ALPHABET: &[u8; 36] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
const ID_SPACE: u32 = 36 * 36 * 36 * 36;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PasteId(u32);

impl PasteId {
    pub fn parse(s: &str) -> Option<Self> {
        let b = s.as_bytes();
        if b.len() != ID_LEN {
            return None;
        }
        let mut n = 0u32;
        for &c in b {
            let digit = match c {
                b'A'..=b'Z' => c - b'A',
                b'0'..=b'9' => c - b'0' + 26,
                _ => return None,
            };
            n = n * 36 + digit as u32;
        }
        Some(PasteId(n))
    }
}

impl fmt::Display for PasteId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut buf = [0u8; ID_LEN];
        let mut n = self.0;
        for slot in buf.iter_mut().rev() {
            *slot = ALPHABET[(n % 36) as usize];
            n /= 36;
        }
        // ALPHABET is ASCII.
        f.write_str(std::str::from_utf8(&buf).unwrap())
    }
}

pub struct Paste {
    pub data: Bytes,
    pub encrypted: bool,
}

/// Fixed-size ring of a user's paste ids, oldest first. No heap allocation.
#[derive(Default)]
struct Ring {
    ids: [u32; SLOTS],
    head: u8,
    len: u8,
}

impl Ring {
    /// Appends `id`, returning the evicted oldest id when full.
    fn push(&mut self, id: u32) -> Option<u32> {
        let (head, len) = (self.head as usize, self.len as usize);
        if len < SLOTS {
            self.ids[(head + len) % SLOTS] = id;
            self.len += 1;
            None
        } else {
            let evicted = std::mem::replace(&mut self.ids[head], id);
            self.head = ((head + 1) % SLOTS) as u8;
            Some(evicted)
        }
    }

    fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        (0..self.len as usize).map(|i| self.ids[(self.head as usize + i) % SLOTS])
    }
}

pub struct Store {
    pastes: HashMap<u32, Paste>,
    users: HashMap<Box<str>, Ring>,
    issued: Box<[u64]>,
    issued_count: u32,
    rng: u64,
}

impl Store {
    pub fn new() -> Self {
        Store {
            pastes: HashMap::new(),
            users: HashMap::new(),
            issued: vec![0u64; ID_SPACE.div_ceil(64) as usize].into_boxed_slice(),
            issued_count: 0,
            rng: RandomState::new().hash_one(0u8) | 1,
        }
    }

    /// Stores a paste for `uid`. Returns `None` once every id has been issued.
    pub fn add(&mut self, uid: &str, data: Bytes, encrypted: bool) -> Option<PasteId> {
        let id = self.fresh_id()?;
        self.pastes.insert(id, Paste { data, encrypted });
        if !self.users.contains_key(uid) {
            self.users.insert(uid.into(), Ring::default());
        }
        let ring = self.users.get_mut(uid).expect("just inserted");
        if let Some(evicted) = ring.push(id) {
            self.pastes.remove(&evicted);
        }
        Some(PasteId(id))
    }

    pub fn get(&self, id: PasteId) -> Option<&Paste> {
        self.pastes.get(&id.0)
    }

    /// The user's live pastes, oldest first.
    pub fn recent(&self, uid: &str) -> Vec<(PasteId, bool)> {
        let Some(ring) = self.users.get(uid) else {
            return Vec::new();
        };
        ring.iter()
            .filter_map(|id| self.pastes.get(&id).map(|p| (PasteId(id), p.encrypted)))
            .collect()
    }

    fn fresh_id(&mut self) -> Option<u32> {
        if self.issued_count >= ID_SPACE {
            return None;
        }
        for _ in 0..32 {
            let candidate = self.random_below(ID_SPACE);
            if self.claim(candidate) {
                return Some(candidate);
            }
        }
        // Nearly exhausted: scan from a random point for a free id.
        let start = self.random_below(ID_SPACE);
        (0..ID_SPACE)
            .map(|offset| (start + offset) % ID_SPACE)
            .find(|&candidate| self.claim(candidate))
    }

    fn claim(&mut self, id: u32) -> bool {
        let (word, bit) = ((id / 64) as usize, 1u64 << (id % 64));
        if self.issued[word] & bit != 0 {
            return false;
        }
        self.issued[word] |= bit;
        self.issued_count += 1;
        true
    }

    /// xorshift64*: ids only need to be hard to guess casually, as before.
    fn random_below(&mut self, n: u32) -> u32 {
        let mut x = self.rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        let r = x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32;
        ((r * n as u64) >> 32) as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add(store: &mut Store, uid: &str, text: &str) -> PasteId {
        store.add(uid, Bytes::copy_from_slice(text.as_bytes()), false).unwrap()
    }

    #[test]
    fn id_round_trip() {
        for n in [0, 1, 35, 36, ID_SPACE - 1] {
            let id = PasteId(n);
            let s = id.to_string();
            assert_eq!(s.len(), 4);
            assert_eq!(PasteId::parse(&s), Some(id));
        }
        assert_eq!(PasteId(0).to_string(), "AAAA");
        assert_eq!(PasteId(ID_SPACE - 1).to_string(), "9999");
        assert_eq!(PasteId::parse("abcd"), None);
        assert_eq!(PasteId::parse("ABC"), None);
        assert_eq!(PasteId::parse("ABCDE"), None);
    }

    #[test]
    fn keeps_last_ten_per_user_and_evicts_oldest() {
        let mut store = Store::new();
        let ids: Vec<_> = (0..12).map(|i| add(&mut store, "bob", &i.to_string())).collect();
        let other = add(&mut store, "alice", "a");

        assert!(store.get(ids[0]).is_none());
        assert!(store.get(ids[1]).is_none());
        assert_eq!(&store.get(ids[2]).unwrap().data[..], b"2");
        assert_eq!(&store.get(ids[11]).unwrap().data[..], b"11");

        let recent: Vec<_> = store.recent("bob").into_iter().map(|(id, _)| id).collect();
        assert_eq!(recent, ids[2..]);
        assert_eq!(store.recent("alice"), vec![(other, false)]);
        assert!(store.recent("nobody").is_empty());
        assert_eq!(store.pastes.len(), 11);
    }

    #[test]
    fn ids_are_unique_and_exhaustion_is_reported() {
        let mut store = Store::new();
        store.issued.fill(u64::MAX);
        store.issued_count = ID_SPACE;
        // Free exactly one id.
        let last = ID_SPACE - 7;
        store.issued[(last / 64) as usize] &= !(1u64 << (last % 64));
        store.issued_count -= 1;

        assert_eq!(add(&mut store, PUBLIC_USER, "x"), PasteId(last));
        assert!(store.add(PUBLIC_USER, Bytes::new(), false).is_none());
    }
}
