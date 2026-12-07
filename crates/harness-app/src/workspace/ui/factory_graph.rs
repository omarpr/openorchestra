//! A factory run's graph in pixels: where each stage's box sits, the path of
//! every route, and the painting of those routes on a canvas. The grid comes
//! from `factory::layout`; this turns it into boxes and polylines (pure, so
//! it is unit-tested) and strokes them. The boxes themselves are ordinary
//! elements laid over the canvas ([`stage_box`]), by the Factory view for a
//! run and by the Workflows page for a workflow.

use gpui::prelude::*;
use gpui::{
    AnyElement, Bounds, Div, PathBuilder, Pixels, Point, Rgba, SharedString, Size, Stateful,
    Window, div, point, px, size,
};

use ::factory::{Edge, Layout, NodePos};

use crate::workspace::agents::{agent_display, agent_icon};
use crate::workspace::tip;
use agent_runtime::AgentKind;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct GraphGeometry {
    /// Each stage's box, by stage name.
    pub boxes: Vec<(String, Bounds<Pixels>)>,
    pub edges: Vec<EdgePath>,
    /// The scale the graph is drawn at: 1.0, or down to its style's
    /// `min_scale` to fit.
    pub scale: f32,
    /// Its style's box width at full size: a box below the main row may be
    /// wider ([`GraphStyle::widen_to`]).
    pub box_w: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct EdgePath {
    pub from: String,
    pub to: String,
    /// The route as a polyline, from the edge of `from`'s box to the edge
    /// of `to`'s; the arrowhead goes on the last point.
    pub points: Vec<Point<Pixels>>,
    /// The run went this way.
    pub taken: bool,
    /// The run went this way, but the workflow has no such route.
    pub dashed: bool,
    pub when: Option<String>,
    /// The route's label: a rerun loop's `feedback` or `retry`, a fix
    /// loop's cap.
    pub label: Option<String>,
    /// Where the label's top-left goes, when there is one: beside its route,
    /// never on a line or a box ([`EdgePath::label_origin`], or beside a fix
    /// loop's route back up).
    pub label_at: Option<Point<Pixels>>,
    /// The label is a fix loop's cap, drawn as a pill beside the loop.
    pub pill: bool,
}

/// The sizes a graph is drawn at, per caller: the run graph's small boxes or
/// the Workflows page's larger ones.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct GraphStyle {
    /// A stage box at full size: room for its two lines of text, their
    /// padding and a 2 px border. Boxes never scale up.
    pub box_w: f32,
    pub box_h: f32,
    /// The space between columns at their natural width; a wide pane
    /// stretches it up to `max_gap_stretch` times this, so a short graph does
    /// not fly apart.
    pub col_gap: f32,
    pub max_gap_stretch: f32,
    pub row_gap: f32,
    /// How far the graph shrinks to fit (at most 1.0): below it the boxes
    /// are too small to read, so the graph scrolls instead.
    pub min_scale: f32,
    /// The stage name's text size at full size.
    pub name_px: f32,
    /// How wide a box below the main row (a fix or branch stage) grows to
    /// fit its name when the cell to its right is empty; `None` keeps every
    /// box `box_w` wide.
    pub widen_to: Option<f32>,
    /// Whether two routes between the same two stages (each with its own
    /// `when`) are drawn as one whose `when` reads both. Off, each is drawn
    /// on its own, as the Workflows page always has.
    pub merge_same_routes: bool,
}

impl GraphStyle {
    /// A run's graph: small boxes, never shrunk (it scrolls instead).
    pub(crate) const RUN: GraphStyle = GraphStyle {
        box_w: 108.0,
        box_h: 40.0,
        col_gap: 16.0,
        max_gap_stretch: 3.0,
        row_gap: 40.0,
        min_scale: 1.0,
        name_px: 12.0,
        widen_to: Some(232.0),
        merge_same_routes: true,
    };
    /// The Workflows page's graph, at full size.
    pub(crate) const WORKFLOW: GraphStyle = GraphStyle {
        box_w: 150.0,
        box_h: 46.0,
        col_gap: 50.0,
        max_gap_stretch: 3.0,
        row_gap: 30.0,
        min_scale: 1.0,
        name_px: 13.0,
        widen_to: None,
        merge_same_routes: false,
    };
}

/// Room around the whole graph.
const PAD: f32 = 10.0;
/// How far a self-loop rises above its box.
const LOOP_RISE: f32 = 16.0;
/// Room between the boxes and the first route stacked below them.
const BELOW_GAP: f32 = 12.0;
/// The spacing of routes stacked above or below the boxes.
const LANE: f32 = 12.0;
/// Line segments per curve.
const SAMPLES: usize = 16;
/// How far a fix loop's routes run from the parent's centre line: down on
/// its left, back up on its right.
const FIX_SIDE: f32 = 8.0;
/// A stage's `×N` badge's least width.
const BADGE_W: f32 = 22.0;
/// A fix loop's cap pill: its height, and its gap from the route back up.
const PILL_H: f32 = 16.0;
const PILL_GAP: f32 = 5.0;

/// How a route is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// To the next column: a curve from side to side.
    Adjacent,
    /// Under every box, in lane `n`: a route skipping columns, or one back
    /// up the graph whose way over the boxes is blocked.
    Below(usize),
    /// Over every box, in lane `n`: a route back up the graph, or one
    /// skipping columns whose way under the boxes is blocked.
    Above(usize),
    /// A stage to itself: an arc on top of its box.
    Loop,
    /// A fix stage to itself: an arc under its box, clear of its loop with
    /// its parent above it.
    LoopUnder,
    /// A parent to its fix stage: straight down between the boxes when the
    /// fix stage sits right under it (`near`), else round the column's left.
    ToFix { near: bool },
    /// A fix stage back to its parent: straight up beside the route down,
    /// or round the column's left outside it.
    FromFix { near: bool },
    /// Any other route into a fix stage: a curve into the side of its box
    /// facing the route's start (`right`).
    IntoFix { right: bool },
}

/// A route's polyline at 1.0 scale, and where a fix loop's cap pill goes.
type Route = (Vec<(f32, f32)>, Option<(f32, f32)>);

/// One route to draw, before it has a path.
struct Planned {
    from: String,
    to: String,
    taken: bool,
    dashed: bool,
    when: Option<String>,
    label: Option<String>,
}

/// The width a box below the main row would take to show `stage` whole at
/// full size: its icon, padding and name.
fn name_width(stage: &str) -> f32 {
    ((34.0 + 6.2 * stage.chars().count() as f32) / 4.0).ceil() * 4.0
}

/// The graph of `l` with `taken` (the run's path, as `Run::path` pairs)
/// marked, drawn in `style` and fitted to `width`: narrower than its
/// natural width it shrinks, but not below the style's `min_scale` (it
/// scrolls instead); wider, its column gaps stretch to fill it, up to the
/// style's `max_gap_stretch`. A taken pair the layout has no route for is
/// drawn dashed; one naming a stage with no box is left out. `label` names
/// each of the layout's routes (the Factory view's is `run_edge_label`).
/// Fix stages tucked under their parent (`l.tucked`) get short loops to it.
pub(crate) fn graph_geometry(
    l: &Layout,
    taken: &[(String, String)],
    width: Pixels,
    style: GraphStyle,
    label: impl Fn(&Edge) -> Option<String>,
) -> GraphGeometry {
    let cell = |stage: &str| {
        l.nodes
            .iter()
            .find(|n| n.stage == stage)
            .map(|n| (n.column, n.row))
    };
    let is_taken = |from: &str, to: &str| taken.iter().any(|(a, b)| a == from && b == to);
    let parent_of = |stage: &str| {
        l.tucked
            .iter()
            .find(|(s, _)| s == stage)
            .map(|(_, p)| p.as_str())
    };

    let mut planned: Vec<Planned> = Vec::new();
    for e in &l.edges {
        if cell(&e.from).is_none() || cell(&e.to).is_none() {
            continue;
        }
        // A second route between the same two stages (another `when`)
        // would take the first one's path and hide it: it is drawn as the
        // first, whose `when` reads both. One with no `when` always applies.
        // The Workflows page keeps drawing each on its own.
        let same = planned
            .iter_mut()
            .find(|q| style.merge_same_routes && q.from == e.from && q.to == e.to);
        if let Some(same) = same {
            same.when = match (same.when.take(), &e.when) {
                (Some(first), Some(next)) if first != *next => Some(format!("{first} or {next}")),
                (Some(first), Some(_)) => Some(first),
                _ => None,
            };
            continue;
        }
        planned.push(Planned {
            from: e.from.clone(),
            to: e.to.clone(),
            taken: is_taken(&e.from, &e.to),
            dashed: false,
            when: e.when.clone(),
            label: label(e),
        });
    }
    for (from, to) in taken {
        let known = planned.iter().any(|p| &p.from == from && &p.to == to);
        if known || cell(from).is_none() || cell(to).is_none() {
            continue;
        }
        planned.push(Planned {
            from: from.clone(),
            to: to.clone(),
            taken: true,
            dashed: true,
            when: None,
            label: None,
        });
    }

    // Whether a route leaving or reaching `stage` upwards (`up`) or
    // downwards would cross another box of its column on the way to its
    // lane.
    let blocked = |stage: &str, up: bool| {
        let (col, row) = cell(stage).expect("planned routes have boxes");
        l.nodes
            .iter()
            .any(|n| n.column == col && if up { n.row < row } else { n.row > row })
    };
    let clear = |p: &Planned, up: bool| !blocked(&p.from, up) && !blocked(&p.to, up);

    // Shapes, with a lane each for the routes that go round the boxes: a
    // skip under them and a route back over them, unless that way crosses a
    // box and the other way does not. A fix stage's routes are placed by
    // what it is tucked under, before any column arithmetic.
    let (mut below, mut above) = (0, 0);
    let shapes: Vec<Shape> = planned
        .iter()
        .map(|p| {
            let (from_col, from_row) = cell(&p.from).expect("planned routes have boxes");
            let (to_col, to_row) = cell(&p.to).expect("planned routes have boxes");
            if p.from == p.to {
                return if parent_of(&p.from).is_some() {
                    Shape::LoopUnder
                } else {
                    Shape::Loop
                };
            }
            if let Some(parent) = parent_of(&p.to) {
                if parent == p.from {
                    return Shape::ToFix {
                        near: to_row == from_row + 1,
                    };
                }
                // Straight across to its side, unless a box of its row is
                // in the way: then round the boxes as any other route.
                let (lo, hi) = (from_col.min(to_col), from_col.max(to_col));
                let in_way = l
                    .nodes
                    .iter()
                    .any(|n| n.row == to_row && n.column > lo && n.column < hi);
                if !in_way {
                    return Shape::IntoFix {
                        right: from_col >= to_col,
                    };
                }
            }
            if parent_of(&p.from) == Some(p.to.as_str()) {
                return Shape::FromFix {
                    near: from_row == to_row + 1,
                };
            }
            if to_col == from_col + 1 {
                return Shape::Adjacent;
            }
            let over = if to_col > from_col {
                !clear(p, false) && clear(p, true)
            } else {
                clear(p, true) || !clear(p, false)
            };
            if over {
                above += 1;
                Shape::Above(above - 1)
            } else {
                below += 1;
                Shape::Below(below - 1)
            }
        })
        .collect();
    let loop_room = if shapes.iter().any(|s| matches!(s, Shape::Loop | Shape::Above(_))) {
        LOOP_RISE + 6.0
    } else {
        0.0
    };
    // Room under the boxes for a fix stage's own loop and its label.
    let under_room = if shapes.contains(&Shape::LoopUnder) {
        LOOP_RISE + 8.0
    } else {
        0.0
    };
    // With fix stages tucked under the main row, a route under the boxes
    // goes straight down to its lane and straight up from it, so it never
    // sweeps through a box of a lower row.
    let square = !l.tucked.is_empty();

    // The frame at 1.0 scale.
    let (box_w, box_h) = (style.box_w, style.box_h);
    let columns = l.columns.max(1) as f32;
    let rows = l.rows.max(1) as f32;
    let top = PAD + loop_room + above as f32 * LANE;
    let boxes_bottom = top + rows * box_h + (rows - 1.0) * style.row_gap;
    let natural_w = 2.0 * PAD + columns * box_w + (columns - 1.0) * style.col_gap;
    let width = f32::from(width);
    let min_scale = style.min_scale.min(1.0);
    let s = (width / natural_w).clamp(min_scale, 1.0);
    let col_gap = if columns > 1.0 && width > natural_w {
        (style.col_gap + (width - natural_w) / (columns - 1.0))
            .min(style.col_gap * style.max_gap_stretch)
    } else {
        style.col_gap
    };

    let origin = |stage: &str| {
        let (col, row) = cell(stage).expect("every node has a cell");
        (
            PAD + col as f32 * (box_w + col_gap),
            top + row as f32 * (box_h + style.row_gap),
        )
    };
    // Each node's width: a box below the main row widens to fit its name
    // when the cell to its right is empty, unless a route then crosses it.
    let mut widths: Vec<f32> = l
        .nodes
        .iter()
        .map(|n| match style.widen_to {
            Some(max)
                if n.row > 0
                    && !l
                        .nodes
                        .iter()
                        .any(|m| m.column == n.column + 1 && m.row == n.row) =>
            {
                name_width(&n.stage).clamp(box_w, max.max(box_w))
            }
            _ => box_w,
        })
        .collect();

    // Every route's polyline at 1.0 scale, and a fix loop's pill origin.
    let route = |widths: &[f32], p: &Planned, shape: Shape| {
        let w = |stage: &str| {
            l.nodes
                .iter()
                .position(|n| n.stage == stage)
                .map_or(box_w, |i| widths[i])
        };
        let (fx, fy) = origin(&p.from);
        let (tx, ty) = origin(&p.to);
        let (fw, tw) = (w(&p.from), w(&p.to));
        // Whether `pts` keeps out of every box but the route's own two.
        let clear_of_boxes = |pts: &[(f32, f32)]| {
            l.nodes.iter().enumerate().all(|(i, n)| {
                let (x, y) = origin(&n.stage);
                n.stage == p.from || n.stage == p.to || !cuts((x, y, widths[i], box_h), pts)
            })
        };
        let mut pill = None;
        let curve = match shape {
            Shape::Adjacent => {
                let a = (fx + fw, fy + box_h / 2.0);
                let d = (tx, ty + box_h / 2.0);
                let mid = (d.0 - a.0) / 2.0;
                cubic(a, (a.0 + mid, a.1), (d.0 - mid, d.1), d)
            }
            Shape::Below(lane) => {
                let apex = boxes_bottom + under_room + BELOW_GAP + lane as f32 * LANE;
                // Deeper lanes leave and arrive further out, so routes
                // sharing a box nest instead of crossing.
                let shift = (lane as f32 * 8.0).min(box_w / 2.0 - 6.0);
                let a = (fx + fw / 2.0 - shift, fy + box_h);
                let d = (tx + tw / 2.0 + shift, ty + box_h);
                if square {
                    let trip = square_trip(a, d, apex);
                    if clear_of_boxes(&trip) {
                        return (trip, pill);
                    }
                    // A box under either end is in the way of its leg (a
                    // skip between two columns that both hold a box under
                    // their first): that leg leaves or arrives by the box's
                    // side facing the other end, down the gap beside it.
                    let east = tx > fx;
                    let mut corners = Vec::new();
                    if blocked(&p.from, false) {
                        let mid = fy + box_h / 2.0;
                        let (side, gap) = if east {
                            (fx + fw, fx + box_w + col_gap / 2.0)
                        } else {
                            (fx, fx - col_gap / 2.0)
                        };
                        corners.extend([(side, mid), (gap, mid), (gap, apex)]);
                    } else {
                        corners.extend([a, (a.0, apex)]);
                    }
                    if blocked(&p.to, false) {
                        let mid = ty + box_h / 2.0;
                        let (side, gap) = if east {
                            (tx, tx - col_gap / 2.0)
                        } else {
                            (tx + tw, tx + box_w + col_gap / 2.0)
                        };
                        corners.extend([(gap, apex), (gap, mid), (side, mid)]);
                    } else {
                        corners.extend([(d.0, apex), d]);
                    }
                    let sides = straight(&corners);
                    if clear_of_boxes(&sides) { sides } else { trip }
                } else {
                    round_trip(a, d, apex)
                }
            }
            Shape::Above(lane) => {
                let apex = top - loop_room - (lane as f32 + 0.5) * LANE;
                let a = (fx + fw * 0.2, fy);
                let d = (tx + tw * 0.8, ty);
                round_trip(a, d, apex)
            }
            Shape::Loop => {
                let a = (fx + fw * 0.35, fy);
                let d = (fx + fw * 0.65, fy);
                round_trip(a, d, fy - LOOP_RISE)
            }
            Shape::LoopUnder => {
                let a = (fx + fw * 0.35, fy + box_h);
                let d = (fx + fw * 0.65, fy + box_h);
                round_trip(a, d, fy + box_h + LOOP_RISE)
            }
            Shape::ToFix { near: true } => {
                let x = fx + fw / 2.0 - FIX_SIDE;
                straight(&[(x, fy + box_h), (x, ty)])
            }
            Shape::FromFix { near: true } => {
                let x = tx + tw / 2.0 + FIX_SIDE;
                pill = Some((x + PILL_GAP, (ty + box_h + fy) / 2.0 - PILL_H / 2.0));
                straight(&[(x, fy), (x, ty + box_h)])
            }
            // Round the column's left, the route down nearer the boxes and
            // the route back up outside it, so the two never cross. Each
            // leaves its box on the far side of its middle from the other
            // box's and arrives on the near side.
            Shape::ToFix { near: false } | Shape::FromFix { near: false } => {
                let (inner, back) = match shape {
                    Shape::ToFix { .. } => (4.0, false),
                    _ => (8.0, true),
                };
                // Down the graph (+1) or up it (-1), from the parent to its
                // fix stage.
                let dir = if (ty > fy) != back { 1.0 } else { -1.0 };
                let x = fx.min(tx) - inner;
                let ay = fy + box_h / 2.0 + 5.0 * dir;
                let dy = ty + box_h / 2.0 - 5.0 * dir;
                if back {
                    let lower = fy.max(ty);
                    pill = Some((fx + 4.0, lower - style.row_gap / 2.0 - PILL_H / 2.0));
                }
                straight(&[(fx, ay), (x, ay), (x, dy), (tx, dy)])
            }
            Shape::IntoFix { right } => {
                let d = if right {
                    (tx + tw, ty + box_h / 2.0)
                } else {
                    (tx, ty + box_h / 2.0)
                };
                let (from_col, from_row) = cell(&p.from).expect("planned routes have boxes");
                let (to_col, to_row) = cell(&p.to).expect("planned routes have boxes");
                // Another box of the route's own column between it and the
                // fix stage's row, which a leg straight down would cut.
                let (lo, hi) = (from_row.min(to_row), from_row.max(to_row));
                let leg_blocked = l
                    .nodes
                    .iter()
                    .any(|n| n.column == from_col && n.row != from_row && n.row >= lo && n.row <= hi);
                if from_col == to_col {
                    // From another box of its column: out of that box's
                    // right side and round into this one's.
                    let a = (fx + fw, fy + box_h / 2.0);
                    let out = a.0.max(d.0) + 20.0;
                    cubic(a, (out, a.1), (out, d.1), d)
                } else if from_row == to_row || leg_blocked {
                    // Side to side, through the gap between the columns.
                    let a = if right { (fx, fy + box_h / 2.0) } else { (fx + fw, fy + box_h / 2.0) };
                    let mid = (d.0 - a.0) / 2.0;
                    let curve = cubic(a, (a.0 + mid, a.1), (d.0 - mid, d.1), d);
                    if from_row == to_row || clear_of_boxes(&curve) {
                        curve
                    } else {
                        // A diagonal across the rows would cut a box on
                        // the way: down or up the gap beside the box it
                        // leaves instead, then along the fix stage's row,
                        // which no box blocks.
                        let gap = if right { fx - col_gap / 2.0 } else { fx + box_w + col_gap / 2.0 };
                        let elbow = straight(&[a, (gap, a.1), (gap, d.1), d]);
                        if clear_of_boxes(&elbow) { elbow } else { curve }
                    }
                } else {
                    // Out of the near edge of the box it comes from, a
                    // little off its middle towards the fix stage's side,
                    // then turning into that side.
                    let x = if right {
                        (fx + fw / 2.0).max(d.0 + 12.0).min(fx + fw - 6.0)
                    } else {
                        (fx + fw / 2.0).min(d.0 - 12.0).max(fx + 6.0)
                    };
                    let a = (x, if from_row < to_row { fy + box_h } else { fy });
                    cubic(a, (a.0, d.1), (a.0, d.1), d)
                }
            }
        };
        (curve, pill)
    };
    let cell_box = |widths: &[f32], i: usize| {
        let (x, y) = origin(&l.nodes[i].stage);
        (x, y, widths[i], box_h)
    };
    let mut routes: Vec<Route>;
    loop {
        routes = planned
            .iter()
            .zip(&shapes)
            .map(|(p, shape)| route(&widths, p, *shape))
            .collect();
        // A widened box goes back to its own width when a route runs
        // through it, or a route of its own runs through another box.
        if widths.iter().all(|w| *w <= box_w) {
            break;
        }
        let index = |stage: &str| l.nodes.iter().position(|n| n.stage == stage);
        let mut narrow: Vec<usize> = Vec::new();
        for (p, (pts, _)) in planned.iter().zip(&routes) {
            let ends = [index(&p.from), index(&p.to)];
            for i in 0..l.nodes.len() {
                let own = ends.contains(&Some(i));
                if (own && widths[i] <= box_w) || !cuts(cell_box(&widths, i), pts) {
                    continue;
                }
                narrow.extend(ends.into_iter().flatten().chain([i]).filter(|j| widths[*j] > box_w));
            }
        }
        if narrow.is_empty() {
            break;
        }
        for i in narrow {
            widths[i] = box_w;
        }
    }

    let scaled = |(x, y): (f32, f32)| point(px(x * s), px(y * s));
    let boxes = l
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let (x, y, w, h) = cell_box(&widths, i);
            (
                n.stage.clone(),
                Bounds::new(point(px(x * s), px(y * s)), size(px(w * s), px(h * s))),
            )
        })
        .collect();

    let edges = planned
        .into_iter()
        .zip(routes)
        .map(|(p, (curve, pill))| {
            let mut e = EdgePath {
                from: p.from,
                to: p.to,
                points: curve.into_iter().map(scaled).collect(),
                taken: p.taken,
                dashed: p.dashed,
                when: p.when,
                label: p.label,
                label_at: None,
                pill: false,
            };
            if e.label.is_some() {
                e.pill = pill.is_some();
                e.label_at = Some(match pill {
                    Some(at) => scaled(at),
                    None => e.label_origin(s),
                });
            }
            e
        })
        .collect();
    GraphGeometry {
        boxes,
        edges,
        scale: s,
        box_w,
    }
}

/// Whether the polyline `pts` passes strictly inside the box `(x, y, w,
/// h)`, off its edges, looked at every 2 px along each segment.
fn cuts((x, y, w, h): (f32, f32, f32, f32), pts: &[(f32, f32)]) -> bool {
    let inside = |(px, py): (f32, f32)| {
        px > x + 0.5 && px < x + w - 0.5 && py > y + 0.5 && py < y + h - 0.5
    };
    pts.windows(2).any(|seg| {
        let (a, b) = (seg[0], seg[1]);
        // Wholly to one side of the box: nothing to look at.
        if a.0.max(b.0) <= x || a.0.min(b.0) >= x + w || a.1.max(b.1) <= y || a.1.min(b.1) >= y + h {
            return false;
        }
        let len = ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt();
        let steps = (len / 2.0).ceil().max(1.0) as usize;
        (0..=steps).any(|i| {
            let t = i as f32 / steps as f32;
            inside((a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t))
        })
    })
}

/// A cubic Bézier from `a` to `d` as [`SAMPLES`] line segments.
fn cubic(a: (f32, f32), b: (f32, f32), c: (f32, f32), d: (f32, f32)) -> Vec<(f32, f32)> {
    (0..=SAMPLES)
        .map(|i| {
            let t = i as f32 / SAMPLES as f32;
            let u = 1.0 - t;
            let (w0, w1, w2, w3) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            (
                w0 * a.0 + w1 * b.0 + w2 * c.0 + w3 * d.0,
                w0 * a.1 + w1 * b.1 + w2 * c.1 + w3 * d.1,
            )
        })
        .collect()
}

/// The straight polyline through `corners`, each leg cut into a few
/// segments so the route's middle point lies halfway along it.
fn straight(corners: &[(f32, f32)]) -> Vec<(f32, f32)> {
    let steps = (SAMPLES / corners.len().saturating_sub(1).max(1)).max(1);
    let mut out = vec![corners[0]];
    for leg in corners.windows(2) {
        let (a, d) = (leg[0], leg[1]);
        out.extend((1..=steps).map(|i| {
            let t = i as f32 / steps as f32;
            (a.0 + (d.0 - a.0) * t, a.1 + (d.1 - a.1) * t)
        }));
    }
    out
}

/// A curve leaving `a` and arriving at `d` vertically, out to `apex` (a
/// height) and back: above both ends when `apex` is smaller, else below.
/// With the ends level it reaches `apex` halfway.
fn round_trip(a: (f32, f32), d: (f32, f32), apex: f32) -> Vec<(f32, f32)> {
    let reach = |y: f32| y + (apex - y) * 4.0 / 3.0;
    cubic(a, (a.0, reach(a.1)), (d.0, reach(d.1)), d)
}

/// [`round_trip`] with square sides: straight from `a` to `apex` (a
/// height), across and straight on to `d`, its two corners rounded. Its
/// middle point lies on the stretch across.
fn square_trip(a: (f32, f32), d: (f32, f32), apex: f32) -> Vec<(f32, f32)> {
    let r = 6.0f32.min((d.0 - a.0).abs() / 2.0).min((apex - a.1).abs());
    let dir = if d.0 >= a.0 { 1.0 } else { -1.0 };
    let v = if apex >= a.1 { 1.0 } else { -1.0 };
    let half = SAMPLES / 2;
    let corner = |from: (f32, f32), turn: (f32, f32), to: (f32, f32)| {
        (0..=half).map(move |i| {
            let t = i as f32 / half as f32;
            let u = 1.0 - t;
            (
                u * u * from.0 + 2.0 * u * t * turn.0 + t * t * to.0,
                u * u * from.1 + 2.0 * u * t * turn.1 + t * t * to.1,
            )
        })
    };
    let mut out = vec![a];
    out.extend(corner((a.0, apex - v * r), (a.0, apex), (a.0 + dir * r, apex)));
    out.extend(corner((d.0 - dir * r, apex), (d.0, apex), (d.0, apex - v * r)));
    out.push(d);
    out
}

impl GraphGeometry {
    /// The room the boxes and routes take, with a margin.
    pub(crate) fn size(&self) -> Size<Pixels> {
        let pad = px(PAD * self.scale());
        let corners = self
            .boxes
            .iter()
            .map(|(_, b)| b.bottom_right())
            .chain(self.edges.iter().flat_map(|e| e.points.iter().copied()));
        let (mut w, mut h) = (px(0.0), px(0.0));
        for p in corners {
            w = w.max(p.x);
            h = h.max(p.y);
        }
        size(w + pad, h + pad)
    }

    /// The scale the graph is drawn at: 1.0, or down to its style's
    /// `min_scale` to fit.
    pub(crate) fn scale(&self) -> f32 {
        self.scale
    }
}

impl EdgePath {
    /// A point halfway along the route, where its hover target sits.
    pub(crate) fn midpoint(&self) -> Point<Pixels> {
        self.points
            .get(self.points.len() / 2)
            .copied()
            .unwrap_or_default()
    }

    /// Where a route's label goes: just right of the top of its arc, or,
    /// for a route under the boxes, just under the box it arrives at, right
    /// of its arriving leg (straight there, where the rest of the bend is
    /// still well away).
    pub(crate) fn label_origin(&self, scale: f32) -> Point<Pixels> {
        let ys = || self.points.iter().map(|p| p.y);
        let top = ys().fold(px(f32::MAX), Pixels::min);
        let bottom = ys().fold(px(f32::MIN), Pixels::max);
        let ends_bottom = match (self.points.first(), self.points.last()) {
            (Some(a), Some(d)) => a.y.max(d.y),
            _ => bottom,
        };
        if let Some(arrival) = self.points.last().filter(|_| bottom > ends_bottom + px(1.0)) {
            return point(arrival.x + px(3.0 * scale), arrival.y + px(3.0 * scale));
        }
        let right = self.points.iter().map(|p| p.x).fold(px(0.0), Pixels::max);
        point(right + px(3.0 * scale), top - px(6.0 * scale))
    }
}

/// `l` with a box for each of `visited` it lacks, in one more column: a
/// stage a run went through that its workflow no longer has.
pub(crate) fn with_loose_stages<'a>(
    mut l: Layout,
    visited: impl IntoIterator<Item = &'a str>,
) -> Layout {
    let column = l.columns;
    let mut row = 0;
    for stage in visited {
        if l.nodes.iter().any(|n| n.stage == stage) {
            continue;
        }
        l.nodes.push(NodePos {
            stage: stage.to_string(),
            column,
            row,
        });
        row += 1;
    }
    if row > 0 {
        l.columns += 1;
        l.rows = l.rows.max(row);
    }
    l
}

/// `l` without the routes that skip columns and that the run never took
/// (`taken`, as `Run::path` pairs): the graph shows them only on **Show skip
/// routes**. Routes to the next column, back routes and loops stay, and so
/// does every route the run took. Done on the layout, before the routes get
/// their lanes, so the ones left keep the lanes nearest the boxes.
pub(crate) fn hide_untaken_skips(l: &mut Layout, taken: &[(String, String)]) {
    let nodes = &l.nodes;
    let column = |stage: &str| nodes.iter().find(|n| n.stage == stage).map(|n| n.column);
    l.edges.retain(|e| {
        let skips = matches!(
            (column(&e.from), column(&e.to)),
            (Some(from), Some(to)) if to > from + 1
        );
        !skips || taken.iter().any(|(a, b)| *a == e.from && *b == e.to)
    });
}

/// Stroke every route of `edges` (positioned from `origin`, the graph's
/// top-left in the window) with its arrowhead: `taken` routes in
/// `taken_color` over the rest in `idle_color`.
pub(crate) fn paint_edges(
    edges: &[EdgePath],
    origin: Point<Pixels>,
    scale: f32,
    taken_color: Rgba,
    idle_color: Rgba,
    window: &mut Window,
) {
    let (idle, taken): (Vec<&EdgePath>, Vec<&EdgePath>) = edges.iter().partition(|e| !e.taken);
    for e in idle.into_iter().chain(taken) {
        let color = if e.taken { taken_color } else { idle_color };
        let width = if e.taken { 2.0 } else { 1.3 } * scale;
        let Some((last, rest)) = e.points.split_last() else {
            continue;
        };
        let Some(first) = rest.first() else {
            continue;
        };
        let mut line = PathBuilder::stroke(px(width));
        if e.dashed {
            line = line.dash_array(&[px(4.0 * scale), px(3.0 * scale)]);
        }
        line.move_to(origin + *first);
        for p in &rest[1..] {
            line.line_to(origin + *p);
        }
        line.line_to(origin + *last);
        if let Ok(path) = line.build() {
            window.paint_path(path, color);
        }
        let before = rest.last().copied().unwrap_or(*first);
        if let Ok(path) = arrowhead(origin + before, origin + *last, 6.0 * scale).build() {
            window.paint_path(path, color);
        }
    }
}

/// How a stage box is drawn: its edge and fill, its name's colour, its
/// second line, the agent icon before its name, and what it says to a
/// screen reader.
pub(crate) struct BoxLook {
    pub edge: Rgba,
    pub fill: Rgba,
    /// A 2 px edge (a run's current stage) instead of 1 px.
    pub thick: bool,
    /// A dashed edge (a stage the start never reaches).
    pub dashed: bool,
    pub name_color: Rgba,
    /// The name's text size at full size (the style's `name_px`).
    pub name_px: f32,
    /// The line under the name, and its colour; none centres the name
    /// alone.
    pub line: Option<(String, Rgba)>,
    /// From [`stage_icon`].
    pub icon: Option<AnyElement>,
    pub aria: String,
    pub selected: bool,
    /// The fill under the pointer; none keeps `fill`.
    pub hover: Option<Rgba>,
}

/// Stage `stage`'s box at `b` (from [`graph_geometry`], drawn at scale
/// `s`): its name, after `look`'s icon, over its second line, both cut with
/// an ellipsis when they do not fit. The caller adds the click, the tooltip
/// and anything else, and any [`repeat_badge`] after every box.
pub(crate) fn stage_box(
    id: impl Into<SharedString>,
    stage: &str,
    b: Bounds<Pixels>,
    s: f32,
    look: BoxLook,
) -> Stateful<Div> {
    // The second line sits under the name's text, not under the icon.
    let indent = if look.icon.is_some() { 13.0 * s + 5.0 * s } else { 0.0 };
    div()
        .id(id.into())
        .role(gpui::Role::Button)
        .aria_label(look.aria)
        .aria_selected(look.selected)
        .absolute()
        .left(b.origin.x)
        .top(b.origin.y)
        .w(b.size.width)
        .h(b.size.height)
        .flex()
        .flex_col()
        .justify_center()
        .overflow_hidden()
        .px(px(8.0 * s))
        .rounded(px(6.0 * s))
        .border_color(look.edge)
        .when(look.thick, |d| d.border_2())
        .when(!look.thick, |d| d.border_1())
        .when(look.dashed, |d| d.border_dashed())
        .bg(look.fill)
        .cursor_pointer()
        .when_some(look.hover, |d, bg| d.hover(move |d| d.bg(bg)))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(5.0 * s))
                .min_w_0()
                .children(look.icon)
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(look.name_px * s))
                        .line_height(px((look.name_px + 3.0) * s))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(look.name_color)
                        .child(stage.to_string()),
                ),
        )
        .when_some(look.line, |d, (line, line_color)| {
            d.child(
                div()
                    .truncate()
                    .pl(px(indent))
                    .text_size(px(11.0 * s))
                    .line_height(px(14.0 * s))
                    .text_color(line_color)
                    .child(line),
            )
        })
}

/// The `×N` badge of a stage the run attempted `n` times, on the top right
/// corner of its box `b` (drawn at scale `s`): [`repeat_pill`]. Drawn after
/// the boxes, over them, since a box clips what it holds.
pub(crate) fn repeat_badge(
    id: impl Into<SharedString>,
    b: Bounds<Pixels>,
    s: f32,
    n: usize,
    edge: Rgba,
    fill: Rgba,
    text: Rgba,
) -> Stateful<Div> {
    repeat_pill(id, s, n, edge, fill, text)
        .absolute()
        // Over the corner, a little low, clear of a loop's label above.
        .top(b.top() - px(6.0 * s))
        // Its right edge just past the box's, so it reads as the corner's.
        .left(b.right() - px(BADGE_W * s - 4.0 * s))
}

/// The `×N` pill of a stage the run attempted `n` times (drawn at scale
/// `s`): `text` on `fill`, edged in the stage's colour `edge`, with `N
/// attempts` in its tooltip. On a graph box's corner ([`repeat_badge`]) or
/// inline in the List view's row.
pub(crate) fn repeat_pill(
    id: impl Into<SharedString>,
    s: f32,
    n: usize,
    edge: Rgba,
    fill: Rgba,
    text: Rgba,
) -> Stateful<Div> {
    let h = 16.0 * s;
    div()
        .id(id.into())
        .flex_none()
        .h(px(h))
        .min_w(px(BADGE_W * s))
        .px(px(4.0 * s))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(h / 2.0))
        .border_1()
        .border_color(edge)
        .bg(fill)
        .text_size(px(11.0 * s))
        .line_height(px(14.0 * s))
        .text_color(text)
        .tooltip(tip(format!("{n} attempts")))
        .child(format!("×{n}"))
}

/// The List view's rows, from the run graph's layout `l` (fix stages
/// tucked): each stage with whether it is tucked under its parent. Main
/// stages go by column, then row; each tucked stage comes right under its
/// parent (two under one parent in their row order); a stage on a branch
/// row comes after the rest of its column, as the graph draws it.
pub(crate) fn rail_rows(l: &Layout) -> Vec<(String, bool)> {
    let tucked = |stage: &str| l.tucked.iter().any(|(s, _)| s == stage);
    let mut main: Vec<&NodePos> = l.nodes.iter().filter(|n| !tucked(&n.stage)).collect();
    main.sort_by_key(|n| (n.column, n.row));
    let mut rows = Vec::with_capacity(l.nodes.len());
    for n in main {
        rows.push((n.stage.clone(), false));
        let mut fixes: Vec<&NodePos> = l
            .nodes
            .iter()
            .filter(|f| l.tucked.iter().any(|(s, p)| *s == f.stage && *p == n.stage))
            .collect();
        fixes.sort_by_key(|f| f.row);
        rows.extend(fixes.into_iter().map(|f| (f.stage.clone(), true)));
    }
    // A tucked stage whose parent has no node: never from
    // `tuck_fix_stages`, but listed rather than lost.
    for n in &l.nodes {
        if !rows.iter().any(|(s, _)| *s == n.stage) {
            rows.push((n.stage.clone(), tucked(&n.stage)));
        }
    }
    rows
}

/// The icon of `kind`, the agent running stage `stage`, for its box, with
/// the agent's name in the tooltip (`id_prefix` keeps its element id apart
/// from another graph's).
pub(crate) fn stage_icon(id_prefix: &str, stage: &str, kind: &AgentKind, s: f32) -> AnyElement {
    div()
        .id(SharedString::from(format!("{id_prefix}-stage-agent-{stage}")))
        .flex_none()
        .flex()
        .items_center()
        .h(px(16.0 * s))
        .tooltip(tip(agent_display(kind)))
        .child(agent_icon(kind, 13.0 * s))
        .into_any_element()
}

/// A filled triangle with its tip at `tip`, pointing from `from`.
fn arrowhead(from: Point<Pixels>, tip: Point<Pixels>, len: f32) -> PathBuilder {
    let (dx, dy) = (f32::from(tip.x - from.x), f32::from(tip.y - from.y));
    let norm = (dx * dx + dy * dy).sqrt().max(f32::EPSILON);
    let (ux, uy) = (dx / norm, dy / norm);
    let base = (f32::from(tip.x) - ux * len, f32::from(tip.y) - uy * len);
    let half = len * 0.5;
    let mut b = PathBuilder::fill();
    b.move_to(tip);
    b.line_to(point(px(base.0 - uy * half), px(base.1 + ux * half)));
    b.line_to(point(px(base.0 + uy * half), px(base.1 - ux * half)));
    b.close();
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::factory::{Blueprint, EdgeKind, Rerun, layout, reruns_for};
    use crate::workspace::factory_board::{edge_label, run_edge_label};

    fn pair(a: &str, b: &str) -> (String, String) {
        (a.to_string(), b.to_string())
    }

    fn builtin_layout() -> Layout {
        let bp = Blueprint::builtin();
        layout(&bp, &reruns_for(&bp, None))
    }

    fn ready_pr() -> Blueprint {
        Blueprint::builtin_named("Request to Ready PR").unwrap()
    }

    /// `l`'s geometry, its routes labelled as the Factory view labels
    /// `bp`'s.
    fn labelled(bp: &Blueprint, l: &Layout, taken: &[(String, String)], width: Pixels) -> GraphGeometry {
        let style = GraphStyle {
            min_scale: 0.8,
            ..GraphStyle::WORKFLOW
        };
        graph_geometry(l, taken, width, style, |e| edge_label(bp, None, e))
    }

    fn geometry(l: &Layout, taken: &[(String, String)], width: Pixels) -> GraphGeometry {
        labelled(&Blueprint::builtin(), l, taken, width)
    }

    /// Whether `p` lies inside `b`, off its edges.
    fn strictly_inside(b: &Bounds<Pixels>, p: Point<Pixels>) -> bool {
        p.x > b.left() + px(0.5) && p.x < b.right() - px(0.5) && p.y > b.top() + px(0.5) && p.y < b.bottom() - px(0.5)
    }

    #[test]
    fn ready_pr_routes_go_round_every_other_box() {
        // Every route shown, skips included, and a retry on both fix stages.
        let bp = ready_pr();
        let mut reruns = reruns_for(&bp, None);
        reruns.push(("code_review_fixes".into(), Rerun::Retry));
        reruns.push(("ci_fixes".into(), Rerun::Retry));
        let l = layout(&bp, &reruns);
        for width in [px(700.0), px(1400.0), px(2400.0)] {
            let g = labelled(&bp, &l, &[], width);
            assert_eq!(g.boxes.len(), 13);
            assert!(g.boxes.iter().all(|(_, b)| b.size.width >= px(120.0)), "boxes stay readable");
            for e in &g.edges {
                for (stage, b) in &g.boxes {
                    if *stage == e.from || *stage == e.to {
                        continue;
                    }
                    assert!(
                        !e.points.iter().any(|p| strictly_inside(b, *p)),
                        "{} → {} runs through {stage}'s box at {width:?}",
                        e.from,
                        e.to
                    );
                }
            }
        }
    }

    #[test]
    fn ready_pr_loops_carry_their_caps_clear_of_the_boxes() {
        let bp = ready_pr();
        let l = layout(&bp, &reruns_for(&bp, None));
        for width in [px(700.0), px(1400.0), px(2400.0)] {
            let g = labelled(&bp, &l, &[pair("ci_fixes", "monitor_ci")], width);
            let s = g.scale();
            for (from, to, label) in [
                ("code_review_fixes", "self_review", "fixes · max 2"),
                ("ci_fixes", "monitor_ci", "fixes · max 3"),
            ] {
                let e = edge(&g, from, to);
                assert_eq!(e.label.as_deref(), Some(label));
                // The label's room: its origin, about 70 × 14 at 11 px.
                let at = e.label_origin(s);
                let room = Bounds::new(at, size(px(70.0 * s), px(14.0 * s)));
                for (stage, b) in &g.boxes {
                    assert!(!room.intersects(b), "{from}'s loop label covers {stage} at {width:?}");
                }
                for other in &g.edges {
                    assert!(
                        !other.points.iter().any(|p| strictly_inside(&room, *p)),
                        "{from}'s loop label sits on {} → {} at {width:?}",
                        other.from,
                        other.to
                    );
                }
                let size = g.size();
                assert!(room.right() <= size.width && room.bottom() <= size.height + px(1.0));
            }
            assert!(edge(&g, "ci_fixes", "monitor_ci").taken);
        }
    }

    fn edge<'a>(g: &'a GraphGeometry, from: &str, to: &str) -> &'a EdgePath {
        g.edges
            .iter()
            .find(|e| e.from == from && e.to == to)
            .unwrap_or_else(|| panic!("no edge {from} → {to}"))
    }

    #[test]
    fn default_graph_fits_and_marks_the_taken_path() {
        let taken = [
            pair("triage", "spec"),
            pair("spec", "implement"),
            pair("implement", "verify"),
            pair("verify", "handoff"),
        ];
        // Six boxes now (verify joined): 1170 px at full size, so 1000 shrinks
        // it without reaching the floor.
        let g = geometry(&builtin_layout(), &taken, px(1000.0));
        assert!(g.scale() < 1.0, "a pane narrower than the graph shrinks it");
        let names: Vec<&str> = g.boxes.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["triage", "spec", "plan", "implement", "verify", "handoff"]);
        for w in g.boxes.windows(2) {
            assert!(w[0].1.right() < w[1].1.left(), "left to right");
            assert_eq!(w[0].1.top(), w[1].1.top(), "one row");
        }
        assert!(edge(&g, "triage", "spec").taken);
        let skip = edge(&g, "triage", "handoff");
        assert!(!skip.taken && !skip.dashed);
        let lowest_box = g.boxes.iter().map(|(_, b)| b.bottom()).max().unwrap();
        let n = skip.points.len();
        assert!(n > 2);
        assert!(
            skip.points[1..n - 1].iter().all(|p| p.y > lowest_box),
            "a route skipping columns passes below every box"
        );
        let size = g.size();
        assert!(size.width <= px(1000.0));
        assert!(g.boxes.iter().all(|(_, b)| b.right() <= size.width));
    }

    /// The space between the first two boxes.
    fn first_gap(g: &GraphGeometry) -> Pixels {
        g.boxes[1].1.left() - g.boxes[0].1.right()
    }

    #[test]
    fn a_wide_pane_stretches_the_gaps_not_the_boxes() {
        let natural = geometry(&builtin_layout(), &[], px(1170.0));
        assert_eq!(natural.boxes[0].1.size.width, px(150.0));
        assert_eq!(first_gap(&natural), px(50.0));

        let g = geometry(&builtin_layout(), &[], px(1200.0));
        assert!((g.scale() - 1.0).abs() < 1e-6, "boxes never scale up");
        assert_eq!(g.boxes[0].1.size.width, px(150.0));
        assert_eq!(g.boxes[0].1.size.height, natural.boxes[0].1.size.height);
        assert!(first_gap(&g) > px(50.0), "the gaps take the room");
        assert!((f32::from(g.size().width) - 1200.0).abs() < 0.5, "it fills the pane");
        // Routes follow the boxes: the adjacent route ends at the next box.
        let spec = g.boxes[1].1;
        let route = edge(&g, "triage", "spec");
        assert!((route.points.last().unwrap().x - spec.left()).abs() < px(0.01));
    }

    #[test]
    fn the_gaps_stop_growing_at_three_times_their_natural_width() {
        let g = geometry(&builtin_layout(), &[], px(3000.0));
        assert_eq!(g.boxes[0].1.size.width, px(150.0));
        assert_eq!(first_gap(&g), px(150.0));
        assert!(g.size().width < px(3000.0));
    }

    #[test]
    fn a_narrow_graph_stops_shrinking_at_0_8() {
        let g = geometry(&builtin_layout(), &[], px(200.0));
        assert_eq!(g.boxes[0].1.size.width, px(120.0));
        assert_eq!(first_gap(&g), px(40.0));
        assert!(g.size().width > px(200.0), "it scrolls instead");
        assert!((g.scale() - 0.8).abs() < 1e-6);
    }

    #[test]
    fn a_floor_of_1_0_keeps_full_size_boxes_and_scrolls() {
        let bp = Blueprint::builtin();
        let g = graph_geometry(&builtin_layout(), &[], px(200.0), GraphStyle::WORKFLOW, |e| edge_label(&bp, None, e));
        assert_eq!(g.boxes[0].1.size.width, px(150.0));
        assert_eq!(g.boxes[0].1.size.height, px(46.0));
        assert_eq!(first_gap(&g), px(50.0));
        assert!(g.size().width > px(200.0), "it scrolls instead");
        assert!((g.scale() - 1.0).abs() < 1e-6);
    }

    #[test]
    fn an_off_blueprint_step_is_dashed() {
        let taken = [
            pair("triage", "implement"),
            pair("implement", "triage"),
        ];
        let g = geometry(&builtin_layout(), &taken, px(700.0));
        let dashed: Vec<&EdgePath> = g.edges.iter().filter(|e| e.dashed).collect();
        assert_eq!(dashed.len(), 1);
        assert_eq!((dashed[0].from.as_str(), dashed[0].to.as_str()), ("implement", "triage"));
        assert!(dashed[0].taken);
        assert!(edge(&g, "triage", "implement").taken);
        assert!(!edge(&g, "triage", "implement").dashed);
        // It points back, so it routes above the boxes.
        let top = g.boxes.iter().map(|(_, b)| b.top()).min().unwrap();
        let n = dashed[0].points.len();
        assert!(dashed[0].points[1..n - 1].iter().all(|p| p.y < top));
    }

    #[test]
    fn a_reverify_lap_draws_as_a_taken_route() {
        // Verify again from the handoff: the handoff's Done routes to
        // verify, which no route of the workflow declares.
        let bp = ready_pr();
        let lap = [
            "implement", "self_review", "verify", "sync_base", "create_pr", "monitor_ci", "handoff", "verify",
            "sync_base",
        ];
        let taken: Vec<(String, String)> = lap.windows(2).map(|w| pair(w[0], w[1])).collect();
        assert!(bp.stage("handoff").unwrap().to.iter().all(|r| r.stage != "verify"));
        let mut l = with_loose_stages(layout(&bp, &reruns_for(&bp, None)), lap);
        hide_untaken_skips(&mut l, &taken);
        for width in [px(700.0), px(1400.0)] {
            let g = labelled(&bp, &l, &taken, width);
            let back = edge(&g, "handoff", "verify");
            assert!(back.taken && back.dashed);
            assert!(back.points.len() > 2);
            // Drawn once, beside the declared routes the run took.
            assert_eq!(g.edges.iter().filter(|e| e.from == "handoff" && e.to == "verify").count(), 1);
            assert!(edge(&g, "verify", "sync_base").taken);
        }
    }

    #[test]
    fn feedback_loop_is_labelled() {
        let g = geometry(&builtin_layout(), &[pair("spec", "spec")], px(700.0));
        let lp = edge(&g, "spec", "spec");
        assert_eq!(lp.label.as_deref(), Some("feedback"));
        assert!(lp.taken && !lp.dashed);
        let spec = g.boxes.iter().find(|(n, _)| n == "spec").unwrap().1;
        assert!(lp.points.iter().all(|p| p.y <= spec.top()), "an arc on top of the box");
        assert!(lp.points.iter().any(|p| p.y < spec.top()));
    }

    #[test]
    fn a_step_to_a_stage_with_no_box_is_left_out() {
        let g = geometry(&builtin_layout(), &[pair("triage", "review")], px(700.0));
        assert!(g.edges.iter().all(|e| e.to != "review"));
        assert!(g.edges.iter().all(|e| !e.dashed));
    }

    #[test]
    fn loose_stages_get_a_last_column() {
        let l = with_loose_stages(builtin_layout(), ["triage", "review"]);
        let review = l.nodes.iter().find(|n| n.stage == "review").unwrap();
        assert_eq!(review.column, 6);
        assert_eq!(l.columns, 7);
        assert_eq!(l.nodes.iter().filter(|n| n.stage == "triage").count(), 1);
        let g = geometry(&l, &[pair("triage", "review")], px(900.0));
        assert!(edge(&g, "triage", "review").dashed);
    }

    fn routes(l: &Layout) -> Vec<(&str, &str)> {
        l.edges
            .iter()
            .map(|e| (e.from.as_str(), e.to.as_str()))
            .collect()
    }

    #[test]
    fn hide_untaken_skips_keeps_taken_and_adjacent() {
        // The builtin's routes: triage→spec, triage→implement,
        // triage→handoff, spec→implement, spec→plan, plan→implement,
        // implement→verify, verify→handoff, and the spec and plan feedback
        // loops. The run went triage → spec → implement.
        let mut l = builtin_layout();
        let taken = [pair("triage", "spec"), pair("spec", "implement")];
        hide_untaken_skips(&mut l, &taken);
        let mut kept = routes(&l);
        kept.sort();
        assert_eq!(
            kept,
            [
                ("implement", "verify"),
                ("plan", "implement"),
                ("plan", "plan"),
                ("spec", "implement"),
                ("spec", "plan"),
                ("spec", "spec"),
                ("triage", "spec"),
                ("verify", "handoff"),
            ],
            "the skips from triage go; taken, adjacent and loop routes stay"
        );

        // A skip the run took stays.
        let mut l = builtin_layout();
        hide_untaken_skips(&mut l, &[pair("triage", "implement")]);
        assert!(routes(&l).contains(&("triage", "implement")));
        assert!(!routes(&l).contains(&("triage", "handoff")));
    }

    /// The Ready PR layout as a run pane draws it: a box for each of
    /// `visited` it lacks, then fix stages tucked under their parents, with
    /// a retry on two of them when `retries`.
    fn ready_pr_run_layout(retries: bool, visited: &[&str]) -> (Blueprint, Layout) {
        let bp = ready_pr();
        let mut reruns = reruns_for(&bp, None);
        if retries {
            reruns.push(("code_review_fixes".into(), Rerun::Retry));
            reruns.push(("ci_fixes".into(), Rerun::Retry));
        }
        let mut l = with_loose_stages(layout(&bp, &reruns), visited.iter().copied());
        ::factory::tuck_fix_stages(&mut l);
        (bp, l)
    }

    fn tucked_ready_pr(retries: bool) -> (Blueprint, Layout) {
        ready_pr_run_layout(retries, &[])
    }

    /// `l`'s geometry in the run graph's style, labelled as a run pane
    /// labels it.
    fn run_geometry(bp: &Blueprint, l: &Layout, taken: &[(String, String)], width: Pixels) -> GraphGeometry {
        graph_geometry(l, taken, width, GraphStyle::RUN, |e| run_edge_label(bp, None, &l.tucked, e))
    }

    fn bounds<'a>(g: &'a GraphGeometry, stage: &str) -> &'a Bounds<Pixels> {
        &g.boxes.iter().find(|(n, _)| n == stage).unwrap_or_else(|| panic!("no box {stage}")).1
    }

    /// Whether route `pts` passes strictly inside `b`, looked at every 2 px
    /// along it, not just at its points.
    fn route_cuts(b: &Bounds<Pixels>, pts: &[Point<Pixels>]) -> bool {
        let f = |p: &Point<Pixels>| (f32::from(p.x), f32::from(p.y));
        let rect = (
            f32::from(b.left()),
            f32::from(b.top()),
            f32::from(b.size.width),
            f32::from(b.size.height),
        );
        cuts(rect, &pts.iter().map(f).collect::<Vec<_>>())
    }

    /// The room a route's label takes: about 6.2 px a character at 11 px,
    /// a pill 16 high with 6 px each side.
    fn label_room(e: &EdgePath, s: f32) -> Option<Bounds<Pixels>> {
        let at = e.label_at?;
        let chars = e.label.as_ref()?.chars().count() as f32;
        let (w, h) = if e.pill { (6.2 * chars + 12.0, 16.0) } else { (6.2 * chars, 14.0) };
        Some(Bounds::new(at, size(px(w * s), px(h * s))))
    }

    #[test]
    fn a_run_graph_of_ready_pr_fits_a_1280_px_pane_at_full_size() {
        // A 1280 px pane leaves 1260 for the graph.
        let (bp, mut l) = tucked_ready_pr(false);
        hide_untaken_skips(&mut l, &[]);
        let g = run_geometry(&bp, &l, &[], px(1260.0));
        assert!((g.scale() - 1.0).abs() < 1e-6);
        assert_eq!(g.box_w, 108.0);
        assert_eq!(g.boxes.len(), 13);
        assert!(g.size().width <= px(1260.5), "{:?}", g.size());
        for (stage, b) in &g.boxes {
            assert_eq!(b.size.height, px(40.0), "{stage}");
            if !matches!(stage.as_str(), "code_review_fixes" | "resolve_conflicts") {
                assert_eq!(b.size.width, px(108.0), "{stage}");
            }
        }
        // Ten columns: the fix stages share their parent's.
        let main_top = bounds(&g, "triage").top();
        assert_eq!(g.boxes.iter().filter(|(_, b)| b.top() == main_top).count(), 10);
    }

    #[test]
    fn a_narrow_run_graph_keeps_full_size_and_scrolls() {
        let (bp, mut l) = tucked_ready_pr(false);
        hide_untaken_skips(&mut l, &[]);
        let g = run_geometry(&bp, &l, &[], px(900.0));
        assert!((g.scale() - 1.0).abs() < 1e-6, "the run graph never shrinks");
        assert!(g.size().width > px(900.0), "it scrolls instead");
        assert_eq!(bounds(&g, "triage").size, size(px(108.0), px(40.0)));
        assert_eq!(first_gap(&g), px(16.0));
    }

    /// No route of `g` runs through a box other than its own two, or
    /// through any label's room, and no label covers a box.
    fn assert_clear(g: &GraphGeometry, at: &str) {
        let s = g.scale();
        let rooms: Vec<(&EdgePath, Bounds<Pixels>)> =
            g.edges.iter().filter_map(|e| Some((e, label_room(e, s)?))).collect();
        for e in &g.edges {
            for (stage, b) in &g.boxes {
                if *stage == e.from || *stage == e.to {
                    continue;
                }
                assert!(!route_cuts(b, &e.points), "{} → {} runs through {stage} {at}", e.from, e.to);
            }
            for (owner, room) in &rooms {
                assert!(
                    !route_cuts(room, &e.points),
                    "{} → {} runs through the label of {} → {} {at}",
                    e.from,
                    e.to,
                    owner.from,
                    owner.to
                );
            }
        }
        for (owner, room) in &rooms {
            for (stage, b) in &g.boxes {
                assert!(!room.intersects(b), "the label of {} → {} covers {stage} {at}", owner.from, owner.to);
            }
        }
    }

    #[test]
    fn run_graph_routes_and_labels_keep_clear_of_boxes_and_lines() {
        // A run that went round both fix loops, verified again from the
        // handoff (a dashed route back) and ran a stage its workflow lost.
        let lap = [
            "implement", "self_review", "code_review_fixes", "self_review", "verify", "sync_base", "create_pr",
            "monitor_ci", "ci_fixes", "monitor_ci", "handoff", "verify", "sync_base", "lost",
        ];
        let lap_taken: Vec<(String, String)> = lap.windows(2).map(|w| pair(w[0], w[1])).collect();
        for retries in [false, true] {
            for show_skips in [false, true] {
                for taken in [Vec::new(), lap_taken.clone()] {
                    let (bp, mut l) = ready_pr_run_layout(retries, &lap);
                    if !show_skips {
                        hide_untaken_skips(&mut l, &taken);
                    }
                    for width in [px(900.0), px(1260.0), px(1600.0), px(2400.0)] {
                        let g = run_geometry(&bp, &l, &taken, width);
                        let at = format!("at {width:?}, retries {retries}, skips {show_skips}, taken {}", taken.len());
                        // The fix stages with long names widen into the
                        // empty cell to their right; ci_fixes fits as it is.
                        assert_eq!(bounds(&g, "code_review_fixes").size.width, px(140.0), "{at}");
                        assert_eq!(bounds(&g, "resolve_conflicts").size.width, px(140.0), "{at}");
                        assert_eq!(bounds(&g, "ci_fixes").size.width, px(108.0), "{at}");
                        assert_clear(&g, &at);
                        if !taken.is_empty() {
                            let back = edge(&g, "handoff", "verify");
                            assert!(back.taken && back.dashed, "{at}");
                            assert!(edge(&g, "ci_fixes", "monitor_ci").taken, "{at}");
                        }
                        if retries {
                            // A fix stage's own loop hangs under its box,
                            // clear of its loop with its parent above it.
                            let lp = edge(&g, "ci_fixes", "ci_fixes");
                            let b = bounds(&g, "ci_fixes");
                            assert!(lp.points.iter().all(|p| p.y >= b.bottom()), "{at}");
                            assert_eq!(lp.label.as_deref(), Some("retry"));
                        }
                    }
                }
            }
        }
    }

    /// A layout built by hand: `nodes` as (stage, column, row), `edges` as
    /// (from, to, kind) with a retry on each self-loop, and `tucked`.
    fn hand_layout(nodes: &[(&str, usize, usize)], edges: &[(&str, &str, EdgeKind)], tucked: &[(&str, &str)]) -> Layout {
        Layout {
            nodes: nodes
                .iter()
                .map(|(stage, column, row)| NodePos {
                    stage: stage.to_string(),
                    column: *column,
                    row: *row,
                })
                .collect(),
            edges: edges
                .iter()
                .map(|(from, to, kind)| Edge {
                    from: from.to_string(),
                    to: to.to_string(),
                    kind: *kind,
                    when: None,
                    rerun: (*kind == EdgeKind::SelfLoop).then_some(Rerun::Retry),
                })
                .collect(),
            columns: nodes.iter().map(|n| n.1 + 1).max().unwrap_or(0),
            rows: nodes.iter().map(|n| n.2 + 1).max().unwrap_or(0),
            tucked: tucked.iter().map(|(s, p)| (s.to_string(), p.to_string())).collect(),
            ends: Default::default(),
        }
    }

    /// Whether two polylines cross each other.
    fn routes_cross(a: &[Point<Pixels>], b: &[Point<Pixels>]) -> bool {
        let f = |p: &Point<Pixels>| (f32::from(p.x), f32::from(p.y));
        let side = |o: (f32, f32), p: (f32, f32), q: (f32, f32)| (p.0 - o.0) * (q.1 - o.1) - (p.1 - o.1) * (q.0 - o.0);
        a.windows(2).any(|s| {
            let (p1, p2) = (f(&s[0]), f(&s[1]));
            b.windows(2).any(|t| {
                let (q1, q2) = (f(&t[0]), f(&t[1]));
                side(p1, p2, q1) * side(p1, p2, q2) < 0.0 && side(q1, q2, p1) * side(q1, q2, p2) < 0.0
            })
        })
    }

    /// A fix loop's cap, a loop's `retry`, nothing else.
    fn hand_label(e: &Edge) -> Option<String> {
        match (e.kind, e.rerun) {
            (_, Some(_)) => Some("retry".into()),
            (EdgeKind::Back, None) => Some("max 2".into()),
            _ => None,
        }
    }

    #[test]
    fn two_fix_stages_under_one_parent_route_round_the_column() {
        use EdgeKind::{Back, Forward, SelfLoop};
        // p has two fix stages, f1 right under it and f2 under f1; c, a
        // branch beside f1, and b both go into f1, and a into f2.
        let l = hand_layout(
            &[("a", 0, 0), ("p", 1, 0), ("f1", 1, 1), ("f2", 1, 2), ("b", 2, 0), ("c", 2, 1)],
            &[
                ("a", "p", Forward),
                ("p", "f1", Forward),
                ("p", "f2", Forward),
                ("f1", "p", Back),
                ("f2", "p", Back),
                ("f2", "f2", SelfLoop),
                ("p", "b", Forward),
                ("p", "c", Forward),
                ("c", "f1", Forward),
                ("b", "f1", Forward),
                ("a", "f2", Forward),
            ],
            &[("f1", "p"), ("f2", "p")],
        );
        for width in [px(400.0), px(1000.0)] {
            let g = graph_geometry(&l, &[], width, GraphStyle::RUN, hand_label);
            let at = format!("at {width:?}");
            assert_clear(&g, &at);
            let (pb, f1, f2) = (bounds(&g, "p"), bounds(&g, "f1"), bounds(&g, "f2"));
            // f1's loop runs straight between the boxes, f2's round the
            // column's left, never over f1.
            assert!(edge(&g, "f1", "p").pill && edge(&g, "f2", "p").pill, "{at}");
            for (from, to) in [("p", "f2"), ("f2", "p")] {
                let e = edge(&g, from, to);
                assert!(e.points.iter().any(|p| p.x < pb.left()), "{from} → {to} goes round the left {at}");
            }
            let (down, up) = (&edge(&g, "p", "f2").points, &edge(&g, "f2", "p").points);
            assert!(!routes_cross(down, up), "the routes round the left nest, not cross {at}");
            assert!(
                down[0] != *up.last().unwrap() && up[0] != *down.last().unwrap(),
                "they meet each box at different heights {at}"
            );
            // f2's pill sits between f1 and f2, off every box and line
            // (`assert_clear`).
            let room = label_room(edge(&g, "f2", "p"), g.scale()).unwrap();
            assert!(room.top() > f1.bottom() && room.bottom() < f2.top(), "{at}");
            // Routes into f1 from the right end on its right side, the one
            // from the left into f2's left side.
            for from in ["b", "c"] {
                let last = *edge(&g, from, "f1").points.last().unwrap();
                assert!((last.x - f1.right()).abs() < px(0.01), "{from} → f1 {at}");
            }
            let into_f2 = edge(&g, "a", "f2");
            let (before, last) = (into_f2.points[into_f2.points.len() - 2], *into_f2.points.last().unwrap());
            assert!((last.x - f2.left()).abs() < px(0.01) && before.x < last.x, "a → f2 {at}");
        }
    }

    #[test]
    fn a_widened_box_narrows_when_a_route_would_cross_it() {
        use EdgeKind::Forward;
        let long = "a_branch_stage_with_a_very_long_name";
        let nodes = [("x", 0, 0), ("y", 1, 0), (long, 1, 1), ("z", 2, 0)];
        let base = [("x", "y", Forward), ("x", long, Forward), ("y", "z", Forward)];
        let width_of = |edges: &[(&str, &str, EdgeKind)]| {
            let l = hand_layout(&nodes, edges, &[]);
            let g = graph_geometry(&l, &[], px(600.0), GraphStyle::RUN, hand_label);
            assert_clear(&g, &format!("{} routes", edges.len()));
            bounds(&g, long).size.width
        };
        // Nothing in the way: it fills the cell to its right.
        assert_eq!(width_of(&base), px(232.0));
        // A skip from x arrives at z's bottom through that cell.
        assert_eq!(width_of(&[base.as_slice(), &[("x", "z", Forward)]].concat()), px(108.0));
        // Its own route to z would start past z's left side.
        assert_eq!(width_of(&[base.as_slice(), &[(long, "z", Forward)]].concat()), px(108.0));
        // The Workflows page never widens.
        let l = hand_layout(&nodes, &base, &[]);
        let g = graph_geometry(&l, &[], px(600.0), GraphStyle::WORKFLOW, hand_label);
        assert_eq!(bounds(&g, long).size.width, px(150.0));
    }

    #[test]
    fn fix_loops_go_straight_down_and_up_with_a_pill_beside_them() {
        let (bp, mut l) = tucked_ready_pr(false);
        hide_untaken_skips(&mut l, &[]);
        for width in [px(900.0), px(1260.0)] {
            let g = run_geometry(&bp, &l, &[], width);
            for (fix, parent, cap) in [
                ("code_review_fixes", "self_review", "max 2"),
                ("resolve_conflicts", "sync_base", "max 2"),
                ("ci_fixes", "monitor_ci", "max 3"),
            ] {
                let (pb, fb) = (bounds(&g, parent), bounds(&g, fix));
                assert_eq!(pb.left(), fb.left(), "{fix} sits in {parent}'s column");
                assert_eq!(fb.top(), pb.bottom() + px(40.0), "{fix} sits right under {parent}");
                let centre = pb.left() + pb.size.width / 2.0;
                let down = edge(&g, parent, fix);
                let up = edge(&g, fix, parent);
                let x = |e: &EdgePath| e.points[0].x;
                assert!(down.points.iter().all(|p| p.x == x(down)) && x(down) < centre, "{fix}: down, left of centre");
                assert!(up.points.iter().all(|p| p.x == x(up)) && x(up) > centre, "{fix}: up, right of centre");
                assert_eq!(down.points.first().unwrap().y, pb.bottom());
                assert_eq!(down.points.last().unwrap().y, fb.top(), "{fix}: the arrow goes down into it");
                assert_eq!(up.points.first().unwrap().y, fb.top());
                assert_eq!(up.points.last().unwrap().y, pb.bottom(), "{fix}: the arrow goes up into {parent}");
                assert!(!down.pill && down.label.is_none());
                assert!(up.pill);
                assert_eq!(up.label.as_deref(), Some(cap));
                let room = label_room(up, g.scale()).unwrap();
                assert!(room.left() > x(up), "{fix}: the pill is right of the route up");
                assert!(room.top() > pb.bottom() && room.bottom() < fb.top(), "{fix}: between the boxes");
            }
        }
    }

    #[test]
    fn a_route_into_a_fix_stage_from_elsewhere_ends_on_its_right_side() {
        let (bp, mut l) = tucked_ready_pr(false);
        hide_untaken_skips(&mut l, &[]);
        // Fix routes stay: none of them skips a column.
        for (from, to) in [
            ("verify", "code_review_fixes"),
            ("self_review", "code_review_fixes"),
            ("code_review_fixes", "self_review"),
        ] {
            assert!(routes(&l).contains(&(from, to)), "{from} → {to}");
        }
        for width in [px(900.0), px(1260.0)] {
            let g = run_geometry(&bp, &l, &[], width);
            let fb = bounds(&g, "code_review_fixes");
            let vb = bounds(&g, "verify");
            let e = edge(&g, "verify", "code_review_fixes");
            let (first, last) = (e.points[0], *e.points.last().unwrap());
            assert_eq!(first.y, vb.bottom(), "it leaves verify's bottom");
            assert!((last.x - fb.right()).abs() < px(0.01), "it ends on the right side");
            assert!((last.y - (fb.top() + fb.size.height / 2.0)).abs() < px(0.01), "at mid-height");
            let before = e.points[e.points.len() - 2];
            assert!(before.x > last.x, "the arrow points left into the box");
            assert!(e.points.iter().all(|p| p.x >= fb.right() - px(0.01)), "never over the box");
        }
    }

    #[test]
    fn edges_with_a_when_get_a_hover_point_on_their_path() {
        let g = geometry(&builtin_layout(), &[], px(700.0));
        let e = edge(&g, "triage", "spec");
        assert!(e.when.is_some());
        let m = e.midpoint();
        assert!(e.points.contains(&m));
    }

    /// A workflow from `(stage, routes)` pairs, starting at `start`.
    fn yaml_bp(stages: &[(&str, &[&str])], start: &str) -> Blueprint {
        let mut y = format!("blueprint:\n  start:\n    to: {start}\n  stages:\n");
        for (name, to) in stages {
            y.push_str(&format!("    {name}:\n      prompt: hi\n      to:\n"));
            for t in *to {
                y.push_str(&format!("        - stage: {t}\n"));
            }
        }
        Blueprint::parse(&y, &|_| Ok(String::new())).expect("test blueprint parses")
    }

    fn rows(want: &[(&str, bool)]) -> Vec<(String, bool)> {
        want.iter().map(|(s, t)| (s.to_string(), *t)).collect()
    }

    #[test]
    fn the_rail_lists_ready_pr_with_fix_stages_under_their_parents() {
        let (_, l) = tucked_ready_pr(false);
        assert_eq!(
            rail_rows(&l),
            rows(&[
                ("triage", false),
                ("spec", false),
                ("plan", false),
                ("implement", false),
                ("self_review", false),
                ("code_review_fixes", true),
                ("verify", false),
                ("sync_base", false),
                ("resolve_conflicts", true),
                ("create_pr", false),
                ("monitor_ci", false),
                ("ci_fixes", true),
                ("handoff", false),
            ])
        );
    }

    #[test]
    fn the_rail_puts_a_branch_after_its_column_and_a_fix_under_a_branch() {
        // a → p, q; p → f, d; q → g, d; f → p; g → q. p and q share a
        // column, each with its fixer.
        let bp = yaml_bp(
            &[
                ("a", &["p", "q"]),
                ("p", &["f", "d"]),
                ("q", &["g", "d"]),
                ("f", &["p"]),
                ("g", &["q"]),
                ("d", &["end"]),
            ],
            "a",
        );
        let mut l = layout(&bp, &reruns_for(&bp, None));
        ::factory::tuck_fix_stages(&mut l);
        // The graph puts both fixers right under the main row, above q.
        let row = |stage: &str| l.nodes.iter().find(|n| n.stage == stage).map(|n| (n.column, n.row));
        assert_eq!(row("q"), Some((1, 3)));
        // The rail puts each under its own parent.
        assert_eq!(
            rail_rows(&l),
            rows(&[("a", false), ("p", false), ("f", true), ("q", false), ("g", true), ("d", false)])
        );
    }

    #[test]
    fn the_rail_of_an_untucked_layout_goes_by_column_then_row() {
        // a → b, c; b → d; c → d: c is a branch under b.
        let bp = yaml_bp(&[("a", &["b", "c"]), ("b", &["d"]), ("c", &["d"]), ("d", &["end"])], "a");
        let mut l = with_loose_stages(layout(&bp, &reruns_for(&bp, None)), ["gone"]);
        // Out of order, as a caller may hand it.
        l.nodes.reverse();
        assert_eq!(
            rail_rows(&l),
            rows(&[("a", false), ("b", false), ("c", false), ("d", false), ("gone", false)])
        );
    }

    #[test]
    fn a_skip_from_a_box_with_a_fix_stage_under_it_leaves_by_its_side() {
        // f is tucked under p, and d sits over q, so p → q (a skip, shown)
        // can go round neither over nor under the boxes straight down.
        let bp = yaml_bp(
            &[("a", &["p"]), ("p", &["f", "b", "q"]), ("f", &["p"]), ("b", &["d", "q"]), ("d", &["end"]), ("q", &["end"])],
            "a",
        );
        let mut l = layout(&bp, &reruns_for(&bp, None));
        ::factory::tuck_fix_stages(&mut l);
        for width in [px(400.0), px(500.0), px(900.0), px(1260.0)] {
            let g = run_geometry(&bp, &l, &[], width);
            edge(&g, "p", "q");
            assert_clear(&g, &format!("at {width:?}"));
        }
    }

    #[test]
    fn a_route_into_a_fix_stage_across_rows_keeps_clear_of_boxes() {
        // w under v blocks v → f's leg down, and c sits between v and f's
        // column in the row above f.
        let bp = yaml_bp(
            &[("a", &["p", "b"]), ("p", &["f"]), ("f", &["p"]), ("b", &["c"]), ("c", &["v", "w"]), ("v", &["f"]), ("w", &["end"])],
            "a",
        );
        let mut l = layout(&bp, &reruns_for(&bp, None));
        ::factory::tuck_fix_stages(&mut l);
        for width in [px(400.0), px(500.0), px(900.0), px(1260.0)] {
            let g = run_geometry(&bp, &l, &[], width);
            edge(&g, "v", "f");
            assert_clear(&g, &format!("at {width:?}"));
        }
    }

    #[test]
    fn two_routes_between_the_same_stages_are_one_with_both_conditions() {
        let y = "blueprint:\n  start:\n    to: a\n  stages:\n    a:\n      prompt: hi\n      to:\n        - stage: p\n    p:\n      prompt: hi\n      to:\n        - stage: f\n        - stage: e\n    f:\n      prompt: hi\n      to:\n        - stage: p\n          when: tests fail\n        - stage: p\n          when: lint fails\n    e:\n      prompt: hi\n      to: end\n";
        let bp = Blueprint::parse(y, &|_| Ok(String::new())).expect("test blueprint parses");
        let mut l = layout(&bp, &reruns_for(&bp, None));
        ::factory::tuck_fix_stages(&mut l);
        let g = run_geometry(&bp, &l, &[], px(900.0));
        let back: Vec<&EdgePath> = g.edges.iter().filter(|e| e.from == "f" && e.to == "p").collect();
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].when.as_deref(), Some("tests fail or lint fails"));
    }

    #[test]
    fn the_workflows_page_draws_each_route_between_the_same_stages() {
        let y = "blueprint:\n  start:\n    to: a\n  stages:\n    a:\n      prompt: hi\n      to: b\n    b:\n      prompt: hi\n      to: c\n    c:\n      prompt: hi\n      to:\n        - stage: a\n          when: tests fail\n        - stage: a\n          when: lint fails\n        - stage: end\n";
        let bp = Blueprint::parse(y, &|_| Ok(String::new())).expect("test blueprint parses");
        let l = layout(&bp, &reruns_for(&bp, None));
        let g = graph_geometry(&l, &[], px(900.0), GraphStyle::WORKFLOW, |e| edge_label(&bp, None, e));
        let back: Vec<&EdgePath> = g.edges.iter().filter(|e| e.from == "c" && e.to == "a").collect();
        let whens: Vec<_> = back.iter().map(|e| e.when.as_deref()).collect();
        assert_eq!(whens, [Some("tests fail"), Some("lint fails")]);
        assert_ne!(back[0].points, back[1].points, "each route back takes its own lane");
    }
}
