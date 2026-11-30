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
}

/// A stage box, a fixed readable size that never scales up: room for its
/// two lines of text (the stage name at 13 px, its status at 11 px), their
/// padding and a 2 px border.
const BOX_W: f32 = 150.0;
const BOX_H: f32 = 46.0;
/// The space between columns at their natural width; a wide pane stretches
/// it up to [`MAX_GAP_STRETCH`] times this.
const COL_GAP: f32 = 50.0;
/// How far the column gaps stretch to fill a wide pane, so a short graph
/// does not fly apart.
const MAX_GAP_STRETCH: f32 = 3.0;
const ROW_GAP: f32 = 30.0;
/// Below this the boxes are too small to read: the graph scrolls instead.
const MIN_SCALE: f32 = 0.8;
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
}

/// One route to draw, before it has a path.
struct Planned {
    from: String,
    to: String,
    taken: bool,
    dashed: bool,
    when: Option<String>,
    label: Option<String>,
}

/// The graph of `l` with `taken` (the run's path, as `Run::path` pairs)
/// marked, fitted to `width`: narrower than its natural width it shrinks,
/// but not below [`MIN_SCALE`] (it scrolls instead); wider, its column gaps
/// stretch to fill it, up to [`MAX_GAP_STRETCH`]. A taken
/// pair the layout has no route for is drawn dashed; one naming a stage
/// with no box is left out. `label` names each of the layout's routes
/// (the Factory view's is `edge_label`).
pub(crate) fn graph_geometry(
    l: &Layout,
    taken: &[(String, String)],
    width: Pixels,
    label: impl Fn(&Edge) -> Option<String>,
) -> GraphGeometry {
    graph_geometry_floored(l, taken, width, MIN_SCALE, label)
}

/// [`graph_geometry`], shrinking no further than `min_scale` (at most 1.0)
/// to fit `width`: the Workflows page keeps its boxes at full size (1.0)
/// and scrolls instead.
pub(crate) fn graph_geometry_floored(
    l: &Layout,
    taken: &[(String, String)],
    width: Pixels,
    min_scale: f32,
    label: impl Fn(&Edge) -> Option<String>,
) -> GraphGeometry {
    let cell = |stage: &str| {
        l.nodes
            .iter()
            .find(|n| n.stage == stage)
            .map(|n| (n.column, n.row))
    };
    let is_taken = |from: &str, to: &str| taken.iter().any(|(a, b)| a == from && b == to);

    let mut planned: Vec<Planned> = Vec::new();
    for e in &l.edges {
        if cell(&e.from).is_none() || cell(&e.to).is_none() {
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
    // box and the other way does not.
    let (mut below, mut above) = (0, 0);
    let shapes: Vec<Shape> = planned
        .iter()
        .map(|p| {
            let (from_col, _) = cell(&p.from).expect("planned routes have boxes");
            let (to_col, _) = cell(&p.to).expect("planned routes have boxes");
            if p.from == p.to {
                return Shape::Loop;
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

    // The frame at 1.0 scale.
    let columns = l.columns.max(1) as f32;
    let rows = l.rows.max(1) as f32;
    let top = PAD + loop_room + above as f32 * LANE;
    let boxes_bottom = top + rows * BOX_H + (rows - 1.0) * ROW_GAP;
    let natural_w = 2.0 * PAD + columns * BOX_W + (columns - 1.0) * COL_GAP;
    let width = f32::from(width);
    let min_scale = min_scale.min(1.0);
    let s = (width / natural_w).clamp(min_scale, 1.0);
    let col_gap = if columns > 1.0 && width > natural_w {
        (COL_GAP + (width - natural_w) / (columns - 1.0)).min(COL_GAP * MAX_GAP_STRETCH)
    } else {
        COL_GAP
    };

    let origin = |stage: &str| {
        let (col, row) = cell(stage).expect("every node has a cell");
        (
            PAD + col as f32 * (BOX_W + col_gap),
            top + row as f32 * (BOX_H + ROW_GAP),
        )
    };
    let boxes = l
        .nodes
        .iter()
        .map(|n| {
            let (x, y) = origin(&n.stage);
            (
                n.stage.clone(),
                Bounds::new(point(px(x * s), px(y * s)), size(px(BOX_W * s), px(BOX_H * s))),
            )
        })
        .collect();

    let edges = planned
        .into_iter()
        .zip(shapes)
        .map(|(p, shape)| {
            let (fx, fy) = origin(&p.from);
            let (tx, ty) = origin(&p.to);
            let curve = match shape {
                Shape::Adjacent => {
                    let a = (fx + BOX_W, fy + BOX_H / 2.0);
                    let d = (tx, ty + BOX_H / 2.0);
                    let mid = (d.0 - a.0) / 2.0;
                    cubic(a, (a.0 + mid, a.1), (d.0 - mid, d.1), d)
                }
                Shape::Below(lane) => {
                    let apex = boxes_bottom + BELOW_GAP + lane as f32 * LANE;
                    // Deeper lanes leave and arrive further out, so routes
                    // sharing a box nest instead of crossing.
                    let shift = (lane as f32 * 8.0).min(BOX_W / 2.0 - 6.0);
                    let a = (fx + BOX_W / 2.0 - shift, fy + BOX_H);
                    let d = (tx + BOX_W / 2.0 + shift, ty + BOX_H);
                    round_trip(a, d, apex)
                }
                Shape::Above(lane) => {
                    let apex = top - loop_room - (lane as f32 + 0.5) * LANE;
                    let a = (fx + BOX_W * 0.2, fy);
                    let d = (tx + BOX_W * 0.8, ty);
                    round_trip(a, d, apex)
                }
                Shape::Loop => {
                    let a = (fx + BOX_W * 0.35, fy);
                    let d = (fx + BOX_W * 0.65, fy);
                    round_trip(a, d, fy - LOOP_RISE)
                }
            };
            EdgePath {
                from: p.from,
                to: p.to,
                points: curve
                    .into_iter()
                    .map(|(x, y)| point(px(x * s), px(y * s)))
                    .collect(),
                taken: p.taken,
                dashed: p.dashed,
                when: p.when,
                label: p.label,
            }
        })
        .collect();
    GraphGeometry { boxes, edges }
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

/// A curve leaving `a` and arriving at `d` vertically, out to `apex` (a
/// height) and back: above both ends when `apex` is smaller, else below.
/// With the ends level it reaches `apex` halfway.
fn round_trip(a: (f32, f32), d: (f32, f32), apex: f32) -> Vec<(f32, f32)> {
    let reach = |y: f32| y + (apex - y) * 4.0 / 3.0;
    cubic(a, (a.0, reach(a.1)), (d.0, reach(d.1)), d)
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

    /// The scale the graph is drawn at: 1.0, or down to [`MIN_SCALE`] to
    /// fit.
    pub(crate) fn scale(&self) -> f32 {
        self.boxes
            .first()
            .map_or(1.0, |(_, b)| f32::from(b.size.width) / BOX_W)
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
    /// The line under the name, and its colour.
    pub line: (String, Rgba),
    /// From [`stage_icon`].
    pub icon: Option<AnyElement>,
    pub aria: String,
    pub selected: bool,
    /// The fill under the pointer; none keeps `fill`.
    pub hover: Option<Rgba>,
}

/// Stage `stage`'s box at `b` (from [`graph_geometry`], drawn at scale
/// `s`): its name, after `look`'s icon, over its second line. The caller
/// adds the click, the tooltip and anything else.
pub(crate) fn stage_box(
    id: impl Into<SharedString>,
    stage: &str,
    b: Bounds<Pixels>,
    s: f32,
    look: BoxLook,
) -> Stateful<Div> {
    // The second line sits under the name's text, not under the icon.
    let indent = if look.icon.is_some() { 13.0 * s + 5.0 * s } else { 0.0 };
    let (line, line_color) = look.line;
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
                        .text_size(px(13.0 * s))
                        .line_height(px(16.0 * s))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(look.name_color)
                        .child(stage.to_string()),
                ),
        )
        .child(
            div()
                .truncate()
                .pl(px(indent))
                .text_size(px(11.0 * s))
                .line_height(px(14.0 * s))
                .text_color(line_color)
                .child(line),
        )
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
    use ::factory::{Blueprint, Rerun, layout, reruns_for};
    use crate::workspace::factory_board::edge_label;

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
        graph_geometry(l, taken, width, |e| edge_label(bp, None, e))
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
        let g = graph_geometry_floored(&builtin_layout(), &[], px(200.0), 1.0, |e| edge_label(&bp, None, e));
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

    #[test]
    fn edges_with_a_when_get_a_hover_point_on_their_path() {
        let g = geometry(&builtin_layout(), &[], px(700.0));
        let e = edge(&g, "triage", "spec");
        assert!(e.when.is_some());
        let m = e.midpoint();
        assert!(e.points.contains(&m));
    }
}
