mod grid;
mod palette;
use crate::{State, api::Craft, groups};
use palette::*;
use rune::tok::{TextStyle, type_};
use rune::{Color, Cursor, Cx, El, ScrollSpec, col, el, row, text, text_input};

fn caption(value: impl Into<String>) -> El {
    text(value.into())
        .font(type_::SECTION.tracking(1.3))
        .color(ink())
}
fn body(value: impl Into<String>) -> El {
    text(value.into()).font(type_::BODY).color(muted())
}
fn title(value: impl Into<String>, size: f32) -> El {
    text(value.into())
        .font(TextStyle::new(size, 600.0))
        .color(ink())
        .truncate()
}
fn panel() -> El {
    col()
        .w_full()
        .padding(16.0)
        .gap(10.0)
        .radius(10.0)
        .fill(surface())
        .border(1.0, line())
}
fn button(key: String, label: String, action: impl Fn(&mut State) + 'static) -> El {
    button_tx(key, label, move |s, _| action(s))
}
fn button_tx(
    key: String,
    label: String,
    action: impl Fn(&mut State, &mut rune::Tx) + 'static,
) -> El {
    row()
        .key(key)
        .role("button")
        .label(label.clone())
        .focusable(true)
        .press_on_return()
        .h(32.0)
        .center_y()
        .px(10.0)
        .radius(6.0)
        .border(1.0, line())
        .fill(control())
        .hover(ink().alpha(0.12))
        .focus_ring(2.0, 1.0, ink())
        .on_press_tx(action)
        .child(text(label).font(type_::LABEL).color(ink()).truncate())
}

pub fn overview(s: &State, cx: &mut Cx<State>) -> El {
    cx.press_cursor(Cursor::Pointer);
    let bar = row()
        .w_full()
        .h(52.0)
        .px(22.0)
        .pl(22.0 + cx.titlebar_inset())
        .center_y()
        .gap(10.0)
        .fill(surface())
        .child(el().size(10.0, 10.0).radius(3.0).fill(ink()))
        .child(caption("BITCRAFT HUB").grow(1.0))
        .child(body(if s.preview { "Sample data" } else { &s.origin }).truncate())
        .child(button(
            "mode".into(),
            if s.preview {
                "Exit preview"
            } else {
                "Try preview"
            }
            .into(),
            |s| s.load_mode(!s.preview),
        ));
    let mut sidebar = col()
        .key("sidebar")
        .w(220.0)
        .gap(10.0)
        .padding(16.0)
        .scroll(ScrollSpec::default())
        .fill(surface())
        .child(caption("PLAYER DIRECTORY"))
        .child(
            text_input(&s.query, type_::BODY)
                .key("search")
                .single_line()
                .label("Search players")
                .placeholder("Search players…", muted())
                .w_full()
                .h(38.0)
                .px(10.0)
                .py(10.0)
                .radius(6.0)
                .fill(bg())
                .border(1.0, line())
                .color(ink())
                .on_edit(|s: &mut State| &mut s.query)
                .on_input_change(|s: &mut State, _| s.search())
                .on_submit(|s: &mut State, _| s.search()),
        );
    if s.search_job.is_pending() {
        sidebar = sidebar.child(body("Searching…"));
    }
    match &s.matches {
        Some(Err(err)) => {
            sidebar = sidebar
                .child(body(format!("Search failed: {err}")).w_full())
                .child(button(
                    "retry-search".into(),
                    "Retry search".into(),
                    State::search,
                ))
        }
        Some(Ok(hits)) if hits.is_empty() => sidebar = sidebar.child(body("No matching players.")),
        Some(Ok(hits)) => {
            for hit in hits {
                let p = hit.clone();
                let id = p.entity_id;
                sidebar = sidebar.child(button_tx(format!("add-{id}"), p.name(), move |s, tx| {
                    s.track(p.clone());
                    tx.scroll_into_view(format!("board-{id}"));
                }));
            }
        }
        None => {}
    }
    sidebar = sidebar
        .child(el().w_full().h(1.0).fill(line()))
        .child(caption(format!("TRACKED  /  {:02}", s.players.len())));
    if s.players.is_empty() {
        sidebar = sidebar.child(body("No players tracked."));
    }
    for p in &s.players {
        let id = p.entity_id;
        sidebar = sidebar.child(button_tx(format!("player-{id}"), p.name(), move |_, tx| {
            tx.scroll_into_view(format!("board-{id}"))
        }));
    }
    let mut page = col()
        .key("dashboard")
        .grow(1.0)
        .min_w(0.0)
        .padding(22.0)
        .gap(14.0)
        .scroll(ScrollSpec::default())
        .child(title("Account Overview", 30.0))
        .child(body(
            "Player status, vitals and workshop activity at a glance.",
        ));
    if let Some(notice) = &s.storage_notice {
        page = page.child(body(notice).color(warning()));
    }
    let page_width = cx.layout_with("dashboard", |r| r[2]).unwrap_or(740.);
    let paired = s.players.len() > 1 && page_width >= 1190.;
    let mut pair = row().w_full().gap(14.).items_start();
    for (i, p) in s.players.iter().enumerate() {
        let id = p.entity_id;
        let b = &s.boards[&id];
        let editing = s.editing == Some(id);
        let signed_in = b
            .snapshot
            .as_ref()
            .and_then(|d| d.activity.as_ref().ok())
            .is_some_and(|a| a.signed_in);
        let mut section = col()
            .w_full()
            .gap(8.)
            .key(format!("board-{id}"))
            .role("group")
            .label(p.name())
            .child(
                row()
                    .center_y()
                    .gap(8.0)
                    .child(
                        col()
                            .grow(1.0)
                            .min_w(0.0)
                            .gap(2.0)
                            .child(
                                caption(if b.status.is_empty() {
                                    "TRACKED PLAYER".into()
                                } else {
                                    format!("TRACKED PLAYER  ·  {}", b.status)
                                })
                                .color(if b.status == "Live" {
                                    success()
                                } else {
                                    muted()
                                })
                                .truncate(),
                            )
                            .child(title(p.name(), 21.0).color(if signed_in {
                                online()
                            } else {
                                ink()
                            })),
                    )
                    .child(if s.preview && p.entity_id == 101 {
                        button(
                            "advance-demo".into(),
                            if s.demo_finished {
                                "Reset demo"
                            } else {
                                "Advance demo"
                            }
                            .into(),
                            State::advance_demo,
                        )
                    } else {
                        button(
                            format!("refresh-{id}"),
                            if b.job.is_pending() {
                                "Refreshing…"
                            } else {
                                "Refresh"
                            }
                            .into(),
                            move |s| s.refresh(id),
                        )
                    })
                    .child(button(
                        format!("edit-layout-{id}"),
                        if editing { "Done" } else { "Edit layout" }.into(),
                        move |s| {
                            s.editing = (!editing).then_some(id);
                            s.gesture = None;
                        },
                    ))
                    .child(button(format!("remove-{id}"), "Untrack".into(), move |s| {
                        s.remove(id)
                    })),
            );
        if editing {
            section = section.child(row().center_y().gap(10.0)
                .child(body("Drag a header to move a tile or its corner to resize. Use arrow keys for one-cell steps.").grow(1.0).wrap())
                .child(button("reset-grid".into(), "Auto arrange".into(), |s| s.edit_layout(|l| *l = Default::default()))));
        }
        if let Some(d) = &b.snapshot {
            section = section.child(grid::dashboard(s, cx, d, p));
        } else {
            section = section.child(panel().child(body("Loading player snapshot…")));
        }
        if paired {
            pair = pair.child(section.w((page_width - 44. - 14.) / 2.));
            if i % 2 == 1 || i + 1 == s.players.len() {
                page = page.child(pair);
                pair = row().w_full().gap(14.).items_start();
            }
        } else {
            page = page.child(section);
        }
    }
    if s.players.is_empty() {
        page = page.child(
            panel()
                .gap(12.0)
                .child(caption("GET STARTED"))
                .child(title("Track your first player", 22.0))
                .child(
                    body(
                        "Search the player directory and select a name to add it to your overview.",
                    )
                    .w_full(),
                )
                .child(
                    body(if s.preview {
                        "Try searching for Rowan."
                    } else {
                        "No API server running? Choose Try preview to explore a sample dashboard."
                    })
                    .w_full(),
                ),
        );
    }
    col().w_full().h_full().fill(bg()).child(bar).child(
        row()
            .grow(1.0)
            .min_h(0.0)
            .w_full()
            .child(sidebar)
            .child(page),
    )
}

fn meter(label: &str, current: Option<f32>, max: Option<f32>, color: Color) -> El {
    let number = |v: Option<f32>| v.map_or_else(|| "—".into(), |v| format!("{v:.0}"));
    let mut track = el().w_full().h(6.0).radius(3.0).fill(control());
    if let (Some(v), Some(m)) = (current, max.filter(|m| *m > 0.0)) {
        track = track.child(
            el().h_full()
                .w_frac((v / m).clamp(0.0, 1.0))
                .radius(3.0)
                .fill(color),
        );
    }
    col()
        .grow(1.0)
        .gap(6.0)
        .child(body(label))
        .child(title(
            format!("{} / {}", number(current), number(max)),
            18.0,
        ))
        .child(track)
}

fn bar(fraction: f32) -> El {
    el().w_full().h(4.0).radius(2.0).fill(track()).child(
        el().w_frac(fraction.clamp(0.0, 1.0))
            .h_full()
            .radius(2.0)
            .fill(progress()),
    )
}

fn project_row(name: String, tier: Option<i32>, status: &str, status_color: Color) -> El {
    row()
        .center_y()
        .gap(8.0)
        .child(title(name, 14.0).color(tier_color(tier, ink())).grow(1.0))
        .child(body(status).color(status_color))
}

fn active_project(c: &Craft, now: i64) -> El {
    let status = if c.deadline().is_some_and(|t| t <= now) {
        "Suspended"
    } else {
        &c.status
    };
    let item = col().gap(4.0).child(project_row(
        format!("{}  ×{}", c.recipe(), c.quantity),
        c.outputs.first().and_then(|o| o.tier),
        status,
        match status {
            "Complete" => success(),
            "Active" => muted(),
            _ => warning(),
        },
    ));
    if let (Some(v), Some(total)) = (c.progress, c.progress_total.filter(|t| *t > 0)) {
        item.child(body(format!("{}  ·  {v}/{total} progress", c.building_name)).truncate())
            .child(bar(v as f32 / total as f32))
    } else {
        item.child(body(format!("{}  ·  Progress unknown", c.building_name)).truncate())
    }
}

fn passive_group(g: groups::Group, now: i64) -> El {
    let station = if g.stations.len() == 1 {
        g.stations.values().next().unwrap().to_string()
    } else {
        format!("{} stations", g.stations.len())
    };
    let mut details = vec![station];
    if g.processing > 0 {
        details.push(format!("{} processing", g.processing));
    }
    if g.queued > 0 {
        details.push(format!("{} queued", g.queued));
    }
    if let Some(finish) = g.next_finish {
        let seconds = ((finish - now).max(0) + 999) / 1000;
        details.push(if seconds == 0 {
            "Finishing".into()
        } else {
            format!("Next in {}:{:02}", seconds / 60, seconds % 60)
        });
    }
    let name = match g.tier {
        Some(t) => format!("{}  ·  T{t}", g.name),
        None => g.name,
    };
    col()
        .gap(4.0)
        .child(project_row(
            name,
            g.tier,
            &format!("{}/{} ready", g.ready, g.total),
            muted(),
        ))
        .child(body(details.join("  ·  ")).w_full().wrap())
        .child(bar(g.ready as f32 / g.total as f32))
}
