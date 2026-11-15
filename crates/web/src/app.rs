//! The app's shell: the welcome screen before signing in; afterwards the sidebar (a floating pane: the space, its
//! channels and direct conversations, one's profile), the main area (a conversation or its files, or the settings),
//! the thread in a pane of its own, and the dialogs over everything. The features are described in the vault,
//! `Polybius/Blueprint.md`.

use sycamore::prelude::*;

use crate::{
    appearance,
    channels::Dialogs,
    chat::{Conversation, Sidebar, ThreadPanel},
    settings::Settings,
    store::{Pane, Phase, Screen, Store},
    ui::icon,
    welcome::Welcome,
};

/// A problem (or a confirmation) to show, until it is dismissed.
fn notice(store: Store) -> View {
    match store.notice.get_clone() {
        Some(text) => view! {
            div(class="toast glass", role="status") {
                span(class="text-text") { (text) }
                button(r#type="button", class="btn btn-icon btn-small", aria-label="Dismiss", on:click=move |_| store.notice.set(None)) {
                    (icon("close-circle", "h-[18px] w-[18px]"))
                }
            }
        },
        None => view! {},
    }
}

/// Escape closes what lies on top: a dialog, the sidebar on a phone, else the thread. Not while writing (a message
/// being edited takes Escape to cancel).
fn close_on_escape(store: Store) {
    use wasm_bindgen::{JsCast, closure::Closure};
    let on_key = Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(move |e: web_sys::KeyboardEvent| {
        if e.key() != "Escape" || e.default_prevented() {
            return;
        }
        let writing = e
            .target()
            .and_then(|t| t.dyn_into::<web_sys::HtmlElement>().ok())
            .is_some_and(|el| matches!(el.tag_name().as_str(), "INPUT" | "TEXTAREA" | "SELECT") || el.is_content_editable());
        if store.dialog.get_untracked().is_some() {
            store.dialog.set(None);
            return;
        }
        if writing {
            return;
        }
        if store.sidebar_open.get_untracked() {
            store.sidebar_open.set(false);
        } else if store.thread.with_untracked(Option::is_some) {
            store.thread.set(None);
        }
    });
    if let Some(window) = web_sys::window() {
        let _ = window.add_event_listener_with_callback("keydown", on_key.as_ref().unchecked_ref());
    }
    on_key.forget(); // lives as long as the page
}

/// The tab's title: the workspace, then the place open (`Team · design`), after the number of conversations with
/// something new.
pub fn tab_title(space: &str, place: Option<&str>, unread: usize) -> String {
    let base = match place {
        Some(place) if !space.is_empty() => format!("{space} · {place}"),
        Some(place) => place.to_owned(),
        None if !space.is_empty() => space.to_owned(),
        None => "Polybius".to_owned(),
    };
    if unread > 0 { format!("({unread}) {base}") } else { base }
}

#[component]
pub fn App() -> View {
    appearance::follow_system();
    // Applied again now that the stylesheets are in: this also gives the browser's bar the theme's colour.
    let (theme, mode) = appearance::remembered();
    appearance::apply(theme, mode);
    let store = Store::new();
    provide_context(store);
    let terminals = crate::terminal::Terminals::new(store);
    provide_context(terminals);
    crate::terminal::listen_for_code_buttons(store, terminals);
    crate::chat::listen_for_held(store);
    crate::notes::listen_for_note_links(store);
    crate::notify::listen_for_taps(store);
    store.start();
    // Selectors, not the signals themselves: a signal notifies whenever it is set, even to the value it has, and these
    // rebuild whole screens.
    let phase = create_selector(move || store.phase.get());
    let screen = create_selector(move || store.screen.get());
    let sidebar_open = create_selector(move || store.sidebar_open.get());
    let title = create_selector(move || {
        let space = store.space.with(|s| s.name.clone());
        let place = match store.screen.get() {
            Screen::Settings => Some("Settings".to_owned()),
            Screen::Chat => store.current.get().and_then(|id| store.channel(id)).map(|c| store.title(&c)),
        };
        tab_title(&space, place.as_deref(), store.unread.with(std::collections::HashSet::len))
    });
    create_effect(move || {
        let text = title.get_clone();
        if store.phase.get() == Phase::Ready
            && let Some(document) = web_sys::window().and_then(|w| w.document())
        {
            document.set_title(&text);
        }
    });
    close_on_escape(store);
    crate::version::watch(store);
    let thread_open = create_selector(move || {
        store.thread.with(Option::is_some) && store.screen.get() == Screen::Chat && store.pane.get() == Pane::Chat
    });
    // The admin's terminals: their panel, and the Run buttons of code blocks (shown through the root's class).
    let terminal = create_selector(move || store.terminal.get() && store.phase.get() == Phase::Ready);
    create_effect(move || {
        let on = terminal.get();
        if let Some(root) = web_sys::window().and_then(|w| w.document()).and_then(|d| d.document_element()) {
            let _ = root.class_list().toggle_with_force("terminal-on", on);
        }
    });
    let docked = create_selector(move || terminal.get() && terminals.shown.get());

    view! {
        (match phase.get() {
            Phase::Loading => view! {
                div(class="app-root grid place-items-center") {
                    div(class="flex flex-col items-center gap-1 text-sm text-faint") {
                        span(class="glass grid h-14 w-14 place-items-center rounded-full") { img(src="/icons/icon.svg", alt="", class="h-7 w-7") }
                        "Connecting…"
                    }
                }
            },
            Phase::SignedOut => view! { Welcome() },
            Phase::Ready => view! {
                div(class=move || if docked.get() { "app-root terminal-docked" } else { "app-root" }) {
                    // On a phone the sidebar slides in over the conversation, over a blur; from md up it stays.
                    (if sidebar_open.get() {
                        view! { div(class="backdrop z-[39] md:hidden", on:click=move |_| store.sidebar_open.set(false)) }
                    } else {
                        view! {}
                    })
                    aside(class=move || if sidebar_open.get() { "sidebar-pane glass pane layered" } else { "sidebar-pane glass pane layered closed" }) {
                        Sidebar()
                    }
                    main(class=move || if thread_open.get() { "main-area with-thread" } else { "main-area" }) {
                        (match screen.get() {
                            Screen::Settings => view! { Settings() },
                            Screen::Chat => view! { Conversation() },
                        })
                    }
                    // On a phone or a narrow window the thread covers the conversation, over a blur too.
                    (if thread_open.get() {
                        view! { div(class="backdrop thread-backdrop z-[44]", on:click=move |_| store.thread.set(None)) }
                    } else {
                        view! {}
                    })
                    ThreadPanel()
                    (if terminal.get() { view! { crate::terminal::TerminalPanel() } } else { view! {} })
                    Dialogs()
                }
            },
        })
        (notice(store))
        (crate::version::pill(store))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tab_reads_workspace_first() {
        assert_eq!(tab_title("Team", Some("design"), 0), "Team · design");
        assert_eq!(tab_title("Team", Some("Settings"), 2), "(2) Team · Settings");
        assert_eq!(tab_title("Team", None, 0), "Team");
        assert_eq!(tab_title("", Some("design"), 0), "design");
        assert_eq!(tab_title("", None, 1), "(1) Polybius");
    }
}
