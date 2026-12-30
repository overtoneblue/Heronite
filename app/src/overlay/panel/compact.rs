use gpui_kit::prelude::*;
use gpui_kit::*;
use heronite_data::console_theme::Clock;

use super::OverlayPanel;
use crate::console::kit::{self, u};
use crate::console::list::Row;
use crate::console::pointer::{self, Clickable};
use crate::console::{look, Btn, Pad};
use crate::icons::Icon;
use crate::theme;
use crate::ui::icon;

impl OverlayPanel {
    pub(super) fn compact_header(&self, title: String, session: String, battery: Option<String>) -> Div {
        let prefs = look::theme();
        let clock = prefs.interface.clock == Clock::On;
        let battery = battery.filter(|_| prefs.interface.status_icons);
        let info = div().flex().items_center().gap(u(12.)).text_size(u(15.)).text_color(theme::text_muted());
        div()
            .flex()
            .flex_none()
            .flex_col()
            .gap(u(5.))
            .px(u(26.))
            .pt(u(21.))
            .pb(u(10.))
            .child(div().flex().items_center().gap(u(14.)).child(kit::title(title, 25.).flex_1().min_w_0().truncate()).when(clock, |d| {
                let time = chrono::Local::now().format(heronite_i18n::time_pattern()).to_string();
                d.child(div().flex_none().text_size(u(16.)).child(time))
            }))
            .child(info.child(div().flex_1().min_w_0().truncate().child(session)).when_some(battery, |d, level| {
                d.child(div().flex().items_center().gap(u(6.)).child(icon(Icon::SportsEsports, u(16.), theme::text_muted())).child(level))
            }))
    }

    pub(super) fn compact_tabs(&self) -> Div {
        let tabs = self.tabs();
        if tabs.len() == 1 {
            return div();
        }
        div()
            .flex()
            .flex_none()
            .items_center()
            .px(u(20.))
            .gap(u(4.))
            .border_b_1()
            .border_color(theme::white_a(0.09))
            .child(self.glyph(Btn::LB).on_pads([Pad::LB]))
            .children(tabs.iter().enumerate().map(|(i, tab)| {
                let active = i == self.tab;
                let ink = if active { theme::text_primary() } else { theme::text_muted() };
                let item = div()
                    .relative()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(u(8.))
                    .h(u(50.))
                    .min_w_0()
                    .on_pads(pointer::along(self.tab, i, Pad::LB, Pad::RB))
                    .child(div().flex_none().child(icon(tab.icon(), u(21.), ink)));
                if !active {
                    return item.flex_1();
                }
                item.flex_none()
                    .px(u(12.))
                    .max_w(u(146.))
                    .child(div().min_w_0().truncate().text_size(u(16.)).font_weight(theme::W_BOLD).child(tab.label()))
                    .child(div().absolute().bottom_0().left(u(10.)).right(u(10.)).h(u(3.)).rounded_full().bg(theme::console_focus()))
            }))
            .child(self.glyph(Btn::RB).on_pads([Pad::RB]))
    }
}

/// Only the folding row has a chevron: the others act immediately or ask for confirmation.
pub(super) fn action(r: &Row, focused: bool, group: Option<bool>) -> Div {
    let ink = if focused { theme::console_on_focus() } else { theme::text_primary() };
    let mark = if r.danger && !focused { theme::danger_text() } else { ink };
    kit::row_base(focused)
        .children(r.icon.map(|ic| icon(ic, u(22.), mark)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(u(18.))
                .text_color(ink)
                .child(div().truncate().child(r.label.clone()))
                .when_some(r.desc.clone().filter(|_| focused), |d, text| d.child(div().truncate().text_size(u(13.)).child(text))),
        )
        .when_some(group, |d, open| d.child(icon(if open { Icon::ExpandLess } else { Icon::ExpandMore }, u(20.), ink)))
}
