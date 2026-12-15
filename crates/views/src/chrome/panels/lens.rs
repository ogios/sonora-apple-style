use std::cell::Cell;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{AnyElement, App, Bounds, Div, Pixels, SpringConfig, Window, canvas, div, px};
use ui::{ActiveTheme as _, Button, HoverFade, Motion, Sprung};

const LEAD: SpringConfig = SpringConfig::new(700., 48., 1.);
const TRAIL: SpringConfig = SpringConfig::new(330., 30., 1.);

/// How close to its target, in pixels, an edge of the lens counts as arrived.
const EPSILON: f32 = 0.25;

/// Where an element was laid out on the last frame, in window coordinates. The render that
/// reads it and the `mark` canvas that records it share one cell.
#[derive(Default)]
struct Mark(Rc<Cell<Option<Bounds<Pixels>>>>);

impl Mark {
    fn get(&self) -> Option<Bounds<Pixels>> {
        self.0.get()
    }

    /// Forgets the bounds, for an entry that is no longer drawn.
    fn clear(&self) {
        self.0.set(None);
    }
}

/// An invisible element that fills its `relative` parent and records the parent's bounds into
/// `mark` each time it is laid out. A change asks for one more frame, so whatever was drawn
/// from the old bounds catches up on the next.
fn mark(mark: &Mark) -> impl IntoElement + use<> {
    let slot = mark.0.clone();
    canvas(
        move |bounds, window, _| {
            if slot.replace(Some(bounds)) != Some(bounds) {
                window.request_animation_frame();
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
}

/// The leading edge stretches ahead while the opposite edge catches up.
struct Edge {
    position: Sprung,
    target: f32,
    spring: SpringConfig,
}

impl Edge {
    fn new(target: f32) -> Self {
        Self {
            position: Sprung::at(target),
            target,
            spring: LEAD,
        }
    }

    fn follow(&mut self, target: f32, near: bool, window: &Window, cx: &App) {
        if target != self.target {
            self.spring = match (target < self.target) == near {
                true => LEAD,
                false => TRAIL,
            };
            self.target = target;
        }
        self.position
            .follow(target, self.spring, EPSILON, window, cx);
    }
}

/// One selection behind the entire sidebar, outside the library's folding clip.
pub(crate) struct Lens {
    frame: Mark,
    entry: Mark,
    selected: Cell<bool>,
    edges: Option<[Edge; 4]>,
    fade: HoverFade,
}

impl Default for Lens {
    fn default() -> Self {
        Self {
            frame: Mark::default(),
            entry: Mark::default(),
            selected: Cell::default(),
            edges: None,
            fade: HoverFade::new(Motion::Base.span()),
        }
    }
}

impl Lens {
    /// Only the selected row measures itself. Its button still owns hover and input.
    pub(crate) fn link(&self, button: Button, active: bool, cx: &App) -> AnyElement {
        div()
            .relative()
            .flex_none()
            .w_full()
            .when(active, |row| {
                self.selected.set(true);
                row.child(mark(&self.entry))
            })
            .child(button.when(active, |button| {
                button
                    .lit(false, cx.theme().sidebar_accent)
                    .backgroundless()
            }))
            .into_any_element()
    }

    /// Draw before the rows so the moving glass never covers labels or intercepts clicks.
    pub(crate) fn layers(&mut self, window: &mut Window, cx: &App) -> Vec<AnyElement> {
        if !ui::liquid(cx) {
            if self.edges.is_some() {
                *self = Self::default();
            }
            return Vec::new();
        }
        let mut layers = vec![mark(&self.frame).into_any_element()];
        if let Some(pill) = self.pill(window, cx) {
            layers.push(pill.into_any_element());
        }
        layers
    }

    fn pill(&mut self, window: &mut Window, cx: &App) -> Option<Div> {
        let selected = self.selected.replace(false);
        if !selected {
            self.entry.clear();
        }
        if let (Some(entry), Some(frame)) = (self.entry.get(), self.frame.get()) {
            let bounds = Bounds {
                origin: entry.origin - frame.origin,
                size: entry.size,
            };
            let targets =
                [bounds.left(), bounds.top(), bounds.right(), bounds.bottom()].map(f32::from);
            let edges = self.edges.get_or_insert_with(|| targets.map(Edge::new));
            for (index, (edge, target)) in edges.iter_mut().zip(targets).enumerate() {
                edge.follow(target, index < 2, window, cx);
            }
        }
        let edges = self.edges.as_ref()?;
        self.fade.set(selected);
        let opacity = self.fade.level(window, cx);
        if opacity <= 0. {
            return None;
        }
        let [left, top, right, bottom] = edges.each_ref().map(|edge| px(edge.position.position()));
        let height = (bottom - top).max(Pixels::ZERO);
        Some(
            ui::liquid_pill(
                div()
                    .absolute()
                    .left(left)
                    .top(top)
                    .w((right - left).max(Pixels::ZERO))
                    .h(height),
                cx,
            )
            .rounded((height / 2.).min(ui::liquid_radius(cx)))
            .opacity(opacity),
        )
    }
}
