//! The agent spinner's glyphs: one small animated pixel mark per kind of thing
//! an agent can be doing or waiting on, so a glance at a tab or a sidebar row
//! says *what* it is busy with, not only that it is busy.
//!
//! Every glyph is a 5×5 grid of square cells drawn in a `size` px box (the
//! arc spinner's box, so swapping one for the other moves nothing), animated
//! by the shared indicator clock `t`. The frames are a pure function of
//! `(glyph, t)` ([`cells`]), so they are tested without a window.

use gpui::{AnyElement, IntoElement, ParentElement, Rgba, Styled, div, px, rgb};

use crate::conductor::Look;
use crate::conductor::activity::Doing;
use crate::theme::{HarnessTheme, tint};

use super::render::spin_arc;

/// Cells per side.
const GRID: u8 = 5;

/// What a glyph depicts. Waiting has two: your OK (a permission prompt) and
/// your answer (a question, or anything else it waits on you for).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Glyph {
    Thinking,
    Searching,
    Writing,
    RunningCode,
    Delegating,
    UsingTool,
    Asking,
    NeedsOk,
}

impl Glyph {
    #[cfg(test)]
    pub(crate) const ALL: [Glyph; 8] = [
        Glyph::Thinking,
        Glyph::Searching,
        Glyph::Writing,
        Glyph::RunningCode,
        Glyph::Delegating,
        Glyph::UsingTool,
        Glyph::Asking,
        Glyph::NeedsOk,
    ];

    /// The glyph for an indicator, `None` for none (at rest), and for an
    /// agent working on nothing it reports (the plain arc).
    pub(crate) fn for_look(look: Look) -> Option<Glyph> {
        match look {
            Look::Rest | Look::Working(None) => None,
            Look::Working(Some(doing)) => Some(match doing {
                Doing::Thinking => Glyph::Thinking,
                Doing::Searching => Glyph::Searching,
                Doing::Writing => Glyph::Writing,
                Doing::RunningCode => Glyph::RunningCode,
                Doing::Delegating => Glyph::Delegating,
                Doing::UsingTool => Glyph::UsingTool,
                Doing::AskingYou => Glyph::Asking,
            }),
            Look::Asking => Some(Glyph::Asking),
            Look::Waiting(agent_runtime::WaitReason::PermissionPrompt) => Some(Glyph::NeedsOk),
            Look::Waiting(_) => Some(Glyph::Asking),
        }
    }

    /// Its color. Amber stays "waiting on you"; green and red keep meaning
    /// passed and failed, so the working glyphs use neither.
    pub(crate) fn color(self, hx: &HarnessTheme) -> Rgba {
        let dark = hx.is_dark();
        let pick = |d: u32, l: u32| rgb(if dark { d } else { l });
        match self {
            Glyph::Thinking => pick(0xb18cff, 0x8250df),
            Glyph::Searching => hx.accent,
            Glyph::Writing => pick(0xf27fb8, 0xbf3989),
            Glyph::RunningCode => pick(0x3cc8b4, 0x0f7b6c),
            Glyph::Delegating | Glyph::UsingTool => hx.tx1,
            Glyph::Asking | Glyph::NeedsOk => hx.amber,
        }
    }
}

/// One lit cell: column, row, opacity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Cell {
    pub x: u8,
    pub y: u8,
    pub alpha: f32,
}

/// A frame: its cells, and a nudge of the whole mark in cell units (the
/// magnifier circles, the question mark bobs).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Frame {
    pub cells: Vec<Cell>,
    pub nudge: (f32, f32),
}

fn step(t: f32, every: f32, n: usize) -> usize {
    ((t.max(0.0) / every) as usize) % n
}

/// 0 → 1 → 0 over `period` seconds, eased.
fn breathe(t: f32, period: f32) -> f32 {
    let phase = (t.max(0.0) / period).fract() * std::f32::consts::TAU;
    0.5 - 0.5 * phase.cos()
}

fn lit(points: &[(u8, u8)], alpha: f32) -> impl Iterator<Item = Cell> + '_ {
    points.iter().map(move |&(x, y)| Cell { x, y, alpha })
}

/// The frame of `glyph` at `t` seconds.
pub(crate) fn cells(glyph: Glyph, t: f32) -> Frame {
    let mut nudge = (0.0, 0.0);
    let cells: Vec<Cell> = match glyph {
        // A comet circling a core that glows and fades: turning it over.
        Glyph::Thinking => {
            const RING: [(u8, u8); 8] =
                [(1, 1), (2, 0), (3, 1), (4, 2), (3, 3), (2, 4), (1, 3), (0, 2)];
            const TAIL: [f32; 4] = [1.0, 0.6, 0.32, 0.14];
            let head = step(t, 0.1, RING.len());
            let mut out: Vec<Cell> = RING
                .iter()
                .enumerate()
                .filter_map(|(i, &(x, y))| {
                    let behind = (head + RING.len() - i) % RING.len();
                    TAIL.get(behind).map(|&alpha| Cell { x, y, alpha })
                })
                .collect();
            out.push(Cell { x: 2, y: 2, alpha: 0.35 + 0.6 * breathe(t, 1.2) });
            out
        }
        // A magnifier on a small circuit, its lens glinting.
        Glyph::Searching => {
            const LENS: [(u8, u8); 8] =
                [(1, 0), (2, 0), (0, 1), (3, 1), (0, 2), (3, 2), (1, 3), (2, 3)];
            let angle = (t.max(0.0) / 1.4).fract() * std::f32::consts::TAU;
            nudge = (0.25 * angle.cos(), 0.25 * angle.sin());
            let mut out: Vec<Cell> = lit(&LENS, 1.0).collect();
            out.extend(lit(&[(3, 3), (4, 4)], 1.0));
            out.push(Cell { x: 1, y: 1, alpha: 0.2 + 0.6 * breathe(t, 0.9) });
            out
        }
        // Lines of text typed out one cell at a time, held, then begun again.
        Glyph::Writing => {
            const TEXT: [(u8, u8); 11] = [
                (0, 0), (1, 0), (2, 0), (3, 0),
                (0, 2), (1, 2), (2, 2), (3, 2), (4, 2),
                (0, 4), (1, 4),
            ];
            const HOLD: usize = 5;
            let n = step(t, 0.08, TEXT.len() + HOLD).min(TEXT.len() - 1) + 1;
            let blink = if step(t, 0.25, 2) == 0 { 1.0 } else { 0.35 };
            TEXT[..n]
                .iter()
                .enumerate()
                .map(|(i, &(x, y))| Cell {
                    x,
                    y,
                    alpha: if i + 1 == n { blink } else { 0.75 },
                })
                .collect()
        }
        // A prompt with a blinking cursor over output scrolling past.
        Glyph::RunningCode => {
            let mut out: Vec<Cell> = lit(&[(0, 0), (1, 1), (0, 2)], 1.0).collect();
            if step(t, 0.4, 2) == 0 {
                out.extend(lit(&[(2, 2), (3, 2)], 1.0));
            }
            let shift = step(t, 0.12, 3);
            out.extend((0..GRID).filter(|x| (x + shift as u8).is_multiple_of(3)).map(|x| Cell {
                x,
                y: 4,
                alpha: 0.55,
            }));
            out
        }
        // A packet carried from one agent to another, which lights on arrival.
        Glyph::Delegating => {
            let s = step(t, 0.13, 6);
            let mut out: Vec<Cell> = lit(&[(0, 1), (0, 2), (0, 3)], 1.0).collect();
            let arrived = if s == 3 || s == 4 { 1.0 } else { 0.35 };
            out.extend(lit(&[(4, 1), (4, 2), (4, 3)], arrived));
            if s < 3 {
                out.push(Cell { x: 1 + s as u8, y: 2, alpha: 1.0 });
            }
            out
        }
        // A hub with sparks running round its corners.
        Glyph::UsingTool => {
            const CORNERS: [(u8, u8); 4] = [(0, 0), (4, 0), (4, 4), (0, 4)];
            let on = step(t, 0.18, CORNERS.len());
            let mut out: Vec<Cell> =
                lit(&[(2, 1), (1, 2), (2, 2), (3, 2), (2, 3)], 0.8).collect();
            out.extend(CORNERS.iter().enumerate().map(|(i, &(x, y))| Cell {
                x,
                y,
                alpha: if i == on { 1.0 } else { 0.15 },
            }));
            out
        }
        // A question mark, bobbing, its dot blinking.
        Glyph::Asking => {
            nudge = (0.0, -0.3 * breathe(t, 1.0));
            let mut out: Vec<Cell> =
                lit(&[(1, 0), (2, 0), (3, 0), (4, 1), (3, 2), (2, 2)], 1.0).collect();
            out.push(Cell { x: 2, y: 4, alpha: if step(t, 0.5, 2) == 0 { 1.0 } else { 0.3 } });
            out
        }
        // A padlock, breathing: it needs your OK to go on.
        Glyph::NeedsOk => {
            let alpha = 0.4 + 0.6 * breathe(t, 1.2);
            lit(
                &[
                    (1, 0), (2, 0), (3, 0),
                    (1, 1), (3, 1),
                    (0, 2), (1, 2), (2, 2), (3, 2), (4, 2),
                    (0, 3), (1, 3), (3, 3), (4, 3),
                    (0, 4), (1, 4), (2, 4), (3, 4), (4, 4),
                ],
                alpha,
            )
            .collect()
        }
    };
    Frame { cells, nudge }
}

/// `glyph` drawn in a `size` px square at `t` seconds.
pub(crate) fn glyph(glyph: Glyph, color: Rgba, size: f32, t: f32) -> gpui::Div {
    let cell = size / GRID as f32;
    let frame = cells(glyph, t);
    let (nx, ny) = frame.nudge;
    div().flex_none().relative().size(px(size)).children(frame.cells.into_iter().map(
        move |c| {
            div()
                .absolute()
                .left(px((c.x as f32 + nx) * cell))
                .top(px((c.y as f32 + ny) * cell))
                .size(px(cell))
                .bg(color)
                .opacity(c.alpha)
        },
    ))
}

/// An agent's spinner for `look`: its activity's glyph, or the plain arc when
/// it works on something it doesn't report. Nothing at rest.
pub(crate) fn activity_spinner(hx: &HarnessTheme, look: Look, size: f32, t: f32) -> Option<AnyElement> {
    match (look, Glyph::for_look(look)) {
        (Look::Rest, _) => None,
        (_, Some(g)) => Some(glyph(g, g.color(hx), size, t).into_any_element()),
        (_, None) => Some(spin_arc(hx.accent, tint(hx.accent, 0.3), size, t).into_any_element()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_glyph_stays_in_its_box_at_every_moment() {
        for g in Glyph::ALL {
            for i in 0..240 {
                let f = cells(g, i as f32 * 0.025);
                assert!(!f.cells.is_empty(), "{g:?} drew nothing at frame {i}");
                for c in &f.cells {
                    assert!(c.x < GRID && c.y < GRID, "{g:?} left the grid: {c:?}");
                    assert!((0.0..=1.0).contains(&c.alpha), "{g:?} alpha {c:?}");
                }
                assert!(f.nudge.0.abs() <= 0.5 && f.nudge.1.abs() <= 0.5);
            }
        }
    }

    #[test]
    fn every_glyph_moves() {
        for g in Glyph::ALL {
            let first = cells(g, 0.0);
            assert!(
                (1..80).any(|i| cells(g, i as f32 * 0.025) != first),
                "{g:?} is a still image"
            );
        }
    }

    #[test]
    fn no_two_glyphs_share_a_shape() {
        let shape = |g| {
            let mut s: Vec<(u8, u8)> = cells(g, 0.0).cells.iter().map(|c| (c.x, c.y)).collect();
            s.sort();
            s
        };
        for (i, a) in Glyph::ALL.iter().enumerate() {
            for b in &Glyph::ALL[i + 1..] {
                assert_ne!(shape(*a), shape(*b), "{a:?} and {b:?} look alike");
            }
        }
    }

    #[test]
    fn looks_pick_their_glyphs() {
        use agent_runtime::WaitReason;
        assert_eq!(Glyph::for_look(Look::Rest), None);
        assert_eq!(Glyph::for_look(Look::Working(None)), None);
        assert_eq!(
            Glyph::for_look(Look::Working(Some(Doing::RunningCode))),
            Some(Glyph::RunningCode)
        );
        assert_eq!(Glyph::for_look(Look::Asking), Some(Glyph::Asking));
        assert_eq!(
            Glyph::for_look(Look::Waiting(WaitReason::PermissionPrompt)),
            Some(Glyph::NeedsOk)
        );
        assert_eq!(Glyph::for_look(Look::Waiting(WaitReason::IdlePrompt)), Some(Glyph::Asking));
    }

    #[test]
    fn waiting_glyphs_are_amber_and_working_ones_are_not() {
        let hx = HarnessTheme::dark_colors();
        for g in Glyph::ALL {
            let waiting = matches!(g, Glyph::Asking | Glyph::NeedsOk);
            assert_eq!(g.color(&hx) == hx.amber, waiting, "{g:?}");
            assert_ne!(g.color(&hx), hx.green, "{g:?}");
            assert_ne!(g.color(&hx), hx.red, "{g:?}");
        }
    }
}
