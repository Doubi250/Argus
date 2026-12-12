//! Additional rows in the same scrollable Magpie hover card. Each account
//! has a separate weekly reset and may have a different sampling history.

use super::*;
use argus_view_logic::monitor_projection::magpie_quota::{Account, Card};

pub(super) fn totals(card: &Card, p: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .mt(px(8.))
        .gap(px(5.))
        .children(card.totals.iter().map(|(value, basis)| {
            div()
                .flex()
                .flex_col()
                .child(
                    div()
                        .font_features(theme::tabular())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(theme::font(15.))
                        .text_color(p.ink)
                        .child(value.clone()),
                )
                .child(
                    div()
                        .text_color(p.muted)
                        .text_size(theme::font(11.))
                        .child(basis.clone()),
                )
        }))
}

pub(super) fn account(account: &Account, p: Palette) -> Div {
    let mut row = div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .py(px(7.))
        .gap(px(3.))
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.ink)
                .text_size(theme::font(13.))
                .truncate()
                .child(account.name.clone()),
        );
    for (label, period) in ["5h", "7d"].into_iter().zip(&account.periods) {
        row = row.child(
            div()
                .flex()
                .gap(px(8.))
                .text_size(theme::font(12.))
                .font_features(theme::tabular())
                .child(
                    div()
                        .w(px(24.))
                        .flex_shrink_0()
                        .text_color(p.accent)
                        .child(label),
                )
                .child(div().min_w_0().text_color(p.ink).child(period.clone())),
        );
    }
    if account.weekly.is_empty() {
        return row;
    }
    // The strip represents 168 consecutive hours, not 168 polls. One
    // observed zero gets a baseline pixel; missing hours stay unpainted.
    let points = account.weekly.clone();
    let chart = canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let width = f32::from(bounds.size.width);
            let height = f32::from(bounds.size.height);
            let column = width / 168.;
            for day in 1..7 {
                let x = bounds.left() + px(width * day as f32 / 7.);
                window.paint_quad(fill(
                    Bounds::new(point(x, bounds.top()), size(px(1.), bounds.size.height)),
                    p.stroke,
                ));
            }
            for &(hour, value) in points.iter() {
                let x = bounds.left() + px(column * f32::from(hour));
                let h = px((height * value.clamp(0., 1.)).max(1.));
                window.paint_quad(fill(
                    Bounds::new(point(x, bounds.bottom() - h), size(px(column), h)),
                    p.accent,
                ));
            }
        },
    );
    row.child(
        div()
            .mt(px(2.))
            .h(px(30.))
            .bg(p.accent.opacity(0.06))
            .child(chart.size_full()),
    )
}
