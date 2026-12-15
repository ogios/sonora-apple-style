use std::collections::HashMap;

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
use gpui::Decorations;
use gpui::accesskit::Role;
use gpui::prelude::*;
use gpui::{AnyElement, App, SharedString, Window, div, px};
use gpui::{
    AnyView, Context, Entity, EventEmitter, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, Rems, Render,
};
use ui::TrafficLightControls;
use ui::WindowControls;
use ui::{
    ActiveTheme as _, Badge, Button, Menu, MenuItem, Picker, Popovers, Popup, Slots, Spin,
    SubmenuState,
};

use crate::chrome::SidebarRight;
use crate::chrome::downloads::DownloadsButton;
use crate::chrome::panels;
use crate::shared::cells;
use crate::shared::marks::ProviderMark;
use i18n::t;
use input::{Refresh, ToggleSidebar};
use router::{Destination, Navigation, Screen, SettingsPage, navigate, open_settings};
use state::{AppSettings, Item, ProviderInfo, Session, Shelf, SideTab, Slot, Sonora, Source};

const SYSTEM_ZOOMS: bool = cfg!(target_os = "windows");
/// The rule between the current screen's controls and the account and sidebar segment.
const SEGMENT_RULE: Pixels = px(1.);
/// The room between the back, forward and refresh buttons.
const HISTORY_GAP: Rems = Rems(0.25);
/// Distance from the sheet edge to its history capsule.
const SHEET_INSIDE: Pixels = px(14.);
/// The branch a debug build was compiled from, as `build.rs` found it, or `None` when it found none.
/// An empty `SONORA_BRANCH` set for the build reaches rustc as it is, so it counts as none.
const BRANCH: Option<&str> = match option_env!("SONORA_BRANCH") {
    Some(branch) if !branch.is_empty() => Some(branch),
    _ => None,
};

/// Tells whether the page a refresh reloaded is still waiting for its data.
pub(crate) type Busy = Box<dyn Fn(&App) -> bool>;

/// The height of AppKit's traffic-light buttons, which the bar centres them by.
#[cfg(target_os = "macos")]
const TRAFFIC_LIGHTS_SIZE: f32 = 14.;
/// The extra room round corners leave before the traffic lights, since their wider curve
/// otherwise crowds the close button.
#[cfg(target_os = "macos")]
const TRAFFIC_LIGHTS_ROUND_PAD: f32 = 4.;
/// The bar's bottom border, which sits inside its height and so out of the centring.
#[cfg(target_os = "macos")]
const TITLE_BAR_BORDER: f32 = 1.;
/// Where hidden traffic lights go: past the window's left edge, where nothing draws or hits them.
#[cfg(target_os = "macos")]
const TRAFFIC_LIGHTS_HIDDEN: f32 = -200.;
/// The width of the three traffic lights and the gap the title bar leaves after them.
#[cfg(target_os = "macos")]
const TRAFFIC_LIGHTS_SPAN: f32 = 65.;

#[derive(Clone, PartialEq)]
pub(crate) struct TitleBarOptions {
    pub navigation: bool,
    pub sidebar_open: bool,
    pub sidebar_right: Option<bool>,
    pub side_tab: Option<SideTab>,
    pub border: bool,
    /// Gives the bar the chrome's colour, for a shell whose page lies on it as a sheet.
    pub sheet: bool,
    pub content: Option<AnyView>,
    /// Lets the fullscreen ambient background show through behind the controls.
    pub transparent: bool,
}

impl Default for TitleBarOptions {
    fn default() -> Self {
        Self {
            navigation: false,
            sidebar_open: false,
            sidebar_right: None,
            side_tab: None,
            border: true,
            sheet: false,
            content: None,
            transparent: false,
        }
    }
}

pub(crate) enum TitleBarEvent {
    ToggleSidebarRight,
    SwitchSide(SideTab),
}

pub(crate) struct TitleBar {
    navigation: Entity<Navigation>,
    settings: Entity<AppSettings>,
    options: TitleBarOptions,
    grabbed: bool,
    /// Set by a refresh and dropped once the page has its data or the user moves on, so the
    /// refresh button turns for exactly that long.
    busy: Option<Busy>,
    /// The refresh icon's turn, which springs back to rest once `busy` is gone.
    spin: Spin,
    /// The place of the refresh button, which grows and folds as pages that reload come and go.
    slots: Slots,
    downloads: Entity<DownloadsButton>,
    /// The account menu's group, so it closes when another of the bar's menus opens.
    popovers: Popovers,
    /// The account menu's submenu for each provider with several accounts, by the provider's
    /// slug, kept between frames so an open one stays open.
    providers: HashMap<&'static str, SubmenuState>,
    /// Where a right click on the bar opened its menu.
    context_menu: Option<Point<Pixels>>,
}

impl EventEmitter<TitleBarEvent> for TitleBar {}

impl TitleBar {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let chrome = super::Chrome::entity(cx);
        cx.observe(&chrome, |_, _, cx| cx.notify()).detach();
        let navigation = router::trail(cx);
        let settings = Sonora::global(cx).settings.clone();

        cx.observe(&navigation, |this, _, cx| {
            this.busy = None;
            cx.notify();
        })
        .detach();
        cx.observe(&settings, |_, _, cx| cx.notify()).detach();
        cx.observe(&Sonora::global(cx).session.clone(), |_, _, cx| cx.notify())
            .detach();
        // Radio placed in the bar shows once there is a station.
        cx.observe(&Sonora::global(cx).radio_stations.clone(), |_, _, cx| {
            cx.notify()
        })
        .detach();
        // and Comments while a song can carry them
        cx.observe(&Sonora::global(cx).comments.clone(), |_, _, cx| cx.notify())
            .detach();
        Self {
            navigation,
            settings,
            options: TitleBarOptions::default(),
            grabbed: false,
            busy: None,
            spin: Spin::default(),
            slots: Slots::new(HISTORY_GAP),
            downloads: cx.new(DownloadsButton::new),
            popovers: Popovers::default(),
            providers: HashMap::new(),
            context_menu: None,
        }
    }

    /// Turns the refresh button until `busy` says the reloaded page has its data.
    pub fn refreshing(&mut self, busy: Busy, cx: &mut Context<Self>) {
        self.busy = Some(busy);
        cx.notify();
    }

    pub fn set_options(&mut self, options: TitleBarOptions, cx: &mut Context<Self>) {
        if self.options == options {
            return;
        }
        self.options = options;
        cx.notify();
    }

    /// Turns the refresh icon while a reloaded page waits for its data, and answers how far it
    /// is turned now.
    fn turn(&mut self, window: &Window, cx: &mut Context<Self>) -> f32 {
        if self.busy.as_ref().is_some_and(|busy| !busy(cx)) {
            self.busy = None;
        }
        match self.busy.is_some() {
            true => self.spin.start(),
            false => self.spin.stop(),
        }
        self.spin.turn(window, cx)
    }

    /// The refresh button, which grows into its place on a page that reloads and folds away on
    /// one that does not.
    fn refresh(
        &mut self,
        slot: Slot,
        turn: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let refreshes = self.navigation.read(cx).current().refreshes();
        let id = SharedString::from(format!("{}-refresh", slot.id()));
        let button = panels::face(Item::Refresh, slot, slot.variant(), id.clone(), cx)
            .turned(turn)
            .on_click(|_, window, cx| window.dispatch_action(Box::new(Refresh), cx));
        self.slots.slot(id, refreshes, button, window, cx)
    }

    /// The items of one of the bar's slots: working controls, or tiles while the bars are
    /// arranged.
    fn items(
        &mut self,
        slot: Slot,
        turn: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let base = div()
            .id(SharedString::from(format!("titlebar-{}", slot.id())))
            .flex()
            .flex_none()
            .items_center()
            .gap(panels::spacing(window))
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        if panels::tiled(cx) {
            let tiles = panels::tiles(slot, slot.variant(), window, cx);
            return panels::frame(slot, base, window, cx)
                .children(tiles)
                .into_any_element();
        }
        let drawn = panels::items(slot, cx)
            .into_iter()
            .map(|item| {
                let element = match item {
                    Item::Refresh => self.refresh(slot, turn, window, cx),
                    item => panels::control(item, slot, slot.variant(), window, cx),
                };
                (item, element)
            })
            .collect();
        base.role(Role::Toolbar)
            .aria_label(i18n::lookup(slot.key(), None))
            .children(panels::lay_out(slot, drawn, cx))
            .into_any_element()
    }

    /// Opens the bar's menu at `position`. The bars have nothing to offer while they are being
    /// arranged.
    fn open_menu(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        if panels::tiled(cx) || !self.options.navigation {
            return;
        }
        self.context_menu = Some(position);
        cx.notify();
    }

    /// The menu a right click on the bar opened: the sidebars to show or hide, and the way to the
    /// customize page.
    fn menu(&self, window: &Window, cx: &mut Context<Self>) -> Option<Popup> {
        let position = self.context_menu?;
        let mut items = Vec::new();
        items.push(
            MenuItem::new("toolbar-sidebar", t!("toolbar-sidebar"))
                .checked(self.options.sidebar_open)
                .on_click(|_, window, cx| window.dispatch_action(Box::new(ToggleSidebar), cx)),
        );
        if let Some(open) = self
            .options
            .sidebar_right
            .filter(|_| SidebarRight::available(window))
        {
            items.push(
                MenuItem::new("toolbar-sidebar-right", t!("toolbar-sidebar-right"))
                    .checked(open)
                    .on_click(
                        cx.listener(|_, _, _, cx| cx.emit(TitleBarEvent::ToggleSidebarRight)),
                    ),
            );
        }
        items.push(MenuItem::separator("toolbar-rule"));
        items.push(
            MenuItem::new("toolbar-customize", t!("panels-customize"))
                .icon("icons/pencil.svg")
                .on_click(|_, _, cx| navigate(Destination::Customize, cx)),
        );
        let menu = Menu::new("toolbar-menu")
            .name(t!("toolbar-menu"))
            .items(items);
        Some(
            Popup::new(position, menu).on_close(cx.listener(|this, _, _, cx| {
                this.context_menu = None;
                cx.notify();
            })),
        )
    }

    /// The right sidebar's switch between the queue and the lyrics, standing over the
    /// sidebar's top left edge.
    fn side_switch(
        &self,
        showing: SideTab,
        width: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = *cx.theme();
        // The tabs carry their names where the sidebar has room for them beside its toggle,
        // and only their glyphs where it does not, as at a large font in a narrow sidebar.
        let queue = t!("queue-title");
        let lyrics = t!("lyrics-title");
        let per_tab = theme.metrics.control_small + ui::SMALL_INSET * 2.;
        let needed = ui::text_width(queue.clone(), window)
            + ui::text_width(lyrics.clone(), window)
            + per_tab * 2.;
        let room = width - theme.metrics.pad * 3. - theme.metrics.control_small * 2.5;
        let named = needed <= room;
        let tab = |id: &'static str,
                   icon: &'static str,
                   label: SharedString,
                   key: &'static str,
                   tab: SideTab| {
            let chosen = showing == tab;
            Button::new(id)
                .ghost()
                .small()
                .icon(icon)
                .when(named, |button| button.label(label))
                .when(!named, |button| button.tooltip(key))
                .selected(chosen)
                .tint(match chosen {
                    true => theme.foreground,
                    false => theme.muted_foreground,
                })
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(TitleBarEvent::SwitchSide(tab))))
        };

        div()
            .flex_none()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(ui::TabBar::new("side-switch").p_0p5().items([
                tab(
                    "side-switch-queue",
                    "icons/list-music.svg",
                    queue,
                    "queue-title",
                    SideTab::Queue,
                ),
                tab(
                    "side-switch-lyrics",
                    "icons/mic-vocal.svg",
                    lyrics,
                    "lyrics-title",
                    SideTab::Lyrics,
                ),
            ]))
    }

    fn lyrics_toggle(&self, open: bool, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_none()
            .items_center()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                Button::new("sidebar-right-toggle")
                    .when(ui::liquid(cx), |button| {
                        ui::liquid_control(button.rounded_full(), cx)
                    })
                    .ghost()
                    .small()
                    .icon(match open {
                        true => "icons/panel-right-close.svg",
                        false => "icons/panel-right-open.svg",
                    })
                    .tooltip("nav-sidebar-right")
                    .aria_expanded(open)
                    .on_click(
                        cx.listener(|_, _, _, cx| cx.emit(TitleBarEvent::ToggleSidebarRight)),
                    ),
            )
    }

    /// Keeps one submenu state for every provider that keeps an account per server and has one,
    /// and drops the states of providers that no longer do.
    fn keep_provider_menus(&mut self, cx: &App) {
        let kinds: Vec<&'static str> = Sonora::global(cx)
            .session
            .read(cx)
            .providers()
            .filter(|info| info.spare || info.several)
            .map(|info| info.kind)
            .collect();
        self.providers.retain(|kind, _| kinds.contains(kind));
        for kind in kinds {
            self.providers.entry(kind).or_default();
        }
    }

    /// The account button and the menu it opens: the connected services to switch between, a
    /// stored guest session, offline, a way to manage them, then Settings. Guest mode
    /// itself starts from its provider's sign-in.
    fn account(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let session = Sonora::global(cx).session.clone();
        let mut infos: Vec<ProviderInfo> = Vec::new();
        let mut offline = None;
        for source in session.read(cx).sources() {
            match source {
                Source::Account(info) => infos.push(info),
                Source::Offline { active, .. } => offline = Some(active),
            }
        }
        let guest = || {
            infos.iter().find(|info| info.guest).map(|info| {
                switch_item(&session, info.slug, t!("login-guest-title"), info.active)
                    .icon("icons/hat-glasses.svg")
            })
        };
        let stored: Vec<&ProviderInfo> = infos
            .iter()
            .filter(|info| info.stored && !info.guest)
            .collect();
        let mut groups: Vec<Vec<&ProviderInfo>> = Vec::new();
        for &info in &stored {
            match groups.iter_mut().find(|group| group[0].kind == info.kind) {
                Some(group) => group.push(info),
                None => groups.push(vec![info]),
            }
        }
        let spares: Vec<(&'static str, &'static str)> = infos
            .iter()
            .filter(|info| info.spare)
            .map(|info| (info.kind, info.slug))
            .collect();
        // A provider with accounts on several servers opens a submenu of them, each under the
        // name that tells it apart, and a way to add another. One with a single account switches
        // at once, like any other provider.
        let mut services: Vec<MenuItem> = Vec::new();
        for group in groups {
            let (kind, name) = (group[0].kind, group[0].name);
            let spare = spares
                .iter()
                .find(|(spared, _)| *spared == kind)
                .map(|(_, slug)| *slug);
            let Some(state) = self
                .providers
                .get(kind)
                .filter(|_| group.len() > 1)
                .cloned()
            else {
                services.extend(group.into_iter().map(|info| {
                    switch_item(&session, info.slug, info.name.into(), info.active)
                        .icon(ProviderMark::of(info.slug).logo())
                }));
                continue;
            };
            let active = group.iter().any(|info| info.active);
            let accounts = group.iter().map(|info| {
                let label = crate::shared::account_label(info)
                    .unwrap_or_else(|| SharedString::from(info.name));
                switch_item(&session, info.slug, label, info.active)
            });
            let add = spare.map(|spare| {
                MenuItem::new(
                    SharedString::from(format!("account-{kind}-add")),
                    t!("settings-provider-add-server"),
                )
                .icon("icons/plus.svg")
                .on_click(move |_, _, cx| crate::screens::settings::add_server(spare, cx))
            });
            let rule = add
                .as_ref()
                .map(|_| MenuItem::separator(SharedString::from(format!("account-{kind}-rule"))));
            services.push(
                MenuItem::new(SharedString::from(format!("account-{kind}-group")), name)
                    .icon(ProviderMark::of(kind).logo())
                    .selected(active)
                    .submenu(
                        Menu::new(SharedString::from(format!("account-{kind}-menu")))
                            .w(Picker::REGULAR)
                            .name(name)
                            .items(accounts)
                            .items(rule)
                            .items(add),
                        state,
                    ),
            );
        }
        services.extend(guest());
        services.extend(offline.map(|active| offline_item(&session, active)));
        // the account's own page leads the menu, on a provider that keeps one
        let own = session.read(cx).own_page().map(|id| {
            let page = cells::account(id.to_owned(), Shelf::Streaming, cx);
            MenuItem::new("account-view", t!("account-view"))
                .icon("icons/user.svg")
                .on_click(move |_, _, cx| navigate(page.clone(), cx))
        });
        let own_rule = own
            .as_ref()
            .map(|_| MenuItem::separator("account-view-rule"));

        div()
            .flex()
            .flex_none()
            .items_center()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                Picker::icon("account", &self.popovers, "icons/circle-user-round.svg")
                    .when(ui::liquid(cx), |picker| {
                        ui::liquid_control(picker.rounded_full(), cx)
                    })
                    .tooltip("tool-account")
                    .name(t!("tool-account"))
                    .width(Picker::REGULAR)
                    .items(own)
                    .items(own_rule)
                    .items(services)
                    .item(MenuItem::separator("account-services"))
                    .item(
                        MenuItem::new("account-manage", t!("account-manage"))
                            .icon("icons/user-round.svg")
                            .on_click(|_, _, cx| {
                                navigate(Destination::Settings(SettingsPage::Accounts), cx)
                            }),
                    )
                    .item(MenuItem::separator("account-pages"))
                    .item(
                        MenuItem::new("account-settings", t!("nav-settings"))
                            .icon("icons/settings.svg")
                            .on_click(|_, _, cx| open_settings(cx)),
                    ),
            )
    }

    /// The thin upright rule that sets the account and sidebar segment apart from the controls
    /// of the current screen.
    fn segment_rule(cx: &App) -> impl IntoElement {
        let theme = cx.theme();

        div()
            .flex_none()
            .w(SEGMENT_RULE)
            .h(theme.metrics.control_small / 2.)
            .mx_1()
            .bg(theme.border)
    }

    fn toggle(&self) -> impl IntoElement {
        let icon = match self.options.sidebar_open {
            true => "icons/panel-left-close.svg",
            false => "icons/panel-left-open.svg",
        };

        div()
            .flex()
            .flex_none()
            .items_center()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                Button::new("sidebar-toggle")
                    .ghost()
                    .flex()
                    .small()
                    .icon(icon)
                    .tooltip("nav-sidebar")
                    .aria_expanded(self.options.sidebar_open)
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(ToggleSidebar), cx)),
            )
    }
}

impl Render for TitleBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.keep_provider_menus(cx);
        panels::animate(window, cx);
        let turn = self.turn(window, cx);
        let start = self.items(Slot::TitleStart, turn, window, cx);
        let end = self.items(Slot::TitleEnd, turn, window, cx);
        self.slots.settle();
        let menu = self.menu(window, cx);
        let theme = *cx.theme();
        let height = ui::snapped(theme.metrics.title_bar, window);
        let navigation = self.options.navigation;
        let navigation_glass = navigation && ui::liquid(cx);
        let sidebar_right = self
            .options
            .sidebar_right
            .filter(|_| SidebarRight::available(window));
        let right = super::Chrome::get(cx).sidebar_right;
        let split = navigation_glass && sidebar_right == Some(true);
        let tabs = self.options.side_tab.filter(|tab| {
            split
                && matches!(tab, SideTab::Queue | SideTab::Lyrics)
                && self.settings.read(cx).lyrics_enabled()
        });
        let content = self.options.content.clone();
        let window_fullscreen = window.is_fullscreen();
        let settings = self.settings.read(cx);
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        let controls =
            matches!(window.window_decorations(), Decorations::Client { .. }) && !window_fullscreen;
        #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
        let controls = settings.window_controls() && !window_fullscreen;
        // Fullscreen hides the traffic lights, so the toggle sits as far from the left edge as
        // the right sidebar's toggle does from the right.
        let inset = traffic_lights_inset(settings, height).filter(|_| !window_fullscreen);
        let decorated = cfg!(not(target_os = "macos")) && controls;
        let leading = decorated && settings.controls_on_left();
        #[cfg(not(target_os = "macos"))]
        let traffic_light = settings
            .traffic_light_controls()
            .then(|| settings.traffic_light_reversed());
        #[cfg(target_os = "macos")]
        let traffic_light = None;
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        let radius = crate::chrome::window_radius(settings, cx, window);
        #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
        let radius: Option<Pixels> = None;

        div()
            .id("title-bar")
            .role(Role::Banner)
            .flex()
            .items_center()
            .w_full()
            .h(height)
            .when(navigation_glass, |this| this.pt(theme.metrics.pad * 1.5))
            .flex_none()
            .when_some(radius, |this, radius| this.rounded_t(radius))
            // A sheet's bar is chrome, which paints its own part of any window. The page colour
            // a see-through window gets from the root, under every shell without a sheet.
            .when(
                !self.options.transparent
                    && !navigation_glass
                    && (self.options.sheet || !theme.transparent),
                |this| {
                    this.bg(match self.options.sheet {
                        true => theme.sidebar,
                        false => theme.background,
                    })
                },
            )
            // The height is a border box, so a bar that drops its border centres its controls
            // one pixel lower than one that keeps it. The edge is always an edge; only its
            // colour goes, and fullscreen's controls land where the workspace's do.
            .border_b_1()
            .border_color(match self.options.border {
                true => theme.title_bar_border,
                false => gpui::transparent_black(),
            })
            .window_control_area(gpui::WindowControlArea::Drag)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(
                    |this, event: &MouseDownEvent, window, _| match event.click_count {
                        1 => this.grabbed = true,
                        2 if !SYSTEM_ZOOMS => titlebar_double_click(window),
                        _ => {}
                    },
                ),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, _| this.grabbed = false),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.open_menu(event.position, cx);
                }),
            )
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, _| this.grabbed = false))
            .on_mouse_move(cx.listener(|this, _: &MouseMoveEvent, window, _| {
                if this.grabbed {
                    this.grabbed = false;
                    window.start_window_move();
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .map(|this| match (leading, inset) {
                        (true, _) => this.pl_2(),
                        (false, Some(inset)) => this.pl(inset),
                        (false, None) => this.pl_3(),
                    })
                    .when(navigation_glass, |this| {
                        this.min_w(super::Chrome::get(cx).sidebar_left)
                    })
                    .map(|this| match navigation && !navigation_glass {
                        true => this.pr_1(),
                        false => this.pr_3(),
                    })
                    .gap_1()
                    .when(leading, |this| {
                        this.child(window_controls(true, traffic_light))
                    })
                    .when(navigation, |this| {
                        this.child(
                            div()
                                .flex()
                                .when(ui::liquid(cx), |this| {
                                    ui::liquid_control(this.rounded_full(), cx)
                                })
                                .child(self.toggle()),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .gap(panels::spacing(window))
                    .items_center()
                    .when(navigation_glass, |this| this.pl(SHEET_INSIDE))
                    .when(navigation, |this| {
                        this.child(
                            div()
                                .flex()
                                .items_center()
                                .when(ui::liquid(cx), |this| {
                                    ui::liquid_control(this.flex_none().rounded_full().p_0p5(), cx)
                                })
                                .child(start),
                        )
                    })
                    .when(dev_badge_shown(), |this| {
                        this.child(div().min_w_0().child(dev_badge()))
                    })
                    .child(div().flex_1())
                    .when(navigation, |this| {
                        this.child(
                            div()
                                .flex_none()
                                .occlude()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(self.downloads.clone()),
                        )
                    })
                    .map(|this| match (navigation, content) {
                        (true, Some(content)) => this
                            .child(content)
                            .when(!split, |this| this.child(Self::segment_rule(cx))),
                        (_, content) => this.children(content),
                    })
                    .when(navigation, |this| this.child(end))
                    .map(|this| match navigation || sidebar_right.is_some() {
                        _ if split => this.pr_3(),
                        true => this.pr_1(),
                        false => this.pr_3(),
                    }),
            )
            .when(navigation || sidebar_right.is_some(), |this| {
                this.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_1()
                        .pr_3()
                        .when(split, |this| {
                            this.w(right)
                                .pl(theme.metrics.pad * 1.5)
                                .when_some(tabs, |this, tab| {
                                    this.child(self.side_switch(tab, right, window, cx))
                                })
                                .child(div().flex_1())
                        })
                        .when(navigation, |this| this.child(self.account(cx)))
                        .when_some(sidebar_right, |this, open| {
                            this.child(self.lyrics_toggle(open, cx))
                        }),
                )
            })
            .when(decorated && !leading, |this| {
                this.child(
                    div()
                        .flex_none()
                        .when(
                            cfg!(target_os = "windows") && traffic_light.is_none(),
                            |this| this.h_full().self_stretch(),
                        )
                        .when(
                            !cfg!(target_os = "windows") || traffic_light.is_some(),
                            |this| this.pr_2(),
                        )
                        .child(window_controls(false, traffic_light)),
                )
            })
            .children(menu)
    }
}

/// Where AppKit's traffic lights sit for the current settings and a title bar of `height`,
/// measured from the window's top-left corner. They are centred in the bar and kept as far from
/// the left edge as from the top, which centres them in the corner, with a little more room for
/// round corners. Hidden controls are moved off the window, since AppKit rebuilds them.
#[cfg(target_os = "macos")]
pub fn traffic_lights(settings: &AppSettings, height: Pixels) -> gpui::Point<Pixels> {
    let left = match settings.window_controls() {
        true => traffic_lights_left(settings, height),
        false => gpui::px(TRAFFIC_LIGHTS_HIDDEN),
    };
    gpui::point(left, traffic_lights_offset(height))
}

#[cfg(target_os = "macos")]
fn traffic_lights_left(settings: &AppSettings, height: Pixels) -> Pixels {
    let pad = match settings.window_rounding() {
        ui::Rounding::Round => gpui::px(TRAFFIC_LIGHTS_ROUND_PAD),
        _ => Pixels::ZERO,
    };
    traffic_lights_offset(height) + pad
}

#[cfg(target_os = "macos")]
fn traffic_lights_offset(height: Pixels) -> Pixels {
    let room = height - gpui::px(TITLE_BAR_BORDER + TRAFFIC_LIGHTS_SIZE);
    room / 2.
}

/// How far past the traffic lights the title bar's content starts while macOS shows them, or
/// `None` when it takes the same padding as the right edge.
fn traffic_lights_inset(settings: &AppSettings, height: Pixels) -> Option<Pixels> {
    #[cfg(target_os = "macos")]
    if settings.window_controls() {
        return Some(traffic_lights_left(settings, height) + gpui::px(TRAFFIC_LIGHTS_SPAN));
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (settings, height);
    None
}

/// Whether the title bar shows the dev badge. A debug build shows it unless `SONORA_DEV_BADGE=0`
/// hides it, for screenshots that should look like a release.
fn dev_badge_shown() -> bool {
    static SHOWN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    cfg!(debug_assertions)
        && *SHOWN.get_or_init(|| std::env::var("SONORA_DEV_BADGE").as_deref() != Ok("0"))
}

/// The tag a debug build carries in its title bar, so it is never mistaken for a release. It names
/// the branch the build came from, or says "dev" when the build saw no branch. A long branch is cut
/// off at the badge's edge, which gives way before the bar's other controls do.
fn dev_badge() -> impl IntoElement {
    let (label, text) = match BRANCH {
        Some(branch) => (
            t!("app-dev-build-branch", branch = branch),
            SharedString::new_static(branch),
        ),
        None => (t!("app-dev-build"), t!("app-dev-badge")),
    };
    div()
        .id("dev-badge")
        .role(Role::Label)
        .aria_value(label)
        .min_w_0()
        .ml_1()
        .child(Badge::text(text).justify_start().overflow_hidden())
}

/// Opens the screen chosen as the startup page in Settings, where a newly switched provider lands.
fn open_startup(cx: &mut App) {
    let startup = Sonora::global(cx).settings.read(cx).startup().to_owned();
    let screen = Screen::from_id(&startup).unwrap_or(Screen::Home);
    navigate(screen.destination(), cx);
}

/// The window controls Sonora draws. `traffic_light` holds whether the dots are reversed when
/// they are drawn as traffic lights, and is `None` for the plain controls.
fn window_controls(leading: bool, traffic_light: Option<bool>) -> AnyElement {
    match traffic_light {
        Some(reversed) => TrafficLightControls::new(leading)
            .reversed(reversed)
            .into_any_element(),
        None => WindowControls::new(leading).into_any_element(),
    }
}

/// Runs the title bar's double-click action. macOS performs the action set in System Settings;
/// the window zooms everywhere else, since there is no such preference.
fn titlebar_double_click(window: &Window) {
    #[cfg(target_os = "macos")]
    window.titlebar_double_click();
    #[cfg(not(target_os = "macos"))]
    window.zoom_window();
}

/// The account menu row that switches to the account `slug`, and opens the start screen once the
/// switch takes.
fn switch_item(
    session: &Entity<Session>,
    slug: &'static str,
    label: SharedString,
    active: bool,
) -> MenuItem {
    let session = session.clone();
    MenuItem::new(SharedString::from(format!("account-{slug}")), label)
        .selected(active)
        .on_click(move |_, _, cx| {
            let before = session.read(cx).provider_slug();
            session.update(cx, |session, cx| session.switch(slug, cx));
            if session.read(cx).provider_slug() != before {
                open_startup(cx);
            }
        })
}

/// The account menu's offline entry. Picking it with no music folder chosen asks for one first.
fn offline_item(session: &Entity<Session>, active: bool) -> MenuItem {
    let session = session.clone();
    MenuItem::new("account-offline", t!("login-offline-title"))
        .icon(crate::shared::blend::LOCAL_MARK)
        .selected(active)
        .on_click(move |_, _, cx| {
            if session.read(cx).local_only() {
                return;
            }
            match session.read(cx).local_paths().is_empty() {
                true => crate::shared::local::choose_offline_folder(open_startup, cx),
                false => {
                    session.update(cx, |session, cx| session.use_local(cx));
                    open_startup(cx);
                }
            }
        })
}
