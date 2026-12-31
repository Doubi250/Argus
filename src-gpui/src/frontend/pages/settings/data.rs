//! Data and history: the sampling interval and the background intervals
//! (the tray's is on the Components page), freeing memory while the window
//! is hidden, the byte and network units and clearing the history. The
//! history's own cards are in `history::settings`.
use super::super::section_rail::{SectionCard, folding};
use super::*;
use crate::frontend::units::{self, ByteUnit, ByteUnitExt, MEGA};
use crate::settings::Settings;

/// The background interval the settings hold for `away` ("minimized" or
/// "tray"), ms.
fn background_interval(settings: &Settings, away: &str) -> u64 {
    if away == "minimized" {
        settings.minimized_interval
    } else {
        settings.tray_interval
    }
}

impl Desktop {
    // ---- Data -------------------------------------------------------------------

    pub(super) fn data_cards(
        &mut self,
        cards: &mut Vec<SectionCard>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let intervals = [500u64, 1000, 2000, 5000];
        let current = self.interval;
        let interval = self.select(
            "sample-interval",
            label("shell.interval.label"),
            intervals
                .iter()
                .map(|ms| {
                    tr!(
                        "shell.interval.option",
                        seconds = crate::regional::seconds(*ms)
                    )
                })
                .collect(),
            intervals.iter().position(|ms| *ms == current),
            false,
            move |this, index, window, cx| {
                this.act(FrontendAction::Interval(intervals[index]), window, cx)
            },
            cx,
        );
        cards.push(self.setting_text(
            "interval",
            "TimerIcon",
            "shell.interval.label",
            "settings.data.intervalDesc",
            vec![interval],
        ));
        // The tray's interval is on the Components page.
        cards.push(self.background_card(
            "settings",
            "minimizedInterval",
            "MinimizeIcon",
            "minimized",
            window,
            cx,
        ));
        let minutes = self.release_hidden_minutes();
        let release = self.select(
            "settings-release-hidden",
            label("settings.data.releaseHidden.title"),
            RELEASE_HIDDEN_MINUTES
                .iter()
                .map(|m| match m {
                    0 => label("settings.data.releaseHidden.never"),
                    _ => tr!("settings.data.releaseHidden.option", minutes = *m),
                })
                .collect(),
            RELEASE_HIDDEN_MINUTES.iter().position(|m| *m == minutes),
            false,
            move |this, index, window, cx| {
                this.preference(
                    "memory.releaseHidden",
                    json!(RELEASE_HIDDEN_MINUTES[index]),
                    window,
                    cx,
                );
            },
            cx,
        );
        cards.push(self.setting_text(
            "releaseHidden",
            "MemoryIcon",
            "settings.data.releaseHidden.title",
            "settings.data.releaseHidden.desc",
            vec![release],
        ));
        cards.push(self.memory_release_card(window, cx));
        cards.push(self.plugins_card(window, cx));
        let byte_unit = ByteUnit::load(&self.prefs);
        let byte_units = self.select(
            "settings-byte-unit",
            label("settings.data.byteUnit.title"),
            ByteUnit::ALL
                .iter()
                .map(|unit| label(&format!("settings.data.byteUnit.{}", unit.key())))
                .collect(),
            ByteUnit::ALL.iter().position(|unit| *unit == byte_unit),
            false,
            move |this, index, window, cx| {
                this.preference(
                    units::PREFERENCE,
                    json!(ByteUnit::ALL[index].key()),
                    window,
                    cx,
                );
            },
            cx,
        );
        cards.push(self.setting_text(
            "byteUnit",
            "ByteUnitIcon",
            "settings.data.byteUnit.title",
            "settings.data.byteUnit.desc",
            vec![byte_units],
        ));
        let unit = self.prefs.get::<String>("netUnit", "bytes".into());
        let units = self.segments(
            "setting-netUnit",
            vec![
                (
                    byte_unit.rate_symbol(MEGA).into(),
                    None,
                    FrontendAction::Preference("netUnit".into(), json!("bytes")),
                    unit != "bits",
                ),
                (
                    "Mbps".into(),
                    None,
                    FrontendAction::Preference("netUnit".into(), json!("bits")),
                    unit == "bits",
                ),
            ],
            cx,
        );
        cards.push(self.setting_text(
            "netUnit",
            "TransferIcon",
            "settings.data.netUnit.title",
            "settings.data.netUnit.desc",
            vec![units],
        ));
        self.history_cards(cards, window, cx);
    }

    fn memory_release_card(&self, window: &mut Window, cx: &mut Context<Self>) -> SectionCard {
        use crate::app_command::{AppCommand, RequestMeta};
        use crate::settings::{MemoryReleaseMode, MemoryReleasePatch};

        let mr = &self.held.settings.memory_release;
        let auto_toggle = self.toggle(
            "settings-memory-release-auto",
            label("settings.data.memoryRelease.title"),
            mr.automatic,
            false,
            |this, on, window, cx| {
                this.request(
                    AppCommand::SetMemoryRelease(MemoryReleasePatch {
                        automatic: Some(on),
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
        let modes = [MemoryReleaseMode::Standard, MemoryReleaseMode::Deep];
        let mode_select = self.select(
            "settings-memory-release-mode",
            label("settings.data.memoryRelease.mode"),
            vec![
                label("performance.memory.release.standard"),
                label("performance.memory.release.deep"),
            ],
            modes.iter().position(|m| *m == mr.mode),
            false,
            move |this, index, window, cx| {
                this.request(
                    AppCommand::SetMemoryRelease(MemoryReleasePatch {
                        mode: Some(modes[index]),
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
        let thresholds = [70u8, 75, 80, 85, 90];
        let threshold_select = self.select(
            "settings-memory-release-threshold",
            label("settings.data.memoryRelease.threshold"),
            thresholds.iter().map(|v| format!("{v}%")).collect(),
            thresholds.iter().position(|v| *v == mr.threshold_percent),
            false,
            move |this, index, window, cx| {
                this.request(
                    AppCommand::SetMemoryRelease(MemoryReleasePatch {
                        threshold_percent: Some(thresholds[index]),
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
        let intervals = [5u32, 15, 30, 60];
        let interval_select = self.select(
            "settings-memory-release-interval",
            label("settings.data.memoryRelease.interval"),
            intervals
                .iter()
                .map(|m| tr!("settings.data.memoryRelease.everyMinutes", minutes = *m))
                .collect(),
            intervals.iter().position(|v| *v == mr.interval_minutes),
            false,
            move |this, index, window, cx| {
                this.request(
                    AppCommand::SetMemoryRelease(MemoryReleasePatch {
                        interval_minutes: Some(intervals[index]),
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
        let skip_fg = self.toggle(
            "settings-memory-release-skip-fg",
            label("settings.data.memoryRelease.skipForeground"),
            mr.skip_foreground,
            false,
            |this, on, window, cx| {
                this.request(
                    AppCommand::SetMemoryRelease(MemoryReleasePatch {
                        skip_foreground: Some(on),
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
        let body = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(row(label("settings.data.memoryRelease.mode"), mode_select))
            .child(row(
                label("settings.data.memoryRelease.threshold"),
                threshold_select,
            ))
            .child(row(
                label("settings.data.memoryRelease.interval"),
                interval_select,
            ))
            .child(row(
                label("settings.data.memoryRelease.skipForeground"),
                skip_fg,
            ))
            .into_any_element();
        let title = label("settings.data.memoryRelease.title");
        let desc = label("settings.data.memoryRelease.desc");
        let element = self.setting_card(
            "memoryRelease",
            self.glyph("SparkleIcon"),
            title.clone(),
            Some(desc.clone().into_any_element()),
            None,
            vec![auto_toggle],
            Some(body),
        );
        SectionCard::new(element, [title, desc])
    }

    pub(in crate::frontend) fn clear_history(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let size = theme::bytes(
            self.held
                .history_usage
                .get()
                .map_or(0., |usage| usage.usage.bytes as f64),
            false,
        );
        self.ask(
            label("settings.data.history.confirm.title"),
            tr!("settings.data.history.confirm.body", size = size),
            label("settings.data.history.clear"),
            true,
            |this, window, cx| {
                if this.options.fixture.is_some() {
                    return;
                }
                this.overlay.busy.insert("clearHistory".into());
                this.request(
                    crate::app_command::AppCommand::ClearHistory,
                    None,
                    crate::app_command::RequestMeta::default(),
                    window,
                    cx,
                );
            },
            window,
            cx,
        );
    }

    /// How often to sample while minimized or in the tray. `superseded` while
    /// a monitor keeps sampling at the refresh interval (`background_superseded`):
    /// faded, yet it still takes a choice for when the interval applies again.
    pub(in crate::frontend) fn background_select(
        &self,
        place: &str,
        away: &'static str,
        superseded: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let current = background_interval(&self.held.settings, away);
        let choices = crate::settings::BACKGROUND_INTERVALS;
        self.select_superseded(
            format!("{place}-background-{away}"),
            label(&format!("settings.data.{away}.title")),
            choices
                .iter()
                .map(|ms| {
                    tr!(
                        "shell.interval.option",
                        seconds = crate::regional::seconds(*ms)
                    )
                })
                .collect(),
            choices.iter().position(|ms| *ms == current),
            superseded,
            move |this, index, window, cx| {
                let ms = choices[index];
                this.edit_settings(
                    crate::frontend::backend::settings_edit::background_intervals(away, ms),
                    window,
                    cx,
                );
            },
            cx,
        )
    }

    /// A background interval's card, its description saying when it applies
    /// (`sampler::WindowState`): minimized to the taskbar, or closed to the
    /// background or hidden in the tray, so the two are not taken for each
    /// other. While the interval does not apply (the desktop or taskbar
    /// monitor keeps sampling at the refresh interval,
    /// `shell::sampling_state`), its drop-down is faded and a note under the
    /// description says which monitor and how often it samples instead. The
    /// note unfolds and folds away as a monitor turns on and off, saying
    /// what it said last while it goes.
    pub(in crate::frontend) fn background_card(
        &self,
        place: &str,
        id: &str,
        glyph: &str,
        away: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SectionCard {
        let superseded = self.background_superseded(away);
        let select = self.background_select(place, away, superseded.is_some(), cx);
        let title = label(&format!("settings.data.{away}.title"));
        let desc_text = label(&format!("settings.data.{away}.desc"));
        let note = SharedString::from(format!("{place}-{id}-pace"));
        let last = window
            .use_keyed_state(SharedString::from(format!("{note}-last")), cx, |_, _| {
                Cell::new((false, true))
            })
            .read(cx);
        let monitors = superseded
            .inspect(|&now| last.set(now))
            .unwrap_or(last.get());
        let note = folding(
            note,
            superseded.is_some(),
            0,
            0.,
            self.background_pace_note(monitors),
            window,
            cx,
        );
        let fast = superseded.is_none() && background_interval(&self.held.settings, away) < 5000;
        let fast_note = folding(
            SharedString::from(format!("{place}-{id}-fast")),
            fast,
            0,
            0.,
            self.background_fast_note(),
            window,
            cx,
        );
        let desc = div()
            .child(desc_text.clone())
            .children(note)
            .children(fast_note);
        SectionCard::new(
            self.setting(
                id,
                self.glyph(glyph),
                title.clone(),
                Some(desc.into_any_element()),
                None,
                vec![select],
            ),
            [title, desc_text],
        )
    }

    /// Whether the desktop and the taskbar monitor are on, when either is
    /// and so keeps sampling at the refresh interval instead of `away`'s;
    /// none while that is the refresh interval anyway.
    fn background_superseded(&self, away: &str) -> Option<(bool, bool)> {
        let settings = &self.held.settings;
        if background_interval(settings, away) == self.interval {
            return None;
        }
        // As `sync_monitors` and `shell::apply_taskbar_monitor` decide.
        let desktop =
            settings.desktop_monitor.enabled && !settings.desktop_monitor.metrics.is_empty();
        let taskbar = settings.taskbar_monitor.enabled;
        (desktop || taskbar).then_some((desktop, taskbar))
    }

    /// Which monitors keep the refresh interval, and how often that samples.
    fn background_pace_note(&self, (desktop, taskbar): (bool, bool)) -> AnyElement {
        let seconds = crate::regional::seconds(self.interval);
        let text = match (desktop, taskbar) {
            (true, true) => tr!("settings.data.monitorPace.both", seconds = seconds),
            (true, false) => tr!("settings.data.monitorPace.desktop", seconds = seconds),
            _ => tr!("settings.data.monitorPace.taskbar", seconds = seconds),
        };
        let p = self.nav.palette;
        div()
            .pt(px(6.))
            .flex()
            .gap(px(6.))
            .text_color(p.ink)
            .child(
                div()
                    .flex_shrink_0()
                    .mt(px(1.))
                    .child(icon("InfoIcon", p.accent)),
            )
            .child(div().flex_1().min_w_0().child(text))
            .into_any_element()
    }

    /// Soft inline note when a background interval under 5 s is selected.
    fn background_fast_note(&self) -> AnyElement {
        let p = self.nav.palette;
        div()
            .pt(px(6.))
            .flex()
            .gap(px(6.))
            .text_color(p.ink)
            .child(
                div()
                    .flex_shrink_0()
                    .mt(px(1.))
                    .child(icon("InfoIcon", p.heat)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(label("settings.data.background.fastHint")),
            )
            .into_any_element()
    }
}
