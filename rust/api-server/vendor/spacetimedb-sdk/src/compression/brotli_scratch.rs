//! Brotli has no resettable reader. Give each stream a new state and lend
//! it the previous stream's allocations through the codec's allocator API.
use brotli::{reader::StandardAlloc, Allocator, BrotliResult, BrotliState, HuffmanCode, SliceWrapper, SliceWrapperMut};

#[derive(Default)]
struct Pool<T: Default + Clone, const LIMIT: usize> {
    blocks: Vec<<StandardAlloc as Allocator<T>>::AllocatedMemory>,
    retained: usize,
}

impl<T: Default + Clone, const LIMIT: usize> Allocator<T> for &mut Pool<T, LIMIT> {
    type AllocatedMemory = <StandardAlloc as Allocator<T>>::AllocatedMemory;

    fn alloc_cell(&mut self, len: usize) -> Self::AllocatedMemory {
        let Some(index) = self.blocks.iter().position(|block| block.slice().len() == len) else {
            return StandardAlloc::default().alloc_cell(len);
        };
        let mut block = self.blocks.swap_remove(index);
        self.retained -= std::mem::size_of_val(block.slice());
        // Match StandardAlloc even on malformed inputs.
        block.slice_mut().fill(T::default());
        block
    }

    fn free_cell(&mut self, block: Self::AllocatedMemory) {
        let size = std::mem::size_of_val(block.slice());
        if size != 0 && self.blocks.len() < 12 && size <= LIMIT - self.retained {
            self.retained += size;
            self.blocks.push(block);
        }
    }
}

#[derive(Default)]
pub(super) struct Scratch {
    bytes: Pool<u8, 36864>,
    indices: Pool<u32, 1024>,
    codes: Pool<HuffmanCode, 12288>,
}

impl Scratch {
    pub(super) fn decompress(&mut self, data: &[u8], output: &mut [u8]) -> Option<usize> {
        let mut state = BrotliState::new(&mut self.bytes, &mut self.indices, &mut self.codes);
        let mut consumed = 0;
        let mut written = 0;
        let result = brotli::BrotliDecompressStream(
            &mut data.len(),
            &mut consumed,
            data,
            &mut output.len(),
            &mut written,
            output,
            &mut 0,
            &mut state,
        );
        (matches!(result, BrotliResult::ResultSuccess) && consumed == data.len()).then_some(written)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_reuses_exact_sizes_and_limits_retained_memory() {
        let mut pool = Pool::<u8, 40>::default();
        let mut alloc = &mut pool;
        let mut first = alloc.alloc_cell(32);
        first.slice_mut().fill(42);
        let ptr = first.slice().as_ptr();
        alloc.free_cell(first);
        for len in [32, 9, 41, 4096] {
            let block = alloc.alloc_cell(len);
            assert_eq!(block.slice().len(), len);
            if len == 32 {
                assert_eq!(block.slice().as_ptr(), ptr);
                assert_eq!(block.slice(), &[0; 32]);
            }
            alloc.free_cell(block);
            assert_eq!(alloc.retained, 32);
        }
    }
}
