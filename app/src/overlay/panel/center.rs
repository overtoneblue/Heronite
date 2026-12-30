mod cards;

use gpui_kit::prelude::*;
use gpui_kit::*;
use heronite_data::console_theme::Clock;
use heronite_i18n::tr;

use super::{OverlayPanel, Tab};
use crate::console::kit::{self, u};
use crate::console::pointer::{self, Clickable};
use crate::console::{look, motion, Btn, Pad};
use crate::icons::Icon;
use crate::theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Game,
    Page(Tab),
    Launcher,
    Capture,
    Quit,
}

impl Target {
    fn icon(self) -> Icon {
        match self {
            Self::Game => Icon::PlayArrow,
            Self::Page(Tab::Home) => Icon::Tune,
            Self::Page(tab) => tab.icon(),
            Self::Launcher => Icon::Home,
            Self::Capture => Icon::PhotoCamera,
            Self::Quit => Icon::PowerSettingsNew,
        }
    }

    fn label(self) -> String {
        match self {
            Self::Game => tr!("Back to game").into(),
            Self::Page(Tab::Home) => tr!("Game menu").into(),
            Self::Page(tab) => tab.label(),
            Self::Launcher => tr!("Back to Heronite").into(),
            Self::Capture => tr!("Take screenshot").into(),
            Self::Quit => tr!("Quit game").into(),
        }
    }

    fn path(self) -> String {
        format!("icons/pulse-{}.svg", self.icon().theme_key())
    }

    fn glyph(self, size: f32, ink: impl Into<Hsla>) -> Svg {
        svg().path(self.path()).size(u(size)).flex_none().text_color(ink.into())
    }
}

struct Rows {
    cards: Vec<Target>,
    dock: Vec<Target>,
}

impl Rows {
    fn new(tabs: &[Tab], playing: bool) -> Self {
        if !playing {
            let pages = tabs.iter().copied().filter(|t| *t != Tab::Home || !tabs.contains(&Tab::Audio));
            let cards: Vec<_> = std::iter::once(Target::Launcher).chain(pages.map(Target::Page)).collect();
            return Self { dock: cards.clone(), cards };
        }
        let feature = if tabs.contains(&Tab::Achievements) { Tab::Achievements } else { Tab::Home };
        let pages = [feature, Tab::Shots, Tab::Audio];
        let cards = std::iter::once(Target::Game).chain(pages.into_iter().filter(|t| tabs.contains(t)).map(Target::Page)).collect();
        let dock =
            [Target::Launcher, Target::Capture].into_iter().chain(tabs.iter().copied().map(Target::Page)).chain([Target::Quit]).collect();
        Self { cards, dock }
    }

    fn row(&self, lower: bool) -> &[Target] {
        if lower {
            &self.dock
        } else {
            &self.cards
        }
    }
}

#[derive(Default)]
pub(super) struct Center {
    focus: Cursor,
    pub(super) detail: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cursor {
    card: Target,
    dock: Option<Target>,
}

impl Default for Cursor {
    fn default() -> Self {
        Self { card: Target::Game, dock: None }
    }
}

impl Cursor {
    fn current(self) -> Target {
        self.dock.unwrap_or(self.card)
    }

    // Services may add tabs after opening. Never transfer focus to a neighbour (especially Quit).
    fn reconcile(&mut self, rows: &Rows) {
        if !rows.cards.contains(&self.card) {
            self.card = rows.cards[0];
        }
        if self.dock.is_some_and(|t| !rows.dock.contains(&t)) {
            self.dock = Some(if rows.dock.contains(&Target::Page(Tab::Home)) { Target::Page(Tab::Home) } else { Target::Launcher });
        }
    }

    fn step(&mut self, pad: Pad, rows: &Rows) {
        self.reconcile(rows);
        match pad {
            Pad::Up => self.dock = None,
            Pad::Down if self.dock.is_none() => {
                self.dock = Some(if self.card == Target::Game { Target::Page(Tab::Home) } else { self.card });
            }
            Pad::Left | Pad::Right | Pad::LB | Pad::RB => {
                let row = rows.row(self.dock.is_some());
                let index = row.iter().position(|t| *t == self.current()).unwrap_or(0);
                let next = index.saturating_add_signed(pad.dir()).min(row.len() - 1);
                *self.dock.as_mut().unwrap_or(&mut self.card) = row[next];
            }
            _ => {}
        }
    }

    fn route(mut self, to: Target, lower: bool, rows: &Rows) -> Vec<Pad> {
        let mut route = Vec::new();
        if lower != self.dock.is_some() {
            let pad = if lower { Pad::Down } else { Pad::Up };
            self.step(pad, rows);
            route.push(pad);
        }
        let row = rows.row(lower);
        let pos = |t| row.iter().position(|v| *v == t).unwrap_or(0);
        route.extend(pointer::along(pos(self.current()), pos(to), Pad::Left, Pad::Right));
        route
    }
}

impl OverlayPanel {
    pub(super) fn dashboard(&self) -> bool {
        self.center.as_ref().is_some_and(|c| !c.detail)
    }

    pub(super) fn dashboard_pad(&mut self, pad: Pad, cx: &mut Context<Self>) {
        let rows = Rows::new(&self.tabs(), self.game.is_some());
        let Some(center) = &mut self.center else { return };
        center.focus.step(pad, &rows);
        let target = center.focus.current();
        match pad {
            Pad::B => self.close(cx),
            Pad::A => self.center_select(target, cx),
            _ => {}
        }
    }

    fn center_select(&mut self, target: Target, cx: &mut Context<Self>) {
        if !self.dashboard() || self.confirm.is_some() {
            return;
        }
        match target {
            Target::Game => self.activate("game", cx),
            Target::Launcher => self.activate("launcher", cx),
            Target::Capture => self.activate("capture", cx),
            Target::Quit => self.activate("quit", cx),
            Target::Page(tab) => {
                let Some(index) = self.tabs().iter().position(|t| *t == tab) else { return };
                if let Some(center) = &mut self.center {
                    center.detail = true;
                }
                self.switch_tab(index, cx);
            }
        }
    }

    fn target_label(&self, target: Target) -> String {
        match target {
            Target::Launcher if self.game.is_none() => tr!("Open Heronite").into(),
            Target::Page(Tab::Home) if self.game.is_none() => Tab::Home.label(),
            _ => target.label(),
        }
    }

    fn target(&self, item: Div, focus: Cursor, target: Target, lower: bool, rows: &Rows) -> Stateful<Div> {
        item.id(SharedString::from(format!("dashboard-{lower}-{target:?}")))
            .role(Role::Button)
            .aria_label(self.target_label(target))
            .on_hover_pads(focus.route(target, lower, rows))
            .on_mouse_down(
                MouseButton::Left,
                self.click(move |p, _, cx| {
                    if let Some(center) = &mut p.center {
                        if lower {
                            center.focus.dock = Some(target);
                        } else {
                            center.focus = Cursor { card: target, dock: None };
                        }
                    }
                    p.center_select(target, cx);
                }),
            )
    }

    fn center_status(&self) -> Div {
        let prefs = look::theme();
        let battery = self.data.controllers.iter().find_map(|(_, b)| *b).filter(|_| prefs.interface.status_icons);
        div()
            .absolute()
            .right(relative(0.05))
            .top(relative(0.04))
            .flex()
            .items_center()
            .gap(u(23.))
            .text_color(theme::white_a(0.97))
            .when_some(battery, |d, b| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(u(8.))
                        .text_size(u(19.))
                        .child(Target::Page(Tab::Controller).glyph(25., theme::white_a(0.9)))
                        .child(format!("{}%", b.percent)),
                )
            })
            .when(prefs.interface.clock == Clock::On, |d| {
                d.child(div().text_size(u(26.)).child(chrono::Local::now().format(heronite_i18n::time_pattern()).to_string()))
            })
    }

    fn dock_row(&self, rows: &Rows, focus: Cursor) -> Div {
        let targets = &rows.dock;
        let pitch = (kit::vw() * 0.84 / targets.len() as f32).min(91.);
        let count = targets.len();
        let side = pitch.min(55.);
        let items = targets.iter().copied().enumerate().map(|(i, t)| {
            let active = focus.dock == Some(t);
            let ink = if active { theme::console_on_focus().into() } else { theme::white_a(0.94) };
            let shape = div()
                .flex()
                .items_center()
                .justify_center()
                .size(u(side))
                .rounded_full()
                .when(active, |d| d.bg(theme::console_focus()).shadow(kit::shadow(0.36, 6., 20.)))
                .child(t.glyph(side.min(27.), ink));
            let slot = div().relative().flex().justify_center().items_center().w(u(pitch)).h(u(60.)).child(shape).when(active, |d| {
                let x = (i as f32 + 0.5 - count as f32 / 2.) * pitch;
                let safe = (kit::vw() * 0.48 - 120.).max(0.);
                let left = pitch / 2. - 120. + x.clamp(-safe, safe) - x;
                let label = div().relative().text_size(u(17.)).truncate().child(self.target_label(t));
                d.child(div().absolute().w(u(240.)).left(u(left)).bottom(u(72.)).flex().justify_center().child(motion::enter(
                    "dock-label",
                    label,
                    130,
                    0.,
                    4.,
                )))
            });
            self.target(slot, focus, t, true, rows)
        });
        div().flex().items_center().children(items)
    }

    fn center_detail(&mut self, tabs: &[Tab], window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let target = Target::Page(self.tab());
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .px(u(26.))
            .py(u(19.))
            .border_b_1()
            .border_color(theme::white_a(0.1))
            .when(tabs.len() > 1, |d| d.child(self.glyph(Btn::LB).on_pads([Pad::LB])))
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(u(12.))
                    .child(target.glyph(25., theme::text_primary()))
                    .child(kit::title(self.target_label(target), 25.).truncate()),
            )
            .when(tabs.len() > 1, |d| d.child(self.glyph(Btn::RB).on_pads([Pad::RB])));
        let detail = div()
            .relative()
            .flex()
            .flex_col()
            .w(u(640.))
            .max_w(relative(0.94))
            .h(u(594.))
            .max_h(relative(0.9))
            .rounded(u(24.))
            .border_1()
            .border_color(theme::white_a(0.14))
            .bg(theme::overlay_fill())
            .shadow(kit::shadow(0.48, 18., 55.))
            .overflow_hidden()
            .eats_clicks()
            .child(header)
            .child(self.render_body(window, cx))
            .when(self.osk.is_none(), |d| d.child(self.render_hints()));
        motion::enter("center-detail", detail, 170, 0., 12.)
    }

    pub(super) fn render_center(&mut self, window: &Window, cx: &mut Context<Self>) -> Div {
        let tabs = self.tabs();
        let rows = Rows::new(&tabs, self.game.is_some());
        let Some(center) = &mut self.center else { return div() };
        center.focus.reconcile(&rows);
        let focus = center.focus;
        let detail = center.detail;
        let shade = |angle, strength, span| {
            div().absolute().inset_0().bg(linear_gradient(
                angle,
                linear_color_stop(theme::black_a(strength), 0.),
                linear_color_stop(theme::black_a(0.), span),
            ))
        };
        let base = div()
            .absolute()
            .inset_0()
            .bg(theme::black_a(0.09))
            .on_pads([Pad::B])
            .child(shade(180., 0.55, 0.24))
            .child(shade(0., 0.93, 0.78))
            .child(self.center_status());
        if detail {
            return base.flex().items_center().justify_center().child(self.center_detail(&tabs, window, cx));
        }
        let content = div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_end()
            .pb(u(27.))
            .when_some(self.error.clone(), |d, e| {
                d.child(div().mb(u(18.)).max_w(relative(0.8)).bg(theme::overlay_fill()).rounded(u(12.)).px(u(18.)).py(u(10.)).child(e))
            })
            .child(self.card_row(&rows, focus, window, cx))
            .child(div().h(u(73.)))
            .child(self.dock_row(&rows, focus));
        base.child(motion::enter("center-home", content, 220, 0., 22.))
    }
}

#[cfg(test)]
mod tests {
    use super::{Cursor, Pad, Rows, Tab, Target::*};

    #[test]
    fn an_idle_console_never_offers_game_actions() {
        let tabs = [Tab::Home, Tab::Audio, Tab::Controller];
        let rows = Rows::new(&tabs, false);
        assert_eq!(rows.cards, [Launcher, Page(Tab::Audio), Page(Tab::Controller)]);
        assert_eq!(rows.dock, [Launcher, Page(Tab::Audio), Page(Tab::Controller)]);
        let mut focus = Cursor::default();
        focus.step(Pad::A, &rows);
        assert_eq!(focus.current(), Launcher);
    }

    #[test]
    fn every_dashboard_action_has_an_embedded_glyph() {
        let tabs = [Tab::Home, Tab::Controller, Tab::Achievements, Tab::FrameGen, Tab::Audio, Tab::Notes, Tab::Shots];
        let rows = Rows::new(&tabs, true);
        for item in rows.cards.into_iter().chain(rows.dock) {
            let name = item.path();
            assert!(crate::assets::Assets::get(&name).is_some(), "{name}");
        }
    }

    #[test]
    fn hiding_tabs_removes_shortcuts_and_async_changes_cannot_focus_quit() {
        let tabs = Rows::new(&[Tab::Home, Tab::Notes], true);
        assert_eq!(tabs.cards, [Game, Page(Tab::Home)]);
        assert_eq!(tabs.dock, [Launcher, Capture, Page(Tab::Home), Page(Tab::Notes), Quit]);
        let mut focus = Cursor { card: Page(Tab::Achievements), dock: Some(Page(Tab::FrameGen)) };
        focus.reconcile(&tabs);
        assert_eq!(focus, Cursor { card: Game, dock: Some(Page(Tab::Home)) });
    }

    #[test]
    fn pointer_routes_match_the_pad_from_both_rows() {
        let tabs = [Tab::Home, Tab::Controller, Tab::Achievements, Tab::FrameGen, Tab::Audio, Tab::Notes, Tab::Shots];
        let tabs = Rows::new(&tabs, true);
        for start in [Cursor::default(), Cursor { card: Page(Tab::Audio), dock: Some(Page(Tab::Controller)) }] {
            for lower in [false, true] {
                for &target in tabs.row(lower) {
                    let mut current = start;
                    for step in start.route(target, lower, &tabs) {
                        assert_ne!(step, Pad::A);
                        current.step(step, &tabs);
                    }
                    assert_eq!(current.current(), target);
                    assert_eq!(current.dock.is_some(), lower);
                }
            }
        }
    }

    #[test]
    fn the_dock_returns_to_the_card_and_never_wraps_onto_quit() {
        let tabs = Rows::new(&[Tab::Home, Tab::Shots, Tab::Audio], true);
        let mut focus = Cursor::default();
        assert_eq!(focus.card, Game);
        focus.step(Pad::Right, &tabs);
        assert_eq!(focus.card, Page(Tab::Home));
        focus.step(Pad::Down, &tabs);
        assert_eq!(focus.dock, Some(Page(Tab::Home)));
        for _ in 0..12 {
            focus.step(Pad::Left, &tabs);
        }
        assert_eq!(focus.dock, Some(Launcher));
        focus.step(Pad::Right, &tabs);
        assert_eq!(focus.dock, Some(Capture));
        for _ in 0..12 {
            focus.step(Pad::Right, &tabs);
        }
        assert_eq!(focus.dock, Some(Quit));
        focus.step(Pad::Up, &tabs);
        assert_eq!(focus, Cursor { card: Page(Tab::Home), dock: None });
    }
}
