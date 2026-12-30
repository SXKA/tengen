//! Lock-free transposition table shared by all search threads.
//!
//! Each entry is two 64-bit atomics: the packed data, and a position tag
//! XORed with that data. This lets probes reject inconsistent reads
//! without locking, though a mixed pair can still match by chance.

use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};

use crate::board::Pos;
use crate::eval::Value;

/// How a stored value relates to the true score.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Bound {
    None = 0,
    /// The true score is at most the value (fail low).
    Upper = 1,
    /// The true score is at least the value (fail high).
    Lower = 2,
    Exact = 3,
}

/// A decoded table entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TtEntry {
    pub best_move: Option<Pos>,
    pub value: Value,
    pub eval: Value,
    pub depth: i32,
    pub bound: Bound,
    pub is_pv: bool,
}

impl TtEntry {
    fn pack(&self, generation: u8) -> u64 {
        let mv = self.best_move.map_or(NO_MOVE, |p| {
            debug_assert!(p.raw() < NO_MOVE as u16);
            p.raw() as u64
        });
        let value = self.value as i16 as u16 as u64;
        let eval = self.eval as i16 as u16 as u64;
        let depth = (self.depth.clamp(-100, 127) as i8) as u8 as u64;
        let flags = self.bound as u64 | (self.is_pv as u64) << 2 | (generation as u64) << 3;
        mv | value << 10 | eval << 26 | depth << 42 | flags << 50
    }

    fn unpack(data: u64) -> TtEntry {
        let mv = data & NO_MOVE;
        let flags = (data >> 50) as u8;
        TtEntry {
            best_move: (mv != NO_MOVE).then(|| Pos::from_raw(mv as u16)),
            value: (data >> 10) as u16 as i16 as Value,
            eval: (data >> 26) as u16 as i16 as Value,
            depth: (data >> 42) as u8 as i8 as i32,
            bound: match flags & 3 {
                1 => Bound::Upper,
                2 => Bound::Lower,
                3 => Bound::Exact,
                _ => Bound::None,
            },
            is_pv: flags & 4 != 0,
        }
    }
}

/// A move takes 10 bits (cells are below 20 × 32); all ones is none.
const NO_MOVE: u64 = (1 << 10) - 1;

/// The search that wrote an entry: 8 bits, reset with the table, so it does
/// not wrap within a game (at most 400 searches on 20 × 20, but one side's
/// moves on 15 × 15 are at most 113). Five bits wrapped every 32 searches,
/// making entries of positions long gone look new and deep.
fn generation_of(data: u64) -> u8 {
    (data >> 53) as u8
}

#[derive(Default)]
struct Slot {
    check: AtomicU64,
    data: AtomicU64,
}

const BUCKET: usize = 4;

/// One cache line of slots.
#[repr(align(64))]
#[derive(Default)]
struct Bucket {
    slots: [Slot; BUCKET],
}

/// The table itself.
/// The buckets, in memory aligned to 2 MiB and advised to the kernel as
/// huge pages on Linux, as Rapfi and Stockfish allocate their tables: with
/// 4 KiB pages nearly every probe of a table this size misses the TLB.
struct Buckets {
    ptr: std::ptr::NonNull<Bucket>,
    len: usize,
    layout: std::alloc::Layout,
}

// SAFETY: the buckets are atomics, shared like a `Box<[Bucket]>`.
unsafe impl Send for Buckets {}
unsafe impl Sync for Buckets {}

const HUGE_PAGE: usize = 2 << 20;

impl Buckets {
    fn new(count: usize) -> Buckets {
        let count = count.max(1);
        let size = (count * std::mem::size_of::<Bucket>()).next_multiple_of(HUGE_PAGE);
        let layout = std::alloc::Layout::from_size_align(size, HUGE_PAGE).expect("table layout");
        // SAFETY: the layout is non-zero. Not `alloc_zeroed`: with this
        // alignment it writes the zeros itself, backing the memory with small
        // pages before the hint below can take effect.
        let raw = unsafe { std::alloc::alloc(layout) };
        let Some(ptr) = std::ptr::NonNull::new(raw.cast::<Bucket>()) else {
            std::alloc::handle_alloc_error(layout)
        };
        #[cfg(target_os = "linux")]
        {
            unsafe extern "C" {
                fn madvise(addr: *mut std::ffi::c_void, len: usize, advice: std::ffi::c_int) -> std::ffi::c_int;
            }
            const MADV_HUGEPAGE: std::ffi::c_int = 14;
            // SAFETY: the range is this allocation; failure only loses the hint.
            unsafe { madvise(raw.cast(), size, MADV_HUGEPAGE) };
        }
        // SAFETY: the allocation holds `size` bytes; all-zero bytes are valid
        // empty buckets (atomics holding 0).
        unsafe { std::ptr::write_bytes(raw, 0, size) };
        Buckets {
            ptr,
            len: count,
            layout,
        }
    }
}

impl std::ops::Deref for Buckets {
    type Target = [Bucket];
    fn deref(&self) -> &[Bucket] {
        // SAFETY: `len` zero-initialised buckets live at `ptr`.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl Drop for Buckets {
    fn drop(&mut self) {
        // SAFETY: allocated in `new` with this layout.
        unsafe { std::alloc::dealloc(self.ptr.as_ptr().cast(), self.layout) };
    }
}

pub struct TranspositionTable {
    buckets: Buckets,
    generation: AtomicU8,
    /// [`Params::tt_keep_depth`](crate::search::Params::tt_keep_depth).
    keep_depth: i32,
    /// [`Params::tt_age_weight`](crate::search::Params::tt_age_weight).
    age_weight: i32,
}

impl TranspositionTable {
    /// A table using about `megabytes` of memory.
    pub fn new(megabytes: usize) -> TranspositionTable {
        let count = (megabytes.max(1) << 20) / std::mem::size_of::<Bucket>();
        // The top bit of each key selects the lower or upper half.
        assert!(count > 0 && count.is_multiple_of(2));
        let p = crate::search::params();
        TranspositionTable {
            buckets: Buckets::new(count),
            generation: AtomicU8::new(0),
            keep_depth: p.tt_keep_depth,
            age_weight: p.tt_age_weight,
        }
    }

    /// Size in megabytes.
    pub fn megabytes(&self) -> usize {
        (self.buckets.len() * std::mem::size_of::<Bucket>()) >> 20
    }

    /// Forget everything.
    pub fn clear(&self) {
        self.generation.store(0, Relaxed);
        for bucket in self.buckets.iter() {
            for slot in &bucket.slots {
                slot.check.store(0, Relaxed);
                slot.data.store(0, Relaxed);
            }
        }
    }

    /// Start a new search: older entries become preferred victims.
    pub fn new_search(&self) {
        self.generation.fetch_add(1, Relaxed);
    }

    fn generation(&self) -> u8 {
        self.generation.load(Relaxed)
    }

    #[inline]
    fn bucket(&self, key: u64) -> &Bucket {
        let index = ((key as u128 * self.buckets.len() as u128) >> 64) as usize;
        &self.buckets[index]
    }

    /// The bucket already distinguishes keys with different top bits.
    /// Keep all 63 remaining bits and reserve zero for an empty slot.
    #[inline]
    fn tag(key: u64) -> u64 {
        (key << 1) | 1
    }

    /// Start loading the bucket of `key` into the cache, ahead of a probe.
    #[inline]
    pub fn prefetch(&self, key: u64) {
        #[cfg(target_arch = "x86_64")]
        {
            let bucket: *const Bucket = self.bucket(key);
            // SAFETY: a prefetch is only a hint and never faults; the pointer
            // is to a live bucket anyway.
            unsafe { std::arch::x86_64::_mm_prefetch::<{ std::arch::x86_64::_MM_HINT_T0 }>(bucket.cast()) };
        }
        #[cfg(not(target_arch = "x86_64"))]
        let _ = key;
    }

    /// Look up a position.
    #[inline]
    pub fn probe(&self, key: u64) -> Option<TtEntry> {
        let tag = Self::tag(key);
        for slot in &self.bucket(key).slots {
            let data = slot.data.load(Relaxed);
            if slot.check.load(Relaxed) ^ data == tag {
                return Some(TtEntry::unpack(data));
            }
        }
        None
    }

    /// Store a result. Keeps an existing deeper result for the same position
    /// unless the new one is exact; otherwise evicts the shallowest, oldest
    /// entry of the bucket.
    pub fn store(&self, key: u64, mut entry: TtEntry) {
        let tag = Self::tag(key);
        let generation = self.generation();
        let bucket = self.bucket(key);
        let mut victim = &bucket.slots[0];
        let mut victim_worth = i32::MAX;
        for slot in &bucket.slots {
            let data = slot.data.load(Relaxed);
            let check = slot.check.load(Relaxed);
            if check ^ data == tag {
                let old = TtEntry::unpack(data);
                if entry.best_move.is_none() {
                    entry.best_move = old.best_move;
                }
                if entry.bound != Bound::Exact
                    && old.depth > entry.depth + self.keep_depth
                    && generation_of(data) == generation
                {
                    return;
                }
                victim = slot;
                break;
            }
            let age = generation.wrapping_sub(generation_of(data)) as i32;
            let worth = if check == 0 && data == 0 {
                i32::MIN
            } else {
                TtEntry::unpack(data).depth - self.age_weight * age
            };
            if worth < victim_worth {
                victim_worth = worth;
                victim = slot;
            }
        }
        let data = entry.pack(generation);
        victim.data.store(data, Relaxed);
        victim.check.store(tag ^ data, Relaxed);
    }

    /// Permille of sampled slots written during the current search.
    pub fn hashfull(&self) -> u32 {
        let generation = self.generation();
        let sample = self.buckets.len().min(1000);
        let used = self.buckets[..sample]
            .iter()
            .flat_map(|b| &b.slots)
            .filter(|s| {
                let data = s.data.load(Relaxed);
                data != 0 && generation_of(data) == generation
            })
            .count();
        (used * 1000 / (sample * BUCKET).max(1)) as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_distinguishes_keys_differing_in_one_bit() {
        for mb in [1, 3] {
            let tt = TranspositionTable::new(mb);
            for key in [0, 42, u64::MAX - 1] {
                tt.clear();
                let adjacent = key ^ 1;
                let opposite = key ^ (1 << 63);
                let first = TtEntry {
                    best_move: Some(Pos::new(1, 2)),
                    value: 17,
                    eval: 2,
                    depth: 5,
                    bound: Bound::Exact,
                    is_pv: false,
                };
                let second = TtEntry { value: 31, ..first };
                let third = TtEntry { value: -9, ..first };
                assert_eq!(tt.probe(key), None);
                tt.store(key, first);
                assert_eq!(tt.probe(adjacent), None);
                assert_eq!(tt.probe(opposite), None);
                tt.store(adjacent, second);
                tt.store(opposite, third);
                assert_eq!(tt.probe(key), Some(first));
                assert_eq!(tt.probe(adjacent), Some(second));
                assert_eq!(tt.probe(opposite), Some(third));
            }
        }
    }

    #[test]
    fn entries_round_trip() {
        let tt = TranspositionTable::new(1);
        let entry = TtEntry {
            best_move: Some(Pos::new(3, 17)),
            value: -29_950,
            eval: 123,
            depth: -3,
            bound: Bound::Lower,
            is_pv: true,
        };
        tt.store(0xdead_beef_0000_1234, entry);
        assert_eq!(tt.probe(0xdead_beef_0000_1234), Some(entry));
        assert_eq!(tt.probe(0xdead_beef_0000_1236), None);
        let empty = TtEntry {
            best_move: None,
            ..entry
        };
        tt.store(42, empty);
        assert_eq!(tt.probe(42).unwrap().best_move, None);
        tt.clear();
        assert_eq!(tt.probe(0xdead_beef_0000_1234), None);
    }

    #[test]
    fn entries_age_without_wrapping_within_a_game() {
        let entry = TtEntry {
            best_move: Some(Pos::new(19, 19)),
            value: 30_000,
            eval: -20_000,
            depth: 127,
            bound: Bound::Exact,
            is_pv: true,
        };
        for generation in [0, 31, 32, 200, 255] {
            let data = entry.pack(generation);
            assert_eq!(TtEntry::unpack(data), entry);
            assert_eq!(generation_of(data), generation);
        }
        // An entry from 32 searches ago is 32 searches old, not current:
        // five bits made it look new (and kept it over fresher results).
        let tt = TranspositionTable::new(1);
        let data = entry.pack(tt.generation());
        for _ in 0..32 {
            tt.new_search();
        }
        assert_eq!(tt.generation().wrapping_sub(generation_of(data)), 32);
        tt.clear();
        assert_eq!(tt.generation(), 0);
    }

    #[test]
    fn keeps_moves_and_deeper_results() {
        let tt = TranspositionTable::new(1);
        let deep = TtEntry {
            best_move: Some(Pos::new(1, 1)),
            value: 5,
            eval: 0,
            depth: 12,
            bound: Bound::Lower,
            is_pv: false,
        };
        tt.store(7, deep);
        tt.store(
            7,
            TtEntry {
                depth: 2,
                best_move: None,
                ..deep
            },
        );
        assert_eq!(tt.probe(7), Some(deep));
        tt.store(
            7,
            TtEntry {
                depth: 2,
                best_move: None,
                bound: Bound::Exact,
                ..deep
            },
        );
        let got = tt.probe(7).unwrap();
        assert_eq!((got.depth, got.best_move), (2, Some(Pos::new(1, 1))));
    }
}
