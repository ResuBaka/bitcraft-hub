use crate::AppState;
use crate::world_map::RegionFilter;
use axum::{
    body::Bytes,
    extract::{Query, State},
    http::{StatusCode, header},
    response::IntoResponse,
};
use entity::shared::Region;
use game_module::module_bindings::*;
use hashlink::LinkedHashMap;
use indexmap::IndexSet;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use spacetimedb_sdk::{Event, Table, TableWithPrimaryKey};
use std::{collections::HashMap, sync::Arc};

const CHUNK: i32 = 96;
const MAX_SPAN: i32 = 8192;
const MAX_CELL: i32 = 96_000;
const MAX_RESULTS: usize = 16_000;
const MAX_PENDING: usize = 2048;
type Cell = (i32, i32);

// Only the upstream join indexes use the fast hasher. Request maps keep RandomState.
type RoadHasher = foldhash::fast::RandomState;
type RoadMap<K, V> = HashMap<K, V, RoadHasher>;

// The snapshot joins over a million locations by ID in a single hash table.
// Once joined, group nearby IDs into small sorted pages. No truncation: the
// page key owns every bit above the offset, including cross-region prefixes.
#[derive(Default)]
struct PavingIndex {
    joining: RoadMap<u64, Paving>,
    pages: RoadMap<u64, Vec<(u16, Paving)>>,
}

impl PavingIndex {
    fn split(id: u64) -> (u64, u16) {
        (id >> 16, id as u16)
    }

    fn compact(&mut self) {
        for (id, paving) in std::mem::take(&mut self.joining) {
            let (page, offset) = Self::split(id);
            self.pages.entry(page).or_default().push((offset, paving));
        }
        for rows in self.pages.values_mut() {
            rows.sort_unstable_by_key(|r| r.0);
            rows.shrink_to_fit();
        }
    }

    fn get_mut(&mut self, id: u64) -> Option<&mut Paving> {
        if self.pages.is_empty() {
            return self.joining.get_mut(&id);
        }
        let (page, offset) = Self::split(id);
        let rows = self.pages.get_mut(&page)?;
        let i = rows.binary_search_by_key(&offset, |r| r.0).ok()?;
        Some(&mut rows[i].1)
    }

    fn insert_if_absent(&mut self, id: u64, slot: u16) -> &mut Paving {
        if self.pages.is_empty() {
            return self.joining.entry(id).or_insert(Paving::new(slot));
        }
        let (page, offset) = Self::split(id);
        let rows = self.pages.entry(page).or_default();
        let i = rows
            .binary_search_by_key(&offset, |r| r.0)
            .unwrap_or_else(|i| {
                rows.insert(i, (offset, Paving::new(slot)));
                i
            });
        &mut rows[i].1
    }

    fn remove(&mut self, id: u64) -> Option<Paving> {
        if self.pages.is_empty() {
            return self.joining.remove(&id);
        }
        let (page, offset) = Self::split(id);
        let rows = self.pages.get_mut(&page)?;
        let i = rows.binary_search_by_key(&offset, |r| r.0).ok()?;
        let (_, paving) = rows.remove(i);
        if rows.is_empty() {
            self.pages.remove(&page);
        }
        Some(paving)
    }
}

struct Paving {
    // Reuse the chunk material dictionary. With the 16-bit page offset
    // each retained road entry is eight bytes, including both coordinates.
    slot: u16,
    packed: (i16, i16),
}

impl Paving {
    // The final slot still indexes the last dictionary entry. Only materials
    // beyond that entry carry an override keyed by the full entity ID.
    const LAST_SLOT: u16 = u16::MAX;
    // For this marker, look in wide_cells. No entry means unlocated;
    // a real (-1, -1) is stored there just like an out-of-range coordinate.
    const INDIRECT: (i16, i16) = (-1, -1);

    fn new(slot: u16) -> Self {
        Self {
            slot,
            packed: Self::INDIRECT,
        }
    }

    fn material(
        &self,
        id: u64,
        types: &IndexSet<i32, RoadHasher>,
        wide: &RoadMap<u64, i32>,
    ) -> i32 {
        if self.slot == Self::LAST_SLOT
            && let Some(&material) = wide.get(&id)
        {
            return material;
        }
        types[usize::from(self.slot)]
    }

    fn cell(&self, id: u64, wide_cells: &RoadMap<u64, Cell>) -> Option<Cell> {
        match self.packed {
            Self::INDIRECT => wide_cells.get(&id).copied(),
            (x, z) => Some((i32::from(x), i32::from(z))),
        }
    }

    // Called only for an unlocated row, including after clearing its old cell.
    fn place(&mut self, id: u64, (x, z): Cell, wide_cells: &mut RoadMap<u64, Cell>) {
        if let (Ok(x), Ok(z)) = (i16::try_from(x), i16::try_from(z))
            && (x, z) != Self::INDIRECT
        {
            self.packed = (x, z);
        } else {
            wide_cells.insert(id, (x, z));
        }
    }

    fn replace_cell(
        &mut self,
        id: u64,
        location: Option<Cell>,
        wide_cells: &mut RoadMap<u64, Cell>,
    ) -> Option<Cell> {
        let before = self.cell(id, wide_cells);
        if before != location {
            if self.packed == Self::INDIRECT && before.is_some() {
                wide_cells.remove(&id);
            }
            self.packed = Self::INDIRECT;
            if let Some(cell) = location {
                self.place(id, cell, wide_cells);
            }
        }
        before
    }
}

#[derive(Default)]
struct ChunkCounts<T> {
    // Sorted, unique (offset, material) pairs. Nearly every cell occurs once;
    // only overlaps need a counter beyond the first copy.
    by_chunk: RoadMap<Cell, Vec<(u16, T)>>,
    extra: RoadMap<(Cell, T), u32>,
}

fn local((x, z): Cell) -> u16 {
    const _: () = assert!(CHUNK * CHUNK <= u16::MAX as i32 + 1);
    (z.rem_euclid(CHUNK) * CHUNK + x.rem_euclid(CHUNK)) as u16
}

fn global(key: Cell, offset: u16) -> Cell {
    // The chunk origin can be below i32::MIN even for a valid cell.
    let width = i64::from(CHUNK);
    let offset = i64::from(offset);
    (
        (i64::from(key.0) * width + offset % width) as i32,
        (i64::from(key.1) * width + offset / width) as i32,
    )
}

impl<T: Copy + Ord + std::hash::Hash> ChunkCounts<T> {
    fn load(&mut self, key: Cell, mut pairs: Vec<(u16, T)>) {
        debug_assert!(!self.by_chunk.contains_key(&key));
        pairs.sort_unstable();
        pairs.dedup_by(|a, b| {
            if a != b {
                return false;
            }
            *self.extra.entry((global(key, a.0), a.1)).or_default() += 1;
            true
        });
        pairs.shrink_to_fit();
        self.by_chunk.insert(key, pairs);
    }

    fn add(&mut self, cell: Cell, material: T) {
        let pairs = self.by_chunk.entry(chunk(cell)).or_default();
        let pair = (local(cell), material);
        match pairs.binary_search(&pair) {
            Ok(_) => *self.extra.entry((cell, material)).or_default() += 1,
            Err(i) => pairs.insert(i, pair),
        }
    }

    fn remove(&mut self, cell: Cell, material: T) {
        if let Some(count) = self.extra.get_mut(&(cell, material)) {
            *count -= 1;
            if *count == 0 {
                self.extra.remove(&(cell, material));
            }
            return;
        }
        let key = chunk(cell);
        if let Some(pairs) = self.by_chunk.get_mut(&key)
            && let Ok(i) = pairs.binary_search(&(local(cell), material))
        {
            pairs.remove(i);
            if pairs.is_empty() {
                self.by_chunk.remove(&key);
            }
        }
    }

    fn cells(&self, key: Cell) -> impl Iterator<Item = (Cell, T)> {
        self.by_chunk
            .get(&key)
            .into_iter()
            .flatten()
            .map(move |&(offset, material)| (global(key, offset), material))
    }

    #[cfg(test)]
    fn count(&self, cell: Cell, material: T) -> u32 {
        assert!(
            self.by_chunk[&chunk(cell)]
                .binary_search(&(local(cell), material))
                .is_ok()
        );
        1 + self.extra.get(&(cell, material)).copied().unwrap_or(0)
    }
}

#[derive(Default)]
struct RegionRoads {
    ready: bool,
    revision: u64,
    subscription_applied: bool,
    paving_loaded: bool,
    locations_loaded: bool,
    paved: PavingIndex,
    wide_cells: RoadMap<u64, Cell>,
    types: IndexSet<i32, RoadHasher>,
    wide_types: RoadMap<u64, i32>,
    chunks: ChunkCounts<u16>,
    wide_chunks: ChunkCounts<i32>,
    staged: Vec<(u64, Cell)>,
    initial_locations: RoadMap<u64, Cell>,
    // A linked FIFO avoids shifting the entire live window at each eviction.
    pending: LinkedHashMap<u64, Cell, RoadHasher>,
}

fn chunk((x, z): Cell) -> Cell {
    (x.div_euclid(CHUNK), z.div_euclid(CHUNK))
}

fn distance_squared(dx2: i32, dz: i32) -> i64 {
    // Staggered hex rows: twice-X units have one third the squared length
    // of a Z row in the world projection.
    i64::from(dx2).pow(2) + 3 * i64::from(dz).pow(2)
}

fn tile_rank((x, z): Cell, (cx, cz): Cell) -> (i64, Cell) {
    (distance_squared(2 * (x - cx) + (z & 1), z - cz), (x, z))
}

fn keep_nearest(tiles: &mut HashMap<Cell, i32>, center: Cell) -> (i64, Cell) {
    let mut ranks: Vec<_> = tiles.keys().map(|&cell| tile_rank(cell, center)).collect();
    let cutoff = *ranks.select_nth_unstable(MAX_RESULTS - 1).1;
    tiles.retain(|&cell, _| tile_rank(cell, center) <= cutoff);
    cutoff
}

// Slots are stable for the region's lifetime. Once full, keep looking up
// known materials, but store new ones at full width in wide_types and
// wide_chunks.
fn intern_type(types: &mut IndexSet<i32, RoadHasher>, id: i32) -> Option<u16> {
    let index = if types.len() <= usize::from(u16::MAX) {
        types.insert_full(id).0
    } else {
        types.get_index_of(&id)?
    };
    u16::try_from(index).ok()
}

impl RegionRoads {
    fn load_paving<'a>(&mut self, rows: impl Iterator<Item = &'a PavedTileState> + Clone) {
        if !self.ready && self.paved.joining.is_empty() && self.initial_locations.is_empty() {
            // No earlier changes to reconcile. Locations, if any, are still staged.
            self.paved
                .joining
                .reserve(rows.clone().filter_map(standalone_type).count());
            for row in rows {
                let Some(material) = standalone_type(row) else {
                    continue;
                };
                let id = row.entity_id;
                let slot = intern_type(&mut self.types, material);
                if slot.is_none() {
                    self.wide_types.insert(id, material);
                } else if !self.wide_types.is_empty() {
                    self.wide_types.remove(&id);
                }
                self.paved
                    .joining
                    .insert(id, Paving::new(slot.unwrap_or(Paving::LAST_SLOT)));
            }
        } else {
            for row in rows {
                self.set_paved(row.entity_id, standalone_type(row));
            }
        }
        self.paving_loaded = true;
        if !self.staged.is_empty() {
            let staged = std::mem::take(&mut self.staged);
            self.join_locations(staged.into_iter());
        }
        self.finish_initial();
    }

    fn load_locations<'a>(&mut self, rows: impl Iterator<Item = &'a LocationState> + Clone) {
        let locations = rows.filter_map(|row| location(row).map(|cell| (row.entity_id, cell)));
        if !self.ready
            && !self.paving_loaded
            && self.paved.joining.is_empty()
            && self.initial_locations.is_empty()
        {
            // Locations usually arrive first. A linear buffer avoids building
            // and draining a second hash table larger than the paving index.
            self.staged.reserve_exact(locations.clone().count());
            self.staged.extend(locations);
        } else if self.paving_loaded
            && !self.locations_loaded
            && !self.ready
            && self.chunks.by_chunk.is_empty()
            && self.wide_chunks.by_chunk.is_empty()
        {
            self.join_locations(locations);
        } else {
            // Early callbacks may already have populated counts.
            for (id, cell) in locations {
                self.set_location(id, Some(cell));
            }
        }
        self.locations_loaded = true;
        self.finish_initial();
    }

    fn join_locations(&mut self, locations: impl Iterator<Item = (u64, Cell)>) {
        // Resolve repeated IDs before counting. Only the last surface location
        // for each piece of paving contributes, even across subscription joins.
        for (id, cell) in locations {
            if let Some(paving) = self.paved.get_mut(id) {
                paving.replace_cell(id, Some(cell), &mut self.wide_cells);
            }
        }

        // Group compact keys first, then sort and deduplicate one chunk at a
        // time. Live edits only shift entries within their own chunk.
        let mut chunks = RoadMap::<Cell, Vec<(u16, u16)>>::default();
        for (&id, paving) in &self.paved.joining {
            let Some(cell) = paving.cell(id, &self.wide_cells) else {
                continue;
            };
            if paving.slot == Paving::LAST_SLOT
                && let Some(&material) = self.wide_types.get(&id)
            {
                self.wide_chunks.add(cell, material);
            } else {
                chunks
                    .entry(chunk(cell))
                    .or_default()
                    .push((local(cell), paving.slot));
            }
        }
        self.chunks.by_chunk.reserve(chunks.len());
        for (key, keys) in chunks {
            self.chunks.load(key, keys);
        }
    }

    // Only interleaved updates need keyed access before paving arrives.
    fn index_staged(&mut self) {
        if !self.staged.is_empty() {
            self.initial_locations
                .extend(std::mem::take(&mut self.staged));
        }
    }

    fn finish_initial(&mut self) {
        if !self.ready && self.paving_loaded {
            // Unmatched snapshot rows can be discarded even if on_applied is late.
            self.initial_locations = RoadMap::default();
            self.ready = self.subscription_applied && self.locations_loaded;
            if self.ready {
                self.paved.compact();
            }
        }
    }

    fn take_pending(&mut self, id: u64) -> Option<Cell> {
        if self.ready {
            self.pending.remove(&id)
        } else {
            self.index_staged();
            self.initial_locations.remove(&id)
        }
    }

    fn type_slot(&self, id: i32) -> Option<u16> {
        self.types
            .get_index_of(&id)
            .and_then(|i| u16::try_from(i).ok())
    }

    fn add_cell(&mut self, cell: Cell, tile_type_id: i32) {
        self.revision = self.revision.wrapping_add(1);
        if let Some(slot) = intern_type(&mut self.types, tile_type_id) {
            self.chunks.add(cell, slot);
        } else {
            self.wide_chunks.add(cell, tile_type_id);
        }
    }

    fn remove_cell(&mut self, cell: Cell, tile_type_id: i32) {
        self.revision = self.revision.wrapping_add(1);
        if let Some(slot) = self.type_slot(tile_type_id) {
            self.chunks.remove(cell, slot);
        } else {
            self.wide_chunks.remove(cell, tile_type_id);
        }
    }

    fn cells_in_chunk(&self, key: Cell) -> impl Iterator<Item = (Cell, i32)> {
        self.chunks
            .cells(key)
            .map(|(cell, slot)| (cell, self.types[usize::from(slot)]))
            .chain(self.wide_chunks.cells(key))
    }

    fn set_paved(&mut self, id: u64, tile_type_id: Option<i32>) {
        let pending = self.take_pending(id);
        if let Some(tile_type_id) = tile_type_id {
            // Only IDs absent from paved can have a pending location.
            let slot = intern_type(&mut self.types, tile_type_id);
            let stored = slot.unwrap_or(Paving::LAST_SLOT);
            let paving = self.paved.insert_if_absent(id, stored);
            let previous = paving.material(id, &self.types, &self.wide_types);
            if slot.is_none() {
                self.wide_types.insert(id, tile_type_id);
            } else if paving.slot == Paving::LAST_SLOT {
                self.wide_types.remove(&id);
            }
            paving.slot = stored;
            if let Some(cell) = pending {
                paving.place(id, cell, &mut self.wide_cells);
                self.add_cell(cell, tile_type_id);
            } else if previous != tile_type_id
                && let Some(cell) = paving.cell(id, &self.wide_cells)
            {
                self.remove_cell(cell, previous);
                self.add_cell(cell, tile_type_id);
            }
        } else if let Some(mut paving) = self.paved.remove(id) {
            let material = paving.material(id, &self.types, &self.wide_types);
            if paving.slot == Paving::LAST_SLOT {
                self.wide_types.remove(&id);
            }
            if let Some(cell) = paving.replace_cell(id, None, &mut self.wide_cells) {
                self.remove_cell(cell, material);
            }
        }
    }

    fn set_location(&mut self, id: u64, location: Option<Cell>) {
        if let Some(paving) = self.paved.get_mut(id) {
            let before = paving.replace_cell(id, location, &mut self.wide_cells);
            let tile_type_id = paving.material(id, &self.types, &self.wide_types);
            if before == location {
                return;
            }
            if let Some(before) = before {
                self.remove_cell(before, tile_type_id);
            }
            if let Some(cell) = location {
                self.add_cell(cell, tile_type_id);
            }
        } else if let Some(cell) = location {
            if self.ready {
                // An update changes the cell without refreshing its position.
                self.pending.replace(id, cell);
                if self.pending.len() > MAX_PENDING {
                    self.pending.pop_front();
                }
            } else if !self.paving_loaded {
                self.index_staged();
                self.initial_locations.insert(id, cell);
            }
        } else {
            self.take_pending(id);
        }
    }
}

#[derive(PartialEq, Eq)]
struct RoadView {
    bounds: Viewport,
    visible: Viewport,
    center: Cell,
    overview: bool,
    filter: RegionFilter,
}

// Never hold this lock while reading the atlas. A render crossing a mutation
// may satisfy its original request but must not repopulate the new generation.
#[derive(Default)]
struct ViewCache {
    generation: u64,
    entries: std::collections::VecDeque<(RoadView, Bytes)>,
}

impl ViewCache {
    fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.entries.clear();
    }

    fn insert(&mut self, generation: u64, view: RoadView, body: Bytes) {
        const MAX_BYTES: usize = 2 * 1024 * 1024;
        if generation != self.generation
            || body.len() > MAX_BYTES
            || self.entries.iter().any(|(key, _)| *key == view)
        {
            return;
        }
        let mut size = body.len() + self.entries.iter().map(|(_, b)| b.len()).sum::<usize>();
        while self.entries.len() >= 8 || size > MAX_BYTES {
            size -= self.entries.pop_front().unwrap().1.len();
        }
        self.entries.push_back((view, body));
    }
}

#[derive(Default)]
pub(crate) struct AtlasRoads {
    views: RwLock<ViewCache>,
    regions: RwLock<HashMap<Region, RegionRoads>>,
    tiers: RwLock<HashMap<i32, i32>>,
}

impl AtlasRoads {
    pub(crate) fn record_memory_metrics(&self) {
        // Skip a sample during a join instead of blocking the scrape. Only
        // visit page headers; never walk the individual paving records.
        let Some(regions) = self.regions.try_read() else {
            return;
        };
        let mut rows = 0;
        let mut bytes = 0;
        for region in regions.values() {
            rows += region.paved.joining.len();
            for page in region.paved.pages.values() {
                rows += page.len();
                bytes += page.capacity() * size_of::<(u16, Paving)>();
            }
        }
        drop(regions);
        metrics::gauge!("atlas_road_index_rows").set(rows as f64);
        metrics::gauge!("atlas_road_page_capacity_bytes").set(bytes as f64);
    }

    async fn render(self: &Arc<Self>, view: RoadView) -> Result<Bytes, StatusCode> {
        let generation = {
            let cache = self.views.read();
            if let Some((_, body)) = cache.entries.iter().find(|(k, _)| *k == view) {
                return Ok(body.clone());
            }
            cache.generation
        };
        let atlas = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            let roads = atlas.describe(atlas.viewport_for_regions(
                view.bounds,
                view.visible,
                view.center,
                view.overview,
                &view.filter,
            ));
            let body = serde_json::to_vec(&roads).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            let body = Bytes::from(body.into_boxed_slice());
            atlas.views.write().insert(generation, view, body.clone());
            Ok(body)
        })
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    }

    pub(super) fn replace_tiers(&self, tiers: impl IntoIterator<Item = (i32, i32)>) {
        let mut current = self.tiers.write();
        *current = tiers.into_iter().collect();
        self.views.write().invalidate();
    }

    pub(super) fn set_tier(&self, id: i32, tier: Option<i32>) {
        let mut tiers = self.tiers.write();
        if let Some(tier) = tier {
            tiers.insert(id, tier);
        } else {
            tiers.remove(&id);
        }
        self.views.write().invalidate();
    }

    fn describe(&self, mut roads: Roads) -> Roads {
        let tiers = self.tiers.read();
        roads.tiers = roads
            .runs
            .iter()
            .filter_map(|&(_, _, _, id)| tiers.get(&id).map(|&tier| (id, tier)))
            .collect();
        roads
    }

    fn update(&self, region: Region, f: impl FnOnce(&mut RegionRoads)) {
        if let Some(roads) = self.regions.write().get_mut(&region) {
            let previous = (roads.ready, roads.revision);
            f(roads);
            if previous != (roads.ready, roads.revision) {
                self.views.write().invalidate();
            }
        }
    }

    pub(crate) fn ready(&self, region: Region) {
        self.update(region, |r| {
            // The driver publishes here after the whole core subscription
            // poll, not inside on_applied. A table omitted from that response
            // has no initial rows. Don't wait for a callback that won't come
            // or keep indexing unrelated live locations as snapshot data.
            r.staged = Vec::new();
            r.paving_loaded = true;
            r.locations_loaded = true;
            r.subscription_applied = true;
            r.finish_initial();
        });
    }

    pub(crate) fn invalidate(&self, region: Region) {
        let mut regions = self.regions.write();
        regions.remove(&region);
        self.views.write().invalidate();
    }

    pub(crate) fn planner_paving(
        &self,
        region: Region,
        tiles: &std::collections::HashSet<Cell>,
    ) -> Option<HashMap<Cell, i32>> {
        let chunks: std::collections::HashSet<_> = tiles.iter().copied().map(chunk).collect();
        self.paving_in_chunks(region, chunks, |cell| tiles.contains(&cell))
    }

    /// Exact small-hex paving, including fertile ground. The planner already bounds
    /// its board size, so don't downsample or apply the map viewport's display cap.
    pub(crate) fn planner_surroundings(
        &self,
        region: Region,
        min: Cell,
        max: Cell,
        claimed: &std::collections::HashSet<Cell>,
    ) -> Option<HashMap<Cell, i32>> {
        let bounds = Viewport {
            min_x: min.0,
            min_z: min.1,
            max_x: max.0,
            max_z: max.1,
        };
        let (start, end) = (chunk(min), chunk(max));
        let chunks = (start.0..=end.0).flat_map(|x| (start.1..=end.1).map(move |z| (x, z)));
        self.paving_in_chunks(region, chunks, |cell| {
            bounds.contains(cell) && !claimed.contains(&cell)
        })
    }

    fn paving_in_chunks(
        &self,
        region: Region,
        chunks: impl IntoIterator<Item = Cell>,
        include: impl Fn(Cell) -> bool,
    ) -> Option<HashMap<Cell, i32>> {
        let regions = self.regions.read();
        let roads = regions.get(&region).filter(|r| r.ready)?;
        let mut paving = HashMap::<Cell, i32>::new();
        for chunk in chunks {
            for (cell, id) in roads.cells_in_chunk(chunk) {
                if include(cell) {
                    paving
                        .entry(cell)
                        .and_modify(|v| *v = (*v).min(id))
                        .or_insert(id);
                }
            }
        }
        Some(paving)
    }

    fn viewport_cells(
        &self,
        bounds: Viewport,
        center: Option<Cell>,
        filter: &RegionFilter,
    ) -> (HashMap<Cell, i32>, bool) {
        let min = chunk((bounds.min_x, bounds.min_z));
        let max = chunk((bounds.max_x, bounds.max_z));
        let cells = (min.0..=max.0).flat_map(|x| (min.1..=max.1).map(move |z| (x, z)));
        let mut chunks: Vec<_> = cells
            .map(|cell| (center.map_or(0, |c| bounds.chunk_distance(cell, c)), cell))
            .collect();
        if center.is_some() {
            chunks.sort_unstable();
        }
        let regions = self.regions.read();
        let ready: Vec<_> = regions
            .iter()
            .filter_map(|(id, r)| (filter.includes(*id) && r.ready).then_some(r))
            .collect();
        let mut tiles = HashMap::<Cell, i32>::new();
        let mut cutoff: Option<(i64, Cell)> = None;
        for (distance, chunk) in chunks {
            // The cutoff can only get closer. Chunks beyond it can't
            // contribute, but ties still need to be visited.
            if cutoff.is_some_and(|(d, _)| distance > d) {
                break;
            }
            for region in &ready {
                for (cell, tile_type_id) in region.cells_in_chunk(chunk) {
                    if !bounds.contains(cell)
                        || center
                            .zip(cutoff)
                            .is_some_and(|(center, limit)| tile_rank(cell, center) > limit)
                    {
                        continue;
                    }
                    // Pick consistently if two rows briefly overlap while replacing paving.
                    tiles
                        .entry(cell)
                        .and_modify(|id| *id = (*id).min(tile_type_id))
                        .or_insert(tile_type_id);
                    if center.is_none() && tiles.len() > MAX_RESULTS {
                        // The padded result will be discarded in favor of the viewport.
                        return (tiles, true);
                    }
                }
            }
            if let Some(center) = center
                && tiles.len() > MAX_RESULTS
                && (cutoff.is_none() || tiles.len() >= 2 * MAX_RESULTS)
            {
                cutoff = Some(keep_nearest(&mut tiles, center));
            }
        }
        drop(regions);
        if let Some(center) = center
            && tiles.len() > MAX_RESULTS
        {
            cutoff = Some(keep_nearest(&mut tiles, center));
        }
        (tiles, cutoff.is_some())
    }

    fn viewport_overview(&self, bounds: Viewport, filter: &RegionFilter) -> Roads {
        let mut scale = 2;
        let mut buckets = HashMap::<Cell, i32>::new();
        let min = chunk((bounds.min_x, bounds.min_z));
        let max = chunk((bounds.max_x, bounds.max_z));
        let regions = self.regions.read();
        for (_, region) in regions
            .iter()
            .filter(|(id, r)| filter.includes(**id) && r.ready)
        {
            for x in min.0..=max.0 {
                for z in min.1..=max.1 {
                    for ((x, z), id) in region.cells_in_chunk((x, z)) {
                        if !bounds.contains((x, z)) {
                            continue;
                        }
                        put_overview_bucket(&mut buckets, (x / scale, z / scale), id);
                        while buckets.len() > MAX_RESULTS {
                            // Fold existing buckets instead of revisiting tiles.
                            // The smallest material ID wins consistently at every scale.
                            let mut coarser = HashMap::new();
                            for ((x, z), id) in buckets.drain() {
                                put_overview_bucket(&mut coarser, (x / 2, z / 2), id);
                            }
                            buckets = coarser;
                            scale *= 2;
                        }
                    }
                }
            }
        }
        drop(regions);
        let mut roads = Roads::new(buckets, false);
        roads.scale = scale;
        roads
    }

    #[cfg(test)]
    fn viewport(&self, bounds: Viewport, visible: Viewport, center: Cell, overview: bool) -> Roads {
        self.viewport_for_regions(bounds, visible, center, overview, &RegionFilter::default())
    }

    fn viewport_for_regions(
        &self,
        bounds: Viewport,
        visible: Viewport,
        center: Cell,
        overview: bool,
        filter: &RegionFilter,
    ) -> Roads {
        let (mut tiles, mut truncated) = self.viewport_cells(
            bounds,
            (!overview && visible == bounds).then_some(center),
            filter,
        );
        let visible_only = truncated && visible != bounds;
        if visible_only {
            drop(tiles);
            (tiles, truncated) =
                self.viewport_cells(visible, (!overview).then_some(center), filter);
        }
        let mut roads = if truncated && overview {
            drop(tiles);
            self.viewport_overview(visible, filter)
        } else {
            Roads::new(tiles, truncated)
        };
        roads.visible_only = visible_only;
        roads
    }
}

fn put_overview_bucket(buckets: &mut HashMap<Cell, i32>, cell: Cell, id: i32) {
    buckets
        .entry(cell)
        .and_modify(|old| *old = (*old).min(id))
        .or_insert(id);
}

fn location(row: &LocationState) -> Option<Cell> {
    (row.dimension == 1).then_some((row.x, row.z))
}

fn standalone_type(row: &PavedTileState) -> Option<i32> {
    (row.related_entity_id == 0).then_some(row.tile_type_id)
}

pub(super) fn listen(ctx: &DbConnection, region: Region, atlas: Arc<AtlasRoads>) {
    {
        let mut regions = atlas.regions.write();
        regions.insert(region, RegionRoads::default());
        atlas.views.write().invalidate();
    }
    let paving = ctx.db.paved_tile_state();
    let target = atlas.clone();
    paving.on_initial_rows(move |_, rows| target.update(region, |r| r.load_paving(rows.iter())));
    let target = atlas.clone();
    paving.on_insert(move |ctx, row| {
        if !matches!(ctx.event, Event::SubscribeApplied) {
            target.update(region, |r| r.set_paved(row.entity_id, standalone_type(row)));
        }
    });
    let target = atlas.clone();
    paving.on_update(move |_, _, row| {
        target.update(region, |r| r.set_paved(row.entity_id, standalone_type(row)))
    });
    let target = atlas.clone();
    paving.on_delete(move |_, row| target.update(region, |r| r.set_paved(row.entity_id, None)));

    let locations = ctx.db.location_state();
    let target = atlas.clone();
    locations
        .on_initial_rows(move |_, rows| target.update(region, |r| r.load_locations(rows.iter())));
    let target = atlas.clone();
    locations.on_insert(move |ctx, row| {
        if !matches!(ctx.event, Event::SubscribeApplied) {
            target.update(region, |r| r.set_location(row.entity_id, location(row)));
        }
    });
    let target = atlas.clone();
    locations.on_update(move |_, _, row| {
        target.update(region, |r| r.set_location(row.entity_id, location(row)))
    });
    locations
        .on_delete(move |_, row| atlas.update(region, |r| r.set_location(row.entity_id, None)));
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Viewport {
    min_x: i32,
    min_z: i32,
    max_x: i32,
    max_z: i32,
}

impl Viewport {
    fn valid(self) -> bool {
        (0..=MAX_CELL).contains(&self.min_x)
            && (self.min_x..=MAX_CELL).contains(&self.max_x)
            && (0..=MAX_CELL).contains(&self.min_z)
            && (self.min_z..=MAX_CELL).contains(&self.max_z)
            && self.max_x - self.min_x < MAX_SPAN
            && self.max_z - self.min_z < MAX_SPAN
    }

    fn contains(self, (x, z): Cell) -> bool {
        (self.min_x..=self.max_x).contains(&x) && (self.min_z..=self.max_z).contains(&z)
    }

    fn center(self) -> Cell {
        ((self.min_x + self.max_x) / 2, (self.min_z + self.max_z) / 2)
    }

    fn chunk_distance(self, (x, z): Cell, (cx, cz): Cell) -> i64 {
        let west = self.min_x.max(x * CHUNK);
        let east = self.max_x.min((x + 1) * CHUNK - 1);
        let south = self.min_z.max(z * CHUNK);
        let north = self.max_z.min((z + 1) * CHUNK - 1);
        // Include both odd- and even-row X extents for a safe lower bound.
        let dx2 = (2 * cx).clamp(2 * west, 2 * east + 1) - 2 * cx;
        let dz = cz.clamp(south, north) - cz;
        distance_squared(dx2, dz)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RoadQuery {
    min_x: i32,
    min_z: i32,
    max_x: i32,
    max_z: i32,
    visible_min_x: Option<i32>,
    visible_min_z: Option<i32>,
    visible_max_x: Option<i32>,
    visible_max_z: Option<i32>,
    center_x: Option<i32>,
    center_z: Option<i32>,
    #[serde(default)]
    overview: bool,
    regions: Option<String>,
}

impl RoadQuery {
    fn viewports(&self) -> Option<(Viewport, Viewport, Cell)> {
        let bounds = Viewport {
            min_x: self.min_x,
            min_z: self.min_z,
            max_x: self.max_x,
            max_z: self.max_z,
        };
        if !bounds.valid() {
            return None;
        }
        let visible = match (
            self.visible_min_x,
            self.visible_min_z,
            self.visible_max_x,
            self.visible_max_z,
        ) {
            (None, None, None, None) => bounds,
            (Some(min_x), Some(min_z), Some(max_x), Some(max_z))
                if min_x <= max_x
                    && min_z <= max_z
                    && bounds.contains((min_x, min_z))
                    && bounds.contains((max_x, max_z)) =>
            {
                Viewport {
                    min_x,
                    min_z,
                    max_x,
                    max_z,
                }
            }
            _ => return None,
        };
        let center = match (self.center_x, self.center_z) {
            (None, None) => visible.center(),
            (Some(x), Some(z)) if visible.contains((x, z)) => (x, z),
            _ => return None,
        };
        Some((bounds, visible, center))
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Roads {
    // Horizontal same-material runs: [first X, last X (inclusive), Z, tile type ID].
    runs: Vec<(i32, i32, i32, i32)>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    tiers: HashMap<i32, i32>,
    truncated: bool,
    visible_only: bool,
    scale: i32,
}

impl Roads {
    fn new(cells: HashMap<Cell, i32>, truncated: bool) -> Self {
        let mut cells: Vec<_> = cells.into_iter().map(|((x, z), id)| (z, x, id)).collect();
        cells.sort_unstable();
        let mut runs: Vec<(i32, i32, i32, i32)> = Vec::new();
        for (z, x, tile_type_id) in cells.into_iter().take(MAX_RESULTS) {
            if let Some(last) = runs.last_mut()
                && last.2 == z
                && last.1 + 1 == x
                && last.3 == tile_type_id
            {
                last.1 = x;
            } else {
                runs.push((x, x, z, tile_type_id));
            }
        }
        Self {
            runs,
            tiers: HashMap::new(),
            truncated,
            visible_only: false,
            scale: 1,
        }
    }
}

pub(crate) async fn get(
    State(state): State<AppState>,
    Query(query): Query<RoadQuery>,
) -> Result<impl IntoResponse, StatusCode> {
    let (bounds, visible, center) = query.viewports().ok_or(StatusCode::BAD_REQUEST)?;
    let filter = RegionFilter::parse(query.regions.as_deref())?;
    let body = state
        .atlas_roads
        .render(RoadView {
            bounds,
            visible,
            center,
            overview: query.overview,
            filter,
        })
        .await?;
    Ok((
        [
            (header::CACHE_CONTROL, "public, max-age=15"),
            (header::CONTENT_TYPE, "application/json"),
        ],
        body,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    impl RegionRoads {
        fn paved_cell(&mut self, id: u64) -> Option<Cell> {
            self.paved.get_mut(id).unwrap().cell(id, &self.wide_cells)
        }

        fn count(&self, cell: Cell, id: i32) -> u32 {
            match self.type_slot(id) {
                Some(slot) => self.chunks.count(cell, slot),
                None => self.wide_chunks.count(cell, id),
            }
        }
    }

    #[tokio::test]
    async fn cached_views_follow_readiness_live_edits_tiers_and_disconnect() {
        let atlas = Arc::new(AtlasRoads::default());
        let bounds = Viewport {
            min_x: 0,
            min_z: 0,
            max_x: 200,
            max_z: 200,
        };
        let view = || RoadView {
            bounds,
            visible: bounds,
            center: bounds.center(),
            overview: false,
            filter: RegionFilter::default(),
        };
        atlas.regions.write().insert(7, RegionRoads::default());
        atlas.update(7, |r| {
            r.load_locations([surface_location(1)].iter());
            r.load_paving([paving(1)].iter());
        });
        let empty = atlas.render(view()).await.unwrap();
        let initial = atlas.views.read().generation;
        atlas.ready(7);
        atlas.views.write().insert(initial, view(), empty.clone());
        let first = atlas.render(view()).await.unwrap();
        assert_ne!(first, empty);
        atlas.update(7, |r| r.set_location(100, Some((8, 8))));
        assert_eq!(atlas.render(view()).await.unwrap().as_ptr(), first.as_ptr());
        let mut other = view();
        other.filter = RegionFilter::parse(Some("8")).unwrap();
        assert_eq!(atlas.render(other).await.unwrap(), empty);
        atlas.set_tier(11, Some(4));
        let tiered = atlas.render(view()).await.unwrap();
        assert_ne!(tiered, first);
        atlas.replace_tiers([]);
        assert_eq!(atlas.render(view()).await.unwrap(), first);
        atlas.update(7, |r| r.set_location(1, Some((91, 4))));
        assert_ne!(atlas.render(view()).await.unwrap(), first);
        atlas.update(7, |r| r.set_paved(1, None));
        assert_eq!(atlas.render(view()).await.unwrap(), empty);
        atlas.update(7, |r| r.set_paved(100, Some(4)));
        assert_ne!(atlas.render(view()).await.unwrap(), empty);
        atlas.invalidate(7);
        assert_eq!(atlas.render(view()).await.unwrap(), empty);
    }

    fn surface_location(entity_id: u64) -> LocationState {
        LocationState {
            entity_id,
            chunk_index: 0,
            x: 96,
            z: 5,
            dimension: 1,
        }
    }

    fn paving(entity_id: u64) -> PavedTileState {
        PavedTileState {
            entity_id,
            tile_type_id: 11,
            related_entity_id: 0,
        }
    }

    #[test]
    fn compact_paving_keeps_full_ids_and_edits_across_page_boundaries() {
        assert_eq!(size_of::<(u16, Paving)>(), 8);
        let ids = [0, (1 << 16) - 1, 1 << 16, 1 << 48, u64::MAX];
        let mut r = RegionRoads {
            subscription_applied: true,
            ..Default::default()
        };
        r.load_locations(ids.map(surface_location).iter());
        r.load_paving(ids.map(paving).iter());
        assert_eq!(r.count((96, 5), 11), 5);
        for id in ids {
            assert_eq!(r.paved_cell(id), Some((96, 5)));
            r.set_location(id, Some((i32::MIN, 5)));
            r.set_paved(id, Some(i32::MAX));
            assert_eq!(r.paved_cell(id), Some((i32::MIN, 5)));
            r.set_paved(id, None);
            assert!(r.wide_cells.is_empty());
        }
        assert!(r.chunks.by_chunk.is_empty());
        r.set_location(u64::MAX, Some((0, 0)));
        r.set_paved(u64::MAX, Some(-10));
        assert_eq!(r.count((0, 0), -10), 1);
    }

    #[test]
    fn compact_paving_preserves_escaped_types_on_snapshot_and_live_changes() {
        let mut r = RegionRoads {
            subscription_applied: true,
            ..Default::default()
        };
        r.types.extend(0..=i32::from(u16::MAX));
        let tile = |id, material| PavedTileState {
            tile_type_id: material,
            ..paving(id)
        };
        r.load_paving(
            [
                tile(1, i32::MIN),
                tile(2, i32::MAX),
                tile(2, 0),
                tile(3, -1),
            ]
            .iter(),
        );
        r.load_locations([1, 2].map(surface_location).iter());
        assert_eq!(r.wide_types.len(), 2);
        assert_eq!(r.count((96, 5), i32::MIN), 1);
        assert_eq!(r.count((96, 5), 0), 1);
        r.set_paved(3, None); // Unlocated material must also be released.
        r.set_paved(1, Some(i32::MAX));
        assert_eq!(r.count((96, 5), i32::MAX), 1);
        r.set_location(1, Some((-1, -1)));
        r.set_paved(1, Some(0));
        assert_eq!(r.count((-1, -1), 0), 1);
        assert!(r.wide_types.is_empty());
        assert!(r.wide_chunks.by_chunk.is_empty());
    }

    #[test]
    fn initial_join_in_either_order_keeps_overlaps_beyond_the_live_window() {
        let locations: Vec<_> = (0..=MAX_PENDING as u64).map(surface_location).collect();
        let related = PavedTileState {
            related_entity_id: 42,
            ..paving(1)
        };
        let tiles = [paving(0), related, paving(MAX_PENDING as u64)];
        let cell = (96, 5);
        for locations_first in [true, false] {
            let mut r = RegionRoads::default();
            if locations_first {
                r.load_locations(locations.iter());
                assert!(r.pending.is_empty());
                r.load_paving(tiles.iter());
            } else {
                r.load_paving(tiles.iter());
                r.load_locations(locations.iter());
            }
            assert!(!r.ready);
            assert_eq!(r.staged.capacity(), 0);
            assert_eq!(r.initial_locations.capacity(), 0);
            assert!(r.paved.get_mut(1).is_none());
            assert_eq!(r.count(cell, 11), 2);
            r.subscription_applied = true;
            r.finish_initial();
            assert!(r.ready);
            r.set_paved(0, None);
            assert_eq!(r.count(cell, 11), 1);
            r.set_paved(2, Some(11)); // a discarded snapshot location
            assert_eq!(r.paved_cell(2), None);
        }
    }

    #[test]
    fn snapshot_counts_only_the_final_location_of_each_paved_entity() {
        let tiles = [paving(1), paving(2)];
        let old = LocationState {
            x: i32::MIN,
            ..surface_location(1)
        };
        let locations = [
            old,
            surface_location(1),
            surface_location(2),
            surface_location(2),
        ];
        for locations_first in [true, false] {
            let mut r = RegionRoads {
                subscription_applied: true,
                ..Default::default()
            };
            if locations_first {
                r.load_locations(locations.iter());
                r.load_paving(tiles.iter());
            } else {
                r.load_paving(tiles.iter());
                r.load_locations(locations.iter());
            }
            assert!(r.ready);
            assert!(r.wide_cells.is_empty());
            assert_eq!(r.chunks.by_chunk.len(), 1);
            assert_eq!(r.count((96, 5), 11), 2);
            r.set_location(2, None);
            r.set_paved(1, None);
            assert!(r.chunks.by_chunk.is_empty());
        }
    }

    #[test]
    fn changes_between_location_and_paving_snapshots_override_staged_rows() {
        let mut r = RegionRoads {
            subscription_applied: true,
            ..Default::default()
        };
        r.load_locations([1, 2, 3, 4].map(surface_location).iter());
        r.set_location(1, Some((-1, -1)));
        r.set_location(2, None);
        r.set_paved(3, None);
        r.set_paved(4, Some(99));
        r.load_paving([1, 2, 3, 4].map(paving).iter());
        assert!(r.ready);
        assert_eq!(r.paved_cell(1), Some((-1, -1)));
        assert_eq!(r.paved_cell(2), None);
        assert_eq!(r.paved_cell(3), None);
        assert_eq!(r.count((96, 5), 11), 1);
        assert_eq!(r.cells_in_chunk((1, 0)).count(), 1);
        assert!(r.initial_locations.is_empty());
    }

    #[test]
    fn escaped_locations_survive_moves_and_are_cleared_on_delete() {
        let id = u64::MAX;
        let mut r = RegionRoads {
            ready: true,
            ..Default::default()
        };
        r.set_location(id, Some((-1, -1)));
        r.set_paved(id, Some(i32::MIN));
        assert_eq!(r.paved_cell(id), Some((-1, -1)));
        r.set_paved(id, Some(i32::MAX));
        assert_eq!(r.count((-1, -1), i32::MAX), 1);
        for cell in [
            (i32::MIN, i32::MAX),
            (i32::MAX, i32::MIN),
            (-97, -96),
            (i32::from(i16::MIN), i32::from(i16::MAX)),
        ] {
            r.set_location(id, Some(cell));
            r.set_location(id, Some(cell));
            assert_eq!(r.paved_cell(id), Some(cell));
            assert_eq!(r.chunks.by_chunk.len(), 1);
            assert_eq!(r.count(cell, i32::MAX), 1);
            assert_eq!(r.cells_in_chunk(chunk(cell)).next(), Some((cell, i32::MAX)));
        }
        assert!(r.wide_cells.is_empty());
        r.set_location(id, Some((-1, -1)));
        r.set_location(id, None);
        assert_eq!(r.paved_cell(id), None);
        r.set_location(id, Some((0, 32_768)));
        r.set_paved(id, None);
        r.set_paved(id, Some(11));
        assert_eq!(r.paved_cell(id), None);
        assert!(r.wide_cells.is_empty());
        assert!(r.chunks.by_chunk.is_empty());
    }

    #[test]
    fn full_type_dictionary_keeps_overflow_materials_distinct_on_live_edits() {
        let atlas = AtlasRoads::default();
        let mut r = RegionRoads {
            ready: true,
            ..Default::default()
        };
        let last = i32::from(u16::MAX);
        for material in 0..=last {
            r.add_cell((0, 0), material);
        }
        let cell = (40_000, 95);
        for (id, material) in [(1, last), (2, i32::MIN), (3, i32::MIN), (4, i32::MAX)] {
            r.set_paved(id, Some(material));
            r.set_location(id, Some(cell));
        }
        assert_eq!(r.count(cell, i32::MIN), 2);
        r.set_paved(2, None);
        atlas.regions.write().insert(7, r);
        let bounds = Viewport {
            min_x: cell.0,
            max_x: cell.0,
            min_z: cell.1,
            max_z: cell.1,
        };
        let check = |material| {
            assert_eq!(
                atlas.planner_paving(7, &[cell].into_iter().collect()),
                Some(HashMap::from([(cell, material)]))
            );
            assert_eq!(
                atlas.viewport(bounds, bounds, cell, false).runs,
                [(cell.0, cell.0, cell.1, material)]
            );
        };
        check(i32::MIN);
        atlas.update(7, |r| r.set_paved(3, Some(last)));
        check(last);
        atlas.update(7, |r| {
            r.set_paved(1, None);
            r.set_location(3, None);
        });
        check(i32::MAX);
        atlas.update(7, |r| {
            r.set_paved(4, None);
            assert!(r.wide_chunks.by_chunk.is_empty());
            assert_eq!(r.cells_in_chunk(chunk(cell)).count(), 0);
        });
    }

    #[test]
    fn overlap_counts_exceed_the_compact_key_range() {
        let mut r = RegionRoads::default();
        for _ in 0..=u16::MAX {
            r.add_cell((95, 95), 11);
        }
        assert_eq!(r.count((95, 95), 11), 65_536);
        r.remove_cell((95, 95), 11);
        assert_eq!(r.count((95, 95), 11), 65_535);
    }

    #[test]
    fn live_locations_evict_the_oldest_unmatched_row() {
        let mut r = RegionRoads {
            subscription_applied: true,
            ..Default::default()
        };
        r.load_paving([].iter());
        r.load_locations([].iter());
        for id in 0..MAX_PENDING as u64 {
            r.set_location(id, Some((96, 5)));
        }
        // Removing a middle entry must not move the newest entry ahead
        // of older ones. Updating a location keeps its original age.
        r.set_location(0, Some((10, 5)));
        r.set_location(2, None);
        for id in MAX_PENDING as u64..MAX_PENDING as u64 + 4 {
            r.set_location(id, Some((96, 5)));
        }
        assert_eq!(r.pending.len(), MAX_PENDING);
        for id in 0..=3 {
            r.set_paved(id, Some(11));
            assert_eq!(r.paved_cell(id), None);
        }
        for id in [4, MAX_PENDING as u64 - 1] {
            r.set_paved(id, Some(11));
            assert_eq!(r.paved_cell(id), Some((96, 5)));
        }
    }

    #[test]
    fn early_changes_and_reconnect_do_not_resurrect_staged_locations() {
        let atlas = AtlasRoads::default();
        atlas.regions.write().insert(7, RegionRoads::default());
        atlas.update(7, |r| r.load_locations([surface_location(1)].iter()));
        atlas.invalidate(7);
        atlas.update(7, |r| r.load_paving([paving(1)].iter()));
        assert!(atlas.regions.read().is_empty());

        atlas.regions.write().insert(7, RegionRoads::default());
        atlas.update(7, |r| {
            r.set_paved(2, Some(15));
            r.load_locations([2, 3, 4].map(surface_location).iter());
            r.set_location(3, None);
            r.set_paved(4, None);
            r.set_location(5, Some((1, 2)));
            r.set_location(5, Some((2, 3)));
            assert!(!r.ready);
            r.load_paving([1, 2, 3, 4, 5].map(paving).iter());
            assert!(!r.ready);
        });
        atlas.ready(7);
        atlas.update(7, |r| {
            assert!(r.ready);
            assert_eq!(r.paved_cell(1), None);
            assert_eq!(r.paved_cell(3), None);
            assert_eq!(r.paved_cell(4), None);
            assert_eq!(r.paved_cell(5), Some((2, 3)));
            assert_eq!(r.cells_in_chunk((1, 0)).count(), 1);
            assert_eq!(r.count((96, 5), 11), 1);
        });
    }

    #[test]
    fn large_prefetch_falls_back_to_the_visible_area_without_truncating_it() {
        let atlas = AtlasRoads::default();
        let mut region = RegionRoads {
            ready: true,
            ..Default::default()
        };
        for x in 0..200 {
            for z in 0..100 {
                region.add_cell((x, z), 11);
            }
        }
        atlas.regions.write().insert(7, region);
        let bounds = Viewport {
            min_x: 0,
            min_z: 0,
            max_x: 199,
            max_z: 99,
        };
        let visible = Viewport {
            min_x: 100,
            min_z: 99,
            ..bounds
        };
        let padded = atlas.viewport(bounds, bounds, bounds.center(), false);
        assert!(padded.truncated);
        assert!(!padded.visible_only);
        let result = atlas.viewport(bounds, visible, visible.center(), true);
        assert!(result.visible_only);
        assert!(!result.truncated);
        assert_eq!(result.runs, [(100, 199, 99, 11)]);
    }

    #[test]
    fn planner_surroundings_preserve_farm_and_road_materials_outside_claim_across_chunks() {
        let atlas = AtlasRoads::default();
        let claim = [(95, 95)].into_iter().collect();
        let query = || atlas.planner_surroundings(14, (95, 95), (97, 96), &claim);
        assert!(query().is_none());
        let mut region = RegionRoads {
            ready: true,
            ..Default::default()
        };
        for cell in [(95, 95), (96, 95), (94, 95), (98, 96), (97, 97)] {
            region.add_cell(cell, 10);
        }
        region.add_cell((97, 96), 353777737);
        atlas.regions.write().insert(14, region);
        assert_eq!(
            query().unwrap(),
            HashMap::from([((96, 95), 10), ((97, 96), 353777737)])
        );
    }

    #[test]
    fn capped_paving_keeps_the_nearest_tiles_across_chunks() {
        let atlas = AtlasRoads::default();
        let mut region = RegionRoads {
            ready: true,
            ..Default::default()
        };
        let mut cells = Vec::new();
        for x in 0..320 {
            for z in 0..175 {
                if (x + 5 * z) % 7 == 0 {
                    continue;
                }
                cells.push((x, z));
                region.add_cell((x, z), 11);
            }
        }
        atlas.regions.write().insert(7, region);
        let bounds = Viewport {
            min_x: 10,
            min_z: 8,
            max_x: 299,
            max_z: 155,
        };
        let center = (246, 130);
        let roads = atlas.viewport(bounds, bounds, center, false);
        assert!(roads.truncated);
        let mut actual: Vec<_> = roads
            .runs
            .into_iter()
            .flat_map(|(west, east, z, _)| (west..=east).map(move |x| (x, z)))
            .collect();
        let mut expected = cells
            .into_iter()
            .filter(|&c| bounds.contains(c))
            .collect::<Vec<_>>();
        expected.sort_unstable_by_key(|&c| tile_rank(c, center));
        expected.truncate(MAX_RESULTS);
        expected.sort_unstable();
        actual.sort_unstable();
        assert_eq!(actual, expected);
    }

    #[test]
    fn overview_keeps_distant_roads_when_a_dense_center_exceeds_the_tile_limit() {
        let atlas = AtlasRoads::default();
        let mut region = RegionRoads {
            ready: true,
            ..Default::default()
        };
        for x in 100..400 {
            for z in 100..400 {
                region.add_cell((x, z), 11);
            }
        }
        let distant = [(5, 6), (703, 570)];
        for cell in distant {
            region.add_cell(cell, 7);
        }
        atlas.regions.write().insert(7, region);
        let bounds = Viewport {
            min_x: 0,
            min_z: 0,
            max_x: 749,
            max_z: 599,
        };
        let roads = atlas.viewport(bounds, bounds, bounds.center(), true);
        assert_eq!(roads.scale, 4);
        assert!(!roads.truncated);
        assert!(
            roads
                .runs
                .iter()
                .map(|(x1, x2, _, _)| (x2 - x1 + 1) as usize)
                .sum::<usize>()
                <= MAX_RESULTS
        );
        for (x, z) in distant {
            let (bx, bz) = (x / roads.scale, z / roads.scale);
            assert!(
                roads
                    .runs
                    .iter()
                    .any(|&(west, east, z, id)| (west..=east).contains(&bx) && z == bz && id == 7)
            );
        }
    }

    #[test]
    fn visible_area_must_be_complete_and_inside_the_prefetch_bounds() {
        let viewports = |max_x, max_z: Option<i32>| {
            serde_json::from_value::<RoadQuery>(serde_json::json!({
                "minX": 0, "minZ": 0, "maxX": 180, "maxZ": 180,
                "visibleMinX": 100, "visibleMinZ": 100,
                "visibleMaxX": max_x, "visibleMaxZ": max_z,
            }))
            .unwrap()
            .viewports()
        };
        assert!(viewports(160, Some(160)).is_some());
        assert!(viewports(190, Some(160)).is_none());
        assert!(viewports(160, None).is_none());
    }

    #[test]
    fn sends_only_tiers_for_tile_types_in_the_response() {
        let atlas = AtlasRoads::default();
        atlas.replace_tiers([(7, 2), (-21, 9), (30, 10)]);
        let runs = || {
            Roads::new(
                HashMap::from([((1, 2), 7), ((2, 2), -21), ((3, 2), 11)]),
                false,
            )
        };
        let described = atlas.describe(runs());
        assert_eq!(described.tiers, HashMap::from([(7, 2), (-21, 9)]));
        atlas.set_tier(7, Some(4));
        atlas.set_tier(-21, None);
        assert_eq!(atlas.describe(runs()).tiers, HashMap::from([(7, 4)]));
    }

    #[test]
    fn omitted_road_tables_release_staging_and_switch_to_bounded_live_joins() {
        for indexed in [false, true] {
            let atlas = AtlasRoads::default();
            let mut r = RegionRoads::default();
            r.load_locations([surface_location(1)].iter());
            if indexed {
                r.set_location(2, Some((3, 4)));
                assert!(r.initial_locations.capacity() > 0);
            } else {
                assert!(r.staged.capacity() > 0);
            }
            atlas.regions.write().insert(7, r);
            atlas.ready(7);
            atlas.update(7, |r| {
                assert!(r.ready);
                assert_eq!(r.staged.capacity(), 0);
                assert_eq!(r.initial_locations.capacity(), 0);
                for id in 0..=MAX_PENDING as u64 {
                    r.set_location(id, Some((1, 2)));
                }
                assert_eq!(r.pending.len(), MAX_PENDING);
                r.set_paved(1, Some(11));
                assert_eq!(r.paved_cell(1), Some((1, 2)));
            });
        }
        let atlas = AtlasRoads::default();
        let mut r = RegionRoads::default();
        r.load_paving([paving(1)].iter());
        atlas.regions.write().insert(7, r);
        atlas.ready(7);
        atlas.update(7, |r| {
            assert!(r.ready);
            r.set_location(1, Some((1, 2)));
            assert_eq!(r.count((1, 2), 11), 1);
        });
    }

    #[test]
    fn joins_both_orders_and_removes_pavement_without_erasing_overlapping_cells() {
        let atlas = AtlasRoads::default();
        atlas.regions.write().insert(7, RegionRoads::default());
        atlas.update(7, |r| {
            r.set_location(1, Some((96, 5)));
            r.set_paved(1, Some(11));
            r.set_paved(2, Some(11));
            r.set_location(2, Some((95, 5)));
            r.set_paved(3, Some(15));
            r.set_location(3, Some((95, 5)));
            r.set_location(4, Some((97, 5))); // location without a paving row
            r.set_paved(5, Some(11));
            r.set_location(5, Some((90, 5))); // outside the query
        });
        let bounds = Viewport {
            min_x: 95,
            max_x: 97,
            min_z: 0,
            max_z: 25,
        };
        assert!(
            atlas
                .viewport(bounds, bounds, bounds.center(), false)
                .runs
                .is_empty()
        );
        atlas.ready(7);
        assert_eq!(
            atlas.viewport(bounds, bounds, bounds.center(), false).runs,
            [(95, 96, 5, 11)]
        );
        // Updating an existing tile's material splits an otherwise contiguous run.
        atlas.update(7, |r| r.set_paved(1, Some(17)));
        assert_eq!(
            atlas.viewport(bounds, bounds, bounds.center(), false).runs,
            [(95, 95, 5, 11), (96, 96, 5, 17)]
        );
        atlas.update(7, |r| {
            r.set_location(2, None);
        });
        assert_eq!(
            atlas.viewport(bounds, bounds, bounds.center(), false).runs,
            [(95, 95, 5, 15), (96, 96, 5, 17)]
        );
        atlas.update(7, |r| {
            r.set_paved(3, None);
            r.set_location(6, Some((97, 5)));
            r.set_paved(6, Some(-91));
            r.set_paved(1, None);
        });
        assert_eq!(
            atlas.viewport(bounds, bounds, bounds.center(), false).runs,
            [(97, 97, 5, -91)]
        );
        atlas.invalidate(7);
        assert!(
            atlas
                .viewport(bounds, bounds, bounds.center(), false)
                .runs
                .is_empty()
        );
    }
}
