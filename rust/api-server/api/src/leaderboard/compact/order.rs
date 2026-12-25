//! Two-tier vector: a flat player array split into fixed-size circular blocks.
//! The inverse index stores physical slots (plus one; zero means absent).
//! Advancing a block head shifts all its logical ranks with one slot write.
//! Only the final block can be short, and a short block always has head zero.
use super::{grow_vec, reserve_vec};

const BLOCK: usize = 512;
const MASK: usize = BLOCK - 1;

#[derive(Default)]
pub(in crate::leaderboard) struct RankOrder {
    players: Vec<u32>,
    heads: Vec<u16>,
    slots: Vec<u32>,
}

impl RankOrder {
    pub(in crate::leaderboard) fn len(&self) -> usize {
        self.players.len()
    }

    pub(super) fn reserve(&mut self, count: usize) {
        reserve_vec(&mut self.players, count);
        reserve_vec(&mut self.slots, count);
        reserve_vec(&mut self.heads, count.div_ceil(BLOCK));
    }

    pub(super) fn buffer_bytes(&self) -> usize {
        (self.players.capacity() + self.slots.capacity()) * size_of::<u32>()
            + self.heads.capacity() * size_of::<u16>()
    }

    pub(in crate::leaderboard) fn position(&self, player: u32) -> Option<usize> {
        let slot = self.slots.get(player as usize)?.checked_sub(1)? as usize;
        let head = self.heads[slot / BLOCK] as usize;
        Some((slot & !MASK) | (slot.wrapping_sub(head) & MASK))
    }

    pub(in crate::leaderboard) fn at(&self, position: usize) -> u32 {
        let head = self.heads[position / BLOCK] as usize;
        self.players[(position & !MASK) | ((position + head) & MASK)]
    }

    pub(super) fn iter_from(&self, start: usize) -> impl Iterator<Item = u32> + '_ {
        let start = start.min(self.len());
        self.players[start & !MASK..]
            .chunks(BLOCK)
            .zip(&self.heads[start / BLOCK..])
            .enumerate()
            .flat_map(move |(i, (block, &head))| {
                let (tail, front) = block.split_at(head as usize);
                let skip = if i == 0 { start & MASK } else { 0 };
                front.iter().chain(tail).skip(skip).copied()
            })
    }

    pub(super) fn insert(&mut self, player: u32, position: usize) {
        let end = self.len();
        if end & MASK == 0 {
            self.heads.push(0);
        }
        grow_vec(&mut self.players, end + 1);
        self.players.push(player);
        if player as usize >= self.slots.len() {
            grow_vec(&mut self.slots, player as usize + 1);
            self.slots.resize(player as usize + 1, 0);
        }
        self.slots[player as usize] = self.len() as u32;
        self.relocate(end, position);
    }

    pub(super) fn remove(&mut self, position: usize) {
        let last = self.len() - 1;
        self.relocate(position, last);
        // A full ring is about to become a short, contiguous tail.
        if last & MASK == MASK {
            let start = last & !MASK;
            let head = std::mem::take(&mut self.heads[last / BLOCK]);
            if head != 0 {
                self.players[start..].rotate_left(head as usize);
                self.reindex(start);
            }
        }
        self.slots[self.players.pop().unwrap() as usize] = 0;
        if last & MASK == 0 {
            self.heads.pop();
        }
    }

    /// Carry the displaced player from the destination towards the old hole.
    /// A complete ring needs just its first/last player replaced. Partial
    /// rings at either end shift only the positions crossed by the move.
    pub(super) fn relocate(&mut self, old: usize, new: usize) {
        if old == new {
            return;
        }
        let mut carry = self.at(old);
        let mut block = new / BLOCK;
        let last = old / BLOCK;
        loop {
            let base = block * BLOCK;
            let start = old.min(new).saturating_sub(base);
            let end = (old.max(new) - base).min(MASK);
            let head = self.heads[block] as usize;
            let mut replace = |offset: usize| {
                let slot = base + ((offset + head) & MASK);
                self.slots[carry as usize] = (slot + 1) as u32;
                std::mem::swap(&mut self.players[slot], &mut carry);
            };
            if start == 0 && end == MASK {
                let offset = if new < old { MASK } else { 0 };
                replace(offset);
                self.heads[block] = ((head + if new < old { MASK } else { 1 }) & MASK) as u16;
            } else if new < old {
                for offset in start..=end {
                    replace(offset);
                }
            } else {
                for offset in (start..=end).rev() {
                    replace(offset);
                }
            }
            if block == last {
                break;
            }
            if new < old {
                block += 1;
            } else {
                block -= 1;
            }
        }
    }

    fn reindex(&mut self, start: usize) {
        for (i, &player) in self.players.iter().enumerate().skip(start) {
            self.slots[player as usize] = (i + 1) as u32;
        }
    }

    /// Flatten only for bulk publication. Mark changed slots absent, compact
    /// the survivors, and merge from the back so unread players are never
    /// overwritten. No second board-sized output array is needed.
    pub(super) fn merge(
        &mut self,
        slots: usize,
        changed: impl Iterator<Item = u32>,
        incoming: &[u32],
        ahead: impl Fn(u32, u32) -> bool,
    ) {
        grow_vec(&mut self.slots, slots);
        self.slots.resize(slots, 0);
        for player in changed {
            self.slots[player as usize] = 0;
        }
        for (block, head) in self.players.chunks_mut(BLOCK).zip(&mut self.heads) {
            if *head != 0 {
                block.rotate_left(std::mem::take(head) as usize);
            }
        }
        self.players.retain(|&p| self.slots[p as usize] != 0);
        let mut left = self.len();
        let mut right = incoming.len();
        grow_vec(&mut self.players, left + right);
        self.players.resize(left + right, 0);
        self.heads.resize(self.len().div_ceil(BLOCK), 0);
        while left > 0 && right > 0 {
            let dest = left + right - 1;
            if ahead(self.players[left - 1], incoming[right - 1]) {
                right -= 1;
                self.players[dest] = incoming[right];
            } else {
                left -= 1;
                self.players[dest] = self.players[left];
            }
        }
        self.players[..right].copy_from_slice(&incoming[..right]);
        self.reindex(0);
    }
}
