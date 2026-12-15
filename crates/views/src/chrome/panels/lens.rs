use std::cell::Cell;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{AnyElement, App, Bounds, Div, Pixels, SpringConfig, Window, canvas, div, px};
use ui::{ActiveTheme as _, Button, HoverFade, Motion, Sprung};

const LEAD: SpringConfig = SpringConfig::new(700., 48., 1.);
const TRAIL: SpringConfig = SpringConfig::new(330., 30., 1.);

/// How close to its target, in pixels, an edge of the lens counts as arrived.
const EPSILON: f32 = 0.25;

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
    entry: Rc<Cell<Option<Bounds<Pixels>>>>,
    target: Rc<Cell<Option<Bounds<Pixels>>>>,
    edges: Option<[Edge; 4]>,
    fade: HoverFade,
}

impl Default for Lens {
    fn default() -> Self {
        Self {
            entry: Rc::default(),
            target: Rc::default(),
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
            .when(active, |row| row.child(self.mark()))
            .child(button.when(active, |button| {
                button
                    .lit(false, cx.theme().sidebar_accent)
                    .backgroundless()
            }))
            .into_any_element()
    }

    /// Navigation buttons and visible deck rows report to the same moving glass.
    pub(crate) fn mark(&self) -> impl IntoElement + use<> {
        let entry = self.entry.clone();
        canvas(move |bounds, _, _| entry.set(Some(bounds)), |_, _, _, _| {})
            .absolute()
            .inset_0()
    }

    /// The deck builds pins during prepaint. Measure the column after all rows so
    /// scrolling a pin out of view clears its target, but switching rows never does.
    pub(crate) fn measure(&self) -> impl IntoElement + use<> {
        let entry = self.entry.clone();
        let target = self.target.clone();
        canvas(
            move |frame, window, _| {
                let next = entry.take().map(|row| Bounds {
                    origin: row.origin - frame.origin,
                    size: row.size,
                });
                if target.replace(next) != next {
                    window.request_animation_frame();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
    }

    /// Draw behind the rows so the glass cannot cover labels or intercept clicks.
    pub(crate) fn pill(&mut self, window: &mut Window, cx: &App) -> Option<Div> {
        if !ui::liquid(cx) {
            if self.edges.is_some() || self.target.get().is_some() {
                *self = Self::default();
            }
            return None;
        }
        let target = self.target.get();
        if let Some(bounds) = target {
            let targets =
                [bounds.left(), bounds.top(), bounds.right(), bounds.bottom()].map(f32::from);
            let edges = self.edges.get_or_insert_with(|| targets.map(Edge::new));
            for (index, (edge, target)) in edges.iter_mut().zip(targets).enumerate() {
                edge.follow(target, index < 2, window, cx);
            }
        }
        let edges = self.edges.as_ref()?;
        self.fade.set(target.is_some());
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
