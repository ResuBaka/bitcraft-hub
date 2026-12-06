use super::raster::{CELLS, CHUNK, CHUNK_LIMIT, Chunk, Coord, HEX_X, HEX_Z, offset_cell};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap, hash_map::Entry},
    fs::File,
    io::{self, BufWriter, Read, Seek, SeekFrom, Write},
    path::Path,
};

pub(super) const TERRAIN_FILE: &str = "routing-v1.bin";
const INDEX_BYTES: usize = (CHUNK_LIMIT * CHUNK_LIMIT * 4) as usize;
const CELL_BYTES: usize = 5;
const CHUNK_BYTES: usize = CELLS * CELL_BYTES;
const SEARCH_LIMIT: usize = 300_000;
const SWIM_DEPTH: i32 = 5;
const MAX_WATER_DEPTH: i32 = 100;
const MAX_CLIMB: i32 = 6;
const MAX_WATER_STEP: i32 = 2;
const GROUND_SPEED: f64 = 18.;
type Point = [f64; 2];

fn index_offset((x, z): Coord) -> usize {
    ((z * CHUNK_LIMIT + x) * 4) as usize
}

// The fixed index maps chunk coordinates to one-based slots. Missing regions
// take no chunk storage, and each request loads only the chunks it explores.
pub(super) fn write_terrain(root: &Path, chunks: &HashMap<Coord, Chunk>) -> io::Result<()> {
    let mut index = vec![0; INDEX_BYTES];
    let mut file = BufWriter::new(File::create(root.join(TERRAIN_FILE))?);
    file.seek(SeekFrom::Start(INDEX_BYTES as u64))?;
    let mut bytes = [0; CHUNK_BYTES];
    for (slot, (&coord, chunk)) in chunks.iter().enumerate() {
        let offset = index_offset(coord);
        index[offset..offset + 4].copy_from_slice(&(slot as u32 + 1).to_le_bytes());
        for (i, cell) in bytes.chunks_exact_mut(CELL_BYTES).enumerate() {
            cell[..2].copy_from_slice(&chunk.elevations[i].to_le_bytes());
            cell[2..4].copy_from_slice(&chunk.water[i].to_le_bytes());
            cell[4] = chunk.water_types[i];
        }
        file.write_all(&bytes)?;
    }
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&index)?;
    file.flush()
}

#[derive(Clone, Copy)]
struct Cell {
    elevation: i32,
    water: i32,
    water_type: u8,
}

impl Cell {
    fn depth(self) -> i32 {
        (self.water - self.elevation).max(0)
    }

    fn swimming(self) -> bool {
        self.depth() >= SWIM_DEPTH
    }

    fn surface(self) -> i32 {
        if self.swimming() {
            self.water
        } else {
            self.elevation
        }
    }

    // BitCraftPublic: Parameters_Params.asset and MovementSpeed.cs.
    fn speed(self) -> f64 {
        if !self.swimming() {
            return GROUND_SPEED;
        }
        match self.water_type {
            3 | 4 => 9., // Ocean, OceanBiome
            _ => 11.,    // Lake, River, Swamp (also the fallback for unknown water)
        }
    }

    fn time_to(self, next: Self) -> Option<u32> {
        // WorldPathFinder.cs and Pathfinding_Player.asset allow smaller
        // water-level changes than climbs between player surface elevations.
        let delta = next.surface() - self.surface();
        let too_steep = if self.depth() > 0 && next.depth() > 0 {
            (next.water - self.water).abs() > MAX_WATER_STEP
        } else {
            delta.abs() > MAX_CLIMB
        };
        if too_steep || next.depth() > MAX_WATER_DEPTH {
            return None;
        }

        // Split each center-to-center movement between the two surfaces.
        // Approximate transition overhead from MoveAnimator.cs.
        let transition = match (self.swimming(), next.swimming()) {
            (false, true) if delta <= -3 => 25. / 24.,
            (false, true) => 19. / 24.,
            (true, false) if next.depth() == 0 => 19. / 24.,
            (false, false) if delta.abs() == 2 => 0.5,
            (false, false) if delta.abs() > 2 => 0.75,
            _ => 0.,
        };
        let meters = HEX_X.hypot(f64::from(delta));
        Some(
            ((meters / 2. * (1. / self.speed() + 1. / next.speed()) + transition) * 1000.).round()
                as u32,
        )
    }
}

struct Terrain {
    file: File,
    chunks: HashMap<Coord, Option<Box<[u8; CHUNK_BYTES]>>>,
}

impl Terrain {
    fn read_chunk(file: &mut File, coord: Coord) -> io::Result<Option<Box<[u8; CHUNK_BYTES]>>> {
        file.seek(SeekFrom::Start(index_offset(coord) as u64))?;
        let mut slot = [0; 4];
        file.read_exact(&mut slot)?;
        let Some(slot) = u32::from_le_bytes(slot).checked_sub(1) else {
            return Ok(None);
        };
        file.seek(SeekFrom::Start(
            INDEX_BYTES as u64 + u64::from(slot) * CHUNK_BYTES as u64,
        ))?;
        let mut bytes = Box::new([0; CHUNK_BYTES]);
        file.read_exact(bytes.as_mut_slice())?;
        Ok(Some(bytes))
    }

    fn sample(&mut self, (x, z): Coord) -> io::Result<Option<Cell>> {
        let bounds = 0..CHUNK * CHUNK_LIMIT;
        if !bounds.contains(&x) || !bounds.contains(&z) {
            return Ok(None);
        }
        let coord = (x / CHUNK, z / CHUNK);
        let chunk = match self.chunks.entry(coord) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(Self::read_chunk(&mut self.file, coord)?),
        };
        Ok(chunk.as_ref().map(|bytes| {
            let i = ((z % CHUNK) * CHUNK + (x % CHUNK)) as usize * CELL_BYTES;
            Cell {
                elevation: i32::from(i16::from_le_bytes([bytes[i], bytes[i + 1]])),
                water: i32::from(i16::from_le_bytes([bytes[i + 2], bytes[i + 3]])),
                water_type: bytes[i + 4],
            }
        }))
    }
}

// BitCraft converts small offset tiles to axial coordinates, rounds each axial
// coordinate to the nearest third and converts the parent back to offset space.
fn parent_terrain_cell(x: i32, z: i32) -> Coord {
    let third = |v: i32| (v + 1).div_euclid(3);
    let row = third(z);
    (third(x - z / 2) + row / 2, row)
}

#[derive(Serialize)]
pub(crate) struct PlannerTerrain {
    // Each index is one planner hex, row-major. Zero means no atlas coverage;
    // other indices select a one-based [elevation, water depth] palette entry.
    samples: Vec<u32>,
    palette: Vec<[i32; 2]>,
}

pub(crate) fn planner_terrain(
    directory: &Path,
    left: i32,
    top: i32,
    cols: i32,
    rows: i32,
) -> anyhow::Result<PlannerTerrain> {
    let version = super::published_version(&directory.join("index.json"))?
        .ok_or_else(|| anyhow::anyhow!("No published atlas"))?;
    let mut terrain = Terrain {
        file: File::open(directory.join(version).join(TERRAIN_FILE))?,
        chunks: HashMap::new(),
    };
    let mut result = PlannerTerrain {
        samples: Vec::with_capacity((cols * rows) as usize),
        palette: Vec::new(),
    };
    let mut keys = HashMap::new();
    for row in 0..rows {
        for col in 0..cols {
            let sample = terrain.sample(parent_terrain_cell(left + col, -(top + row)))?;
            let key = sample.map_or(0, |cell| {
                let info = [cell.elevation, cell.depth()];
                *keys.entry(info).or_insert_with(|| {
                    result.palette.push(info);
                    result.palette.len() as u32
                })
            });
            result.samples.push(key);
        }
    }
    Ok(result)
}

#[derive(Deserialize)]
pub(super) struct Endpoints {
    x: f64,
    z: f64,
    to_x: f64,
    to_z: f64,
}

impl Endpoints {
    pub(super) fn valid(&self) -> bool {
        let bounds = -HEX_X..=(CHUNK * CHUNK_LIMIT) as f64 * HEX_X;
        [self.x, self.z, self.to_x, self.to_z]
            .into_iter()
            .all(|n| bounds.contains(&n))
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub(super) enum Route {
    Found {
        points: Vec<Point>,
        distance: f64,
        seconds: f64,
    },
    OutsideTerrain,
    BlockedEndpoint,
    NoRoute,
    SearchLimit,
}

pub(super) fn find(root: &Path, endpoints: Endpoints) -> io::Result<Route> {
    let mut terrain = Terrain {
        file: File::open(root.join(TERRAIN_FILE))?,
        chunks: HashMap::new(),
    };
    search(
        [endpoints.x, endpoints.z],
        [endpoints.to_x, endpoints.to_z],
        SEARCH_LIMIT,
        |coord| terrain.sample(coord),
    )
}

fn center((x, z): Coord) -> Point {
    [
        (f64::from(x) + f64::from(z % 2) / 2.) * HEX_X,
        f64::from(z) * HEX_Z,
    ]
}

fn neighbors((x, z): Coord) -> [Coord; 6] {
    let right = x + z % 2;
    [
        (x - 1, z),
        (x + 1, z),
        (right - 1, z - 1),
        (right, z - 1),
        (right - 1, z + 1),
        (right, z + 1),
    ]
}

fn axial((x, z): Coord) -> Coord {
    (x - z.div_euclid(2), z)
}

fn direction(from: Coord, to: Coord) -> Coord {
    let (a, b) = axial(from);
    let (c, d) = axial(to);
    (c - a, d - b)
}

fn steps_to(from: Coord, to: Coord) -> u32 {
    let (q, r) = direction(from, to);
    q.abs().max(r.abs()).max((q + r).abs()) as u32
}

fn distance(a: Point, b: Point) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

struct Step {
    parent: Coord,
    total_ms: u32,
    edge_ms: u32,
}

fn search(
    from: Point,
    to: Point,
    limit: usize,
    mut sample: impl FnMut(Coord) -> io::Result<Option<Cell>>,
) -> io::Result<Route> {
    let start = offset_cell(from[0], from[1] / HEX_Z);
    let end = offset_cell(to[0], to[1] / HEX_Z);
    let (Some(first), Some(last)) = (sample(start)?, sample(end)?) else {
        return Ok(Route::OutsideTerrain);
    };
    if first.depth() > MAX_WATER_DEPTH || last.depth() > MAX_WATER_DEPTH {
        return Ok(Route::BlockedEndpoint);
    }
    if start == end {
        let distance = distance(from, to);
        return Ok(Route::Found {
            points: vec![from, to],
            distance,
            seconds: distance / first.speed(),
        });
    }

    // Weighted A*: favor progress toward the goal on long routes. This is
    // intentionally approximate, and bounds work on disconnected terrain.
    let priority = |ms, steps| Reverse((ms + steps * 1150, steps, ms));
    let mut open = BinaryHeap::from([(priority(0, steps_to(start, end)), start)]);
    let mut steps = HashMap::from([(
        start,
        Step {
            parent: start,
            total_ms: 0,
            edge_ms: 0,
        },
    )]);
    let mut expanded = 0;
    while let Some((Reverse((_, _, elapsed)), here)) = open.pop() {
        if elapsed != steps[&here].total_ms {
            continue;
        }
        if here == end {
            let mut cursor = end;
            let mut path = vec![end];
            let mut travel_ms = 0;
            while cursor != start {
                let step = &steps[&cursor];
                cursor = step.parent;
                travel_ms += step.edge_ms;
                path.push(cursor);
            }
            let mut points = vec![from, center(start)];
            for cells in path.windows(3).rev() {
                if direction(cells[0], cells[1]) != direction(cells[1], cells[2]) {
                    points.push(center(cells[1]));
                }
            }
            points.extend([center(end), to]);
            points.dedup();
            let start_offset = distance(from, center(start));
            let end_offset = distance(to, center(end));
            return Ok(Route::Found {
                points,
                distance: start_offset + (path.len() - 1) as f64 * HEX_X + end_offset,
                seconds: f64::from(travel_ms) / 1000.
                    + start_offset / first.speed()
                    + end_offset / last.speed(),
            });
        }
        if expanded >= limit {
            return Ok(Route::SearchLimit);
        }
        expanded += 1;
        let Some(current) = sample(here)? else {
            continue;
        };
        for next in neighbors(here) {
            let Some(edge_ms) = sample(next)?.and_then(|cell| current.time_to(cell)) else {
                continue;
            };
            let total_ms = elapsed + edge_ms;
            if steps
                .get(&next)
                .is_some_and(|known| known.total_ms <= total_ms)
            {
                continue;
            }
            steps.insert(
                next,
                Step {
                    parent: here,
                    total_ms,
                    edge_ms,
                },
            );
            open.push((priority(total_ms, steps_to(next, end)), next));
        }
    }
    Ok(Route::NoRoute)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn planner_hexes_sample_their_parent_across_staggered_rows_and_chunk_edges() {
        for (x, z) in [(31, 31), (32, 32), (13, 101), (0, 2)] {
            let q = x - z / 2;
            for dr in -1..=1 {
                for dq in -1..=1 {
                    let small_row = 3 * z + dr;
                    let small_col = 3 * q + dq + small_row / 2;
                    assert_eq!(parent_terrain_cell(small_col, small_row), (x, z));
                }
            }
        }
    }

    fn land(elevation: i32) -> Cell {
        Cell {
            elevation,
            water: 0,
            water_type: 0,
        }
    }

    #[test]
    fn routes_around_a_cliff_instead_of_crossing_it() {
        let route = search(center((1, 2)), center((5, 2)), 100, |(x, z)| {
            Ok(((0..=6).contains(&x) && (0..=5).contains(&z))
                .then(|| land(if x == 3 && z <= 3 { 12 } else { 0 })))
        })
        .unwrap();
        let Route::Found {
            points,
            distance,
            seconds,
        } = route
        else {
            panic!("expected detour, got {route:?}");
        };
        assert!(points.iter().any(|point| point[1] >= 4. * HEX_Z));
        assert!(distance > 4. * HEX_X);
        assert!((seconds - distance / GROUND_SPEED).abs() < 0.01);
    }

    #[test]
    fn applies_swim_speeds_and_respects_water_and_cliff_limits() {
        let shore = land(0);
        let ocean = Cell {
            elevation: -10,
            water: 0,
            water_type: 3,
        };
        let lake = Cell {
            water_type: 1,
            ..ocean
        };
        assert!(ocean.time_to(ocean) > lake.time_to(lake));
        assert!(lake.time_to(lake) > shore.time_to(shore));
        assert!(shore.time_to(ocean).is_some());
        assert!(ocean.time_to(Cell { water: 3, ..ocean }).is_none());
        assert!(
            ocean
                .time_to(Cell {
                    elevation: -101,
                    ..ocean
                })
                .is_none()
        );
        assert!(shore.time_to(land(7)).is_none());
        assert!(shore.time_to(land(2)) > shore.time_to(shore));
    }

    #[test]
    fn distinguishes_missing_terrain_disconnected_routes_and_search_limits() {
        let islands = |coord| Ok([(1, 1), (10, 10)].contains(&coord).then(|| land(0)));
        let from = center((1, 1));
        let to = center((10, 10));
        assert!(matches!(
            search(from, center((9, 9)), 10, islands).unwrap(),
            Route::OutsideTerrain
        ));
        assert!(matches!(
            search(from, to, 10, islands).unwrap(),
            Route::NoRoute
        ));
        assert!(matches!(
            search(from, to, 1, |_| Ok(Some(land(0)))).unwrap(),
            Route::SearchLimit
        ));
    }
}
