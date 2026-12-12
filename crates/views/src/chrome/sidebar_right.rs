use gpui::prelude::*;
use gpui::{Context, Entity, Pixels, Render, StyleRefinement, Window, div, px};
use state::{AppSettings, Playback, Queue, SideTab, Sonora};
use ui::{ActiveTheme as _, MIN_CONTENT, Panel, Room, Side};

use crate::chrome::Aside;

const MIN_WIDTH: Pixels = px(240.);
const MAX_WIDTH: Pixels = px(560.);

fn fills_content(width: Pixels) -> bool {
    !Room::of(width).fits(Room::Wide)
}

pub(crate) struct SidebarRight {
    aside: Entity<Aside>,
    settings: Entity<AppSettings>,
    width: Pixels,
    open: bool,
    sliding: bool,
}

impl SidebarRight {
    pub(crate) fn new(
        queue: Entity<Queue>,
        playback: Entity<Playback>,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings = Sonora::global(cx).settings.clone();
        let width = px(settings.read(cx).sidebar_right_width()).clamp(MIN_WIDTH, MAX_WIDTH);
        let open = settings.read(cx).sidebar_right_open();
        let tab = settings.read(cx).sidebar_right_tab();
        let aside = cx.new(|cx| Aside::new(queue, playback, tab, cx));

        Self {
            aside,
            settings,
            width,
            open,
            sliding: false,
        }
    }

    /// The width the panel stands at when open, whether or not it is.
    pub(crate) fn panel_width(&self) -> Pixels {
        self.width
    }

    /// Set while the workspace slides the panel open or shut, so it stays drawn as it goes.
    pub(crate) fn set_sliding(&mut self, sliding: bool) {
        self.sliding = sliding;
    }

    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    pub(crate) fn available(window: &Window) -> bool {
        !fills_content(window.viewport_size().width)
    }

    pub(crate) fn covers_content(&self, _window: &Window) -> bool {
        false
    }

    pub(crate) fn occupied_width(&self, window: &Window) -> Pixels {
        match self.open && Self::available(window) {
            false => Pixels::ZERO,
            true => self.width,
        }
    }

    /// The width the left sidebar has to leave free for this one. It counts an open sidebar
    /// even while the window is too narrow to show it, so the left sidebar collapses first and
    /// stays collapsed when this one hides in turn.
    pub(crate) fn reserved_width(&self) -> Pixels {
        match self.open {
            false => Pixels::ZERO,
            true => self.width,
        }
    }

    pub(crate) fn toggle(&mut self, cx: &mut Context<Self>) {
        self.open = !self.open;
        if self.open {
            let tab = self.aside.read(cx).tab();
            self.aside.update(cx, |aside, cx| aside.show(tab, cx));
        }
        self.remember(cx);
        cx.notify();
    }

    pub(crate) fn show(&mut self, tab: SideTab, cx: &mut Context<Self>) {
        if self.open && self.aside.read(cx).tab() == tab {
            self.close(cx);
            return;
        }
        if self.aside.read(cx).tab() != tab {
            self.settings
                .update(cx, |settings, cx| settings.set_sidebar_right_tab(tab, cx));
        }
        self.aside.update(cx, |aside, cx| aside.show(tab, cx));
        self.open = true;
        self.remember(cx);
        cx.notify();
    }

    /// Shows `tab`, keeping the panel open even when it already shows it.
    pub(crate) fn switch(&mut self, tab: SideTab, cx: &mut Context<Self>) {
        if self.open && self.aside.read(cx).tab() == tab {
            return;
        }
        self.show(tab, cx);
    }

    pub(crate) fn close(&mut self, cx: &mut Context<Self>) {
        self.aside.update(cx, |aside, cx| aside.dismiss(cx));
        self.open = false;
        self.remember(cx);
        cx.notify();
    }

    fn remember(&self, cx: &mut Context<Self>) {
        let open = self.open;
        self.settings
            .update(cx, |settings, cx| settings.set_sidebar_right_open(open, cx));
    }

    fn persist(&self, cx: &mut Context<Self>) {
        let width = self.width / px(1.);
        self.settings.update(cx, |settings, cx| {
            settings.set_sidebar_right_width(width, cx)
        });
    }
}

impl Render for SidebarRight {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !(self.open || self.sliding) || !Self::available(window) {
            return div().into_any_element();
        }

        let theme = *cx.theme();
        // Under Liquid Glass the queue and lyrics stand straight on the dark window, with no
        // panel or border of their own, the way Cider's queue does; only the page is framed.
        let liquid = ui::liquid(cx);

        Panel::new("sidebar-right", Side::Right, self.width)
            .limits(MIN_WIDTH, MAX_WIDTH)
            .reach(super::cap(MIN_WIDTH, MAX_WIDTH, MIN_CONTENT, window))
            .grip_above(super::Chrome::beside(cx))
            .on_resize(cx.listener(|this, width: &Pixels, _, cx| {
                this.width = *width;
                this.persist(cx);
                cx.notify();
            }))
            .when(!theme.transparent && !liquid, |this| {
                this.bg(theme.background)
            })
            .map(|this| match liquid {
                true => this.border_color(gpui::transparent_black()),
                false => this.border_color(theme.border),
            })
            .child(
                div().relative().flex().flex_col().flex_1().min_h_0().child(
                    self.aside
                        .clone()
                        .cached(StyleRefinement::default().size_full())
                        .island(),
                ),
            )
            .into_any_element()
    }
}
