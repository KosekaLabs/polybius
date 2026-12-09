//! The Files pill: each person's pinned and recent repository files across the channels they can read, in the sidebar
//! below Search (its count, the pinned files'). A file opens in the shared full-stage window (`ui::stage_window`),
//! beneath the header; its way there opens it in its channel's Repo pane.

use polybius_protocol::{Id, UserFile, UserFileInput, UserFiles};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{tr, trf},
    markdown,
    store::{Screen, Store},
    ui::icon,
};

thread_local! {
    /// The lists' readings: a live update makes any reading still on its way too old to show.
    static READINGS: api::Readings = const { api::Readings::new() };
}

/// Loads the signed-in person's pinned and recent files from the server.
pub fn load(store: Store) {
    let asked = READINGS.with(api::Readings::ask);
    spawn_local(async move {
        if let Ok(files) = api::get::<UserFiles>("/api/me/files").await
            && store.user_files.is_alive()
            && READINGS.with(|r| r.take(asked))
        {
            store.user_files.set(files);
        }
    });
}

/// Applies a live `Event::UserFiles` update: the lists as they are now, after every change from any device (this one's
/// pins and visits included), so it alone sets them once loaded, and a reading on its way, older, no longer shows.
pub fn take(store: Store, files: UserFiles) {
    READINGS.with(|r| r.take(r.ask()));
    store.user_files.set(files);
}

/// Whether `(channel_id, path)` is currently pinned by the signed-in person.
pub fn is_pinned(store: Store, channel_id: Id, path: &str) -> bool {
    store.user_files.with(|f| f.pinned.iter().any(|item| item.channel_id == channel_id && item.path == path))
}

/// Pins `(channel_id, path)` for the signed-in person.
pub fn pin(store: Store, channel_id: Id, path: String) {
    spawn_local(async move {
        let form = UserFileInput { channel_id, path };
        // (The lists follow from the live update the change sends: a reply could arrive after a newer one.)
        if let Err(e) = api::put::<UserFiles>("/api/me/files/pinned", &form).await {
            store.fail(e);
        }
    });
}

/// Unpins `(channel_id, path)` for the signed-in person.
pub fn unpin(store: Store, channel_id: Id, path: String) {
    spawn_local(async move {
        let url = format!("/api/me/files/pinned?channel_id={channel_id}&path={}", markdown::encode(&path));
        if let Err(e) = api::delete::<UserFiles>(&url).await {
            store.fail(e);
        }
    });
}

/// Records `(channel_id, path)` as recently opened by the signed-in person (best-effort, silent on failure).
pub fn record_recent(channel_id: Id, path: String) {
    if path.trim().is_empty() {
        return;
    }
    spawn_local(async move {
        let form = UserFileInput { channel_id, path };
        let _ = api::post::<UserFiles>("/api/me/files/recent", &form).await;
    });
}

/// A pin/unpin toggle icon button for a repository file, shared across Repo viewers and the Files view.
pub fn pin_button(store: Store, channel_id: Id, path: String) -> View {
    let p_check = path.clone();
    let pinned = create_selector(move || is_pinned(store, channel_id, &p_check));
    let label = move || if pinned.get() { tr("Unpin file") } else { tr("Pin file") };
    view! {
        button(
            r#type="button",
            class="btn btn-small btn-icon btn-glass btn-toggle",
            aria-label=label,
            title=label,
            aria-pressed=move || pinned.get().to_string(),
            on:click=move |e: web_sys::MouseEvent| {
                e.stop_propagation();
                if pinned.get_untracked() {
                    unpin(store, channel_id, path.clone());
                } else {
                    pin(store, channel_id, path.clone());
                }
            },
        ) {
            (move || icon(if pinned.get() { "bold/pin" } else { "pin" }, "h-4 w-4"))
        }
    }
}

/// Opens the Files screen (cross-faded, unless the sidebar slides away over it on a phone).
pub fn open(store: Store) {
    load(store);
    crate::ui::show_screen(store, Screen::Files);
}

/// The sidebar's "Files" pill, directly below "Search", with a badge showing the number of pinned files.
pub fn side_pill(store: Store) -> View {
    let count = create_selector(move || store.user_files.with(|f| f.pinned.len()));
    crate::ui::SidePill::new(store, Screen::Files)
        .with_count(count, |n| trf("Files: {count}", &[("count", &n.to_string())]))
        .view(move || open(store))
}

/// The Files view: Pinned files and Recent files across all channels, plus the shared full-stage file viewer overlay.
#[component]
pub fn FilesView() -> View {
    let store = use_context::<Store>();
    // The file currently open in the full-stage viewer overlay: `(channel_id, channel_display_name, path)`.
    let viewing = create_signal(None::<(Id, String, String)>);

    // Clear the open overlay if the user switches away from Files and back? Keeping it lets them return smoothly;
    // clicking the header Back button closes it cleanly.
    let header_content = move || match viewing.get_clone() {
        Some((channel_id, channel_name, path)) => {
            let title = crate::notes::shown_name_of(&path).to_owned();
            let channel_label = format!("#{channel_name}");
            let pin_btn = pin_button(store, channel_id, path.clone());
            let jump_path = path.clone();
            let go = crate::ui::go_there(tr("Open in the channel"), move || {
                viewing.set(None);
                crate::notes::open_in_channel(store, channel_id, &jump_path);
            });
            view! {
                button(
                    r#type="button",
                    class="btn btn-icon btn-glass h-9 w-9 shrink-0",
                    aria-label=tr("Back to files"),
                    title=tr("Back to files"),
                    on:click=move |_| viewing.set(None),
                ) { (icon("alt-arrow-left", "h-5 w-5")) }
                div(class="min-w-0 flex-1 px-1/3 leading-tight") {
                    h1(class="truncate text-[15px] font-semibold leading-tight tracking-tight") { (title) }
                    p(class="truncate text-xs text-muted") { (channel_label) " · " (path) }
                }
                (pin_btn)
                (go)
            }
        }
        None => view! {
            (crate::ui::screen_title(Screen::Files, view! {}))
        },
    };

    let render_row = move |item: UserFile, show_time: bool| {
        let channel_id = item.channel_id;
        let channel_slug = item.channel_name.clone();
        let channel_display = if item.channel_display_name.is_empty() { item.channel_name.clone() } else { item.channel_display_name.clone() };
        let path = item.path.clone();
        let name = crate::notes::shown_name_of(&path).to_owned();
        let glyph = crate::notes::icon_of(&path);
        let subtitle = format!("#{channel_display} · {path}");
        let when = if show_time { crate::code::when(item.at) } else { String::new() };
        let pin_btn = pin_button(store, channel_id, path.clone());
        let open_channel_slug = channel_slug.clone();
        let open_path = path.clone();
        view! {
            div(class="files-row row-pill") {
                button(
                    r#type="button",
                    class="flex min-w-0 flex-1 items-center gap-1 py-1 text-left",
                    on:click=move |_| {
                        viewing.set(Some((channel_id, open_channel_slug.clone(), open_path.clone())));
                    },
                ) {
                    (icon(glyph, "h-5 w-5 shrink-0 opacity-75"))
                    span(class="min-w-0 flex-1 leading-tight") {
                        span(class="block truncate text-sm font-medium text-text") { (name) }
                        span(class="block truncate text-xs text-muted") { (subtitle) }
                    }
                    (if show_time {
                        view! { span(class="hidden shrink-0 text-xs tabular-nums text-faint sm:inline") { (when.clone()) } }
                    } else {
                        view! {}
                    })
                }
                (pin_btn)
            }
        }
    };

    let body = move || {
        let files = store.user_files.get_clone();
        untrack(move || {
            let pinned_count = files.pinned.len();
            let recent_count = files.recent.len();
            if pinned_count == 0 && recent_count == 0 {
                return view! {
                    div(class="empty-state") {
                        (icon("folder-with-files", "h-8 w-8"))
                        p { (tr("No pinned or recent files yet.")) }
                        p(class="text-xs text-faint") { (tr("Pin files from any channel's Repo to keep them here.")) }
                    }
                };
            }
            let pinned_rows: Vec<View> = files.pinned.into_iter().map(|item| render_row(item, false)).collect();
            let recent_rows: Vec<View> = files.recent.into_iter().map(|item| render_row(item, true)).collect();
            let pinned_block = if pinned_rows.is_empty() {
                view! { p(class="empty-note px-1/3") { (tr("No pinned files yet.")) } }
            } else {
                view! { div(class="space-y-1/5") { (pinned_rows) } }
            };
            let recent_block = if recent_rows.is_empty() {
                view! { p(class="empty-note px-1/3") { (tr("No recent files yet.")) } }
            } else {
                view! { div(class="space-y-1/5") { (recent_rows) } }
            };
            view! {
                section(class="files-section space-y-1/2") {
                    div(class="flex items-center justify-between px-1/3") {
                        h2(class="section-label") { (tr("Pinned")) (crate::chat::section_count(move || pinned_count)) }
                    }
                    (pinned_block)
                }
                section(class="files-section space-y-1/2 pt-2") {
                    div(class="flex items-center justify-between px-1/3") {
                        h2(class="section-label") { (tr("Recent")) (crate::chat::section_count(move || recent_count)) }
                    }
                    (recent_block)
                }
            }
        })
    };

    let overlay = move || {
        let Some((channel_id, _, path)) = viewing.get_clone() else { return view! {} };
        untrack(move || {
            crate::ui::stage_window(
                "files-window",
                tr("File"),
                crate::notes::file_body(store, channel_id, path, false),
            )
        })
    };

    view! {
        section(class="files-page relative h-full") {
            (crate::ui::screen_head(view! { (header_content) }))
            (crate::ui::screen_page("", create_node_ref(), crate::ui::PageFoot::Stage, view! {
                div(class="mx-auto w-full max-w-[60rem] space-y-2 py-1") { (body) }
            }))
            (overlay)
        }
    }
}
