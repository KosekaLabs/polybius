//! Watching an agent's browser tabs. An agent's profile lists the tabs one may watch (the heads, every one; anyone
//! else, those it opened for them), read once for every view showing them, and again whenever the server says the
//! agent's tabs changed (`Event::BrowserTabsChanged`). One opens in a wide dialog, live on a connection of its own
//! (`/api/browser/tabs/{id}/live`); in a conversation with the agent, its header's button shows its browser as a window
//! floating in the stage, the same view: the page as the server's browser draws it, a ring where the agent last clicked and
//! what it typed, where it typed it, over the picture, and the agent's latest steps below, newest first. The connection
//! closes with the dialog or the window; the tab closed, either says so.

use std::cell::RefCell;

use polybius_protocol::{BrowserAction, BrowserActionKind, BrowserTab, BrowserWatch, Id};
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{tr, trf},
    store::{Dialog, Store},
    ui::icon,
};

/// The size of a tab's window on the server, which the actions' places are given in.
const WIDTH: f64 = 1280.0;
const HEIGHT: f64 = 800.0;

/// How long a click's ring stays on the picture, in milliseconds.
const RING_MS: u32 = 1600;

/// The host of an address (`example.com`), else the address.
fn host(url: &str) -> String {
    url.split_once("://")
        .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or(rest))
        .filter(|h| !h.is_empty())
        .unwrap_or(url)
        .to_owned()
}

/// An action in words, for the steps' list.
fn action_words(action: &BrowserAction) -> String {
    let text = action.text.as_str();
    match action.kind {
        BrowserActionKind::Opened => trf("Opened {address}", &[("address", &host(text))]),
        BrowserActionKind::Read => tr("Read the page").to_owned(),
        BrowserActionKind::Clicked if text.is_empty() => tr("Clicked").to_owned(),
        BrowserActionKind::Clicked => trf("Clicked “{what}”", &[("what", &text)]),
        BrowserActionKind::Typed => trf("Typed “{text}”", &[("text", &text)]),
        BrowserActionKind::Pressed => trf("Pressed {key}", &[("key", &text)]),
        BrowserActionKind::Scrolled => match text {
            "up" => tr("Scrolled up").to_owned(),
            "top" => tr("Scrolled to the top").to_owned(),
            "bottom" => tr("Scrolled to the bottom").to_owned(),
            "down" => tr("Scrolled down").to_owned(),
            _ => tr("Scrolled to an element").to_owned(),
        },
        BrowserActionKind::Went => match text {
            "back" => tr("Went back").to_owned(),
            "forward" => tr("Went forward").to_owned(),
            _ => tr("Reloaded the page").to_owned(),
        },
        BrowserActionKind::Looked => match text {
            "the page" => tr("Looked at the page").to_owned(),
            "the whole page" => tr("Looked at the whole page").to_owned(),
            _ => tr("Looked at an image").to_owned(),
        },
        BrowserActionKind::Other => tr("Did something").to_owned(),
    }
}

/// The icon of an action.
fn action_icon(kind: BrowserActionKind) -> &'static str {
    match kind {
        BrowserActionKind::Opened | BrowserActionKind::Went => "global",
        BrowserActionKind::Read | BrowserActionKind::Looked => "eye",
        BrowserActionKind::Clicked => "cursor",
        BrowserActionKind::Typed | BrowserActionKind::Pressed => "keyboard",
        BrowserActionKind::Scrolled => "mouse-minimalistic",
        BrowserActionKind::Other => "global",
    }
}

/// An agent's tabs one may watch, in its profile: none shown when there are none.
pub fn tabs_section(store: Store, agent: Id) -> View {
    let tabs = agent_tabs(store, agent);
    view! {
        (if tabs.with(Vec::is_empty) {
            view! {}
        } else {
            let rows: Vec<View> = tabs
                .get_clone()
                .into_iter()
                .map(|tab| {
                    let id = tab.id;
                    view! {
                        li {
                            button(
                                r#type="button",
                                class="flex w-full min-w-0 items-center gap-1 rounded-lg py-1/2 text-left hover:bg-accent-soft",
                                on:click=move |_| store.dialog.set(Some(Dialog::BrowserTab(id))),
                            ) {
                                span(class="device-kind") { (icon("global", "h-5 w-5")) }
                                span(class="min-w-0 flex-1") {
                                    span(class="block truncate text-sm font-medium") { (tab.name.clone()) }
                                    span(class="block truncate text-xs text-muted") { (host(&tab.url)) }
                                }
                                span(class="shrink-0 text-xs text-faint") { (crate::time::clock(tab.used)) }
                            }
                        }
                    }
                })
                .collect();
            view! {
                section(class="space-y-1/2") {
                    h3(class="text-sm font-semibold") { (tr("Browser tabs")) }
                    ul(class="divide-y divide-border") { (rows) }
                }
            }
        })
    }
}

thread_local! {
    /// How many views show each agent's tabs now (only those agents' tabs are read when they change), and the latest
    /// question asked for each (an older answer, come late, is dropped).
    static WATCHED: RefCell<std::collections::HashMap<Id, (usize, u32)>> = RefCell::new(std::collections::HashMap::new());
}

/// Reads the tabs of `agent` the person may watch again, once for every view showing them, the latest used first: a
/// list that did not change wakes none of them. With none left, its browser's window goes (and does not come back by
/// itself with the agent's next tab).
fn read(store: Store, agent: Id) {
    let Some(question) = WATCHED.with_borrow_mut(|all| {
        all.get_mut(&agent).map(|(_, asked)| {
            *asked = asked.wrapping_add(1);
            *asked
        })
    }) else {
        return;
    };
    spawn_local(async move {
        let Ok(mut list) = api::get::<Vec<BrowserTab>>(&format!("/api/browser/tabs?agent={agent}")).await else { return };
        if WATCHED.with_borrow(|all| all.get(&agent).map(|(_, asked)| *asked)) != Some(question) {
            return;
        }
        list.sort_by_key(|t| std::cmp::Reverse(t.used));
        if list.is_empty() && store.browser_shown.get_untracked() == Some(agent) {
            store.browser_shown.set(None);
        }
        if store.browser_tabs.with_untracked(|all| all.get(&agent) != Some(&list)) {
            store.browser_tabs.update(|all| {
                all.insert(agent, list);
            });
        }
    });
}

/// The server says the tabs of `agent` changed (`Event::BrowserTabsChanged`): read again if a view shows them.
pub fn changed(store: Store, agent: Id) {
    read(store, agent);
}

/// The tabs of `agent` the person may watch, the latest used first, as every view showing them reads them (its
/// profile's list, its conversation's header button and its browser's window): read as the first of them shows, and
/// again whenever the server says they changed.
pub fn agent_tabs(store: Store, agent: Id) -> ReadSignal<Vec<BrowserTab>> {
    let first = WATCHED.with_borrow_mut(|all| {
        let (views, _) = all.entry(agent).or_insert((0, 0));
        *views += 1;
        *views == 1
    });
    if first {
        read(store, agent);
    }
    // (The last view gone, its list goes too: one showing them again later reads them anew, never shows a stale list
    // meanwhile, tabs closed since included.)
    on_cleanup(move || {
        let last = WATCHED.with_borrow_mut(|all| {
            let Some((views, _)) = all.get_mut(&agent) else { return false };
            *views -= 1;
            let last = *views == 0;
            if last {
                all.remove(&agent);
            }
            last
        });
        if last && store.browser_tabs.is_alive() && store.browser_tabs.with_untracked(|all| all.contains_key(&agent)) {
            store.browser_tabs.update(|all| {
                all.remove(&agent);
            });
        }
    });
    create_selector(move || store.browser_tabs.with(|all| all.get(&agent).cloned().unwrap_or_default()))
}

/// In the header of a conversation with an agent, left of its toggles, while the agent has tabs one may watch: shows its
/// browser as a window floating in the stage (`stage_window`), or hides it again (no cross: the same button). Its look
/// says whether the window shows.
pub fn header_button(store: Store, agent: Id) -> View {
    let tabs = agent_tabs(store, agent);
    let shown = create_selector(move || store.browser_shown.get() == Some(agent));
    view! {
        (if tabs.with(Vec::is_empty) {
            view! {}
        } else {
            view! {
                button(
                    r#type="button",
                    class=move || if shown.get() { "btn btn-icon btn-primary h-10 w-10 shrink-0" } else { "btn btn-icon btn-glass h-10 w-10 shrink-0" },
                    aria-label=tr("Browser"),
                    title=tr("Browser"),
                    aria-pressed=move || shown.get().to_string(),
                    on:click=move |_| store.browser_shown.set(if shown.get_untracked() { None } else { Some(agent) }),
                ) { (icon("global", "h-5 w-5")) }
            }
        })
    }
}

/// The agent's browser, live, as a window floating in the stage while its header's button says so (`header_button`):
/// over the conversation or the profile, never in their place; the header whole above it, and the window down to just
/// above the message box (one writes to the agent while watching it), the sidebar's margins on its sides, its content
/// scrolling behind its own blurred edges. Its latest used
/// tab shows; with several, the others are chosen above it. It goes when the agent has no tab left.
pub fn stage_window(store: Store, agent: Id) -> View {
    let tabs = agent_tabs(store, agent);
    let picked = create_signal(None::<u32>);
    // The tab shown: the one picked while it stays open, else the latest used.
    let shown = create_selector(move || {
        let open = tabs.with(|t| t.iter().map(|t| t.id).collect::<Vec<_>>());
        picked.get().filter(|id| open.contains(id)).or_else(|| open.first().copied())
    });
    let open = create_selector(move || store.browser_shown.get() == Some(agent) && shown.with(Option::is_some));
    view! {
        (if open.get() {
            let choice = move || {
                let list = tabs.get_clone();
                if list.len() < 2 {
                    return view! {};
                }
                let segments = list
                    .into_iter()
                    .map(|t| {
                        let name = t.name.clone();
                        crate::ui::Segment::new(t.id, view! { (name.clone()) }).named(t.name).with_tip(t.url)
                    })
                    .collect();
                crate::ui::segmented(segments, move || shown.get(), move |id| picked.set(Some(id)), "glass-chip max-w-full", tr("Tabs"))
            };
            let tab = move || shown.get().map_or_else(|| view! {}, |id| untrack(|| tab_view(store, id)));
            crate::ui::stage_window(
                "browser-window",
                tr("Browser"),
                view! {
                    div(class="under-bars from-top to-bottom absolute inset-0 overflow-y-auto overflow-x-hidden overscroll-contain px-2", data-scroll-edges="fade") {
                        div(class="space-y-1") {
                            (choice)
                            (tab)
                        }
                    }
                    div(class="pane-blur upper", data-blur="to top", aria-hidden="true")
                    div(class="pane-blur lower", data-blur="to bottom", aria-hidden="true")
                },
            )
        } else {
            view! {}
        })
    }
}

/// A live connection, and what it calls (kept alive as long as it is).
type Socket = (web_sys::WebSocket, Vec<Closure<dyn FnMut(JsValue)>>);

thread_local! {
    /// Each watched tab's live connection, by the view watching it (a dialog's, the stage's window): each its own.
    static SOCKETS: RefCell<std::collections::HashMap<u32, Socket>> = RefCell::new(std::collections::HashMap::new());
    /// The next view's number.
    static NEXT: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

fn close(view: u32) {
    if let Some((socket, listeners)) = SOCKETS.with_borrow_mut(|all| all.remove(&view)) {
        socket.set_onclose(None);
        socket.set_onmessage(None);
        let _ = socket.close();
        drop(listeners);
    }
}

fn live_url(id: u32) -> Option<String> {
    let location = web_sys::window()?.location();
    let scheme = if location.protocol().ok()? == "https:" { "wss" } else { "ws" };
    let path = crate::api::ws_path(&format!("/api/browser/tabs/{id}/live"));
    Some(format!("{scheme}://{}{path}", location.host().ok()?))
}

/// Where the tab's connection stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Connecting,
    Live,
    /// Dropped: the dialog offers to connect again.
    Lost,
    /// The tab closed, or may no longer be watched.
    Closed,
}

/// A tab, watched live (the dialog's content).
pub fn tab_view(store: Store, id: u32) -> View {
    let me = NEXT.with(|n| {
        let it = n.get();
        n.set(it.wrapping_add(1));
        it
    });
    let tab = create_signal(None::<BrowserTab>);
    let frame = create_signal(None::<String>);
    let actions = create_signal(Vec::<BrowserAction>::new());
    let state = create_signal(State::Connecting);
    // The latest click or typing, shown over the picture (a click's ring fades after a moment).
    let mark = create_signal(None::<BrowserAction>);
    let marks = create_signal(0_u32);
    let take = move |said: BrowserWatch| match said {
        BrowserWatch::Opening { tab: shown, actions: kept } => {
            state.set(State::Live);
            tab.set(Some(shown));
            let mut kept = kept;
            kept.reverse();
            actions.set(kept);
        }
        BrowserWatch::Frame { data, .. } => frame.set(Some(format!("data:image/jpeg;base64,{data}"))),
        BrowserWatch::Action { action } => {
            if action.x.is_some() {
                let count = marks.get_untracked().wrapping_add(1);
                marks.set(count);
                mark.set(Some(action.clone()));
                if action.kind == BrowserActionKind::Clicked {
                    gloo_timers::callback::Timeout::new(RING_MS, move || {
                        if marks.is_alive() && marks.get_untracked() == count {
                            mark.set(None);
                        }
                    })
                    .forget();
                }
            }
            actions.update(|list| {
                list.insert(0, action);
                list.truncate(40);
            });
        }
        BrowserWatch::Tab { tab: shown } => tab.set(Some(shown)),
        BrowserWatch::Closed => {
            state.set(State::Closed);
            close(me);
        }
    };
    let open = move || {
        close(me);
        state.set(State::Connecting);
        let Some(socket) = live_url(id).and_then(|url| web_sys::WebSocket::new(&url).ok()) else {
            state.set(State::Lost);
            return;
        };
        let on_message = Closure::<dyn FnMut(JsValue)>::new(move |e: JsValue| {
            let text = e.dyn_ref::<web_sys::MessageEvent>().and_then(|m| m.data().as_string());
            if let Some(said) = text.and_then(|t| serde_json::from_str::<BrowserWatch>(&t).ok())
                && state.is_alive()
            {
                take(said);
            }
        });
        let on_close = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
            if state.is_alive() && state.get_untracked() != State::Closed {
                state.set(State::Lost);
            }
        });
        socket.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        socket.set_onclose(Some(on_close.as_ref().unchecked_ref()));
        SOCKETS.with_borrow_mut(|all| all.insert(me, (socket, vec![on_message, on_close])));
    };
    open();
    on_cleanup(move || close(me));
    let agent = move || {
        tab.with(|t| t.as_ref().map(|t| t.agent)).and_then(|a| store.user(a)).map(|u| u.display_name).unwrap_or_default()
    };
    let heading = move || match tab.get_clone() {
        Some(shown) => view! {
            div(class="min-w-0 space-y-1/5") {
                p(class="truncate text-sm font-semibold") { (shown.name.clone()) }
                p(class="flex min-w-0 items-center gap-1/2 text-xs text-muted") {
                    (icon("global", "h-4 w-4 shrink-0"))
                    span(class="truncate") { (shown.url.clone()) }
                }
            }
        },
        None => view! {},
    };
    let status = move || match state.get() {
        State::Connecting => view! { p(class="text-xs text-faint") { (tr("Connecting…")) } },
        State::Live => view! {
            p(class="flex items-center gap-1/2 text-xs text-muted") {
                span(class="link-dot static", aria-hidden="true")
                (move || trf("{agent}'s tab, live", &[("agent", &agent())]))
            }
        },
        State::Lost => view! {
            p(class="flex items-center gap-1 text-xs text-record") {
                (tr("The connection dropped."))
                button(r#type="button", class="btn btn-small", on:click=move |_| open()) { (tr("Connect again")) }
            }
        },
        State::Closed => view! { p(class="text-xs text-faint") { (tr("This tab is closed.")) } },
    };
    // Over the picture: a ring where the agent clicked, a bubble with what it typed, at the field.
    let marker = move || match mark.get_clone() {
        Some(action) => {
            let (x, y) = (action.x.unwrap_or(0.0) / WIDTH * 100.0, action.y.unwrap_or(0.0) / HEIGHT * 100.0);
            let style = format!("left:{x:.2}%;top:{y:.2}%");
            if action.kind == BrowserActionKind::Typed {
                view! {
                    span(class="browser-typed", style=style) { (action.text.clone()) }
                }
            } else {
                view! { span(class="browser-ring", style=style, aria-hidden="true") }
            }
        }
        None => view! {},
    };
    let picture = move || match frame.get_clone() {
        Some(src) => view! { img(class="browser-frame", src=src, alt=tr("The tab's page")) },
        None => {
            view! { div(class="browser-frame grid place-items-center text-sm text-faint") { (tr("Waiting for the page…")) } }
        }
    };
    let steps = move || {
        let rows: Vec<View> = actions
            .get_clone()
            .into_iter()
            .map(|action| {
                let words = action_words(&action);
                view! {
                    li(class="flex min-w-0 items-center gap-1 py-1/3 text-sm") {
                        (icon(action_icon(action.kind), "h-4 w-4 shrink-0 text-muted"))
                        span(class="min-w-0 flex-1 truncate") { (words) }
                        span(class="shrink-0 text-xs text-faint") { (crate::time::clock(action.at)) }
                    }
                }
            })
            .collect();
        if rows.is_empty() {
            view! { p(class="text-sm text-faint") { (tr("Nothing done here yet.")) } }
        } else {
            view! { ul(class="divide-y divide-border") { (rows) } }
        }
    };
    view! {
        div(class="space-y-1") {
            (heading)
            (status)
            div(class="browser-screen") {
                (picture)
                (marker)
            }
            section(class="space-y-1/2") {
                h3(class="text-sm font-semibold") { (tr("Steps")) }
                (steps)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tab_shows_its_host() {
        assert_eq!(host("https://example.com/a/b?c"), "example.com");
        assert_eq!(host("http://example.com:8080"), "example.com:8080");
        assert_eq!(host("about:blank"), "about:blank");
    }
}
