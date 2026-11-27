//! Waiting for you: every card still open that the person may decide (an agent's request, a proposal for the
//! instructions or the conduct, a terminal's read, commits held for the heads), gathered in one view of the stage
//! wherever and however long ago each was posted, so none is lost far back in a conversation. Each card can be decided
//! right there, or opened where it was posted. The sidebar shows its pill, with how many wait, only while one does.

use polybius_protocol::{Event, Message};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{tr, trf},
    store::{Screen, Store},
    ui::icon,
};

/// Reads again the cards waiting for the person.
pub fn load(store: Store) {
    spawn_local(async move {
        if let Ok(cards) = api::get::<Vec<Message>>("/api/agent/waiting").await {
            store.waiting.set(cards);
        }
    });
}

/// A card posted, or one that changed (decided, by anyone, anywhere): the cards waiting are read again.
pub fn heard(store: Store, event: &Event) {
    let card = match event {
        Event::MessagePosted { message, .. } | Event::MessageEdited(message) => message.permission.is_some(),
        _ => false,
    };
    if card {
        load(store);
    }
}

/// Opens the view (cross-faded, unless the sidebar slides away over it on a phone).
pub fn open(store: Store) {
    load(store);
    if store.screen.get_untracked() == Screen::Waiting {
        store.sidebar_open.set(false);
    } else if store.sidebar_open.get_untracked() {
        store.screen.set(Screen::Waiting);
        store.sidebar_open.set(false);
    } else {
        crate::ui::cross_fade(move || store.screen.set(Screen::Waiting));
    }
}

/// The sidebar's pill, while a card waits for the person: how many, and the view it opens.
pub fn side_pill(store: Store) -> View {
    let count = create_selector(move || store.waiting.with(Vec::len));
    let current = create_selector(move || store.screen.get() == Screen::Waiting);
    view! {
        (if count.get() > 0 || current.get() {
            let n = count.get();
            view! {
                div(class="side-entry waiting-entry") {
                    button(
                        r#type="button",
                        class=move || if current.get() { "row-pill side-row waiting-pill active" } else { "row-pill side-row waiting-pill" },
                        aria-current=move || if current.get() { "page" } else { "false" },
                        aria-label=trf("Waiting for you: {count}", &[("count", &n.to_string())]),
                        on:click=move |_| open(store),
                    ) {
                        span(class="channel-badge waiting-badge h-9 w-9 flex-none") { (icon("inbox-unread", "h-[18px] w-[18px]")) }
                        span(class="min-w-0 flex-1 truncate") { (tr("Waiting for you")) }
                        (if n > 0 { view! { span(class="unread-count waiting-count") { (n.to_string()) } } } else { view! {} })
                    }
                }
            }
        } else {
            view! {}
        })
    }
}

/// The view: each card waiting, oldest first, with where and when it was posted.
#[component]
pub fn WaitingView() -> View {
    let store = use_context::<Store>();
    let body = move || {
        let cards = store.waiting.get_clone();
        untrack(move || cards_view(store, cards))
    };
    view! {
        section(class="waiting-page relative h-full") {
            div(class="menu-blur upper", data-blur="to top", aria-hidden="true")
            header(class="main-head absolute inset-x-0 top-0 z-30 pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))] pb-1/3", data-size-var="--header-height") {
                div(class="flex h-[var(--entry-height)] w-full items-center gap-1 pl-1/3") {
                    (crate::ui::channel_badge(Some("inbox-unread".to_owned()), "h-9 w-9 flex-none", "h-[18px] w-[18px]"))
                    h1(class="min-w-0 flex-1 truncate px-1/3 text-[15px] font-semibold leading-tight tracking-tight") { (tr("Waiting for you")) }
                }
            }
            div(
                class="absolute inset-0 overflow-y-auto overflow-x-hidden pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))]",
                style="padding-top: calc(var(--header-height, 64px) + var(--header-ramp)); padding-bottom: calc(var(--space-3) + var(--safe-bottom));",
                aria-live="polite",
            ) {
                div(class="mx-auto w-full max-w-[60rem] space-y-[var(--space)] py-1") { (body) }
            }
        }
    }
}

/// The cards, each under where and when it was posted, with a way there.
fn cards_view(store: Store, cards: Vec<Message>) -> View {
    if cards.is_empty() {
        return view! {
            div(class="search-empty") {
                (icon("inbox-line", "h-8 w-8"))
                p { (tr("Nothing is waiting for you.")) }
            }
        };
    }
    View::from(
        cards
            .into_iter()
            .filter_map(|m| {
                let request = m.permission.clone()?;
                let place = store.channel(m.channel_id).map(|c| store.title(&c)).unwrap_or_default();
                let when = format!("{} {}", crate::time::day(m.created_at), crate::time::clock(m.created_at));
                let author = m.author_id;
                let opened = m.clone();
                let card = crate::approvals::card(store, request, author);
                Some(view! {
                    section(class="waiting-card") {
                        div(class="search-meta waiting-where") {
                            span(class="font-medium text-text") { (place) }
                            span { (when) }
                            button(r#type="button", class="btn btn-ghost waiting-open", on:click=move |_| crate::search::open_message(store, &opened)) {
                                (icon("arrow-right-up", "h-4 w-4"))
                                span { (tr("Open in the conversation")) }
                            }
                        }
                        (card)
                    }
                })
            })
            .collect::<Vec<_>>(),
    )
}
