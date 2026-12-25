use crate::compact::{Column, EntityIds, pack_blocks};
use game_module::module_bindings::LocationState;

// At most 128 KiB of SDK rows per block. This is a storage boundary only:
// duplicates on either side must still coalesce in the same worker batch.
pub(super) const BLOCK_ROWS: usize = 4096;

pub(crate) struct Snapshot(Vec<Block>);

struct Block {
    ids: EntityIds,
    chunks: Column<u32, u64>,
    xs: Column<i16, i32>,
    zs: Column<i16, i32>,
    dimensions: Column<u16, u32>,
}

impl Snapshot {
    pub(super) fn len(&self) -> usize {
        self.0.iter().map(|block| block.ids.len()).sum()
    }

    pub(super) fn new(data: Vec<LocationState>) -> Self {
        Self(pack_blocks(data, BLOCK_ROWS, |rows| Block {
            ids: EntityIds::new(rows.iter().map(|row| row.entity_id)),
            chunks: Column::new(rows.iter().map(|row| row.chunk_index)),
            xs: Column::new(rows.iter().map(|row| row.x)),
            zs: Column::new(rows.iter().map(|row| row.z)),
            dimensions: Column::new(rows.iter().map(|row| row.dimension)),
        }))
    }

    pub(super) fn into_rows(self) -> impl Iterator<Item = LocationState> + Send {
        self.0.into_iter().flat_map(|block| {
            block
                .ids
                .decode()
                .enumerate()
                .map(move |(i, entity_id)| LocationState {
                    entity_id,
                    chunk_index: block.chunks.get(i),
                    x: block.xs.get(i),
                    z: block.zs.get(i),
                    dimension: block.dimensions.get(i),
                })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Message, SpacetimeUpdateMessages};
    use super::*;

    fn row(id: u64) -> LocationState {
        LocationState {
            entity_id: id,
            chunk_index: u64::from(u32::MAX),
            x: i32::from(i16::MIN),
            z: i32::from(i16::MAX),
            dimension: u32::from(u16::MAX),
        }
    }

    #[test]
    fn queued_size_tracks_checked_id_width_and_omits_old_live_row() {
        assert!(size_of::<Message>() < size_of::<SpacetimeUpdateMessages<LocationState>>());
        for (first_id, width) in [(0, 14), (u64::MAX, 18)] {
            let mut rows: Vec<_> = (0..BLOCK_ROWS as u64).map(row).collect();
            rows[0].entity_id = first_id;
            rows[0].chunk_index = 0;
            rows[0].x = 0;
            rows[0].z = 0;
            rows[0].dimension = 1;
            let snapshot = Snapshot::new(rows.clone());
            assert_eq!(snapshot.len(), rows.len());
            let [block] = snapshot.0.as_slice() else {
                panic!("expected one compact block");
            };
            let bytes = block.ids.bytes()
                + block.chunks.bytes()
                + block.xs.bytes()
                + block.zs.bytes()
                + block.dimensions.bytes();
            assert_eq!(bytes, width * BLOCK_ROWS);
            assert!(bytes + size_of::<Block>() + size_of::<Message>() < (width + 1) * BLOCK_ROWS);
            assert!(snapshot.into_rows().eq(rows));
        }
    }

    #[test]
    fn mixed_width_blocks_round_trip_in_order_with_duplicate_ids() {
        let mut rows: Vec<_> = (0..(2 * BLOCK_ROWS + 2) as u64).map(row).collect();
        rows[BLOCK_ROWS - 1].x = i32::MIN;
        rows[BLOCK_ROWS].entity_id = rows[BLOCK_ROWS - 1].entity_id;
        rows[BLOCK_ROWS].z = i32::MAX;
        rows[BLOCK_ROWS + 1].dimension = u32::MAX;
        rows[2 * BLOCK_ROWS].chunk_index = u64::MAX;
        let snapshot = Snapshot::new(rows.clone());
        let [first, second, last] = snapshot.0.as_slice() else {
            panic!("expected two full blocks and a tail");
        };
        assert_eq!(first.xs.bytes(), 4 * BLOCK_ROWS);
        assert_eq!(first.zs.bytes(), 0);
        assert_eq!(second.xs.bytes(), 0);
        assert_eq!(second.zs.bytes(), 4 * BLOCK_ROWS);
        assert_eq!(second.dimensions.bytes(), 4 * BLOCK_ROWS);
        assert_eq!(last.chunks.bytes(), 16);
        assert!(snapshot.into_rows().eq(rows));
    }
}
