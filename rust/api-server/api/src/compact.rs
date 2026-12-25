//! Lossless storage for large snapshots. Never infer the high bits of an
//! entity ID from the region: a single region may contain IDs from others.

/// Pack from the tail so the SDK allocation can be released progressively.
/// Shrink geometrically to bound copying even when the allocator has to move
/// the buffer. Restore the original order before putting the snapshot on a queue.
pub(crate) fn pack_blocks<T, B>(
    mut data: Vec<T>,
    block_rows: usize,
    pack: impl Fn(&[T]) -> B,
) -> Vec<B> {
    let mut blocks = Vec::with_capacity(data.len().div_ceil(block_rows));
    for start in (0..data.len()).step_by(block_rows).rev() {
        blocks.push(pack(&data[start..]));
        data.truncate(start);
        if start >= block_rows && start <= data.capacity() / 2 {
            data.shrink_to_fit();
        }
    }
    blocks.reverse();
    blocks
}

pub(crate) enum EntityIds {
    Relative { base: u64, offsets: Box<[u32]> },
    Full(Box<[u64]>),
}

/// One column of a snapshot block. The ID column supplies the row count.
/// A uniform column (e.g. dimension) needs no per-row allocation.
pub(crate) enum Column<N, W> {
    Constant(W),
    Narrow(Box<[N]>),
    Wide(Box<[W]>),
}

impl<N, W> Column<N, W>
where
    N: Copy + TryFrom<W>,
    W: Copy + Eq + From<N>,
{
    pub(crate) fn new(values: impl ExactSizeIterator<Item = W> + Clone) -> Self {
        let mut check = values.clone();
        if let Some(first) = check.next()
            && check.all(|v| v == first)
        {
            return Self::Constant(first);
        }
        let mut narrow = Vec::with_capacity(values.len());
        for value in values.clone() {
            let Ok(value) = N::try_from(value) else {
                // Only this column of this block needs the original width.
                return Self::Wide(values.collect());
            };
            narrow.push(value);
        }
        Self::Narrow(narrow.into_boxed_slice())
    }

    pub(crate) fn get(&self, index: usize) -> W {
        match self {
            Self::Constant(value) => *value,
            Self::Narrow(values) => W::from(values[index]),
            Self::Wide(values) => values[index],
        }
    }

    #[cfg(test)]
    pub(crate) fn bytes(&self) -> usize {
        match self {
            Self::Constant(_) => 0,
            Self::Narrow(values) => std::mem::size_of_val(&**values),
            Self::Wide(values) => std::mem::size_of_val(&**values),
        }
    }
}

impl EntityIds {
    pub(crate) fn new(ids: impl ExactSizeIterator<Item = u64> + Clone) -> Self {
        let (min, max) = ids
            .clone()
            .fold((u64::MAX, 0), |(min, max), id| (min.min(id), max.max(id)));
        if max.saturating_sub(min) > u64::from(u32::MAX) {
            Self::Full(ids.collect())
        } else {
            Self::Relative {
                base: min,
                offsets: ids.map(|id| (id - min) as u32).collect(),
            }
        }
    }

    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Relative { offsets, .. } => offsets.len(),
            Self::Full(ids) => ids.len(),
        }
    }

    pub(crate) fn bytes(&self) -> usize {
        match self {
            Self::Relative { offsets, .. } => std::mem::size_of_val(&**offsets),
            Self::Full(ids) => std::mem::size_of_val(&**ids),
        }
    }

    pub(crate) fn at(&self, pos: usize) -> u64 {
        match self {
            Self::Relative { base, offsets } => base + u64::from(offsets[pos]),
            Self::Full(ids) => ids[pos],
        }
    }

    pub(crate) fn decode(self) -> impl ExactSizeIterator<Item = u64> {
        (0..self.len()).map(move |i| self.at(i))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unordered_ids_round_trip_at_the_offset_boundary() {
        let min = u64::MAX - u64::from(u32::MAX);
        for (input, width) in [
            (vec![], 4),
            (vec![u64::MAX], 4),
            (vec![u64::MAX, min, min + 1, min], 4),
            (vec![min - 1, u64::MAX], 8),
            (vec![u64::MAX, 0, u64::MAX], 8),
        ] {
            let ids = EntityIds::new(input.iter().copied());
            assert_eq!(ids.len(), input.len());
            assert_eq!(ids.bytes(), width * input.len());
            let mut ids = ids.decode();
            for id in input {
                let left = ids.len();
                assert_eq!(ids.next(), Some(id));
                assert_eq!(ids.len(), left - 1);
            }
            assert_eq!(ids.next(), None);
        }
    }
}
