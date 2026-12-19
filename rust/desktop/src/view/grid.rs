use super::{active_project, body, caption, meter, palette::*, passive_group};
use crate::{
    State,
    api::{Dashboard, Player},
    groups,
    layout::{self, BLOCKS, Block, GAP, Gesture, Handle, ROW, Rect},
};
use rune::{Cursor, Cx, Drag, El, Key, Phase, ScrollSpec, col, el, row};

pub(super) fn dashboard(s: &State, cx: &Cx<State>, d: &Dashboard, player: &Player) -> El {
    let id = player.entity_id;
    let saved = &player.layout;
    let board = &s.boards[&id];
    let editing = s.editing == Some(id);
    let key = format!("block-grid-{id}");
    // Read just the width. A page scroll or a tile height change doesn't resize the grid columns.
    let width = cx.layout_with(&key, |r| r[2]).unwrap_or(696.0);
    let mut prefs = saved.clone();
    if editing
        && let Some(g) = s.gesture
        && g.target != g.start
    {
        prefs.pin(g.block, g.target);
    }
    let mut active = col().w_full().gap(10.);
    let mut passive = col().w_full().gap(10.);
    let (mut active_count, mut passive_count) = (0, 0);
    match &d.crafts {
        Ok(crafts) => {
            for c in crafts.iter().filter(|c| c.kind == "Active") {
                active = active.child(active_project(c, s.now_ms));
                active_count += 1;
            }
            for g in groups::passive(crafts) {
                passive = passive.child(passive_group(g, s.now_ms));
                passive_count += 1;
            }
            if active_count == 0 {
                active = active.child(body("No projects."));
            }
            if passive_count == 0 {
                passive = passive.child(body("No projects."));
            }
        }
        Err(e) => {
            let error = || body(format!("Could not load crafts: {e}")).w_full().wrap();
            active = active.child(error());
            passive = passive.child(error());
        }
    }
    let activity = match &d.activity {
        Ok(_) => activity_tile(board),
        Err(e) => body(format!("Could not load activity: {e}"))
            .w_full()
            .wrap(),
    };
    let vitals = match &d.stats {
        Ok(v) if v.available => row()
            .w_full()
            .gap(12.)
            .child(meter("Health", v.health, v.max_health, health()))
            .child(meter("Stamina", v.stamina, v.max_stamina, stamina())),
        Ok(_) => body("Stats are unavailable for this region."),
        Err(e) => body(format!("Could not load stats: {e}")).w_full().wrap(),
    };

    let rects = layout::arrange(
        width,
        &prefs,
        active_count,
        passive_count,
        board.display.current.kind.is_some(),
    );
    let rows = rects.iter().map(|r| r.y + r.h).max().unwrap_or(0);
    let pitch = layout::pitch(width);
    let mut grid = el().key(key).w_full().h(rows as f32 * ROW - GAP);
    for ((block, rect), content) in BLOCKS
        .into_iter()
        .zip(rects)
        .zip([activity, vitals, active, passive])
    {
        let w = rect.w as f32 * pitch - GAP;
        let h = rect.h as f32 * ROW - GAP;
        let mut tile = col()
            .key(format!("tile-{id}-{}", block.id()))
            .role("group")
            .label(block.title())
            .absolute(rect.x as f32 * pitch, rect.y as f32 * ROW)
            .size(w, h)
            .padding(if editing { 8. } else { 12. })
            .pb(if editing { 18. } else { 12. })
            .gap(if editing { 4. } else { 6. })
            .radius(10.)
            .fill(surface())
            .border(1., line());
        let label = caption(block.title().to_uppercase()).truncate();
        if editing {
            let mut header = row().w_full().center_y().gap(4.).child(handle(
                row()
                    .grow(1.)
                    .h(18.)
                    .center_y()
                    .gap(5.)
                    .child(body("≡"))
                    .child(label),
                block,
                rect,
                width,
                Handle::Move,
            ));
            if saved.pinned(block) {
                header = header.child(
                    el().key(format!("auto-{}", block.id()))
                        .role("button")
                        .label(format!("Auto arrange {}", block.title()))
                        .focusable(true)
                        .press_on_return()
                        .px(5.)
                        .radius(4.)
                        .border(1., line())
                        .focus_ring(2., 1., ink())
                        .on_press(move |s: &mut State| s.edit_layout(|l| l.reset(block)))
                        .child(body("Auto")),
                );
            }
            tile = tile.child(header);
        } else {
            tile = tile.child(label);
        }
        tile = tile.child(
            col()
                .key("contents")
                .grow(1.)
                .min_h(0.)
                .scroll(ScrollSpec::default())
                .child(content),
        );
        if editing {
            tile = tile.child(handle(
                row()
                    .absolute(w - 68., h - 18.)
                    .size(64., 16.)
                    .px(5.)
                    .center_y()
                    .justify_end()
                    .child(body(format!("{} × {}  ↘", rect.w, rect.h)).color(ink())),
                block,
                rect,
                width,
                Handle::Resize,
            ));
        }
        grid = grid.child(tile);
    }
    grid
}

fn activity_tile(board: &crate::Board) -> El {
    let c = &board.display.current;
    let project = board.project();
    let recipe = board.recipe();
    let mut pane = col()
        .w_full()
        .gap(3.)
        .child(body(&c.label).color(ink()).w_full().wrap());
    if let Some(detail) = &c.detail {
        pane = pane.child(body(detail).wrap());
    }
    if let Some(kind) = c.kind {
        let name = project
            .and_then(|p| p.recipe_name.clone())
            .or_else(|| recipe.and_then(|r| r.name.clone()))
            .unwrap_or_else(|| {
                c.recipe
                    .map_or("Recipe unavailable".into(), |id| format!("Recipe #{id}"))
            });
        let tier = project
            .and_then(|p| p.outputs.first()?.tier)
            .or_else(|| recipe.and_then(|r| r.tier));
        pane = pane.child(
            body(
                tier.filter(|t| *t > 0)
                    .map_or(name.clone(), |t| format!("{name} · T{t}")),
            )
            .color(tier_color(tier, muted()))
            .wrap(),
        );
        if kind == "gather" {
            pane = match board.health() {
                Ok(h) => {
                    if let Some(max) = recipe.and_then(|r| r.max_health).filter(|m| *m > 0) {
                        pane.child(body(format!("{h} / {max} HP")))
                            .child(super::bar(h as f32 / max as f32))
                    } else {
                        pane.child(body(format!("{h} HP")))
                    }
                }
                Err(status) => pane.child(body(status).wrap()),
            };
        } else {
            if let Some(p) = project {
                pane = pane
                    .child(body(format!("{} · Quantity {}", p.building_name, p.quantity)).wrap());
            }
            pane = match (
                project.and_then(|p| p.progress),
                project.and_then(|p| p.progress_total),
            ) {
                (Some(n), Some(total)) if total > 0 => pane
                    .child(body(format!("{n} / {total}")))
                    .child(super::bar(n as f32 / total as f32)),
                (Some(n), _) => pane.child(body(format!("{n} progress · Total unknown"))),
                _ => pane.child(body("Progress unavailable")),
            };
        }
    }
    pane
}

fn handle(el: El, block: Block, rect: Rect, width: f32, kind: Handle) -> El {
    let (verb, cursor) = match kind {
        Handle::Move => ("Move", Cursor::Grab),
        Handle::Resize => ("Resize", Cursor::ResizeNwse),
    };
    let min_w = layout::min_width(width);
    el.key(format!("{}-{}", verb.to_lowercase(), block.id()))
        .label(format!("{verb} {} (arrow keys)", block.title()))
        .focusable(true)
        .cursor(cursor)
        .radius(4.)
        .hover(ink().alpha(0.1))
        .focus_ring(2., 1., ink())
        .on_key(move |s: &mut State, ev, _| {
            let (dx, dy) = match ev.key {
                Key::Left => (-1, 0),
                Key::Right => (1, 0),
                Key::Up => (0, -1),
                Key::Down => (0, 1),
                _ => return false,
            };
            let target = rect.adjust(kind, dx, dy, min_w);
            if rect != target {
                s.edit_layout(|l| l.pin(block, target));
            }
            true
        })
        .on_drag(move |s: &mut State, drag: &mut Drag, tx| {
            match drag.phase {
                Phase::Down => {
                    s.gesture = Some(Gesture {
                        block,
                        start: rect,
                        target: rect,
                        pitch: layout::pitch(width),
                    })
                }
                Phase::Move | Phase::Up => {
                    let Some(g) = &mut s.gesture else { return };
                    g.target = g.start.adjust(
                        kind,
                        (drag.dx / g.pitch).round() as i32,
                        (drag.dy / ROW).round() as i32,
                        min_w,
                    );
                    if drag.phase == Phase::Up {
                        let g = s.gesture.take().unwrap();
                        if !drag.cancelled() && g.start != g.target {
                            s.edit_layout(|l| l.pin(g.block, g.target));
                        }
                    }
                }
            }
            tx.instant();
        })
}
