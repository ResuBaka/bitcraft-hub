//! Claim lookup primitives. An absent or incomplete snapshot must never be
//! interpreted as proof that a location is unclaimed.
#![allow(dead_code)] // Includes standalone snapshot helpers used by tests.

use super::map_details::{Bounds, Building, BuildingKind};
use crate::compact::EntityIds;
use crate::world_map::RegionFilter;
use entity::shared::Region;
use parking_lot::RwLock;
use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClaimAtLocation {
    Claim(u64),
    Unclaimed,
    Unknown,
}

type TileCoordinates = (i32, i32);

// The index needs equality and a consistent sort order, not signed spatial
// ordering. Preserve the full bit pattern of both axes in one comparison key.
fn coordinate_key((x, z): TileCoordinates) -> u64 {
    (u64::from(x as u32) << 32) | u64::from(z as u32)
}

// Tiles whose coordinates fit two signed 16-bit axes use the compact base.
// Flip the sign bits so each axis sorts in signed order, including regions
// spanning zero. Anything outside this range uses the wide fallback.
fn pack(coords: TileCoordinates) -> Option<u32> {
    let (x, z) = coords;
    if i16::try_from(x).is_err() || i16::try_from(z).is_err() {
        return None;
    }
    Some(((u32::from(x as u16) << 16) | u32::from(z as u16)) ^ 0x8000_8000)
}

fn unpack(packed: u32) -> TileCoordinates {
    let packed = packed ^ 0x8000_8000;
    ((packed >> 16) as i16 as i32, packed as u16 as i16 as i32)
}
const MAX_UNMATCHED_LOCATIONS: usize = 4096;
const MAX_TILE_EDITS: usize = 4096;
const MAX_DIRTY_COORDS: usize = 2 * MAX_TILE_EDITS;

#[derive(Clone, Copy, PartialEq, Eq)]
enum TileLocation {
    Overworld(TileCoordinates),
    Interior,
}

impl From<(u32, i32, i32)> for TileLocation {
    fn from((dimension, x, z): (u32, i32, i32)) -> Self {
        if dimension == 1 {
            Self::Overworld((x, z))
        } else {
            Self::Interior
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct OverworldTile {
    claim: u64,
    coords: TileCoordinates,
}

#[derive(Clone, Copy)]
struct TileRow {
    id: u64,
    tile: OverworldTile,
}

enum ClaimSlots {
    Narrow(Box<[u16]>),
    Wide(Box<[u32]>),
}

impl ClaimSlots {
    fn at(&self, pos: usize) -> usize {
        match self {
            Self::Narrow(slots) => usize::from(slots[pos]),
            Self::Wide(slots) => slots[pos] as usize,
        }
    }

    fn bytes(&self) -> usize {
        match self {
            Self::Narrow(slots) => size_of_val(&**slots),
            Self::Wide(slots) => size_of_val(&**slots),
        }
    }
}

// Bound the cost of recovering a tile from its ID. The two directories
// together cost at most six bytes per block of 64 tiles.
const LOOKUP_BLOCK: usize = 64;

/// A dense region stores the x coordinate once per column. Adjacent offsets
/// delimit its sorted z values; equal offsets represent an empty column.
enum Coordinates {
    Packed(Box<[u32]>),
    Columns {
        first: u32,
        starts: Box<[u32]>,
        zs: Box<[u16]>,
        /// Column of the first tile in each coordinate-order block.
        block_columns: Box<[u16]>,
    },
}

impl Coordinates {
    fn new(rows: &[(u64, u64, u32)]) -> Self {
        let Some(&(_, _, min)) = rows.first() else {
            return Self::Packed(Box::default());
        };
        let first = min >> 16;
        let columns = ((rows.last().unwrap().2 >> 16) - first + 1) as usize;
        let directory_bytes = (columns + 1) * size_of::<u32>()
            + rows.len().div_ceil(LOOKUP_BLOCK) * size_of::<u16>()
            + rows.len() / LOOKUP_BLOCK * size_of::<u32>();
        if directory_bytes >= rows.len() * size_of::<u16>() {
            return Self::Packed(rows.iter().map(|row| row.2).collect());
        }
        let mut starts = Vec::with_capacity(columns + 1);
        let mut zs = Vec::with_capacity(rows.len());
        for &(_, _, key) in rows {
            let column = ((key >> 16) - first) as usize;
            while starts.len() <= column {
                starts.push(zs.len() as u32);
            }
            zs.push(key as u16);
        }
        starts.push(zs.len() as u32);
        Self::Columns {
            first,
            starts: starts.into_boxed_slice(),
            zs: zs.into_boxed_slice(),
            block_columns: rows
                .iter()
                .step_by(LOOKUP_BLOCK)
                .map(|&(_, _, key)| ((key >> 16) - first) as u16)
                .collect(),
        }
    }

    fn bytes(&self) -> usize {
        match self {
            Self::Packed(keys) => size_of_val(&**keys),
            Self::Columns {
                starts,
                zs,
                block_columns,
                ..
            } => size_of_val(&**starts) + size_of_val(&**zs) + size_of_val(&**block_columns),
        }
    }

    fn at(&self, pos: usize) -> TileCoordinates {
        match self {
            Self::Packed(keys) => unpack(keys[pos]),
            Self::Columns {
                first,
                starts,
                zs,
                block_columns,
            } => {
                let block = pos / LOOKUP_BLOCK;
                let mut column = usize::from(block_columns[block]);
                if starts[column + 1] as usize <= pos {
                    // Skip empty columns too. The next block can still start
                    // in the same column as the last tile of this block.
                    let end = block_columns
                        .get(block + 1)
                        .map_or(starts.len() - 1, |&x| usize::from(x));
                    column +=
                        starts[column + 1..=end].partition_point(|&start| start as usize <= pos);
                }
                unpack(((first + column as u32) << 16) | u32::from(zs[pos]))
            }
        }
    }

    // Sequential scans (rebuilds) recover x without a reverse search per row.
    fn for_each_key(&self, mut visit: impl FnMut(usize, u32)) {
        match self {
            Self::Packed(keys) => {
                for (i, &key) in keys.iter().enumerate() {
                    visit(i, key);
                }
            }
            Self::Columns {
                first, starts, zs, ..
            } => {
                for (column, pair) in starts.windows(2).enumerate() {
                    let x = (first + column as u32) << 16;
                    let start = pair[0] as usize;
                    for (i, &z) in zs[start..pair[1] as usize].iter().enumerate() {
                        visit(start + i, x | u32::from(z));
                    }
                }
            }
        }
    }

    fn column(first: u32, starts: &[u32], key: u32) -> Range<usize> {
        let x = (key >> 16).wrapping_sub(first) as usize;
        if x >= starts.len() - 1 {
            return 0..0;
        }
        starts[x] as usize..starts[x + 1] as usize
    }

    /// Bounds have the same x. The caller already knows x when walking the result.
    fn visible(&self, low: u32, high: u32) -> Range<usize> {
        match self {
            Self::Packed(keys) => {
                keys.partition_point(|&k| k < low)..keys.partition_point(|&k| k <= high)
            }
            Self::Columns {
                first, starts, zs, ..
            } => {
                let range = Self::column(*first, starts, low);
                let offset = range.start;
                let column = &zs[range];
                offset + column.partition_point(|&z| z < low as u16)
                    ..offset + column.partition_point(|&z| z <= high as u16)
            }
        }
    }

    fn z_at(&self, pos: usize) -> u16 {
        match self {
            Self::Packed(keys) => keys[pos] as u16,
            Self::Columns { zs, .. } => zs[pos],
        }
    }
}

/// With column offsets, relative IDs and narrow claim slots, the per-tile
/// arrays use 2 + 4 + 2 + 4 bytes. Widths are chosen again on each rebuild.
struct CompactBase {
    coords: Coordinates,
    /// Direct-mapped (packed coordinate, lower bound within search slice) pairs.
    /// This array belongs to the immutable base, never to its edit overlay.
    search_hints: Box<[AtomicU64]>,
    /// Entity IDs aligned with `coords` in the same coordinate order.
    ids: EntityIds,
    /// Claim-dictionary slot per tile, aligned with `coords`.
    claim_slots: ClaimSlots,
    /// In ID order: `perm[j]` is the coordinate position of the j-th smallest ID.
    perm: Box<[u32]>,
    /// Largest relative ID in each full ID-order block of a dense base.
    block_max_ids: Box<[u32]>,
    /// Claim dictionary: slot -> claim ID.
    claims: Box<[u64]>,
    /// Out-of-range tiles by ID.
    wide_by_id: HashMap<u64, OverworldTile>,
    /// Out-of-range tile IDs by coordinate.
    wide_by_coord: HashMap<TileCoordinates, Vec<u64>>,
}

impl CompactBase {
    const HINT_BITS: u32 = 9;

    fn build(tiles: impl Iterator<Item = (u64, OverworldTile)>) -> Self {
        // The initial join filters out interior/missing rows.
        let (min, max) = tiles.size_hint();
        let mut narrow: Vec<(u64, u64, u32)> = Vec::with_capacity(max.unwrap_or(min));
        let mut wide_by_id = HashMap::new();
        let mut wide_by_coord: HashMap<TileCoordinates, Vec<u64>> = HashMap::new();
        for (id, tile) in tiles {
            match pack(tile.coords) {
                Some(key) => narrow.push((id, tile.claim, key)),
                None => {
                    wide_by_coord.entry(tile.coords).or_default().push(id);
                    wide_by_id.insert(id, tile);
                }
            }
        }
        narrow.sort_unstable_by_key(|&(_, _, key)| key);
        Self::from_sorted(narrow, wide_by_id, wide_by_coord)
    }

    fn from_sorted(
        narrow: Vec<(u64, u64, u32)>,
        wide_by_id: HashMap<u64, OverworldTile>,
        wide_by_coord: HashMap<TileCoordinates, Vec<u64>>,
    ) -> Self {
        let count = u32::try_from(narrow.len()).expect("a region has too many overworld tiles");
        // Check the entire span before narrowing any ID. Subtracting the
        // minimum preserves ID order even across a high-bit boundary.
        let ids = EntityIds::new(narrow.iter().map(|&(id, _, _)| id));
        let perm = match &ids {
            EntityIds::Relative { offsets, .. } => {
                // Sort contiguous integer keys instead of chasing two random
                // offsets per comparison. Discard the upper half before
                // allocating coordinates and claim slots.
                let mut keys: Vec<u64> = offsets
                    .iter()
                    .enumerate()
                    .map(|(pos, &offset)| (u64::from(offset) << 32) | pos as u64)
                    .collect();
                keys.sort_unstable();
                keys.into_iter().map(|key| key as u32).collect()
            }
            EntityIds::Full(ids) => {
                let mut by_id: Vec<u32> = (0..count).collect();
                by_id.sort_unstable_by_key(|&pos| ids[pos as usize]);
                by_id.into_boxed_slice()
            }
        };
        let coords = Coordinates::new(&narrow);
        let block_max_ids = match (&ids, &coords) {
            (EntityIds::Relative { offsets, .. }, Coordinates::Columns { .. }) => {
                let (blocks, _) = perm.as_chunks::<LOOKUP_BLOCK>();
                blocks
                    .iter()
                    .map(|block| offsets[block[LOOKUP_BLOCK - 1] as usize])
                    .collect()
            }
            _ => Box::default(),
        };
        // Claim dictionary: one entry per distinct claim ID. `slot_of` is
        // built while walking `narrow`, so each tile costs one lookup.
        let mut claims: Vec<u64> = Vec::new();
        let mut slot_of = GameIdMap::default();
        let claim_slots: Vec<u32> = narrow
            .iter()
            .map(|&(_, claim, _)| {
                *slot_of.entry(claim).or_insert_with(|| {
                    let slot = u32::try_from(claims.len()).expect("too many claims");
                    claims.push(claim);
                    slot
                })
            })
            .collect();
        // Slots are zero-based, so all 65,536 values are usable.
        let claim_slots = if claims.len() <= usize::from(u16::MAX) + 1 {
            ClaimSlots::Narrow(claim_slots.into_iter().map(|slot| slot as u16).collect())
        } else {
            ClaimSlots::Wide(claim_slots.into_boxed_slice())
        };
        Self {
            search_hints: if count >= 4096 {
                // (0, 0) is valid even before the first search: zero is the minimum key.
                (0..1 << Self::HINT_BITS)
                    .map(|_| AtomicU64::new(0))
                    .collect()
            } else {
                Box::default()
            },
            coords,
            ids,
            claim_slots,
            perm,
            block_max_ids,
            claims: claims.into_boxed_slice(),
            wide_by_id,
            wide_by_coord,
        }
    }

    /// Coordinate positions of the compact-base tiles at `coords`.
    fn base_positions_at(&self, coords: TileCoordinates) -> Range<usize> {
        let Some(key) = pack(coords) else {
            return 0..0;
        };
        match &self.coords {
            Coordinates::Packed(keys) => self.matches(key, keys, key, 0),
            Coordinates::Columns {
                first, starts, zs, ..
            } => {
                let range = Coordinates::column(*first, starts, key);
                if range.is_empty() {
                    return 0..0;
                }
                self.matches(key, &zs[range.clone()], key as u16, range.start)
            }
        }
    }

    fn matches<T: Copy + Ord>(
        &self,
        key: u32,
        slice: &[T],
        value: T,
        offset: usize,
    ) -> Range<usize> {
        let search = || slice.partition_point(|&entry| entry < value);
        let start = if self.search_hints.is_empty() {
            search()
        } else {
            let bucket = key.wrapping_mul(0x9e37_79b9) >> (32 - Self::HINT_BITS);
            let hint = &self.search_hints[bucket as usize];
            // Readers may replace each other's hints. An atomic pair prevents
            // mixing a different key's position into this lookup; only hits matter.
            let pair = hint.load(Ordering::Relaxed);
            if (pair >> 32) as u32 == key {
                pair as u32 as usize
            } else {
                let pos = search();
                hint.store((u64::from(key) << 32) | pos as u64, Ordering::Relaxed);
                pos
            }
        };
        let count = slice[start..]
            .iter()
            .take_while(move |&&entry| entry == value)
            .count();
        offset + start..offset + start + count
    }

    fn claim_at(&self, pos: usize) -> u64 {
        self.claims[self.claim_slots.at(pos)]
    }

    /// `(id, claim)` of the compact-base tiles at `coords`.
    fn base_at(&self, coords: TileCoordinates) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.base_positions_at(coords)
            .map(|pos| (self.ids.at(pos), self.claim_at(pos)))
    }

    fn position(&self, id: u64) -> Option<usize> {
        let mut perm = &self.perm[..];
        let index = match &self.ids {
            EntityIds::Relative { base, offsets } => {
                let offset = u32::try_from(id.checked_sub(*base)?).ok()?;
                // Search contiguous maxima first. Only the final block
                // needs indirect reads through the ID-order permutation.
                if !self.block_max_ids.is_empty() {
                    let block = self.block_max_ids.partition_point(|&max| max < offset);
                    let start = block * LOOKUP_BLOCK;
                    perm = &perm[start..perm.len().min(start + LOOKUP_BLOCK)];
                }
                perm.binary_search_by_key(&offset, |&pos| offsets[pos as usize])
            }
            EntityIds::Full(ids) => perm.binary_search_by_key(&id, |&pos| ids[pos as usize]),
        };
        index.ok().map(|i| perm[i] as usize)
    }

    /// Tile for `id` in the compact base.
    fn get_by_id(&self, id: u64) -> Option<OverworldTile> {
        match self.position(id) {
            Some(pos) => Some(OverworldTile {
                claim: self.claim_at(pos),
                coords: self.coords.at(pos),
            }),
            None => self.wide_by_id.get(&id).copied(),
        }
    }
}

struct SortedOverworld {
    base: CompactBase,
    edits: HashMap<u64, Option<OverworldTile>>,
    // An empty list masks a coordinate whose base occupants were all removed.
    dirty_coords: HashMap<TileCoordinates, Vec<(u64, u64)>>,
}

impl SortedOverworld {
    fn new(rows: Vec<TileRow>) -> Self {
        Self::from_tiles(rows.into_iter().map(|row| (row.id, row.tile)))
    }

    fn from_tiles(tiles: impl Iterator<Item = (u64, OverworldTile)>) -> Self {
        // The builder sorts coordinates and constructs its own ID permutation.
        Self {
            base: CompactBase::build(tiles),
            edits: HashMap::new(),
            dirty_coords: HashMap::new(),
        }
    }

    fn get(&self, id: u64) -> Option<OverworldTile> {
        if let Some(&edit) = self.edits.get(&id) {
            return edit;
        }
        self.base.get_by_id(id)
    }

    fn dirty_at(&mut self, coords: TileCoordinates) -> &mut Vec<(u64, u64)> {
        self.dirty_coords.entry(coords).or_insert_with(|| {
            let mut list: Vec<_> = self.base.base_at(coords).collect();
            if let Some(ids) = self.base.wide_by_coord.get(&coords) {
                list.extend(ids.iter().map(|&id| (id, self.base.wide_by_id[&id].claim)));
            }
            list
        })
    }

    fn replace(&mut self, id: u64, previous: Option<OverworldTile>, next: Option<OverworldTile>) {
        if previous == next {
            return;
        }
        if let Some(old) = previous {
            if let Some(tile) = next.filter(|tile| tile.coords == old.coords) {
                // Same-coordinate update: refresh the occupant entry in place.
                let occupants = self.dirty_at(old.coords);
                let occupant = occupants
                    .iter_mut()
                    .find(|(owner, _)| *owner == id)
                    .expect("existing tile must occupy its coordinates");
                occupant.1 = tile.claim;
                if pack(old.coords).is_none() {
                    // Wide tiles live outside the base; keep that view current.
                    self.base.wide_by_id.insert(id, tile);
                }
                self.edits.insert(id, next);
                self.maybe_rebuild();
                return;
            }
            self.remove(id, old);
        }
        if let Some(tile) = next {
            self.add(id, tile);
        }
        self.edits.insert(id, next);
        self.maybe_rebuild();
    }

    fn remove(&mut self, id: u64, old: OverworldTile) {
        if pack(old.coords).is_none() {
            self.base.wide_by_id.remove(&id);
            if let Some(ids) = self.base.wide_by_coord.get_mut(&old.coords) {
                ids.retain(|&tile_id| tile_id != id);
                if ids.is_empty() {
                    self.base.wide_by_coord.remove(&old.coords);
                }
            }
            // A dirty occupant set must stop reporting the removed claim.
            if let Some(list) = self.dirty_coords.get_mut(&old.coords) {
                list.retain(|&(owner, _)| owner != id);
            }
        } else {
            let occupants = self.dirty_at(old.coords);
            occupants.retain(|&(owner, _)| owner != id);
        }
    }

    fn add(&mut self, id: u64, tile: OverworldTile) {
        if pack(tile.coords).is_none() {
            let claim = tile.claim;
            self.base.wide_by_id.insert(id, tile);
            self.base
                .wide_by_coord
                .entry(tile.coords)
                .or_default()
                .push(id);
            // Keep a dirty occupant set at this coordinate reporting the claim.
            if let Some(list) = self.dirty_coords.get_mut(&tile.coords) {
                list.push((id, claim));
            }
        } else {
            self.dirty_at(tile.coords).push((id, tile.claim));
        }
    }

    fn lookup(&self, coords: TileCoordinates) -> ClaimAtLocation {
        if let Some(rows) = self.dirty_coords.get(&coords) {
            return Self::resolve(rows.iter().map(|&(_, claim)| claim));
        }
        let claims = self
            .base
            .base_positions_at(coords)
            .map(|pos| self.base.claim_at(pos));
        match self.base.wide_by_coord.get(&coords) {
            Some(ids) => {
                Self::resolve(claims.chain(ids.iter().map(|&id| self.base.wide_by_id[&id].claim)))
            }
            None => Self::resolve(claims),
        }
    }

    fn resolve(mut claims: impl Iterator<Item = u64>) -> ClaimAtLocation {
        let Some(first) = claims.next() else {
            return ClaimAtLocation::Unclaimed;
        };
        if claims.all(|claim| claim == first) {
            ClaimAtLocation::Claim(first)
        } else {
            ClaimAtLocation::Unknown
        }
    }

    fn map_tiles(&self, bounds: Bounds, output: &mut HashMap<TileCoordinates, Option<u64>>) {
        let mut add = |coords, result| {
            let claim = match result {
                ClaimAtLocation::Claim(id) => Some(id),
                ClaimAtLocation::Unknown => None,
                ClaimAtLocation::Unclaimed => return,
            };
            output
                .entry(coords)
                .and_modify(|old| {
                    if *old != claim {
                        *old = None;
                    }
                })
                .or_insert(claim);
        };
        // The compact base is sorted by x then z. Seek directly into each
        // visible column instead of scanning every claim tile in the world.
        let min_z = bounds.min_z.max(i32::from(i16::MIN));
        let max_z = bounds.max_z.min(i32::from(i16::MAX));
        if min_z <= max_z {
            let min_x = bounds.min_x.max(i32::from(i16::MIN));
            let max_x = bounds.max_x.min(i32::from(i16::MAX));
            for x in min_x..=max_x {
                let low = pack((x, min_z)).unwrap();
                let high = pack((x, max_z)).unwrap();
                let Range {
                    start: mut pos,
                    end,
                } = self.base.coords.visible(low, high);
                while pos < end {
                    let z = self.base.coords.z_at(pos);
                    let coords = (x, (z ^ 0x8000) as i16 as i32);
                    let start = pos;
                    pos += 1;
                    while pos < end && self.base.coords.z_at(pos) == z {
                        pos += 1;
                    }
                    if !self.dirty_coords.contains_key(&coords) {
                        add(
                            coords,
                            Self::resolve((start..pos).map(|i| self.base.claim_at(i))),
                        );
                    }
                }
            }
        }
        // Dirty coordinates override their baseline rows (including removals).
        for &coords in self.dirty_coords.keys() {
            if bounds.contains(coords) {
                add(coords, self.lookup(coords));
            }
        }
        for &coords in self.base.wide_by_coord.keys() {
            if bounds.contains(coords) && !self.dirty_coords.contains_key(&coords) {
                add(coords, self.lookup(coords));
            }
        }
    }

    fn maybe_rebuild(&mut self) {
        if self.edits.len() >= MAX_TILE_EDITS || self.dirty_coords.len() >= MAX_DIRTY_COORDS {
            self.rebuild();
        }
    }

    fn rebuild(&mut self) {
        // A dirty coordinate holds its complete current occupant list. Merge
        // just these replacements into the already sorted base, including
        // empty lists (deletions). Wide maps are updated eagerly on every edit.
        let mut dirty: Vec<_> = std::mem::take(&mut self.dirty_coords)
            .into_iter()
            .filter_map(|(coords, rows)| Some((pack(coords)?, rows)))
            .collect();
        dirty.sort_unstable_by_key(|&(key, _)| key);
        let mut dirty = dirty.into_iter().peekable();
        let mut rows = Vec::with_capacity(self.base.ids.len() + self.edits.len());
        self.edits = HashMap::new();
        self.base.coords.for_each_key(|pos, key| {
            while let Some((changed, occupants)) = dirty.next_if(|&(changed, _)| changed < key) {
                rows.extend(
                    occupants
                        .into_iter()
                        .map(|(id, claim)| (id, claim, changed)),
                );
            }
            if dirty.peek().is_none_or(|&(changed, _)| changed != key) {
                rows.push((self.base.ids.at(pos), self.base.claim_at(pos), key));
            }
        });
        for (key, occupants) in dirty {
            rows.extend(occupants.into_iter().map(|(id, claim)| (id, claim, key)));
        }
        // Moving the last outliers into range must also release their tables.
        self.base.wide_by_id.shrink_to_fit();
        self.base.wide_by_coord.shrink_to_fit();
        self.base = CompactBase::from_sorted(
            rows,
            std::mem::take(&mut self.base.wide_by_id),
            std::mem::take(&mut self.base.wide_by_coord),
        );
    }

    /// Tiles held by the compact base plus the wide fallback.
    fn rows(&self) -> usize {
        self.base.ids.len() + self.base.wide_by_id.len()
    }

    /// Approximate retained bytes, including directories and the wide
    /// fallback maps (overlay capacity excluded).
    fn bytes(&self) -> usize {
        let wide = self.base.wide_by_id.capacity()
            * (std::mem::size_of::<u64>() + std::mem::size_of::<OverworldTile>())
            + self.base.wide_by_coord.capacity()
                * (std::mem::size_of::<TileCoordinates>() + std::mem::size_of::<Vec<u64>>())
            + self
                .base
                .wide_by_coord
                .values()
                .map(|ids| ids.capacity() * std::mem::size_of::<u64>())
                .sum::<usize>();
        std::mem::size_of_val(&*self.base.search_hints)
            + size_of_val(&*self.base.block_max_ids)
            + self.base.coords.bytes()
            + self.base.ids.bytes()
            + self.base.claim_slots.bytes()
            + self.base.perm.len() * std::mem::size_of::<u32>()
            + self.base.claims.len() * std::mem::size_of::<u64>()
            + wide
    }
}

// These keys are single, server-assigned game IDs. Use the SplitMix64 finalizer
// for the temporary join and claim dictionary: both the bucket and fingerprint
// bits need to vary even when the IDs are sequential or share a long prefix.
#[derive(Default)]
struct GameIdHasher(u64);

impl std::hash::Hasher for GameIdHasher {
    fn write(&mut self, bytes: &[u8]) {
        self.0 = u64::from_ne_bytes(bytes.try_into().expect("expected one u64 game ID"));
    }

    fn write_u64(&mut self, id: u64) {
        self.0 = id;
    }

    fn finish(&self) -> u64 {
        let x = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }
}

type GameIdMap<V> = HashMap<u64, V, std::hash::BuildHasherDefault<GameIdHasher>>;

// Keep the join bucket at 24 bytes and a staged location at 16. No packed
// coordinate is reserved as a sentinel. Only the last location per entity
// is observed when the join is published, including out-of-range positions.
#[derive(Clone, Copy)]
enum PendingLocation {
    Missing,
    Interior,
    Packed(u32),
    Wide,
}

impl PendingLocation {
    fn stage(
        wide: &mut GameIdMap<TileCoordinates>,
        id: u64,
        location: Option<TileLocation>,
    ) -> Self {
        match location {
            None => Self::Missing,
            Some(TileLocation::Interior) => Self::Interior,
            Some(TileLocation::Overworld(coords)) => match pack(coords) {
                Some(key) => Self::Packed(key),
                None => {
                    wide.insert(id, coords);
                    Self::Wide
                }
            },
        }
    }
}

#[derive(Default)]
struct PendingTiles {
    claims: GameIdMap<(u64, PendingLocation)>,
    wide: GameIdMap<TileCoordinates>,
    // If locations arrive first, retain them in callback order until we can
    // probe the smaller claim map. Keep subsequent edits separate so even one
    // live event doesn't double the allocation for the whole location stream.
    locations: Vec<(u64, PendingLocation)>,
    edits: Vec<(u64, PendingLocation)>,
}

impl PendingTiles {
    fn join_locations(&mut self) {
        let rows = std::mem::take(&mut self.locations);
        for (id, location) in rows.into_iter().chain(std::mem::take(&mut self.edits)) {
            if let Some(row) = self.claims.get_mut(&id) {
                row.1 = location;
            }
        }
    }
}

// The compact-base index is intentionally the largest variant of the
// snapshot-join state; boxing it would add indirection to the hot lookup path.
#[allow(clippy::large_enum_variant)]
enum Overworld {
    Loading(PendingTiles),
    Ready(SortedOverworld),
    Unavailable,
}

impl Default for Overworld {
    fn default() -> Self {
        Self::Loading(PendingTiles::default())
    }
}

impl Overworld {
    fn lookup(&self, coords: TileCoordinates) -> ClaimAtLocation {
        match self {
            Self::Loading(_) | Self::Unavailable => ClaimAtLocation::Unknown,
            Self::Ready(index) => index.lookup(coords),
        }
    }
}

#[derive(Default)]
struct LiveRegion {
    overworld: Overworld,
    map_buildings: HashMap<(BuildingKind, u64), Building>,
    // Interior lookups use descriptions/networks, not tile coordinates. Keep
    // the tile's claim here so a subsequent move can still be indexed.
    interior_tiles: HashMap<u64, u64>,
    missing_locations: HashMap<u64, u64>,
    unmatched_locations: HashMap<u64, (TileLocation, u64)>,
    next_location: u64,
    unmatched: VecDeque<u64>,
    descriptions: HashMap<u32, u64>,
    networks: HashMap<u64, u64>,
    initial_applied: bool,
    claims_initial_received: bool,
    locations_initial_received: bool,
    descriptions_initial_received: bool,
    networks_initial_received: bool,
}

impl LiveRegion {
    fn store_location(
        &mut self,
        id: u64,
        claim: u64,
        previous: Option<OverworldTile>,
        location: Option<TileLocation>,
    ) {
        let next = match location {
            Some(TileLocation::Overworld(coords)) => Some(OverworldTile { claim, coords }),
            Some(TileLocation::Interior) => {
                self.interior_tiles.insert(id, claim);
                None
            }
            None => {
                self.missing_locations.insert(id, claim);
                None
            }
        };
        let Overworld::Ready(index) = &mut self.overworld else {
            unreachable!("loading tiles keep their location in the pending join")
        };
        index.replace(id, previous, next);
    }

    fn set_claim(&mut self, id: u64, claim: Option<u64>) {
        let index = match &mut self.overworld {
            Overworld::Unavailable => return,
            Overworld::Loading(pending) => {
                match claim {
                    Some(claim) => {
                        pending
                            .claims
                            .entry(id)
                            .and_modify(|entry| entry.0 = claim)
                            .or_insert_with(|| {
                                let location = self.unmatched_locations.remove(&id).map(|v| v.0);
                                (
                                    claim,
                                    PendingLocation::stage(&mut pending.wide, id, location),
                                )
                            });
                    }
                    None => {
                        pending.claims.remove(&id);
                        if !self.claims_initial_received {
                            pending.edits.push((id, PendingLocation::Missing));
                        }
                        self.unmatched_locations.remove(&id);
                    }
                }
                return;
            }
            Overworld::Ready(index) => index,
        };
        let previous = index.get(id);
        let Some(claim) = claim else {
            index.replace(id, previous, None);
            self.interior_tiles.remove(&id);
            self.missing_locations.remove(&id);
            self.unmatched_locations.remove(&id);
            return;
        };
        if let Some(tile) = previous {
            index.replace(id, previous, Some(OverworldTile { claim, ..tile }));
        } else if let Some(tile_claim) = self.interior_tiles.get_mut(&id) {
            *tile_claim = claim;
        } else if let Some((location, _)) = self.unmatched_locations.remove(&id) {
            self.store_location(id, claim, None, Some(location));
        } else {
            self.missing_locations.insert(id, claim);
        }
    }

    fn set_location(&mut self, id: u64, location: Option<TileLocation>) {
        let (previous, claim) = match &mut self.overworld {
            Overworld::Unavailable => return,
            Overworld::Loading(pending) => {
                if !self.claims_initial_received {
                    let value = PendingLocation::stage(&mut pending.wide, id, location);
                    pending.edits.push((id, value));
                    return;
                }
                if let Some(entry) = pending.claims.get_mut(&id) {
                    entry.1 = PendingLocation::stage(&mut pending.wide, id, location);
                    return;
                }
                (None, None)
            }
            Overworld::Ready(index) => {
                let previous = index.get(id);
                let claim = previous
                    .map(|tile| tile.claim)
                    .or_else(|| self.interior_tiles.remove(&id))
                    .or_else(|| self.missing_locations.remove(&id));
                (previous, claim)
            }
        };
        match (claim, location) {
            (Some(claim), location) => self.store_location(id, claim, previous, location),
            (None, Some(location)) => self.remember_location(id, location),
            (None, None) => {
                self.unmatched_locations.remove(&id);
            }
        }
    }

    fn remember_location(&mut self, id: u64, location: TileLocation) {
        // A stale queue entry must not evict a newer location for the same ID.
        if self.unmatched.len() == MAX_UNMATCHED_LOCATIONS {
            let old = self.unmatched.pop_front().unwrap();
            let expired = self
                .next_location
                .wrapping_sub(MAX_UNMATCHED_LOCATIONS as u64);
            if let std::collections::hash_map::Entry::Occupied(entry) =
                self.unmatched_locations.entry(old)
                && entry.get().1 == expired
            {
                entry.remove();
            }
        }
        self.unmatched.push_back(id);
        self.unmatched_locations
            .insert(id, (location, self.next_location));
        self.next_location = self.next_location.wrapping_add(1);
    }

    fn finish_overworld_initial(&mut self) {
        if self.claims_initial_received
            && self.locations_initial_received
            && let Overworld::Loading(pending) = &mut self.overworld
        {
            // Drain the pending join straight into the compact builder instead
            // of materializing another region-sized Vec<TileRow>.
            let tiles = std::mem::take(&mut pending.claims).into_iter().filter_map(
                |(id, (claim, location))| match location {
                    PendingLocation::Packed(key) => Some((
                        id,
                        OverworldTile {
                            claim,
                            coords: unpack(key),
                        },
                    )),
                    PendingLocation::Wide => Some((
                        id,
                        OverworldTile {
                            claim,
                            coords: pending.wide[&id],
                        },
                    )),
                    PendingLocation::Interior => {
                        self.interior_tiles.insert(id, claim);
                        None
                    }
                    PendingLocation::Missing => {
                        self.missing_locations.insert(id, claim);
                        None
                    }
                },
            );
            self.overworld = Overworld::Ready(SortedOverworld::from_tiles(tiles));
        }
    }
}

#[derive(Default)]
pub(crate) struct ClaimLocationSubscriptions {
    regions: RwLock<HashMap<Region, RwLock<LiveRegion>>>,
}

impl ClaimLocationSubscriptions {
    pub(crate) fn reset(&self, region: Region) {
        self.regions.write().insert(region, RwLock::default());
    }

    pub(crate) fn invalidate(&self, region: Region) {
        self.regions.write().remove(&region);
    }

    fn update(&self, region: Region, update: impl FnOnce(&mut LiveRegion)) {
        // Hold the registry read lock so a reset cannot replace this region
        // mid-update. Only this region's index is write-locked during a rebuild.
        if let Some(state) = self.regions.read().get(&region) {
            update(&mut state.write());
        }
    }

    /// Called after the SDK poll dispatches all core table callbacks. If
    /// either table was omitted, live edits cannot reconstruct the missing
    /// snapshot. Release the join and wait for a reset on reconnect. An
    /// explicitly empty pair of callbacks already produced a ready index.
    pub(crate) fn finish_initial(&self, region: Region) {
        self.update(region, |state| {
            if matches!(state.overworld, Overworld::Loading(_)) {
                state.overworld = Overworld::Unavailable;
                state.unmatched = VecDeque::new();
                state.unmatched_locations = HashMap::new();
            }
            state.initial_applied = true;
        });
    }

    pub(crate) fn set_map_buildings(
        &self,
        region: Region,
        kind: BuildingKind,
        items: impl IntoIterator<Item = (u64, Option<Building>)>,
    ) {
        self.update(region, |state| {
            for (id, building) in items {
                if let Some(building) = building {
                    state.map_buildings.insert((kind, id), building);
                } else {
                    state.map_buildings.remove(&(kind, id));
                }
            }
        });
    }

    pub(super) fn map_buildings(&self, bounds: Bounds, regions: &RegionFilter) -> Vec<Building> {
        let mut out = Vec::new();
        for (id, region) in self.regions.read().iter() {
            if !regions.includes(*id) {
                continue;
            }
            let region = region.read();
            if region.initial_applied {
                out.extend(
                    region
                        .map_buildings
                        .values()
                        .filter(|b| bounds.contains((b.x, b.z)))
                        .copied(),
                );
            }
        }
        out
    }

    /// Read one ready region, including edits that have not yet been compacted.
    pub(crate) fn planner_tiles(
        &self,
        region: Region,
        claim: u64,
    ) -> Option<std::collections::HashSet<TileCoordinates>> {
        let regions = self.regions.read();
        let region = regions.get(&region)?.read();
        let Overworld::Ready(index) = &region.overworld else {
            return None;
        };
        if !region.initial_applied
            || region
                .missing_locations
                .values()
                .any(|&owner| owner == claim)
        {
            return None;
        }
        let base = &index.base;
        let mut tiles = std::collections::HashSet::new();
        if let Some(slot) = base.claims.iter().position(|&id| id == claim) {
            for i in 0..base.ids.len() {
                if base.claim_slots.at(i) == slot && !index.edits.contains_key(&base.ids.at(i)) {
                    tiles.insert(base.coords.at(i));
                }
            }
        }
        tiles.extend(
            base.wide_by_id
                .values()
                .chain(index.edits.values().flatten())
                .filter(|t| t.claim == claim)
                .map(|t| t.coords),
        );
        Some(tiles)
    }

    pub(super) fn map_tiles(
        &self,
        bounds: Bounds,
        regions: &RegionFilter,
    ) -> HashMap<TileCoordinates, Option<u64>> {
        let mut out = HashMap::new();
        for (id, region) in self.regions.read().iter() {
            if !regions.includes(*id) {
                continue;
            }
            let region = region.read();
            if region.initial_applied
                && let Overworld::Ready(index) = &region.overworld
            {
                index.map_tiles(bounds, &mut out);
            }
        }
        out
    }

    pub(crate) fn claims_initial<'a>(
        &self,
        region: Region,
        rows: impl IntoIterator<Item = &'a game_module::module_bindings::ClaimTileState>,
    ) {
        self.update(region, |state| {
            let rows = rows.into_iter();
            if let Overworld::Loading(pending) = &mut state.overworld
                && !state.claims_initial_received
            {
                // All earlier location events are still buffered. Build only
                // the claim side of the join, with the last claim per ID.
                pending.claims.reserve(rows.size_hint().0);
                for row in rows {
                    pending
                        .claims
                        .insert(row.entity_id, (row.claim_id, PendingLocation::Missing));
                }
                pending.join_locations();
                state.claims_initial_received = true;
            } else {
                for row in rows {
                    state.set_claim(row.entity_id, Some(row.claim_id));
                }
            }
            state.finish_overworld_initial();
        });
    }

    pub(crate) fn claim(&self, region: Region, id: u64, claim: Option<u64>) {
        self.update(region, |state| state.set_claim(id, claim));
    }

    pub(crate) fn locations_initial<'a>(
        &self,
        region: Region,
        rows: impl IntoIterator<Item = &'a game_module::module_bindings::LocationState>,
    ) {
        self.update(region, |state| {
            let rows = rows.into_iter().map(|row| {
                (
                    row.entity_id,
                    TileLocation::from((row.dimension, row.x, row.z)),
                )
            });
            match &mut state.overworld {
                Overworld::Unavailable => return,
                Overworld::Loading(pending) if !state.claims_initial_received => {
                    pending.locations.append(&mut pending.edits);
                    pending.locations.extend(rows.map(|(id, location)| {
                        (
                            id,
                            PendingLocation::stage(&mut pending.wide, id, Some(location)),
                        )
                    }));
                }
                Overworld::Loading(pending) => {
                    // Only the most recent unmatched rows can still join a late
                    // claim. Don't insert and evict every building/road in turn.
                    let mut recent = VecDeque::new();
                    for (id, location) in rows {
                        if let Some(entry) = pending.claims.get_mut(&id) {
                            entry.1 = PendingLocation::stage(&mut pending.wide, id, Some(location));
                        } else {
                            if recent.len() == MAX_UNMATCHED_LOCATIONS {
                                recent.pop_front();
                            }
                            recent.push_back((id, location));
                        }
                    }
                    state.unmatched_locations.reserve(recent.len());
                    state.unmatched.reserve(recent.len());
                    for (id, location) in recent {
                        state.remember_location(id, location);
                    }
                }
                Overworld::Ready(_) => {
                    for (id, location) in rows {
                        state.set_location(id, Some(location));
                    }
                }
            }
            state.locations_initial_received = true;
            state.finish_overworld_initial();
        });
    }

    pub(crate) fn location(&self, region: Region, id: u64, location: Option<(u32, i32, i32)>) {
        self.update(region, |state| {
            state.set_location(id, location.map(Into::into));
        });
    }

    pub(crate) fn descriptions_initial<'a>(
        &self,
        region: Region,
        rows: impl IntoIterator<Item = &'a game_module::module_bindings::DimensionDescriptionState>,
    ) {
        self.update(region, |state| {
            for row in rows {
                state
                    .descriptions
                    .insert(row.dimension_id, row.dimension_network_entity_id);
            }
            state.descriptions_initial_received = true;
        });
    }

    pub(crate) fn description(&self, region: Region, dimension: u32, network: Option<u64>) {
        self.update(region, |state| {
            if let Some(network) = network {
                state.descriptions.insert(dimension, network);
            } else {
                state.descriptions.remove(&dimension);
            }
        });
    }

    pub(crate) fn networks_initial<'a>(
        &self,
        region: Region,
        rows: impl IntoIterator<Item = &'a game_module::module_bindings::DimensionNetworkState>,
    ) {
        self.update(region, |state| {
            for row in rows {
                state.networks.insert(row.entity_id, row.claim_entity_id);
            }
            state.networks_initial_received = true;
        });
    }

    pub(crate) fn network(&self, region: Region, id: u64, claim: Option<u64>) {
        self.update(region, |state| {
            if let Some(claim) = claim {
                state.networks.insert(id, claim);
            } else {
                state.networks.remove(&id);
            }
        });
    }

    pub(crate) fn lookup(&self, region: Region, dimension: u32, x: i32, z: i32) -> ClaimAtLocation {
        let regions = self.regions.read();
        let Some(state) = regions.get(&region) else {
            return ClaimAtLocation::Unknown;
        };
        let state = state.read();
        if !state.initial_applied {
            return ClaimAtLocation::Unknown;
        }
        if dimension != 1 {
            if !state.descriptions_initial_received || !state.networks_initial_received {
                return ClaimAtLocation::Unknown;
            }
            return match state
                .descriptions
                .get(&dimension)
                .and_then(|id| state.networks.get(id))
            {
                Some(0) => ClaimAtLocation::Unclaimed,
                Some(claim) => ClaimAtLocation::Claim(*claim),
                None => ClaimAtLocation::Unknown,
            };
        }
        if !state.claims_initial_received
            || !state.locations_initial_received
            || !state.missing_locations.is_empty()
        {
            return ClaimAtLocation::Unknown;
        }
        state.overworld.lookup(mobile_tile(x, z))
    }
}

/// Convert the stored mobile offset coordinates into the small offset tile
/// used by LocationState. This follows BitCraft's FloatHexTile -> world ->
/// HexCoordinates rounding -> OffsetCoordinatesSmall conversion.
pub(crate) fn mobile_tile(location_x: i32, location_z: i32) -> (i32, i32) {
    const OUTER: f32 = 10.0 / 3.0;
    const INNER: f32 = OUTER * 0.866_025_4_f32;
    let axial_x = (location_x - location_z / 2) as f32 / 1000.0;
    let axial_z = location_z as f32 / 1000.0;
    let world_x = 2.0 * axial_x * INNER + axial_z * INNER;
    let world_z = 1.5 * axial_z * OUTER;
    let mut x = world_x / (INNER * 2.0);
    let mut y = -x;
    let offset = world_z / (OUTER * 3.0);
    x -= offset;
    y -= offset;
    let mut ix = x.round() as i32;
    let iy = y.round() as i32;
    let mut iz = (-x - y).round() as i32;
    if ix + iy + iz != 0 {
        let dx = (x - ix as f32).abs();
        let dy = (y - iy as f32).abs();
        let dz = (-x - y - iz as f32).abs();
        if dx > dy && dx > dz {
            ix = -iy - iz;
        } else if dz > dy {
            iz = -ix - iy;
        }
    }
    (ix + iz / 2, iz)
}

/// A complete region snapshot is joined by tile entity ID, then indexed by
/// exact tile coordinates. Duplicate coordinates are ambiguous, not unclaimed.
#[derive(Default)]
pub(crate) struct ClaimLocationSnapshot {
    tiles: HashMap<(Region, u32, i32, i32), Option<u64>>,
    dimensions: HashMap<(Region, u32), u64>,
    region_ready: HashMap<Region, bool>,
}

impl ClaimLocationSnapshot {
    pub(crate) fn replace_region(
        &mut self,
        region: Region,
        claims: impl IntoIterator<Item = (u64, u64)>,
        locations: impl IntoIterator<Item = (u64, u32, i32, i32)>,
        dimensions: impl IntoIterator<Item = (u32, u64)>,
    ) -> bool {
        let locations: HashMap<_, _> = locations
            .into_iter()
            .map(|(id, dimension, x, z)| (id, (dimension, x, z)))
            .collect();
        let mut tiles = HashMap::new();
        let mut complete = true;
        for (id, claim_id) in claims {
            let Some(&(dimension, x, z)) = locations.get(&id) else {
                complete = false;
                continue;
            };
            tiles
                .entry((region, dimension, x, z))
                .and_modify(|claim: &mut Option<u64>| {
                    if *claim != Some(claim_id) {
                        *claim = None;
                    }
                })
                .or_insert(Some(claim_id));
        }
        self.tiles
            .retain(|(key_region, ..), _| *key_region != region);
        self.tiles.extend(tiles);
        self.dimensions
            .retain(|(key_region, _), _| *key_region != region);
        self.dimensions.extend(
            dimensions
                .into_iter()
                .map(|(dimension, claim)| ((region, dimension), claim)),
        );
        self.region_ready.insert(region, complete);
        complete
    }

    pub(crate) fn invalidate_region(&mut self, region: Region) {
        self.region_ready.insert(region, false);
    }

    pub(crate) fn lookup(
        &self,
        region: Region,
        dimension: u32,
        location_x: i32,
        location_z: i32,
    ) -> ClaimAtLocation {
        if !self.region_ready.get(&region).copied().unwrap_or(false) {
            return ClaimAtLocation::Unknown;
        }
        if dimension != 1 {
            return match self.dimensions.get(&(region, dimension)) {
                Some(0) => ClaimAtLocation::Unclaimed,
                Some(claim) => ClaimAtLocation::Claim(*claim),
                None => ClaimAtLocation::Unknown,
            };
        }
        let (x, z) = mobile_tile(location_x, location_z);
        match self.tiles.get(&(region, dimension, x, z)) {
            Some(Some(claim)) => ClaimAtLocation::Claim(*claim),
            Some(None) => ClaimAtLocation::Unknown,
            None => ClaimAtLocation::Unclaimed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entity_span_selects_width_again_after_edits_and_rebuilds() {
        // Cross a high-byte boundary with exactly u32::MAX between endpoints.
        let high = 0xff00_0000_0000_0000;
        let low = high - u64::from(u32::MAX);
        let tile = |claim, x| OverworldTile {
            claim,
            coords: (x, 0),
        };
        let mut index = SortedOverworld::from_tiles(
            [
                (high, tile(u64::MAX, 1)),
                (low, tile(0, 2)),
                (low - 1, tile(7, i32::MIN)),
            ]
            .into_iter(),
        );
        assert!(matches!(index.base.ids, EntityIds::Relative { .. }));
        assert_eq!(index.get(high).unwrap().claim, u64::MAX);
        assert_eq!(index.get(low).unwrap().claim, 0);
        // Neither the underflow nor overflow may alias an endpoint.
        assert_eq!(index.get(low - 1).unwrap().claim, 7);
        assert!(index.get(high + 1).is_none());
        assert_eq!(
            index
                .base
                .perm
                .iter()
                .map(|&i| index.base.ids.at(i as usize))
                .collect::<Vec<_>>(),
            [low, high]
        );

        // Moving the wide tile into the packed base increases the span by one.
        index.replace(low - 1, index.get(low - 1), Some(tile(7, 1)));
        assert_eq!(index.lookup((1, 0)), ClaimAtLocation::Unknown);
        index.rebuild();
        assert!(matches!(index.base.ids, EntityIds::Full(_)));
        assert_eq!(index.bytes(), 3 * (18 + 8));
        assert_eq!(index.lookup((1, 0)), ClaimAtLocation::Unknown);
        index.replace(low - 1, index.get(low - 1), None);
        index.rebuild();
        assert!(matches!(index.base.ids, EntityIds::Relative { .. }));
        assert_eq!(index.bytes(), 2 * (14 + 8));
        assert_eq!(index.lookup((1, 0)), ClaimAtLocation::Claim(u64::MAX));
        assert!(index.get(low - 1).is_none());
    }

    #[test]
    fn claim_slots_use_the_last_u16_slot_then_widen_independently() {
        let count = u64::from(u16::MAX) + 1;
        let tile = |i: u64| OverworldTile {
            claim: u64::MAX - i,
            coords: ((i / 256) as i32, (i % 256) as i32),
        };
        let mut index = SortedOverworld::from_tiles((0..count).rev().map(|i| (i, tile(i))));
        assert!(matches!(index.base.claim_slots, ClaimSlots::Narrow(_)));
        assert_eq!(index.get(count - 1).unwrap().claim, tile(count - 1).claim);
        let before = index.bytes();
        index.replace(count, None, Some(tile(count)));
        index.rebuild();
        assert!(matches!(index.base.claim_slots, ClaimSlots::Wide(_)));
        assert!(matches!(index.base.ids, EntityIds::Relative { .. }));
        // All claim slots widen. The new column and block need one more
        // offset and one more reverse column entry.
        assert_eq!(index.bytes() - before, 2 * count as usize + 14 + 8 + 4 + 2);
        for i in [0, count - 1, count] {
            assert_eq!(
                index.lookup(tile(i).coords),
                ClaimAtLocation::Claim(tile(i).claim)
            );
        }
        index.replace(
            count,
            index.get(count),
            Some(OverworldTile {
                claim: u64::MAX,
                ..tile(count)
            }),
        );
        index.rebuild();
        assert!(matches!(index.base.claim_slots, ClaimSlots::Narrow(_)));
        assert_eq!(index.get(count).unwrap().claim, u64::MAX);
        assert_eq!(index.bytes(), before + 12 + 4 + 2);
    }

    #[test]
    fn extreme_entity_ids_preserve_planner_and_map_edits_in_both_orders() {
        use game_module::module_bindings::{ClaimTileState, LocationState};
        let bounds = Bounds {
            min_x: 0,
            min_z: 0,
            max_x: 3,
            max_z: 0,
        };
        for first in [0, u64::MAX - u64::from(u32::MAX)] {
            let ids = [first, u64::MAX];
            let claims = ids.map(|entity_id| ClaimTileState {
                entity_id,
                claim_id: u64::MAX,
            });
            let locations = ids.map(|entity_id| LocationState {
                entity_id,
                chunk_index: 0,
                dimension: 1,
                x: 1,
                z: 0,
            });
            for claims_first in [true, false] {
                let index = ClaimLocationSubscriptions::default();
                index.reset(1);
                if claims_first {
                    index.claims_initial(1, &claims);
                    index.locations_initial(1, &locations);
                } else {
                    index.locations_initial(1, &locations);
                    index.claims_initial(1, &claims);
                }
                index.finish_initial(1);
                index.claim(1, first, Some(7));
                assert_eq!(index.lookup(1, 1, 1000, 0), ClaimAtLocation::Unknown);
                index.location(1, u64::MAX, Some((1, 2, 0)));
                let check = || {
                    assert_eq!(index.planner_tiles(1, u64::MAX).unwrap(), [(2, 0)].into());
                    assert_eq!(index.planner_tiles(1, 7).unwrap(), [(1, 0)].into());
                    assert_eq!(
                        index.map_tiles(bounds, &RegionFilter::default()),
                        HashMap::from([((1, 0), Some(7)), ((2, 0), Some(u64::MAX))])
                    );
                };
                check();
                index.update(1, |state| {
                    let Overworld::Ready(index) = &mut state.overworld else {
                        panic!()
                    };
                    index.rebuild();
                });
                check();
            }
        }
    }

    #[test]
    fn live_index_waits_for_initial_rows_and_tracks_out_of_order_updates() {
        use game_module::module_bindings::{ClaimTileState, LocationState};
        let index = ClaimLocationSubscriptions::default();
        index.reset(1);
        assert_eq!(index.lookup(1, 1, 1000, 2000), ClaimAtLocation::Unknown);
        let locations = [LocationState {
            entity_id: 42,
            chunk_index: 1,
            x: 1,
            z: 2,
            dimension: 1,
        }];
        index.locations_initial(1, &locations);
        assert_eq!(index.lookup(1, 1, 1000, 2000), ClaimAtLocation::Unknown);
        index.claims_initial(
            1,
            &[ClaimTileState {
                entity_id: 42,
                claim_id: 99,
            }],
        );
        assert_eq!(index.lookup(1, 1, 1000, 2000), ClaimAtLocation::Unknown);
        index.finish_initial(1);
        assert_eq!(index.lookup(1, 1, 1000, 2000), ClaimAtLocation::Claim(99));
        index.claim(1, 43, Some(100));
        assert_eq!(index.lookup(1, 1, 1000, 2000), ClaimAtLocation::Unknown);
        index.location(1, 43, Some((1, 2, 2)));
        assert_eq!(index.lookup(1, 1, 1000, 2000), ClaimAtLocation::Claim(99));
        index.claim(1, 42, None);
        assert_eq!(index.lookup(1, 1, 1000, 2000), ClaimAtLocation::Unclaimed);
        index.invalidate(1);
        assert_eq!(index.lookup(1, 1, 1000, 2000), ClaimAtLocation::Unknown);
    }

    #[test]
    fn incomplete_snapshot_discards_the_join_and_waits_for_reconnect() {
        use game_module::module_bindings::{ClaimTileState, LocationState};
        let claims = [ClaimTileState {
            entity_id: 1,
            claim_id: 99,
        }];
        let locations = [LocationState {
            entity_id: 1,
            chunk_index: 0,
            dimension: 1,
            x: 1,
            z: 2,
        }];
        for claims_only in [true, false] {
            let index = ClaimLocationSubscriptions::default();
            index.reset(1);
            if claims_only {
                index.claims_initial(1, &claims);
                index.location(1, 2, Some((1, 5, 6)));
            } else {
                index.locations_initial(1, &locations);
            }
            index.finish_initial(1);
            for id in 1..=5000 {
                index.claim(1, id, Some(99));
                index.location(1, id, Some((1, 1, 2)));
            }
            index.update(1, |state| {
                assert!(matches!(state.overworld, Overworld::Unavailable));
                assert_eq!(state.unmatched.capacity(), 0);
                assert_eq!(state.unmatched_locations.capacity(), 0);
            });
            assert_eq!(index.lookup(1, 1, 1000, 2000), ClaimAtLocation::Unknown);
            assert_eq!(index.planner_tiles(1, 99), None);
            index.reset(1);
            index.claims_initial(1, &claims);
            index.locations_initial(1, &locations);
            index.finish_initial(1);
            assert_eq!(index.lookup(1, 1, 1000, 2000), ClaimAtLocation::Claim(99));
        }
    }

    #[test]
    fn pending_locations_preserve_extreme_coordinates_and_last_update() {
        use game_module::module_bindings::{ClaimTileState, LocationState};

        assert_eq!(std::mem::size_of::<(u64, PendingLocation)>(), 16);
        assert_eq!(std::mem::size_of::<(u64, u64, PendingLocation)>(), 24);
        for claims_first in [true, false] {
            let index = ClaimLocationSubscriptions::default();
            index.reset(1);
            let claims = [1, 2, 3].map(|entity_id| ClaimTileState {
                entity_id,
                claim_id: 7,
            });
            let locations = [
                (1, i32::MIN),
                (2, i32::MAX),
                (3, 0),
                (1, i32::MAX),
                (2, i16::MIN.into()),
                (3, i16::MAX.into()),
            ]
            .map(|(entity_id, x)| LocationState {
                entity_id,
                chunk_index: 0,
                dimension: 1,
                x,
                z: x,
            });
            if claims_first {
                index.claims_initial(1, &claims);
                index.locations_initial(1, &locations);
            } else {
                index.locations_initial(1, &locations);
                index.claims_initial(1, &claims);
            }
            index.update(1, |region| {
                let Overworld::Ready(tiles) = &region.overworld else {
                    panic!("join incomplete")
                };
                for (id, x) in [(1, i32::MAX), (2, i16::MIN.into()), (3, i16::MAX.into())] {
                    assert_eq!(tiles.get(id).unwrap().coords, (x, x));
                }
            });
        }
    }

    #[test]
    fn releases_unrelated_initial_locations_after_the_join() {
        use game_module::module_bindings::{ClaimTileState, LocationState};

        let index = ClaimLocationSubscriptions::default();
        index.reset(1);
        let locations: Vec<_> = (0..128)
            .map(|id| LocationState {
                entity_id: id,
                chunk_index: 1,
                x: id as i32,
                z: 0,
                dimension: 1,
            })
            .collect();
        // Building and portal locations may arrive alongside claim tiles.
        index.locations_initial(1, &locations);
        index.claims_initial(
            1,
            &[ClaimTileState {
                entity_id: 1,
                claim_id: 99,
            }],
        );
        index.finish_initial(1);
        assert_eq!(index.lookup(1, 1, 1000, 0), ClaimAtLocation::Claim(99));
        assert_eq!(index.lookup(1, 1, 2000, 0), ClaimAtLocation::Unclaimed);
        let regions = index.regions.read();
        let region = regions[&1].read();
        let Overworld::Ready(overworld) = &region.overworld else {
            panic!("the initial join should build the sorted index");
        };
        assert_eq!(overworld.rows(), 1);
        assert_eq!(overworld.base.coords.at(0), (1, 0));
        assert_eq!(region.unmatched_locations.capacity(), 0);
        assert_eq!(region.missing_locations.capacity(), 0);
    }

    #[test]
    fn large_location_stream_preserves_matches_and_last_rows_in_both_orders() {
        use game_module::module_bindings::{ClaimTileState, LocationState};

        let location = |entity_id, x| LocationState {
            entity_id,
            chunk_index: 0,
            dimension: 1,
            x,
            z: 0,
        };
        let claims = [(1, 7), (2, 8), (2, 9)].map(|(entity_id, claim_id)| ClaimTileState {
            entity_id,
            claim_id,
        });
        let mut locations = vec![location(1, 4), location(2, 5)];
        let last_unrelated = 10 + (2 * MAX_UNMATCHED_LOCATIONS) as u64;
        locations.extend((10..=last_unrelated).map(|id| location(id, 6)));
        locations.push(location(2, 4));

        for claims_first in [true, false] {
            let index = ClaimLocationSubscriptions::default();
            index.reset(1);
            if claims_first {
                index.claims_initial(1, &claims);
                index.locations_initial(1, &locations);
            } else {
                index.locations_initial(1, &locations);
                index.claims_initial(1, &claims);
            }
            index.finish_initial(1);
            assert_eq!(index.lookup(1, 1, 4000, 0), ClaimAtLocation::Unknown);
            assert_eq!(index.lookup(1, 1, 5000, 0), ClaimAtLocation::Unclaimed);
            index.claim(1, 1, None);
            assert_eq!(index.lookup(1, 1, 4000, 0), ClaimAtLocation::Claim(9));
            index.update(1, |state| {
                assert!(state.unmatched_locations.len() <= MAX_UNMATCHED_LOCATIONS);
                assert!(!state.unmatched_locations.contains_key(&10));
            });
            if claims_first {
                // A late claim can still join the recent tail of the location batch.
                index.claim(1, last_unrelated, Some(11));
                assert_eq!(index.lookup(1, 1, 6000, 0), ClaimAtLocation::Claim(11));
            }
        }
    }

    #[test]
    fn staged_locations_respect_deletes_reinserts_and_reconnects() {
        use game_module::module_bindings::{ClaimTileState, LocationState};

        let index = ClaimLocationSubscriptions::default();
        let claims = [1, 2].map(|entity_id| ClaimTileState {
            entity_id,
            claim_id: 7,
        });
        let locations = [1, 2].map(|entity_id| LocationState {
            entity_id,
            chunk_index: 0,
            dimension: 1,
            x: 1,
            z: 0,
        });
        index.reset(1);
        index.locations_initial(1, &locations);
        index.location(1, 1, None);
        index.claim(1, 2, None);
        index.claims_initial(1, &claims);
        index.finish_initial(1);
        assert_eq!(index.lookup(1, 1, 1000, 0), ClaimAtLocation::Unknown);
        index.location(1, 1, Some((1, 2, 0)));
        assert_eq!(index.lookup(1, 1, 2000, 0), ClaimAtLocation::Unknown);
        index.location(1, 2, Some((2, 3, 0)));
        assert_eq!(index.lookup(1, 1, 1000, 0), ClaimAtLocation::Unclaimed);
        assert_eq!(index.lookup(1, 1, 2000, 0), ClaimAtLocation::Claim(7));

        index.reset(1);
        index.locations_initial(1, &locations);
        index.location(1, 2, Some((1, 4, 0)));
        index.invalidate(1);
        index.reset(1);
        index.claims_initial(1, &claims);
        index.locations_initial(1, []);
        index.finish_initial(1);
        assert_eq!(index.lookup(1, 1, 1000, 0), ClaimAtLocation::Unknown);
        index.claim(1, 1, None);
        index.claim(1, 2, None);
        assert_eq!(index.lookup(1, 1, 4000, 0), ClaimAtLocation::Unclaimed);
    }

    #[test]
    fn stale_eviction_does_not_remove_a_newer_unmatched_location() {
        let index = ClaimLocationSubscriptions::default();
        index.reset(1);
        index.claims_initial(1, []);
        index.locations_initial(1, []);
        index.finish_initial(1);
        index.location(1, 1, Some((1, 1, 0)));
        index.location(1, 1, Some((1, 2, 0)));
        for id in 2..=MAX_UNMATCHED_LOCATIONS as u64 {
            index.location(1, id, Some((1, 3, 0)));
        }
        index.claim(1, 1, Some(7));
        assert_eq!(index.lookup(1, 1, 2000, 0), ClaimAtLocation::Claim(7));
    }

    #[test]
    fn updates_between_initial_callbacks_survive_publication() {
        use game_module::module_bindings::{ClaimTileState, LocationState};

        for claims_first in [true, false] {
            let index = ClaimLocationSubscriptions::default();
            index.reset(1);
            let claims = [ClaimTileState {
                entity_id: 2,
                claim_id: 8,
            }];
            let locations = [LocationState {
                entity_id: 2,
                chunk_index: 0,
                x: -2,
                z: 2,
                dimension: 1,
            }];
            if claims_first {
                index.claims_initial(1, &claims);
                index.claim(1, 2, Some(9));
                index.location(1, 3, Some((1, 1, -2)));
                index.claim(1, 3, Some(17));
                index.locations_initial(1, &locations);
            } else {
                index.locations_initial(1, &locations);
                index.location(1, 2, Some((1, -3, 2)));
                index.claim(1, 3, Some(17));
                index.location(1, 3, Some((1, 1, -2)));
                index.claims_initial(1, &claims);
            }
            index.finish_initial(1);
            assert_eq!(index.lookup(1, 1, 1000, -2000), ClaimAtLocation::Claim(17));
            let (x, claim) = if claims_first { (-2, 9) } else { (-3, 8) };
            assert_eq!(
                index.lookup(1, 1, x * 1000, 2000),
                ClaimAtLocation::Claim(claim)
            );
        }
    }

    #[test]
    fn tiles_can_move_between_the_overworld_and_interiors() {
        let index = ClaimLocationSubscriptions::default();
        index.reset(1);
        assert_eq!(index.planner_tiles(1, 99), None);
        index.claims_initial(1, []);
        index.locations_initial(1, []);
        index.finish_initial(1);
        index.claim(1, 42, Some(99));
        assert_eq!(index.planner_tiles(1, 99), None);
        assert_eq!(index.lookup(1, 1, 1000, 2000), ClaimAtLocation::Unknown);
        index.location(1, 42, Some((7, 1, 2)));
        assert_eq!(index.lookup(1, 1, 1000, 2000), ClaimAtLocation::Unclaimed);
        index.claim(1, 42, Some(101));
        index.location(1, 42, Some((1, 1, 2)));
        assert_eq!(index.planner_tiles(1, 101), Some([(1, 2)].into()));
        assert!(index.planner_tiles(1, 99).unwrap().is_empty());
        assert_eq!(index.planner_tiles(2, 101), None);
        assert_eq!(index.lookup(1, 1, 1000, 2000), ClaimAtLocation::Claim(101));
        index.location(1, 42, Some((7, 1, 2)));
        assert_eq!(index.lookup(1, 1, 1000, 2000), ClaimAtLocation::Unclaimed);
        index.location(1, 42, None);
        assert_eq!(index.lookup(1, 1, 1000, 2000), ClaimAtLocation::Unknown);
        index.claim(1, 42, None);
        assert_eq!(index.lookup(1, 1, 1000, 2000), ClaimAtLocation::Unclaimed);
    }

    #[test]
    fn overlapping_tiles_preserve_ambiguity_through_moves_and_deletes() {
        use game_module::module_bindings::{ClaimTileState, LocationState};
        let index = ClaimLocationSubscriptions::default();
        index.reset(1);
        index.claims_initial(
            1,
            &(1..=3)
                .map(|entity_id| ClaimTileState {
                    entity_id,
                    claim_id: 99,
                })
                .collect::<Vec<_>>(),
        );
        index.locations_initial(
            1,
            &(1..=3)
                .map(|entity_id| LocationState {
                    entity_id,
                    chunk_index: 1,
                    x: 1,
                    z: 2,
                    dimension: 1,
                })
                .collect::<Vec<_>>(),
        );
        index.finish_initial(1);
        assert_eq!(index.lookup(1, 1, 1000, 2000), ClaimAtLocation::Claim(99));
        index.claim(1, 2, Some(100));
        assert_eq!(index.lookup(1, 1, 1000, 2000), ClaimAtLocation::Unknown);
        index.location(1, 2, Some((1, 5, 2)));
        assert_eq!(index.lookup(1, 1, 1000, 2000), ClaimAtLocation::Claim(99));
        assert_eq!(index.lookup(1, 1, 5000, 2000), ClaimAtLocation::Claim(100));
        index.claim(1, 1, None); // promote another tile at the old coordinate
        assert_eq!(index.lookup(1, 1, 1000, 2000), ClaimAtLocation::Claim(99));
        index.claim(1, 3, Some(101));
        assert_eq!(index.lookup(1, 1, 1000, 2000), ClaimAtLocation::Claim(101));
        index.claim(1, 3, None);
        assert_eq!(index.lookup(1, 1, 1000, 2000), ClaimAtLocation::Unclaimed);
        assert_eq!(index.lookup(1, 1, 5000, 2000), ClaimAtLocation::Claim(100));
    }

    #[test]
    fn live_mutations_match_rebuilt_snapshot_with_duplicate_coordinates() {
        let index = ClaimLocationSubscriptions::default();
        index.reset(1);
        index.claims_initial(1, []);
        index.locations_initial(1, []);
        index.finish_initial(1);
        let mut claims = HashMap::new();
        let mut locations = HashMap::new();
        let mut random = 42u64;
        for step in 0..2000 {
            random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
            let id = (random >> 32) % 16;
            let x = ((random >> 40) % 4) as i32;
            let claim = (random >> 48) % 3;
            match (random >> 56) % 4 {
                0 => {
                    claims.insert(id, claim);
                    index.claim(1, id, Some(claim));
                }
                1 => {
                    claims.remove(&id);
                    locations.remove(&id);
                    index.claim(1, id, None);
                }
                2 => {
                    locations.insert(id, (1, x, 0));
                    index.location(1, id, Some((1, x, 0)));
                }
                _ => {
                    locations.remove(&id);
                    index.location(1, id, None);
                }
            }
            // Regularly complete outstanding joins to exercise known results,
            // not just the conservative Unknown result for incomplete regions.
            if step % 7 == 0 {
                for &id in claims.keys() {
                    let coords = *locations.entry(id).or_insert((1, (id % 4) as i32, 0));
                    index.location(1, id, Some(coords));
                }
            }
            if step % 57 == 0 {
                index.update(1, |state| {
                    if let Overworld::Ready(overworld) = &mut state.overworld {
                        overworld.rebuild();
                    }
                });
            }
            let mut snapshot = ClaimLocationSnapshot::default();
            snapshot.replace_region(
                1,
                claims.iter().map(|(&id, &claim)| (id, claim)),
                locations.iter().map(|(&id, &(dim, x, z))| (id, dim, x, z)),
                [],
            );
            for x in 0..5 {
                assert_eq!(
                    index.lookup(1, 1, x * 1000, 0),
                    snapshot.lookup(1, 1, x * 1000, 0),
                    "step {step}, tile {x}"
                );
            }
        }
    }

    #[test]
    fn reverse_lookups_cover_exact_and_partial_blocks_and_empty_columns() {
        for count in [63, 64, 65, 128, 129] {
            let rows: Vec<_> = (0..count)
                .map(|i| {
                    // The ID and coordinate blocks have different boundaries.
                    let id = (count - i) as u64 * 2;
                    let x = [-5, -4, 1, 2, 5][i % 5];
                    let tile = OverworldTile {
                        coords: (x, i as i32),
                        claim: id + 1,
                    };
                    (id, tile)
                })
                .collect();
            let mut index = SortedOverworld::from_tiles(rows.iter().copied());
            assert!(matches!(index.base.coords, Coordinates::Columns { .. }));
            assert_eq!(index.base.block_max_ids.len(), count / LOOKUP_BLOCK);
            for _ in 0..2 {
                for &(id, tile) in &rows {
                    assert!(index.get(id) == Some(tile));
                    assert!(index.get(id + 1).is_none());
                }
                index.rebuild();
            }
        }
    }

    #[test]
    fn dense_columns_preserve_gaps_overlaps_and_edits_across_rebuilds() {
        let tile = |x, z, claim| OverworldTile {
            coords: (x, z),
            claim,
        };
        let mut rows = vec![
            (1, tile(-2, -1, 1)),
            (2, tile(-2, -1, 2)),
            (3, tile(0, -1, 3)),
            (4, tile(0, -1, 3)),
            (5, tile(1, -32768, 4)),
            (6, tile(1, 32767, 5)),
        ];
        rows.extend((7..=5000).map(|id| (id, tile(2, id as i32, 6))));
        let mut index = SortedOverworld::from_tiles(rows.into_iter());
        assert!(matches!(index.base.coords, Coordinates::Columns { .. }));
        let bounds = Bounds {
            min_x: -3,
            max_x: 1,
            min_z: -1,
            max_z: 0,
        };
        for _ in 0..2 {
            assert_eq!(index.lookup((-2, -1)), ClaimAtLocation::Unknown);
            assert_eq!(index.lookup((0, -1)), ClaimAtLocation::Claim(3));
            for x in [-3, -1, 1, 3] {
                assert_eq!(index.lookup((x, -1)), ClaimAtLocation::Unclaimed);
            }
        }
        let mut map = HashMap::new();
        index.map_tiles(bounds, &mut map);
        assert_eq!(map, HashMap::from([((-2, -1), None), ((0, -1), Some(3))]));
        index.replace(1, index.get(1), Some(tile(-3, 0, 7)));
        index.replace(2, index.get(2), None);
        index.replace(3, index.get(3), Some(tile(0, -1, 8)));
        index.replace(5, index.get(5), Some(tile(i32::MAX, 1, 5)));
        index.replace(5000, index.get(5000), Some(tile(3, -1, 9)));
        for _ in 0..2 {
            map.clear();
            index.map_tiles(bounds, &mut map);
            assert_eq!(map, HashMap::from([((-3, 0), Some(7)), ((0, -1), None)]));
            assert_eq!(index.lookup((1, -32768)), ClaimAtLocation::Unclaimed);
            assert_eq!(index.lookup((1, 32767)), ClaimAtLocation::Claim(5));
            assert_eq!(index.lookup((i32::MAX, 1)), ClaimAtLocation::Claim(5));
            assert_eq!(index.lookup((3, -1)), ClaimAtLocation::Claim(9));
            assert_eq!(index.get(4).unwrap().coords, (0, -1));
            index.rebuild();
        }
        assert_eq!(index.rows(), 4999);
    }

    #[test]
    fn large_base_hints_follow_edits_overlaps_and_rebuilds() {
        let mut index = SortedOverworld::new(
            (0..5000)
                .map(|id| TileRow {
                    id,
                    tile: OverworldTile {
                        claim: id,
                        coords: (id as i32, 0),
                    },
                })
                .collect(),
        );
        for x in (0..5000).chain((0..5000).rev()) {
            assert_eq!(index.lookup((x, 0)), ClaimAtLocation::Claim(x as u64));
        }
        // Warm a miss and a hit before moving their occupants via the overlay.
        let target = (-1, -1);
        assert_eq!(index.lookup(target), ClaimAtLocation::Unclaimed);
        for id in [0, 1234] {
            let old = index.get(id).unwrap();
            assert_eq!(index.lookup(old.coords), ClaimAtLocation::Claim(id));
            index.replace(
                id,
                Some(old),
                Some(OverworldTile {
                    claim: id,
                    coords: target,
                }),
            );
            assert_eq!(index.lookup(old.coords), ClaimAtLocation::Unclaimed);
        }
        assert_eq!(index.lookup(target), ClaimAtLocation::Unknown);
        index.rebuild();
        assert_eq!(index.lookup(target), ClaimAtLocation::Unknown);
        assert_eq!(index.lookup((0, 0)), ClaimAtLocation::Unclaimed);
        assert_eq!(index.lookup((1234, 0)), ClaimAtLocation::Unclaimed);
        assert_eq!(index.lookup((1235, 0)), ClaimAtLocation::Claim(1235));
    }

    #[test]
    fn repeated_moves_rebuild_when_dirty_coordinates_reach_the_limit() {
        let start = OverworldTile {
            claim: 17,
            coords: (0, 0),
        };
        let mut index = SortedOverworld::new(vec![TileRow { id: 1, tile: start }]);
        for x in 1..MAX_DIRTY_COORDS as i32 {
            let previous = index.get(1);
            let next = OverworldTile {
                coords: (x, 0),
                ..start
            };
            index.replace(1, previous, Some(next));
            assert_eq!(index.lookup((x - 1, 0)), ClaimAtLocation::Unclaimed);
            assert_eq!(index.lookup((x, 0)), ClaimAtLocation::Claim(17));
        }
        assert!(index.edits.is_empty() && index.dirty_coords.is_empty());
        assert_eq!(index.rows(), 1);
        assert_eq!(index.base.coords.at(0), (MAX_DIRTY_COORDS as i32 - 1, 0));
    }

    #[test]
    fn distinct_edits_rebuild_and_keep_deleted_coordinates_empty() {
        let rows = (0..MAX_TILE_EDITS as i32)
            .map(|x| TileRow {
                id: x as u64,
                tile: OverworldTile {
                    claim: 17,
                    coords: (-x, i32::MIN),
                },
            })
            .collect();
        let mut index = SortedOverworld::new(rows);
        for id in 0..MAX_TILE_EDITS as u64 {
            let previous = index.get(id);
            index.replace(id, previous, None);
        }
        assert!(index.edits.is_empty() && index.dirty_coords.is_empty());
        assert!(index.base.coords.bytes() == 0 && index.base.ids.bytes() == 0);
        assert_eq!(index.lookup((0, i32::MIN)), ClaimAtLocation::Unclaimed);
    }

    #[test]
    fn interior_lookup_joins_dimension_description_to_network() {
        let index = ClaimLocationSubscriptions::default();
        index.reset(2);
        index.finish_initial(2);
        index.description(2, 15, Some(1000));
        index.network(2, 1000, Some(99));
        assert_eq!(index.lookup(2, 15, 0, 0), ClaimAtLocation::Unknown);
        index.update(2, |region| {
            region.descriptions_initial_received = true;
            region.networks_initial_received = true;
        });
        assert_eq!(index.lookup(2, 15, 0, 0), ClaimAtLocation::Claim(99));
        index.network(2, 1000, Some(0));
        assert_eq!(index.lookup(2, 15, 0, 0), ClaimAtLocation::Unclaimed);
        index.network(2, 1000, None);
        assert_eq!(index.lookup(2, 15, 0, 0), ClaimAtLocation::Unknown);
    }

    #[test]
    fn converts_mobile_coordinates_to_tile_centers() {
        assert_eq!(mobile_tile(0, 0), (0, 0));
        assert_eq!(mobile_tile(1000, 2000), (1, 2));
        assert_eq!(mobile_tile(-1000, -2000), (-1, -2));
    }

    #[test]
    fn joins_by_entity_and_distinguishes_unknown_from_unclaimed() {
        let mut snapshot = ClaimLocationSnapshot::default();
        assert_eq!(snapshot.lookup(1, 1, 1000, 2000), ClaimAtLocation::Unknown);
        assert!(!snapshot.replace_region(1, [(42, 99)], [], []));
        assert_eq!(snapshot.lookup(1, 1, 1000, 2000), ClaimAtLocation::Unknown);
        assert!(snapshot.replace_region(1, [(42, 99)], [(42, 1, 1, 2)], [(3, 123), (4, 0)]));
        assert_eq!(
            snapshot.lookup(1, 1, 1000, 2000),
            ClaimAtLocation::Claim(99)
        );
        assert_eq!(
            snapshot.lookup(1, 1, 9000, 9000),
            ClaimAtLocation::Unclaimed
        );
        assert_eq!(snapshot.lookup(2, 1, 1000, 2000), ClaimAtLocation::Unknown);
        assert_eq!(snapshot.lookup(1, 3, 0, 0), ClaimAtLocation::Claim(123));
        assert_eq!(snapshot.lookup(1, 4, 0, 0), ClaimAtLocation::Unclaimed);
        snapshot.invalidate_region(1);
        assert_eq!(snapshot.lookup(1, 1, 1000, 2000), ClaimAtLocation::Unknown);
    }

    #[test]
    fn pack_unpack_preserves_narrow_and_wide_coordinates() {
        for coords in [
            (0, 0),
            (1, 2),
            (-1, -2),
            (32_767, -32_768),
            (-32_768, 32_767),
            (32_767, 32_767),
            (-32_768, -32_768),
            (100, -100),
        ] {
            assert!(pack(coords).is_some());
            assert_eq!(unpack(pack(coords).unwrap()), coords);
        }
        assert_eq!(pack((32_768, 0)), None);
        assert_eq!(pack((-32_769, 0)), None);
        assert_eq!(pack((0, 32_768)), None);
        assert_eq!(pack((0, -32_769)), None);
        assert_eq!(pack((i32::MAX, 0)), None);
        assert_eq!(pack((0, i32::MIN)), None);
    }

    #[test]
    fn wide_coordinates_use_fallback_for_lookups_and_edits() {
        let mut index = SortedOverworld::new(vec![TileRow {
            id: 1,
            tile: OverworldTile {
                claim: 17,
                coords: (100_000, 0),
            },
        }]);
        assert_eq!(index.lookup((100_000, 0)), ClaimAtLocation::Claim(17));
        assert_eq!(index.lookup((100_001, 0)), ClaimAtLocation::Unclaimed);

        // Same-coordinate wide update through the fast path.
        let previous = index.get(1);
        index.replace(
            1,
            previous,
            Some(OverworldTile {
                claim: 18,
                coords: (100_000, 0),
            }),
        );
        assert_eq!(index.lookup((100_000, 0)), ClaimAtLocation::Claim(18));
        assert_eq!(index.get(1).unwrap().claim, 18);

        // Wide to narrow move.
        let previous = index.get(1);
        index.replace(
            1,
            previous,
            Some(OverworldTile {
                claim: 19,
                coords: (3, 0),
            }),
        );
        assert_eq!(index.lookup((3, 0)), ClaimAtLocation::Claim(19));
        assert_eq!(index.lookup((100_000, 0)), ClaimAtLocation::Unclaimed);

        // Narrow to wide move.
        let previous = index.get(1);
        index.replace(
            1,
            previous,
            Some(OverworldTile {
                claim: 20,
                coords: (-50_000, -40_000),
            }),
        );
        assert_eq!(index.lookup((-50_000, -40_000)), ClaimAtLocation::Claim(20));
        assert_eq!(index.lookup((3, 0)), ClaimAtLocation::Unclaimed);

        // Delete the wide tile.
        let previous = index.get(1);
        index.replace(1, previous, None);
        assert_eq!(index.lookup((-50_000, -40_000)), ClaimAtLocation::Unclaimed);
        assert!(index.get(1).is_none());
        assert_eq!(index.rows(), 0);
    }

    #[test]
    fn wide_and_negative_coordinates_survive_rebuild() {
        let mut index = SortedOverworld::new(vec![
            TileRow {
                id: 1,
                tile: OverworldTile {
                    claim: 1,
                    coords: (2, 3),
                },
            },
            TileRow {
                id: 2,
                tile: OverworldTile {
                    claim: 2,
                    coords: (-2, -3),
                },
            },
            TileRow {
                id: 3,
                tile: OverworldTile {
                    claim: 3,
                    coords: (32_767, -32_768),
                },
            },
            TileRow {
                id: 4,
                tile: OverworldTile {
                    claim: 4,
                    coords: (32_768, 0),
                },
            },
            TileRow {
                id: 5,
                tile: OverworldTile {
                    claim: 5,
                    coords: (-32_769, 0),
                },
            },
        ]);
        let expected = [
            ((2, 3), 1),
            ((-2, -3), 2),
            ((32_767, -32_768), 3),
            ((32_768, 0), 4),
            ((-32_769, 0), 5),
        ];
        for &(coords, claim) in &expected {
            assert_eq!(index.lookup(coords), ClaimAtLocation::Claim(claim));
        }
        assert_eq!(index.rows(), 5);
        index.rebuild();
        for &(coords, claim) in &expected {
            assert_eq!(
                index.lookup(coords),
                ClaimAtLocation::Claim(claim),
                "after rebuild at {coords:?}"
            );
        }
        assert_eq!(index.rows(), 5);
        assert_eq!(index.get(4).unwrap().coords, (32_768, 0));
        assert_eq!(index.get(2).unwrap().coords, (-2, -3));
    }

    #[test]
    fn dirty_wide_and_narrow_occupants_mix_to_unknown() {
        // Tile 7 is wide; the same-coordinate wide update builds the dirty
        // occupant list from the wide view first.
        let mut index = SortedOverworld::new(vec![TileRow {
            id: 7,
            tile: OverworldTile {
                claim: 10,
                coords: (40_000, 0),
            },
        }]);
        let previous = index.get(7);
        index.replace(
            7,
            previous,
            Some(OverworldTile {
                claim: 11,
                coords: (40_000, 0),
            }),
        );
        assert_eq!(index.lookup((40_000, 0)), ClaimAtLocation::Claim(11));

        // A narrow tile moving into the same coordinate sees both occupants.
        index.replace(
            8,
            None,
            Some(OverworldTile {
                claim: 12,
                coords: (40_000, 0),
            }),
        );
        assert_eq!(index.lookup((40_000, 0)), ClaimAtLocation::Unknown);
        let previous = index.get(8);
        index.replace(8, previous, None);
        assert_eq!(index.lookup((40_000, 0)), ClaimAtLocation::Claim(11));
    }

    #[test]
    fn live_mutations_match_rebuilt_snapshot_with_wide_and_negative_coordinates() {
        let index = ClaimLocationSubscriptions::default();
        index.reset(1);
        index.claims_initial(1, []);
        index.locations_initial(1, []);
        index.finish_initial(1);
        let mut claims = HashMap::new();
        let mut locations = HashMap::new();
        let mut random = 0x5EED_u64;
        for step in 0..2000 {
            random = random
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let id = (random >> 32) % 16;
            let x = ((random >> 40) % 7) as i32 - 3;
            let claim = (random >> 48) % 3;
            let wide = ((random >> 52) % 8) == 0;
            let wide_coord = |r: u64| (((r % 4) as i32) - 2) * 400_000;
            match (random >> 56) % 4 {
                0 => {
                    claims.insert(id, claim);
                    index.claim(1, id, Some(claim));
                }
                1 => {
                    claims.remove(&id);
                    locations.remove(&id);
                    index.claim(1, id, None);
                }
                2 => {
                    let (x, z) = if wide {
                        (wide_coord(random), 0)
                    } else {
                        (x, 0)
                    };
                    locations.insert(id, (1, x, z));
                    index.location(1, id, Some((1, x, z)));
                }
                _ => {
                    locations.remove(&id);
                    index.location(1, id, None);
                }
            }
            // Regularly complete outstanding joins to exercise known results,
            // not just the conservative Unknown result for incomplete regions.
            if step % 7 == 0 {
                for &id in claims.keys() {
                    let coords = *locations.entry(id).or_insert((1, (id % 7) as i32 - 3, 0));
                    index.location(1, id, Some(coords));
                }
            }
            if step % 57 == 0 {
                index.update(1, |state| {
                    if let Overworld::Ready(overworld) = &mut state.overworld {
                        overworld.rebuild();
                    }
                });
            }
            let mut snapshot = ClaimLocationSnapshot::default();
            snapshot.replace_region(
                1,
                claims.iter().map(|(&id, &claim)| (id, claim)),
                locations.iter().map(|(&id, &(dim, x, z))| (id, dim, x, z)),
                [],
            );
            for (x, z) in [
                (-3, 0),
                (3, 0),
                (7, 0),
                (-400_000, 0),
                (400_000, 0),
                (8_191, 0),
                (8_191, 8_191),
            ] {
                assert_eq!(
                    index.lookup(1, 1, x, z),
                    snapshot.lookup(1, 1, x, z),
                    "step {step}, tile ({x}, {z})"
                );
            }
        }
    }
}

#[cfg(test)]
mod benchmarks;
