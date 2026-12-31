//! External plugin settings card (`settings.data.plugins`): master switch,
//! Magpie local gateway options, provider diagnostics, and plugins directory actions.

use super::super::section_rail::SectionCard;
use super::*;
use crate::app_command::{AppCommand, RequestMeta};
use crate::frontend::widgets::Tone;
use crate::settings::{MagpiePluginPatch, PluginsPatch};

const POLL_SECONDS: [u32; 5] = [2, 5, 15, 30, 60];

impl Desktop {
    pub(super) fn plugins_card(&self, window: &mut Window, cx: &mut Context<Self>) -> SectionCard {
        let plugins = &self.held.settings.plugins;
        let magpie = &plugins.magpie;
        let master_toggle = self.toggle(
            "settings-plugins-enabled",
            label("settings.data.plugins.title"),
            plugins.enabled,
            false,
            |this, on, window, cx| {
                this.request(
                    AppCommand::SetPlugins(PluginsPatch {
                        enabled: Some(on),
                        ..Default::default()
                    }),
                    Some(Answer::Settings),
                    RequestMeta::default(),
                    window,
                    cx,
                );
            },
            window,
            cx,
        );

        let magpie_toggle = self.toggle(
            "settings-plugins-magpie-enabled",
            label("settings.data.plugins.magpie.enabled"),
            magpie.enabled,
            false,
            |this, on, window, cx| {
                this.request(
                    AppCommand::SetPlugins(PluginsPatch {
                        magpie: Some(MagpiePluginPatch {
                            enabled: Some(on),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    Some(Answer::Settings),
                    RequestMeta::default(),
                    window,
                    cx,
                );
            },
            window,
            cx,
        );

        let poll_select = self.select(
            "settings-plugins-magpie-poll",
            label("settings.data.plugins.magpie.poll"),
            POLL_SECONDS
                .iter()
                .map(|s| tr!("settings.data.plugins.everySeconds", seconds = *s))
                .collect(),
            POLL_SECONDS.iter().position(|s| *s == magpie.poll_seconds),
            false,
            move |this, index, window, cx| {
                this.request(
                    AppCommand::SetPlugins(PluginsPatch {
                        magpie: Some(MagpiePluginPatch {
                            poll_seconds: Some(POLL_SECONDS[index]),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    Some(Answer::Settings),
                    RequestMeta::default(),
                    window,
                    cx,
                );
            },
            cx,
        );

        let show_route = self.toggle(
            "settings-plugins-magpie-route",
            label("settings.data.plugins.magpie.showRoute"),
            magpie.show_route,
            false,
            |this, on, window, cx| {
                this.request(
                    AppCommand::SetPlugins(PluginsPatch {
                        magpie: Some(MagpiePluginPatch {
                            show_route: Some(on),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    Some(Answer::Settings),
                    RequestMeta::default(),
                    window,
                    cx,
                );
            },
            window,
            cx,
        );

        let show_remaining = self.toggle(
            "settings-plugins-magpie-remaining",
            label("settings.data.plugins.magpie.showRemaining"),
            magpie.show_remaining,
            false,
            |this, on, window, cx| {
                this.request(
                    AppCommand::SetPlugins(PluginsPatch {
                        magpie: Some(MagpiePluginPatch {
                            show_remaining: Some(on),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    Some(Answer::Settings),
                    RequestMeta::default(),
                    window,
                    cx,
                );
            },
            window,
            cx,
        );

        let show_today = self.toggle(
            "settings-plugins-magpie-today",
            label("settings.data.plugins.magpie.showTodayUsage"),
            magpie.show_today_usage,
            false,
            |this, on, window, cx| {
                this.request(
                    AppCommand::SetPlugins(PluginsPatch {
                        magpie: Some(MagpiePluginPatch {
                            show_today_usage: Some(on),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    Some(Answer::Settings),
                    RequestMeta::default(),
                    window,
                    cx,
                );
            },
            window,
            cx,
        );

        let show_cost = self.toggle(
            "settings-plugins-magpie-cost",
            label("settings.data.plugins.magpie.showUsageCost"),
            magpie.show_usage_cost,
            false,
            |this, on, window, cx| {
                this.request(
                    AppCommand::SetPlugins(PluginsPatch {
                        magpie: Some(MagpiePluginPatch {
                            show_usage_cost: Some(on),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    Some(Answer::Settings),
                    RequestMeta::default(),
                    window,
                    cx,
                );
            },
            window,
            cx,
        );

        let show_concurrency = self.toggle(
            "settings-plugins-magpie-concurrency",
            label("settings.data.plugins.magpie.showConcurrency"),
            magpie.show_concurrency,
            false,
            |this, on, window, cx| {
                this.request(
                    AppCommand::SetPlugins(PluginsPatch {
                        magpie: Some(MagpiePluginPatch {
                            show_concurrency: Some(on),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    Some(Answer::Settings),
                    RequestMeta::default(),
                    window,
                    cx,
                );
            },
            window,
            cx,
        );

        let reload_btn = self
            .btn_small(
                "settings-plugins-reload",
                label("settings.data.plugins.reload"),
                Some("RefreshIcon"),
                Tone::Plain,
            )
            .on_click(cx.listener(|this, _, window, cx| {
                this.request(
                    AppCommand::ReloadPlugins,
                    Some(Answer::PluginsStatus),
                    RequestMeta::default(),
                    window,
                    cx,
                );
            }));

        let open_dir_btn = self
            .btn_small(
                "settings-plugins-open-dir",
                label("settings.data.plugins.openFolder"),
                Some("FolderOpenIcon"),
                Tone::Plain,
            )
            .on_click(cx.listener(|this, _, window, cx| {
                this.request(
                    AppCommand::OpenPluginsDir,
                    None,
                    RequestMeta::default(),
                    window,
                    cx,
                );
            }));

        let p = self.nav.palette;
        let row = |name: String, control: AnyElement| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .py(px(4.))
                .child(
                    div()
                        .text_size(theme::font(12.5))
                        .text_color(p.muted)
                        .child(name),
                )
                .child(control)
        };

        let status_rows = self.held.plugins_status.get().map(|status| {
            let lines = status.providers.iter().map(|prov| {
                let state = if let Some(err) = &prov.error {
                    err.clone()
                } else if !prov.enabled {
                    label("settings.data.plugins.disabled")
                } else {
                    tr!("settings.data.plugins.itemsCount", count = prov.item_count)
                };
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .py(px(2.))
                    .text_size(theme::font(12.))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(p.ink)
                            .child(format!("{} ({})", prov.name, prov.id)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(if prov.error.is_some() {
                                p.danger
                            } else {
                                p.muted
                            })
                            .child(state),
                    )
            });
            div()
                .mt(px(6.))
                .pt(px(6.))
                .border_t_1()
                .border_color(p.stroke)
                .flex()
                .flex_col()
                .gap(px(2.))
                .children(lines)
        });

        let body = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(row(
                label("settings.data.plugins.magpie.enabled"),
                magpie_toggle,
            ))
            .child(row(label("settings.data.plugins.magpie.poll"), poll_select))
            .child(row(
                label("settings.data.plugins.magpie.showRoute"),
                show_route,
            ))
            .child(row(
                label("settings.data.plugins.magpie.showRemaining"),
                show_remaining,
            ))
            .child(row(
                label("settings.data.plugins.magpie.showTodayUsage"),
                show_today,
            ))
            .child(row(
                label("settings.data.plugins.magpie.showUsageCost"),
                show_cost,
            ))
            .child(row(
                label("settings.data.plugins.magpie.showConcurrency"),
                show_concurrency,
            ))
            .child(row(
                label("settings.data.plugins.magpie.url"),
                div()
                    .text_size(theme::font(12.))
                    .font_family(theme::mono_font())
                    .text_color(p.faint)
                    .child(magpie.base_url.clone())
                    .into_any_element(),
            ))
            .children(status_rows)
            .child(
                div()
                    .mt(px(6.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(reload_btn)
                    .child(open_dir_btn),
            )
            .into_any_element();

        let title = label("settings.data.plugins.title");
        let desc = label("settings.data.plugins.desc");
        let element = self.setting_card(
            "plugins",
            self.glyph("ServicesIcon"),
            title.clone(),
            Some(desc.clone().into_any_element()),
            None,
            vec![master_toggle],
            Some(body),
        );
        SectionCard::new(element, [title, desc, "Magpie".into()])
    }
}
