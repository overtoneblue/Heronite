use gpui_kit::prelude::*;
use gpui_kit::*;
use heronite_i18n::tr;
use heronite_images::Variant;

use super::{Cursor, OverlayPanel, Rows, Tab, Target};
use crate::console::kit::{self, u};
use crate::console::motion;
use crate::theme;

struct Card {
    title: String,
    caption: String,
    picture: Option<ImageSource>,
    progress: Option<f32>,
}

impl OverlayPanel {
    fn game_image(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<ImageSource> {
        if self.data.artwork.is_empty() {
            return None;
        }
        let chain = self.data.artwork.clone();
        let w = (408. * kit::scale() * window.scale_factor()).round() as u32;
        let id = format!("dashboard:{w}").into();
        self.icons(cx).get_or_request(&id, || chain, w, w * 3 / 4, Variant::Cover, 100).map(ImageSource::Render)
    }

    fn summary(&mut self, target: Target, window: &Window, cx: &mut Context<Self>) -> Card {
        let mut c = Card { title: self.target_label(target), caption: String::new(), picture: None, progress: None };
        match target {
            Target::Launcher => {
                c.title = "Heronite".to_string();
                c.caption = tr!("No game running").to_string();
            }
            Target::Page(Tab::Controller) => {
                c.caption =
                    self.data.controllers.first().map(|(c, _)| c.name.clone()).unwrap_or_else(|| tr!("No controller found").to_string());
            }
            Target::Game => {
                if let Some(game) = &self.game {
                    c.title = game.title();
                    let session = super::super::duration_label(game.game.started.elapsed().as_secs() / 60);
                    c.caption = tr!("Session {session}", session);
                    c.picture = self.game_image(window, cx);
                }
            }
            Target::Page(Tab::Shots) => {
                c.picture = self.data.shots.first().and_then(|s| self.thumb(&s.path)).map(ImageSource::from);
                c.caption = self
                    .data
                    .shots
                    .first()
                    .and_then(|s| s.taken_at)
                    .and_then(super::super::shots::taken_label)
                    .unwrap_or_else(|| tr!("Nothing yet").to_string());
            }
            Target::Page(Tab::Audio) => {
                let output = self.data.audio.as_ref().and_then(|a| a.as_ref()).and_then(|a| a.outputs.get(a.default_output?));
                if let Some(level) = output.and_then(|o| o.level) {
                    c.progress = Some(if level.muted { 0. } else { (f32::from(level.volume) / 100.).min(1.) });
                    c.caption = if level.muted { tr!("Muted").to_string() } else { format!("{}%", level.volume) };
                } else {
                    c.caption = tr!("Audio mixer").to_string();
                }
            }
            Target::Page(Tab::Achievements) => {
                if let Some(set) = self.achievements.as_ref().and_then(|a| a.set()) {
                    c.caption = format!("{} / {}", set.unlocked(), set.total());
                    c.progress = Some(set.unlocked() as f32 / set.total().max(1) as f32);
                }
            }
            Target::Page(Tab::Home) => {
                c.caption = self
                    .game
                    .as_ref()
                    .and_then(|g| g.fps.as_ref())
                    .filter(|fps| fps.limit > 0)
                    .map(|fps| format!("{} · {}", tr!("FPS limit"), fps.limit))
                    .unwrap_or_else(|| tr!("More options").to_string());
            }
            _ => {}
        }
        c
    }

    pub(super) fn card_row(&mut self, rows: &Rows, focus: Cursor, window: &Window, cx: &mut Context<Self>) -> Div {
        let targets = &rows.cards;
        let units = targets.len() as f32 + 0.58;
        let slot = ((kit::vw() * 0.86 - 18. * (targets.len() - 1) as f32) / units).clamp(1., 249.);
        let wide = slot * 1.58;
        let items = targets.iter().copied().enumerate().map(|(index, t)| {
            let active = focus.dock.is_none() && focus.card == t;
            let game = index == 0;
            let width = if game { wide } else { slot };
            let height = if game { 310. } else { 251. };
            let card = self.summary(t, window, cx);
            let mut surface = div()
                .relative()
                .flex()
                .flex_col()
                .justify_between()
                .w_full()
                .h_full()
                .rounded(u(18.))
                .overflow_hidden()
                .bg(Rgba { a: 0.74, ..theme::overlay_fill() })
                .child(div().absolute().inset_0().rounded(u(18.)).bg(linear_gradient(
                    145.,
                    linear_color_stop(theme::white_a(0.105), 0.),
                    linear_color_stop(theme::white_a(0.006), 0.84),
                )));
            if let Some(pic) = card.picture {
                surface = surface
                    .child(div().absolute().inset_0().child(img(pic).size_full().rounded(u(18.)).object_fit(ObjectFit::Cover)))
                    .child(div().absolute().inset_0().rounded(u(18.)).bg(linear_gradient(
                        0.,
                        linear_color_stop(theme::black_a(0.97), 0.),
                        linear_color_stop(theme::black_a(0.), 0.8),
                    )));
            }
            let head = div().relative().flex().items_center().child(if game {
                div()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .h(u(39.))
                    .gap(u(8.))
                    .pl(u(11.))
                    .pr(u(17.))
                    .rounded_full()
                    .bg(theme::white_a(0.95))
                    .child(t.glyph(21., theme::overlay_fill()))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(theme::overlay_fill())
                            .text_size(u(16.))
                            .font_weight(theme::W_BOLD)
                            .child(self.target_label(t)),
                    )
            } else {
                div()
                    .flex()
                    .justify_center()
                    .items_center()
                    .size(u(43.))
                    .rounded(u(13.))
                    .bg(theme::white_a(0.95))
                    .child(t.glyph(26., theme::overlay_fill()))
            });
            let text = div()
                .relative()
                .flex()
                .flex_col()
                .min_w_0()
                .gap(u(5.))
                .child(div().text_size(u(18.)).text_color(theme::white_a(0.84)).truncate().child(card.caption))
                .child(kit::title(card.title, if game { 31. } else { 24. }).truncate())
                .when_some(card.progress, |d, level| {
                    d.child(
                        div()
                            .mt(u(7.))
                            .h(u(4.))
                            .w_full()
                            .rounded_full()
                            .bg(theme::white_a(0.21))
                            .child(div().h_full().w(relative(level)).rounded_full().bg(theme::white_a(0.94))),
                    )
                });
            let pad = (width * 0.105).min(23.);
            let inner = surface
                .p(u(pad))
                .child(head)
                .child(text)
                .child(div().absolute().inset_0().rounded(u(18.)).border_1().border_color(theme::white_a(0.14)));
            let frame = div().absolute().left_0().w(u(width)).h(u(height)).rounded(u(18.)).shadow(kit::shadow(0.4, 10., 26.)).child(inner);
            let lift = if motion::reduced() { 0. } else { 11. };
            let frame = motion::spring(("center-card", index), frame, motion::LIFT, active, move |d, k| {
                let k = k.clamp(0., 1.);
                let color = Rgba { a: k, ..theme::console_focus() };
                d.bottom(u(lift * k))
                    .when(k > 0.01, |d| d.child(div().absolute().inset(-u(6.)).border(u(3.)).border_color(color).rounded(u(24.))))
            });
            let item = div().relative().w(u(width)).h(u(height + 12.)).child(frame);
            self.target(item, focus, t, false, rows)
        });
        div().flex().gap(u(18.)).items_end().children(items)
    }
}
