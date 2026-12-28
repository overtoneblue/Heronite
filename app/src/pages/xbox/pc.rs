//! Xbox on Linux. The account and the public Game Pass catalogue are
//! independent. Only the titles the user picks from Game Pass are added.

use gpui_kit::base::input::{InputEvent, InputState};
use heronite_data::fuzzy::fold;
use heronite_epic::util::file_size_local;
use heronite_images::ImageRef;
use heronite_xbox::pc::{game_pass, Product};

use super::*;
use crate::pages::shelf::{cover_tile, GameArt};
use crate::pages::store_folder::{Owner, StoreFolder};
use crate::ui::controls::row;
use crate::ui::fields::{meta_text, new_input, search_box};

const PER_PAGE: usize = 10;

pub(super) struct Store {
    pub folder: Entity<StoreFolder>,
    art: Entity<GameArt>,
    search: Entity<InputState>,
    games: Vec<Product>,
    matches: Vec<usize>,
    start: usize,
    loading: bool,
    error: Option<String>,
}

impl Store {
    pub fn new(ctx: &PageCtx, window: &mut Window, cx: &mut Context<XboxPage>) -> Self {
        let folder = cx.new(|cx| StoreFolder::new(ctx.data_paths.clone(), Owner::Store("xbox", "Xbox"), cx));
        cx.observe(&folder, |_, _, cx| cx.notify()).detach();
        let search = new_input(window, cx, "", tr!("Search games"));
        cx.subscribe(&search, |this, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.pc.filter(cx);
                cx.notify();
            }
        })
        .detach();
        Self {
            folder,
            art: GameArt::get(&ctx.data_paths, &ctx.app, cx),
            search,
            games: Vec::new(),
            matches: Vec::new(),
            start: 0,
            loading: false,
            error: None,
        }
    }

    fn filter(&mut self, cx: &App) {
        let query = fold(self.search.read(cx).value().trim());
        self.start = 0;
        self.matches = self
            .games
            .iter()
            .enumerate()
            .filter_map(|(i, g)| {
                let title = fold(&g.name);
                query.split_whitespace().all(|word| title.contains(word)).then_some(i)
            })
            .collect();
    }

    fn page(&self) -> impl Iterator<Item = &Product> {
        self.matches.iter().skip(self.start).take(PER_PAGE).map(|&i| &self.games[i])
    }

    fn browse_label(&self) -> &'static str {
        if self.loading {
            tr!("Loading…")
        } else if self.games.is_empty() {
            tr!("Browse PC Game Pass")
        } else {
            tr!("Refresh")
        }
    }
}

fn key(game: &Product) -> String {
    format!("sideload_xbox_pc_{}", game.id.to_ascii_lowercase())
}

impl XboxPage {
    fn browse(&mut self, cx: &mut Context<Self>) {
        if self.pc.loading || !self.reading.enabled(cx) {
            return;
        }
        self.pc.loading = true;
        self.pc.error = None;
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async { game_pass() }).await;
            this.update(cx, |this, cx| {
                this.pc.loading = false;
                match result {
                    Ok(games) if !games.is_empty() => {
                        this.pc.games = games;
                        this.pc.filter(cx);
                    }
                    _ => this.pc.error = Some(tr!("Could not load PC Game Pass. Try again later.").into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn run_action(&mut self, id: &str, cx: &mut Context<Self>) {
        match id {
            "read" => self.svc.update(cx, |s, cx| s.sync(cx)),
            "account" => self.svc.update(cx, |s, cx| s.change_account(cx)),
            "browse" => self.browse(cx),
            "prev" => self.pc.start = self.pc.start.saturating_sub(PER_PAGE),
            "next" if self.pc.start + PER_PAGE < self.pc.matches.len() => self.pc.start += PER_PAGE,
            _ => {
                if let Some(game) = self.pc.page().find(|game| game.id == id) {
                    let key = key(game);
                    if self.shelf.in_sight(&key, cx) {
                        cx.emit(PageEvent::ShowGame(key));
                    } else {
                        self.svc.update(cx, |s, cx| s.add(game.clone(), cx));
                    }
                }
            }
        }
        cx.notify();
    }

    pub(super) fn result_line(&self, cx: &App) -> Option<(String, bool)> {
        let s = self.svc.read(cx);
        if let Some(Err(error)) = &s.account.last {
            return Some((error.clone(), true));
        }
        match s.last.as_ref()? {
            Ok(r) if r.added == 0 => Some((tr!("Everything was already up to date.").into(), false)),
            Ok(r) => Some((trn!(r.added, "Added {n} game to the Collection.", "Added {n} games to the Collection."), false)),
            Err(e) => Some((e.clone(), true)),
        }
    }

    fn account_label(&self, cx: &App) -> &'static str {
        let a = &self.svc.read(cx).account;
        if a.signing_in && a.gamertag.is_some() {
            tr!("Working…")
        } else if a.signing_in {
            tr!("Waiting for the login window...")
        } else if a.gamertag.is_some() {
            tr!("Sign out")
        } else {
            tr!("Sign in with Microsoft")
        }
    }

    pub(super) fn desktop(&mut self, games: Div, window: &mut Window, cx: &mut Context<Self>) -> (&'static str, Div) {
        let s = self.svc.read(cx);
        let name = s.account.gamertag.as_deref().filter(|s| !s.is_empty()).unwrap_or("Xbox");
        let sign = action_button(
            "xbox-account",
            if s.account.gamertag.is_some() { ButtonKind::Glass } else { ButtonKind::Primary },
            self.account_label(cx),
            !s.busy(),
            cx.listener(|this, _, _, cx| this.run_action("account", cx)),
        )
        .when(!s.busy(), tab_button);
        let detail = if s.account.gamertag.is_some() {
            tr!("Signed in to Xbox")
        } else {
            tr!("Ferestre opens Microsoft sign-in and uses your system keyring.")
        };
        let account = row(name.to_string(), Some(detail), sign);
        let mut body = div().flex().flex_col().gap(px(16.)).child(card([account.into_any_element()])).child(games);
        if self.reading.enabled(cx) {
            body = body.child(self.catalog(window, cx));
        }
        (tr!("Microsoft does not officially support Xbox on Linux."), body.child(self.pc.folder.clone()))
    }

    fn catalog(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let pc = &self.pc;
        let browse = icon_button_sm(
            "xbox-browse",
            ButtonKind::Glass,
            Icon::TravelExplore,
            pc.browse_label(),
            !pc.loading,
            cx.listener(|this, _, _, cx| this.run_action("browse", cx)),
        )
        .when(!pc.loading, tab_button);
        let mut rows = vec![row("PC Game Pass", Some(tr!("Choose games to add to your Collection.")), browse).into_any_element()];
        if let Some(e) = &pc.error {
            rows.push(methods::notice(e.clone(), methods::Tone::Warning).into_any_element());
        }
        if !pc.games.is_empty() {
            rows.push(div().py(px(10.)).child(search_box(&pc.search)).into_any_element());
            if pc.matches.is_empty() {
                rows.push(empty_row(tr!("No matches")).into_any_element());
            }
            for game in pc.page() {
                let chain: Vec<_> = game.cover.clone().map(ImageRef::Url).into_iter().collect();
                let src = pc.art.update(cx, |a, cx| a.cover(&game.id, &chain, 44., window.scale_factor(), cx));
                let cover = cover_tile(src, None, 44.).into_any_element();
                let shown = self.shelf.in_sight(&key(game), cx);
                let (icon, label) = if shown { (Icon::Visibility, tr!("Show")) } else { (Icon::Add, tr!("Add")) };
                let enabled = shown || !self.svc.read(cx).busy();
                let id = game.id.clone();
                let action = icon_button_sm(
                    SharedString::from(id.clone()),
                    ButtonKind::Glass,
                    icon,
                    label,
                    enabled,
                    cx.listener(move |this, _, _, cx| this.run_action(&id, cx)),
                )
                .aria_label(format!("{label} · {}", game.name))
                .when(enabled, tab_button);
                let content = div()
                    .flex()
                    .flex_col()
                    .child(div().text_size(px(14.)).text_color(theme::text_primary()).truncate().child(game.name.clone()))
                    .children(game.bytes.map(|n| meta_text(file_size_local(n as f64))));
                rows.push(list_item(Some(cover), content, action).into_any_element());
            }
            pc.art.update(cx, |a, _| a.trim(window));
            let count = pc.matches.len();
            if count > PER_PAGE {
                let button = |id: &'static str, icon, title, on| {
                    icon_button_sm(id, ButtonKind::Glass, icon, title, on, cx.listener(move |this, _, _, cx| this.run_action(id, cx)))
                        .when(on, tab_button)
                };
                rows.push(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(px(12.))
                        .py(px(10.))
                        .child(button("prev", Icon::ChevronLeft, tr!("Back"), pc.start > 0))
                        .child(meta_text(format!("{} / {}", pc.start / PER_PAGE + 1, count.div_ceil(PER_PAGE))))
                        .child(button("next", Icon::ChevronRight, tr!("Next"), pc.start + PER_PAGE < count))
                        .into_any_element(),
                );
            }
        }
        card(rows)
    }

    pub(super) fn console_rows(&self, cx: &App) -> Vec<Row> {
        let s = self.svc.read(cx);
        let enabled = self.reading.enabled(cx);
        let mut rows = self.reading.console_rows(cx);
        rows.push(
            Row::action("account", self.account_label(cx))
                .icon(Icon::AccountCircle)
                .desc(tr!("Microsoft does not officially support Xbox on Linux."))
                .enabled(!s.busy()),
        );
        if let Some(name) = &s.account.gamertag {
            rows.push(Row::info("profile", tr!("Signed in to Xbox"), name.clone()));
        }
        // Inserting a status row above the catalogue moves focus to a different game.
        let status = self.result_line(cx).map(|(text, _)| text).unwrap_or_else(|| self.summary_line(cx));
        rows.push(Row::action("read", tr!("Read games now")).desc(status).icon(Icon::Refresh).enabled(!s.busy() && enabled));
        rows.extend(self.pc.folder.read(cx).console_rows());
        if enabled {
            let pc = &self.pc;
            rows.push(Row::header("PC Game Pass"));
            rows.push(Row::action("browse", pc.browse_label()).icon(Icon::TravelExplore).enabled(!pc.loading));
            if let Some(e) = &pc.error {
                rows.push(Row::info("error", e.clone(), ""));
            }
            if !pc.games.is_empty() {
                rows.push(Row::text("search", tr!("Search games"), pc.search.read(cx).value().to_string()).icon(Icon::FaSearch));
                if pc.matches.is_empty() {
                    rows.push(Row::info("empty", tr!("No matches"), ""));
                }
                if pc.start > 0 {
                    rows.push(Row::action("prev", tr!("Back")).icon(Icon::ChevronLeft));
                }
                for game in pc.page() {
                    let shown = self.shelf.in_sight(&key(game), cx);
                    rows.push(
                        Row::action(game.id.clone(), game.name.clone())
                            .verb(if shown { tr!("Show") } else { tr!("Add") })
                            .enabled(shown || !s.busy()),
                    );
                }
                if pc.start + PER_PAGE < pc.matches.len() {
                    rows.push(Row::action("next", tr!("Next")).icon(Icon::ChevronRight));
                }
            }
        }
        rows
    }

    pub(super) fn pc_pad(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if matches!(id, "next" | "prev") {
            self.run_action(id, cx);
            if let Some(first) = self.pc.page().next() {
                self.console_list.focus_id(&self.console_rows(cx), &first.id);
            }
            return true;
        }
        if id == "search" {
            let now = self.pc.search.read(cx).value().to_string();
            crate::console::layers::open_osk(
                &mut self.layer,
                tr!("Search games"),
                &now,
                window,
                cx,
                |this: &mut Self, text, window, cx| {
                    this.pc.search.update(cx, |s, cx| s.set_value(text, window, cx));
                    this.pc.filter(cx);
                    cx.notify();
                },
            );
            return true;
        }
        StoreFolder::console_activate(&self.pc.folder, id, &mut self.layer, window, cx)
    }
}
