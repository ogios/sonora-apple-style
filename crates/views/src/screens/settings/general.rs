use gpui::prelude::*;
use gpui::{AnyElement, App, Context, SharedString, Window};
use i18n::{Language, t};
use router::{NavEntry, Screen};
use ui::{MenuItem, OptionCard, Pace, Picker, Rounding, Saver, Stillness, Switch};

use super::appearance::corner;
use super::rows::{grid, segmented};
use super::{Group, LANGUAGES, SettingsView, Slot};
use crate::shared::popups::matches_query;

const STARTUP: &str = "startup";
const ENTRIES: &str = "entries";

impl SettingsView {
    pub(super) fn general_groups(&self, cx: &App) -> Vec<Group> {
        vec![
            Group::new("settings-group-startup", "icons/house.svg").rows([
                Slot::Startup,
                Slot::Entries,
                Slot::Language,
            ]),
            Group::new("settings-group-window", "icons/panel-left-open.svg")
                .rows([Slot::Tray, Slot::TrayIcon])
                .rows(self.decoration_slots(cx)),
            Group::new("settings-group-motion", "icons/loader-circle.svg").rows([
                Slot::Motion,
                Slot::Pace,
                Slot::FrameCap,
                Slot::Saver,
            ]),
            Group::new("settings-group-context-menus", "icons/list.svg").rows([Slot::AdaptiveMenu]),
        ]
    }

    /// The rows about the window's own frame, which differ by platform.
    #[allow(
        unused_variables,
        reason = "cx is only read on Linux and FreeBSD, where rounding follows the decorations"
    )]
    fn decoration_slots(&self, cx: &App) -> Vec<Slot> {
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        let mut slots = vec![Slot::ServerSideDecorations, Slot::Side, Slot::TrafficLights];
        // Server-side decorations put the compositor in charge of the frame, so window
        // rounding is only ever this app's call with client-side ones.
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        if !self.settings.read(cx).server_side_decorations() {
            slots.push(Slot::WindowRounding);
        }
        #[cfg(not(any(target_os = "linux", target_os = "freebsd", target_os = "macos")))]
        let slots = vec![
            Slot::Decorations,
            Slot::Side,
            Slot::TrafficLights,
            Slot::WindowRounding,
        ];
        #[cfg(target_os = "macos")]
        let slots = vec![Slot::Decorations, Slot::WindowRounding];
        slots
    }

    pub(super) fn startup_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let chosen = Screen::from_id(self.settings.read(cx).startup()).unwrap_or(Screen::Home);
        let current = i18n::lookup(chosen.key(), None);
        let guest = !self.session.read(cx).authenticated();

        let picker = Picker::new(STARTUP, &self.popovers, current)
            .width(Picker::NARROW)
            .items(Screen::ALL.map(|screen| {
                let item = MenuItem::new(screen.id(), i18n::lookup(screen.key(), None))
                    .selected(screen == chosen);
                match guest && screen.needs_account() {
                    true => item.disabled().tooltip("settings-startup-no-guest"),
                    false => item.on_click(cx.listener(move |this, _, _, cx| {
                        this.settings
                            .update(cx, |settings, cx| settings.set_startup(screen.id(), cx));
                        cx.notify();
                    })),
                }
            }));

        self.row(t!("settings-startup"), picker.into_any_element())
    }

    pub(super) fn entries_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let picker = Picker::new(ENTRIES, &self.popovers, t!("settings-entries-pick"))
            .width(Picker::REGULAR)
            .sticky()
            .items(NavEntry::ALL.map(|entry| {
                let shown = self.settings.read(cx).nav_shown(entry.id());

                MenuItem::new(entry.id(), i18n::lookup(entry.key(), None))
                    .selected(shown)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.settings.update(cx, |settings, cx| {
                            settings.set_nav_shown(entry.id(), !shown, cx)
                        });
                        cx.notify();
                    }))
            }));

        self.row(t!("settings-entries"), picker.into_any_element())
    }

    pub(super) fn language_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let chosen = self.settings.read(cx).language().to_owned();
        let current = match Language::from_id(&chosen) {
            Some(language) => SharedString::from(language.label()),
            None => t!("settings-language-system"),
        };

        let asked = self.languages.query();
        let entries = std::iter::once((i18n::AUTO, t!("settings-language-system")))
            .chain(
                Language::ALL
                    .into_iter()
                    .map(|language| (language.id(), SharedString::from(language.label()))),
            )
            .filter(|(id, label)| matches_query(id, label, &asked))
            .collect::<Vec<_>>();
        let barren = entries.is_empty();
        let count = entries.len();
        let cursor = self.languages.cursor(count);
        let submitted = entries.clone();

        let picker = Picker::new(LANGUAGES, &self.popovers, current)
            .width(Picker::WIDE)
            .menu(self.languages.menu("languages-menu", Picker::WIDE))
            .items(entries.into_iter().enumerate().map(|(place, (id, label))| {
                MenuItem::new(id, label)
                    .selected(place == cursor)
                    .checked(chosen == id)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.settings
                            .update(cx, |settings, cx| settings.set_language(id, cx));
                        this.popovers.close();
                        cx.notify();
                    }))
            }))
            .when(barren, |picker| {
                picker
                    .item(MenuItem::new("language-empty", t!("settings-language-none")).disabled())
            });
        let picker = self.languages.controls(
            picker,
            count,
            move |this, place, _, cx| {
                let Some((id, _)) = submitted.get(place) else {
                    return;
                };
                this.settings
                    .update(cx, |settings, cx| settings.set_language(*id, cx));
                this.popovers.close();
                cx.notify();
            },
            cx,
        );

        self.row(t!("settings-language"), picker.into_any_element())
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    pub(super) fn server_side_decorations_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let enabled = self.settings.read(cx).server_side_decorations();

        self.row(
            t!("settings-server-side-decorations"),
            Switch::new("server-side-decorations", enabled)
                .on_click(cx.listener(move |this, _, window, cx| {
                    let decorations = this.settings.update(cx, |settings, cx| {
                        settings.set_server_side_decorations(!enabled, cx);
                        settings.window_decorations()
                    });
                    window.request_decorations(decorations);
                }))
                .into_any_element(),
        )
    }

    #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
    pub(super) fn decorations_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let on = self.settings.read(cx).window_controls();

        self.row(
            t!("settings-window-controls"),
            Switch::new("window-controls", on)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.settings
                        .update(cx, |settings, cx| settings.set_window_controls(!on, cx));
                }))
                .into_any_element(),
        )
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn traffic_light_controls_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let on = self.settings.read(cx).traffic_light_controls();

        self.row(
            t!("settings-traffic-light-controls"),
            Switch::new("traffic-light-controls", on)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.settings.update(cx, |settings, cx| {
                        settings.set_traffic_light_controls(!on, cx)
                    });
                }))
                .into_any_element(),
        )
    }

    /// The window's corners as one card per rounding, each showing a corner at that radius.
    /// AppKit has no square window, so macOS offers only the corners it can draw.
    #[cfg(any(
        target_os = "windows",
        target_os = "linux",
        target_os = "freebsd",
        target_os = "macos"
    ))]
    pub(super) fn window_rounding_row(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let current = self.settings.read(cx).window_rounding();
        let offered = Rounding::ALL
            .into_iter()
            .filter(|rounding| cfg!(not(target_os = "macos")) || *rounding != Rounding::Square)
            .collect::<Vec<_>>();

        let cards =
            grid(offered.len() as u16, window, cx).children(offered.into_iter().map(|rounding| {
                OptionCard::new(SharedString::from(format!("window-{}", rounding.id())))
                    .thumb(corner(rounding, cx))
                    .label(rounding.label())
                    .selected(current == rounding)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.settings.update(cx, |settings, cx| {
                            settings.set_window_rounding(rounding, cx)
                        });
                        cx.notify();
                    }))
            }));

        self.stacked(t!("settings-window-rounding"), cards)
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn side_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let settings = self.settings.read(cx);
        let left = settings.controls_on_left();
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        let shown = !settings.server_side_decorations();
        #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
        let shown = settings.window_controls();

        let sides = segmented(
            "controls-side",
            [(true, t!("common-left")), (false, t!("common-right"))],
            left,
            cx.listener(move |this, left: &bool, _, cx| {
                if !shown {
                    return;
                }
                let left = *left;
                this.settings
                    .update(cx, |settings, cx| settings.set_controls_on_left(left, cx));
            }),
        )
        .when(!shown, |bar| bar.opacity(0.65));

        self.row(t!("settings-controls-side"), sides.into_any_element())
    }

    pub(super) fn motion_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let current = self.settings.read(cx).stillness();

        let choices = segmented(
            "motion",
            Stillness::ALL.map(|choice| (choice, choice.label())),
            current,
            cx.listener(|this, choice: &Stillness, _, cx| {
                let choice = *choice;
                this.settings
                    .update(cx, |settings, cx| settings.set_stillness(choice, cx));
                cx.notify();
            }),
        );

        self.row(t!("settings-motion"), choices.into_any_element())
    }

    pub(super) fn pace_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let current = self.settings.read(cx).pace();

        let choices = segmented(
            "pace",
            Pace::ALL.map(|choice| (choice, choice.label())),
            current,
            cx.listener(|this, choice: &Pace, _, cx| {
                let choice = *choice;
                this.settings
                    .update(cx, |settings, cx| settings.set_pace(choice, cx));
                cx.notify();
            }),
        );

        self.row(t!("settings-pace"), choices.into_any_element())
    }

    pub(super) fn saver_row(&self, active: bool, cx: &mut Context<Self>) -> AnyElement {
        let settings = self.settings.read(cx);
        let (id, label, current) = match active {
            true => ("frame-cap", t!("settings-frame-cap"), settings.frame_cap()),
            false => ("saver", t!("settings-saver"), settings.saver()),
        };

        let choices = segmented(
            id,
            Saver::ALL.map(|choice| (choice, choice.label())),
            current,
            cx.listener(move |this, choice: &Saver, _, cx| {
                let choice = *choice;
                this.settings.update(cx, |settings, cx| match active {
                    true => settings.set_frame_cap(choice, cx),
                    false => settings.set_saver(choice, cx),
                });
                cx.notify();
            }),
        );

        super::Row::new(label, choices.into_any_element())
            .detail(t!("settings-saver-detail"))
            .into_any_element()
    }

    pub(super) fn adaptive_menu_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let on = self.settings.read(cx).adaptive_menu();

        self.row(
            t!("settings-adaptive-menu"),
            Switch::new("adaptive-menu", on)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.settings
                        .update(cx, |settings, cx| settings.set_adaptive_menu(!on, cx));
                }))
                .into_any_element(),
        )
    }

    pub(super) fn tray_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let on = self.settings.read(cx).close_to_tray();

        self.row(
            t!("settings-close-to-tray"),
            Switch::new("close-to-tray", on)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.settings
                        .update(cx, |settings, cx| settings.set_close_to_tray(!on, cx));
                }))
                .into_any_element(),
        )
    }

    pub(super) fn tray_icon_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let on = self.settings.read(cx).tray_icon();

        self.row(
            t!("settings-tray-icon"),
            Switch::new("tray-icon", on)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.settings
                        .update(cx, |settings, cx| settings.set_tray_icon(!on, cx));
                }))
                .into_any_element(),
        )
    }
}
