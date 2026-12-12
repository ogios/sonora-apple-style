use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, ClickEvent, Div, ElementId, FontWeight, Hsla, Interactivity, MouseButton,
    MouseDownEvent, Pixels, SharedString, Stateful, StyleRefinement, Window, div, point, px,
    relative, svg,
};

use crate::ExplicitBadge;
use crate::artwork::cover_palette;
use crate::artwork::{Artwork, Avatar, ROUNDED};
use crate::button::Button;
use crate::fade_line;
use crate::glass::{GLASS_BLUR, blurring, liquid};
use crate::glow::{Glow, hover_fill};
use crate::label::upper;
use crate::lens::nest;
use crate::metrics::{LEADING, Text, snapped};
use crate::motion::{HoverFade, Motion, animates};
use crate::skeleton::Skeleton;
use crate::theme::ActiveTheme as _;
use crate::tooltip::{Perch, Tipped as _};

const BAR_TITLE: (Pixels, Pixels) = (px(140.), px(11.));
const BAR_META: (Pixels, Pixels) = (px(90.), px(9.));
const PLAY_RATIO: f32 = 0.24;
const PLAY_MIN: Pixels = px(20.);
const PLAY_MAX: Pixels = px(40.);
const PLAY_INSET: Pixels = px(8.);
/// How much of the accent colour the play button keeps over the artwork it blurs.
const PLAY_FILL: f32 = 0.55;
const SCRIM_RATIO: f32 = 0.45;
const SCRIM_MIN: Pixels = px(14.);
const TIGHT: Pixels = px(2.);
/// How small a tile's play button starts as it appears under the pointer, and how far below
/// its place it rises from.
const PLAY_SHRUNK: f32 = 0.6;
const PLAY_RISE: Pixels = px(6.);
/// How much a tile's cover swells toward the pointer under Liquid Glass.
const LIFT: f32 = 0.035;

pub const CARD_GROUP: &str = "card";

type Press = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;
type Summon = Box<dyn Fn(&MouseDownEvent, &mut Window, &mut App) + 'static>;
type Ahead = Box<dyn Fn(bool, &mut App)>;
type DragStart = Rc<dyn Fn(&MouseDownEvent, &mut Window, &mut App) + 'static>;

#[derive(IntoElement)]
pub struct Card {
    base: Stateful<Div>,
    title: SharedString,
    eyebrow: Option<SharedString>,
    size: Option<Text>,
    weight: Option<FontWeight>,
    meta: Option<AnyElement>,
    bare: bool,
    trailing: Option<AnyElement>,
    cover: Option<String>,
    fallback: Option<SharedString>,
    accent: bool,
    art: Option<Pixels>,
    art_radius: Option<Pixels>,
    circle: bool,
    tint: Option<Hsla>,
    explicit: bool,
    fill: bool,
    hovered: Option<StyleRefinement>,
    press: Option<Press>,
    loading: bool,
    tile: Option<Pixels>,
    play: Option<Press>,
    ahead: Option<Ahead>,
    hint: bool,
    underline: bool,
    playing: bool,
    chosen: bool,
    action: Option<AnyElement>,
    drag_start: Option<DragStart>,
    menu: Option<Summon>,
}

impl Card {
    #[track_caller]
    pub fn new(id: impl Into<ElementId>, title: impl Into<SharedString>) -> Self {
        Self {
            base: div().id(id),
            title: title.into(),
            eyebrow: None,
            size: None,
            weight: None,
            meta: None,
            bare: false,
            trailing: None,
            cover: None,
            fallback: None,
            accent: false,
            art: None,
            art_radius: None,
            circle: false,
            tint: None,
            explicit: false,
            fill: true,
            hovered: None,
            press: None,
            loading: false,
            tile: None,
            play: None,
            ahead: None,
            hint: false,
            underline: false,
            playing: false,
            chosen: false,
            action: None,
            drag_start: None,
            menu: None,
        }
    }

    pub fn skeleton(id: impl Into<ElementId>) -> Self {
        Self::new(id, "").loading()
    }

    pub fn drag_start(
        mut self,
        handler: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.drag_start = Some(Rc::new(handler));
        self
    }

    pub fn tile(mut self, width: Pixels) -> Self {
        self.tile = Some(width);
        self
    }

    pub fn tile_height(art: Pixels, window: &Window, cx: &App) -> Pixels {
        let theme = *cx.theme();
        let caption_inset = theme.metrics.pad * 1.5;
        let line = |step: Text| px((theme.text(step) / px(1.) * LEADING).round());

        snapped(
            art + caption_inset * 2. + line(Text::Body) + TIGHT + line(Text::Small),
            window,
        )
    }

    pub fn play(
        mut self,
        playing: bool,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.play = Some(Box::new(handler));
        self.playing = playing;
        self
    }

    /// Reports pointer entry and exit so the caller can prepare the page behind the card.
    pub fn ahead(mut self, handler: impl Fn(bool, &mut App) + 'static) -> Self {
        self.ahead = Some(Box::new(handler));
        self
    }

    pub fn hint(mut self) -> Self {
        self.hint = true;
        self
    }

    pub fn underline(mut self) -> Self {
        self.underline = true;
        self
    }

    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.action = Some(action.into_any_element());
        self
    }

    pub fn cover(mut self, cover: Option<String>) -> Self {
        self.cover = cover;
        self
    }

    pub fn fallback(mut self, icon: impl Into<SharedString>) -> Self {
        self.fallback = Some(icon.into());
        self
    }

    pub fn accent(mut self) -> Self {
        self.accent = true;
        self
    }

    pub fn art(mut self, art: Pixels) -> Self {
        self.art = Some(art);
        self
    }

    pub fn art_radius(mut self, radius: Pixels) -> Self {
        self.art_radius = Some(radius);
        self
    }

    pub fn circle(mut self) -> Self {
        self.circle = true;
        self
    }

    pub fn eyebrow(mut self, eyebrow: impl Into<SharedString>) -> Self {
        self.eyebrow = Some(eyebrow.into());
        self
    }

    pub fn size(mut self, size: Text) -> Self {
        self.size = Some(size);
        self
    }

    pub fn weight(mut self, weight: FontWeight) -> Self {
        self.weight = Some(weight);
        self
    }

    pub fn tint(mut self, tint: Hsla) -> Self {
        self.tint = Some(tint);
        self
    }

    pub fn meta(mut self, meta: impl IntoElement) -> Self {
        self.meta = Some(meta.into_any_element());
        self
    }

    pub fn bare_meta(mut self, meta: impl IntoElement) -> Self {
        self.meta = Some(meta.into_any_element());
        self.bare = true;
        self
    }

    pub fn explicit(mut self) -> Self {
        self.explicit = true;
        self
    }

    pub fn trailing(mut self, trailing: impl IntoElement) -> Self {
        self.trailing = Some(trailing.into_any_element());
        self
    }

    pub fn flat(mut self) -> Self {
        self.fill = false;
        self
    }

    pub fn loading(mut self) -> Self {
        self.loading = true;
        self.fill = false;
        self
    }

    pub fn press(mut self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.press = Some(Box::new(handler));
        self
    }

    pub fn menu(
        mut self,
        handler: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.menu = Some(Box::new(handler));
        self
    }

    pub fn chosen(mut self, chosen: bool) -> Self {
        self.chosen = chosen;
        self
    }
}

impl Styled for Card {
    fn style(&mut self) -> &mut StyleRefinement {
        self.base.style()
    }
}

impl InteractiveElement for Card {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.base.interactivity()
    }

    fn hover(mut self, f: impl FnOnce(StyleRefinement) -> StyleRefinement) -> Self {
        self.hovered = Some(f(self.hovered.take().unwrap_or_default()));
        self
    }
}

impl StatefulInteractiveElement for Card {}

impl RenderOnce for Card {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            mut base,
            title,
            eyebrow,
            size,
            weight,
            meta,
            bare,
            trailing,
            cover,
            fallback,
            accent,
            art,
            art_radius,
            circle,
            tint,
            explicit,
            fill,
            hovered,
            press,
            loading,
            tile,
            play,
            ahead,
            hint,
            underline,
            playing,
            chosen,
            action,
            drag_start,
            menu,
        } = self;

        let theme = *cx.theme();
        let inset = theme.metrics.pad;
        let height = snapped(theme.metrics.list_row, window);
        let listed = art.is_none() && tile.is_none();
        // The play button wears the cover's own colours once the cache has the art,
        // and the theme's primary until then.
        let play_fill =
            theme.cover_fill(cover.as_deref().and_then(|cover| cover_palette(cover, cx)));
        let art_radius = art_radius.or_else(|| tile.map(|_| theme.radius));
        // Snapped once here so the cover, which snaps its own edge, and the hover scrim over it
        // cover exactly the same device pixels.
        let art = snapped(art.or(tile).unwrap_or(height - inset * 2.), window);
        let hovered = match (hovered, fill) {
            (Some(style), _) => Some(style),
            (None, true) => Some(StyleRefinement::default().bg(theme.table_hover)),
            (None, false) => None,
        };
        let overrides = std::mem::take(base.style());
        // Under Liquid Glass a row's cover nests in the row's rounded shape, whatever radius the
        // caller gave it, so the cover's corners follow the row's curve rather than poking into
        // it; see `nest`.
        let nested = (liquid(cx) && tile.is_none()).then(|| {
            let outer = overrides
                .corner_radii
                .top_left
                .map_or(theme.radius, |radius| radius.to_pixels(window.rem_size()));
            nest(outer, inset, art, circle)
        });
        let art_radius = match nested {
            Some(nested) if !circle => art_radius.or(Some(nested.radius)),
            _ => art_radius,
        };
        let lead = nested.map_or(inset, |nested| nested.lead);
        // How far the pointer's arrival has come, from 0 at rest to 1 hovered, while motion is
        // on: the play control fades and pops in by it and a tile's cover lifts. Without an id
        // or with motion off the control simply shows on hover, as a group style.
        let fade = base
            .interactivity()
            .element_id
            .clone()
            .filter(|_| {
                animates(cx)
                    && (play.is_some() || tile.is_some() || hovered.is_some() || action.is_some())
            })
            .map(|id| {
                window.use_keyed_state((id, "card-hover"), cx, |_, _| {
                    HoverFade::new(Motion::Base.span())
                })
            });
        let arrival = match &fade {
            Some(fade) => fade.update(cx, |fade, cx| fade.level(window, cx)),
            None => 0.,
        };
        let view = window.current_view();
        let animated = fade.is_some();
        // The hover fill fades by the same arrival, eased, where there is a fade to read.
        let (glow, hovered) = match (animated, hovered) {
            (true, Some(style)) if !chosen => {
                let (fill, rest) = hover_fill(style);
                let lit =
                    fill.and_then(|fill| Glow::of(fade.clone()?, arrival, view).fill(None, fill));
                (lit, Some(rest))
            }
            (_, hovered) => (None, hovered),
        };
        let lift = match animated && liquid(cx) && tile.is_some() {
            true => 1. + LIFT * arrival,
            false => 1.,
        };

        let leading = match loading {
            true => Skeleton::new()
                .size(art)
                .when(circle, Skeleton::circle)
                .into_any_element(),
            false if circle => Avatar::new(cover).size(art).into_any_element(),
            false => Artwork::new(cover)
                .size(art)
                .when_some(art_radius, Artwork::corner_radius)
                .when_some(fallback, Artwork::fallback)
                .when(accent, Artwork::accent)
                .into_any_element(),
        };
        let leading = match play {
            None => leading,
            Some(play) => {
                let glyph = match playing {
                    true => "icons/pause-filled.svg",
                    false => "icons/play-filled.svg",
                };
                let hint = match playing {
                    true => "play-pause",
                    false => "common-play",
                };
                let control = match tile {
                    Some(_) => {
                        let size =
                            px((art / px(1.) * PLAY_RATIO).round()).clamp(PLAY_MIN, PLAY_MAX);

                        // The control fades, rises and grows with the shared eased hover level.
                        div()
                            .id("card-play")
                            .absolute()
                            .right(PLAY_INSET)
                            .bottom(PLAY_INSET)
                            .when(!playing && !animated, |this| {
                                this.invisible()
                                    .group_hover(CARD_GROUP, |style| style.visible())
                            })
                            .when(!playing && animated, |this| {
                                this.when(arrival <= 0., |this| this.invisible()).when(
                                    arrival < 1.,
                                    |this| {
                                        this.opacity(arrival)
                                            .layer_scale(
                                                (PLAY_SHRUNK + (1. - PLAY_SHRUNK) * arrival)
                                                    .max(0.01),
                                            )
                                            .layer_translate(point(
                                                Pixels::ZERO,
                                                PLAY_RISE * (1. - arrival),
                                            ))
                                    },
                                )
                            })
                            .child(
                                Button::new("card-play-button")
                                    .primary()
                                    .icon(glyph)
                                    .tooltip(hint)
                                    .size(size)
                                    .rounded_full()
                                    .fill(play_fill.background.opacity(PLAY_FILL), play_fill.hover)
                                    .tint(play_fill.foreground)
                                    .when(blurring(cx), |button| button.backdrop_blur(GLASS_BLUR))
                                    .shadow_sm()
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_click(move |event, window, cx| {
                                        cx.stop_propagation();
                                        play(event, window, cx);
                                    }),
                            )
                            .into_any_element()
                    }
                    None => {
                        let corner = match (circle, art_radius) {
                            (true, _) => art / 2.,
                            (false, Some(radius)) => radius,
                            (false, None) => theme.radius.min(ROUNDED),
                        };
                        let size = px((art / px(1.) * SCRIM_RATIO).round()).max(SCRIM_MIN);

                        div()
                            .id("card-scrim")
                            .absolute()
                            .inset_0()
                            .when(!playing && !animated, |this| {
                                this.invisible()
                                    .group_hover(CARD_GROUP, |style| style.visible())
                            })
                            .when(!playing && animated, |this| {
                                this.when(arrival <= 0., |this| this.invisible())
                                    .opacity(arrival)
                            })
                            .child(
                                div()
                                    .id("card-play")
                                    .size_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(corner)
                                    .cursor_pointer()
                                    .bg(theme.overlay)
                                    .tip(hint, Perch::Pointer)
                                    .child(
                                        svg()
                                            .path(icons::path(glyph))
                                            .size(size)
                                            .flex_none()
                                            .text_color(theme.overlay_foreground),
                                    )
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_click(move |event, window, cx| {
                                        cx.stop_propagation();
                                        play(event, window, cx);
                                    }),
                            )
                            .into_any_element()
                    }
                };

                div()
                    .relative()
                    .flex_none()
                    .size(art)
                    .when(lift != 1., |this| this.layer_scale(lift))
                    .child(leading)
                    .child(control)
                    .into_any_element()
            }
        };

        let title = div()
            .id("card-title")
            .min_w_0()
            .overflow_hidden()
            .when_some(drag_start.clone(), |this, drag_start| {
                this.on_mouse_down(MouseButton::Right, move |event, window, cx| {
                    drag_start(event, window, cx)
                })
            })
            .when_some(weight, |this, weight| this.font_weight(weight))
            .when(underline, |this| this.hover(|style| style.underline()))
            .when(hint && !title.is_empty(), |this| {
                this.tip_label(title.clone(), Perch::Pointer)
            })
            .text_color(tint.unwrap_or(theme.foreground))
            .when_some(size, |this, size| this.text_size(theme.text(size)))
            .child(fade_line(title));
        let heading = match explicit {
            false => title.into_any_element(),
            true => div()
                .flex()
                .items_center()
                .gap(px(3.))
                .min_w_0()
                .child(title)
                .child(div().flex_none().child(ExplicitBadge::new()))
                .into_any_element(),
        };
        let caption = meta.map(|meta| match bare {
            true => div().child(meta),
            false => div()
                .min_w_0()
                .overflow_hidden()
                .text_size(theme.text(Text::Small))
                .text_color(theme.muted_foreground)
                .child(fade_line(meta)),
        });

        let floats = action.is_some() && tile.is_none() && liquid(cx);
        let mut card = base
            .group(CARD_GROUP)
            .when(floats, |this| this.relative())
            .when(fade.is_some() || ahead.is_some(), |this| {
                this.on_hover(move |hovered, _, cx| {
                    if let Some(fade) = &fade {
                        fade.update(cx, |fade, _| fade.set(*hovered));
                        cx.notify(view);
                    }
                    if let Some(ahead) = &ahead {
                        ahead(*hovered, cx);
                    }
                })
            })
            .flex()
            .when_else(
                tile.is_some(),
                |this| this.flex_col().w(art),
                |this| this.items_center().gap_3().px(lead),
            )
            .rounded(theme.radius)
            .when(listed, |this| {
                this.flex_none().h(height).py(inset).w_full().min_w_0()
            })
            .when(chosen, |this| this.bg(theme.table_active))
            .when_some(glow, |this, lit| this.bg(lit))
            .when_some(hovered.filter(|_| !chosen), |this, style| {
                this.hover(move |_| style)
            })
            .when_some(press, |this, press| {
                this.cursor_pointer()
                    .on_click(move |event, window, cx| press(event, window, cx))
            })
            .when_some(menu, |this, menu| {
                this.on_mouse_down(MouseButton::Right, move |event, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    menu(event, window, cx);
                })
            })
            .child(match drag_start.clone() {
                Some(drag_start) => div()
                    .flex_none()
                    .on_mouse_down(MouseButton::Right, move |event, window, cx| {
                        drag_start(event, window, cx)
                    })
                    .child(leading)
                    .into_any_element(),
                None => leading,
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .line_height(relative(LEADING))
                    .when(tile.is_some(), |this| {
                        this.w_full().flex_none().p(inset * 1.5)
                    })
                    .when_else(
                        loading,
                        |this| {
                            this.gap_2()
                                .child(Skeleton::new().w(BAR_TITLE.0).h(BAR_TITLE.1))
                                .child(Skeleton::new().w(BAR_META.0).h(BAR_META.1))
                        },
                        |this| match eyebrow {
                            None => this.gap(TIGHT).child(heading).children(caption),
                            Some(eyebrow) => this
                                .when(tile.is_some(), |this| this.gap_1())
                                .child(
                                    div()
                                        .text_size(theme.text(Text::Small))
                                        .text_color(theme.muted_foreground)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(upper(eyebrow)),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .min_w_0()
                                        .gap(TIGHT)
                                        .child(heading)
                                        .children(caption),
                                ),
                        },
                    ),
            )
            .children(trailing.map(|trailing| div().flex_none().child(trailing)))
            .children(action.map(|action| {
                // Under Liquid Glass the action floats over the row's trailing edge only while
                // the row is hovered, so the title keeps that room the rest of the time.
                div()
                    .id("card-action")
                    .flex_none()
                    .when(floats, |this| {
                        this.absolute()
                            .top_0()
                            .bottom_0()
                            .right(inset)
                            .flex()
                            .items_center()
                    })
                    .when(animated, |this| {
                        this.opacity(arrival)
                            .when(arrival <= 0., |this| this.invisible())
                    })
                    .when(!animated, |this| {
                        this.invisible()
                            .group_hover(CARD_GROUP, |style| style.visible())
                    })
                    .child(action)
            }));

        card.style().refine(&overrides);
        card
    }
}
