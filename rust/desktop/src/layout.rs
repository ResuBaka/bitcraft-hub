//! Player block geometry in grid cells; pixel measurements are only used by the view.
use serde::{Deserialize, Serialize};

pub const COLS: i32 = 12;
pub const ROW: f32 = 40.0;
pub const GAP: f32 = 8.0;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Block {
    Activity,
    Stats,
    ActiveCrafts,
    PassiveCrafts,
}
pub const BLOCKS: [Block; 4] = [
    Block::Activity,
    Block::Stats,
    Block::ActiveCrafts,
    Block::PassiveCrafts,
];
impl Block {
    pub fn id(self) -> &'static str {
        match self {
            Self::Activity => "activity",
            Self::Stats => "stats",
            Self::ActiveCrafts => "active-crafts",
            Self::PassiveCrafts => "passive-crafts",
        }
    }
    pub fn title(self) -> &'static str {
        match self {
            Self::Activity => "Activity",
            Self::Stats => "Vitals",
            Self::ActiveCrafts => "Active crafts",
            Self::PassiveCrafts => "Passive crafts",
        }
    }
}

#[derive(Default, Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    fn bounded(self, min_w: i32) -> Self {
        let w = self.w.clamp(min_w, COLS);
        Self {
            w,
            x: self.x.clamp(0, COLS - w),
            y: self.y.clamp(0, 100),
            h: self.h.clamp(2, 24),
        }
    }
    fn overlaps(self, b: Self) -> bool {
        self.x < b.x + b.w && b.x < self.x + self.w && self.y < b.y + b.h && b.y < self.y + self.h
    }
    pub fn adjust(self, handle: Handle, dx: i32, dy: i32, min_w: i32) -> Self {
        match handle {
            Handle::Move => Self {
                x: self.x.saturating_add(dx),
                y: self.y.saturating_add(dy),
                ..self
            },
            Handle::Resize => Self {
                w: self.w.saturating_add(dx).min(COLS - self.x),
                h: self.h.saturating_add(dy),
                ..self
            },
        }
        .bounded(min_w)
    }
}

#[derive(Clone, Copy)]
pub enum Handle {
    Move,
    Resize,
}

#[derive(Clone, Copy)]
pub struct Gesture {
    pub block: Block,
    pub start: Rect,
    pub target: Rect,
    pub pitch: f32,
}

// Newest edit gets first choice of its requested cells. Only manual preferences
// are persisted: measuring a smaller window never overwrites the wide layout.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Layout(Vec<(Block, Rect)>);
impl Layout {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn pinned(&self, block: Block) -> bool {
        self.0.iter().any(|(b, _)| *b == block)
    }
    pub fn reset(&mut self, block: Block) {
        self.0.retain(|(b, _)| *b != block);
    }
    pub fn pin(&mut self, block: Block, rect: Rect) {
        self.reset(block);
        self.0.insert(0, (block, rect));
    }
}

pub fn pitch(width: f32) -> f32 {
    (width + GAP) / COLS as f32
}
pub fn min_width(width: f32) -> i32 {
    ((180.0 + GAP) / pitch(width)).ceil().clamp(3., 12.) as i32
}

/// Fill the earliest available row, favoring the requested width and then the
/// closest horizontal position. Automatic tiles may give up two columns to
/// fill a hole; pinned tiles always retain their (bounded) size.
fn fit(mut r: Rect, shrink_to: i32, placed: &[Option<Rect>; 4]) -> Rect {
    let desired = r;
    loop {
        for w in (shrink_to..=desired.w).rev() {
            r.w = w;
            if let Some(x) = (0..=COLS - w)
                .filter(|&x| {
                    !placed
                        .iter()
                        .flatten()
                        .any(|b| (Rect { x, ..r }).overlaps(*b))
                })
                .min_by_key(|&x| (x - desired.x).abs())
            {
                return Rect { x, ..r };
            }
        }
        r.y += 1;
    }
}

pub fn arrange(
    width: f32,
    layout: &Layout,
    active: usize,
    passive: usize,
    work_detail: bool,
) -> [Rect; 4] {
    let min_w = min_width(width);
    let mut placed = [None; 4];
    for &(block, request) in &layout.0 {
        if placed[block as usize].is_some() {
            continue;
        }
        let r = request.bounded(min_w);
        placed[block as usize] = Some(fit(r, r.w, &placed));
    }
    let narrow = width < 540.;
    let single_row = width >= 1200. && active <= 2 && passive <= 2;
    let craft_split = if active > passive.saturating_add(2) {
        7
    } else if passive >= active && passive > 0 {
        // Passive summaries also carry station counts and a countdown.
        5
    } else {
        6
    };
    for block in BLOCKS {
        if placed[block as usize].is_some() {
            continue;
        }
        let craft_height = |n: usize, row: i32| (52 + n.min(8) as i32 * row + 39) / 40;
        let (w, h) = match block {
            Block::Activity => (
                4,
                if work_detail {
                    4
                } else if narrow {
                    2
                } else {
                    3
                },
            ),
            Block::Stats => (8, if work_detail && !narrow { 4 } else { 3 }),
            Block::ActiveCrafts => (craft_split, craft_height(active, 54).clamp(3, 9)),
            Block::PassiveCrafts => (COLS - craft_split, craft_height(passive, 68).clamp(3, 9)),
        };
        let r = Rect {
            w: if narrow {
                COLS
            } else if single_row {
                3
            } else {
                w
            },
            h,
            ..Rect::default()
        }
        .bounded(min_w);
        placed[block as usize] = Some(fit(
            r,
            if narrow { COLS } else { (r.w - 2).max(min_w) },
            &placed,
        ));
    }
    let mut tiles = placed.map(Option::unwrap);
    // Use any leftover strip beside an automatic tile. Do this after packing:
    // growing a tile earlier could steal a useful spot from a later block.
    for block in BLOCKS {
        if layout.pinned(block) {
            continue;
        }
        let i = block as usize;
        for left in [false, true] {
            loop {
                let r = tiles[i];
                let wider = Rect {
                    x: r.x - i32::from(left),
                    w: r.w + 1,
                    ..r
                };
                if wider.x < 0
                    || wider.x + wider.w > COLS
                    || tiles
                        .iter()
                        .enumerate()
                        .any(|(j, b)| j != i && wider.overlaps(*b))
                {
                    break;
                }
                tiles[i] = wider;
            }
        }
    }
    tiles
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid(rects: [Rect; 4]) {
        for (i, r) in rects.iter().enumerate() {
            assert!(r.x >= 0 && r.y >= 0 && r.x + r.w <= COLS && r.w >= 3 && r.h >= 2);
            assert!(rects[..i].iter().all(|other| !r.overlaps(*other)));
        }
    }

    #[test]
    fn new_pin_wins_collisions_and_old_requests_survive_reflow() {
        let wanted = Rect {
            x: 6,
            y: 1,
            w: 6,
            h: 4,
        };
        let mut layout = Layout::default();
        layout.pin(Block::Activity, wanted);
        layout.pin(Block::PassiveCrafts, wanted);
        let wide = arrange(700., &layout, 3, 3, true);
        assert_eq!(wide[Block::PassiveCrafts as usize], wanted);
        assert_ne!(wide[Block::Activity as usize], wanted);
        for width in [300., 416., 540., 700., 1600.] {
            for n in [0, 1, 6, 1000] {
                valid(arrange(width, &layout, n, 2, true));
            }
        }
        layout.reset(Block::PassiveCrafts);
        assert_eq!(
            arrange(700., &layout, 20, 0, true)[Block::Activity as usize],
            wanted
        );
    }

    #[test]
    fn automatic_tiles_respond_to_width_and_content() {
        let l = Layout::default();
        let stacked = arrange(416., &l, 1, 1, false);
        assert!(stacked.iter().all(|r| r.w == COLS));
        let normal = arrange(696., &l, 1, 1, false);
        assert_eq!(normal[0].y, normal[1].y);
        assert_eq!(normal[2].y, normal[3].y);
        assert!(normal[2].y > normal[0].y);
        assert!(arrange(1500., &l, 1, 1, false).iter().all(|r| r.y == 0));
        let busy = arrange(696., &l, 1, 300, false);
        assert!(busy[3].h > normal[3].h && busy[3].w > busy[2].w);
        valid(busy);
    }
}
