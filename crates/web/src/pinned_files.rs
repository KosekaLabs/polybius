//! Files: each person's pinned and recently visited repository files across all channels they can read, opened from the
//! sidebar's "Files" pill (directly below "Search", with a badge showing the pinned count). Clicking any file opens it
//! in the shared full-stage window (`ui::stage_window`) right beneath the header, keeping the header visible.

use std::cell::Cell;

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

/// Loads the signed-in person's pinned and recent files from the server.
pub fn load(store: Store) {
    thread_local! {
        static ASKED: Cell<u64> = const { Cell::new(0) };
    }
    let asked = ASKED.with(|n| {
        n.set(n.get() + 1);
        n.get()
    });
    spawn_local(async move {
        if let Ok(files) = api::get::<UserFiles>("/api/me/files").await
            && ASKED.with(Cell::get) == asked
            && store.user_files.is_alive()
        {
            store.user_files.set(files);
        }
    });
}

/// Applies a live `Event::UserFilesChanged` update.
pub fn take(store: Store, files: UserFiles) {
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
        match api::put::<UserFiles>("/api/me/pinned-files", &form).await {
            Ok(files) if store.user_files.is_alive() => store.user_files.set(files),
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
}

/// Unpins `(channel_id, path)` for the signed-in person.
pub fn unpin(store: Store, channel_id: Id, path: String) {
    spawn_local(async move {
        let url = format!("/api/me/pinned-files?channel_id={channel_id}&path={}", markdown::encode(&path));
        match api::delete::<UserFiles>(&url).await {
            Ok(files) if store.user_files.is_alive() => store.user_files.set(files),
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
}

/// Records `(channel_id, path)` as recently opened by the signed-in person (best-effort, silent on failure).
pub fn record_recent(store: Store, channel_id: Id, path: String) {
    if path.trim().is_empty() {
        return;
    }
    spawn_local(async move {
        let form = UserFileInput { channel_id, path };
        if let Ok(files) = api::post::<UserFiles>("/api/me/recent-files", &form).await
            && store.user_files.is_alive()
        {
            store.user_files.set(files);
        }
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
            class=move || if pinned.get() { "btn btn-small btn-icon btn-glass pin-active" } else { "btn btn-small btn-icon btn-glass" },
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
    if store.screen.get_untracked() == Screen::Files {
        store.sidebar_open.set(false);
    } else if store.sidebar_open.get_untracked() {
        store.screen.set(Screen::Files);
        store.sidebar_open.set(false);
    } else {
        crate::ui::cross_fade(move || store.screen.set(Screen::Files));
    }
}

/// The sidebar's "Files" pill, directly below "Search", with a badge showing the number of pinned files.
pub fn side_pill(store: Store) -> View {
    let count = create_selector(move || store.user_files.with(|f| f.pinned.len()));
    let current = create_selector(move || store.screen.get() == Screen::Files);
    let mut pill = crate::ui::SidePill::new("files", "folder-with-files", tr("Files"), current);
    pill.label = Some(Box::new(move || trf("Files: {count}", &[("count", &count.get().to_string())])));
    pill.end = view! {
        (move || {
            let n = count.get();
            if n > 0 { view! { span(class="unread-count files-count") { (n.to_string()) } } } else { view! {} }
        })
    };
    pill.view(move || open(store))
}

/// Icon for a repository file based on its extension.
fn file_icon(path: &str) -> &'static str {
    let lower = path.to_lowercase();
    if lower.ends_with(".md") {
        "document-text"
    } else if lower.ends_with(".excalidraw") {
        "palette-2"
    } else if lower.ends_with(".html") || lower.ends_with(".htm") {
        "window-frame"
    } else if lower.ends_with(".png")
        || lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || lower.ends_with(".gif")
        || lower.ends_with(".webp")
        || lower.ends_with(".svg")
    {
        "file-image"
    } else {
        "file-code"
    }
}

/// Human-friendly display name for a repo file path.
fn display_name(path: &str) -> String {
    let file = path.rsplit('/').next().unwrap_or(path);
    file.strip_suffix(".md")
        .or_else(|| file.strip_suffix(".excalidraw"))
        .or_else(|| file.strip_suffix(".html"))
        .or_else(|| file.strip_suffix(".htm"))
        .unwrap_or(file)
        .to_owned()
}

/// Opens a file directly in its channel's Repo view.
fn open_in_channel(store: Store, channel_id: Id, path: String) {
    store.screen.set(Screen::Chat);
    store.open(channel_id);
    store.pane.set(crate::store::Pane::Folder);
    let lower = path.to_lowercase();
    let is_image = lower.ends_with(".png")
        || lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || lower.ends_with(".gif")
        || lower.ends_with(".webp")
        || lower.ends_with(".svg");
    if lower.ends_with(".md") || lower.ends_with(".excalidraw") || lower.ends_with(".html") || lower.ends_with(".htm") || is_image
    {
        store.files_repo.set(false);
        store.open_path.set(Some(path));
    } else {
        store.code_rev.set(None);
        store.code.set(crate::store::CodeView::File { path });
        crate::code::show_in_files(store);
    }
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
            let title = display_name(&path);
            let channel_label = format!("#{channel_name}");
            let pin_btn = pin_button(store, channel_id, path.clone());
            let jump_path = path.clone();
            view! {
                button(
                    r#type="button",
                    class="btn btn-icon btn-glass h-9 w-9 shrink-0",
                    aria-label=tr("Back to files"),
                    title=tr("Back to files"),
                    on:click=move |_| viewing.set(None),
                ) { (icon("alt-arrow-left", "h-5 w-5")) }
                div(class="min-w-0 flex-1 leading-tight") {
                    h1(class="truncate text-[15px] font-semibold tracking-tight") { (title) }
                    p(class="truncate text-xs text-muted") { (channel_label) " · " (path) }
                }
                (pin_btn)
                button(
                    r#type="button",
                    class="btn btn-small btn-glass shrink-0",
                    title=tr("Open in channel"),
                    on:click=move |_| {
                        viewing.set(None);
                        open_in_channel(store, channel_id, jump_path.clone());
                    },
                ) {
                    (icon("arrow-right-up", "h-4 w-4"))
                    span(class="hidden sm:inline") { (tr("Open in channel")) }
                }
            }
        }
        None => view! {
            (crate::ui::channel_badge(Some("folder-with-files".to_owned()), "h-9 w-9 flex-none", "h-[18px] w-[18px]"))
            h1(class="min-w-0 flex-1 truncate px-1/3 text-[15px] font-semibold leading-tight tracking-tight") { (tr("Files")) }
        },
    };

    let render_row = move |item: UserFile, show_time: bool| {
        let channel_id = item.channel_id;
        let channel_slug = item.channel_name.clone();
        let channel_display = if item.channel_display_name.is_empty() { item.channel_name.clone() } else { item.channel_display_name.clone() };
        let path = item.path.clone();
        let name = display_name(&path);
        let glyph = file_icon(&path);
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
                        record_recent(store, channel_id, open_path.clone());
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
                    div(class="search-empty") {
                        (icon("folder-with-files", "h-8 w-8"))
                        p { (tr("No pinned or recent files yet.")) }
                        p(class="text-xs text-faint") { (tr("Pin files from any channel's Repo to keep them here.")) }
                    }
                };
            }
            let pinned_rows: Vec<View> = files.pinned.into_iter().map(|item| render_row(item, false)).collect();
            let recent_rows: Vec<View> = files.recent.into_iter().map(|item| render_row(item, true)).collect();
            let pinned_block = if pinned_rows.is_empty() {
                view! { p(class="px-1/3 py-1 text-sm text-muted") { (tr("No pinned files yet.")) } }
            } else {
                view! { div(class="space-y-1/5") { (pinned_rows) } }
            };
            let recent_block = if recent_rows.is_empty() {
                view! { p(class="px-1/3 py-1 text-sm text-muted") { (tr("No recent files yet.")) } }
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
                crate::notes::render_standalone_file(store, channel_id, path),
            )
        })
    };

    view! {
        section(class="files-page relative h-full") {
            header(class="main-head absolute inset-x-0 top-0 z-30 pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))] pb-1/3", data-size-var="--header-height", data-size-var-on=".main-area") {
                div(class="flex h-[var(--entry-height)] w-full items-center gap-1 pl-1/3") {
                    (header_content)
                }
            }
            div(
                class="glass-page absolute inset-0 overflow-y-auto overflow-x-hidden overscroll-contain pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))]",
                style="padding-top: calc(var(--header-height, 64px) + var(--blur-distance)); padding-bottom: calc(var(--space) + var(--safe-bottom));",
            ) {
                div(class="mx-auto w-full max-w-[60rem] space-y-2 py-1") { (body) }
            }
            (overlay)
        }
    }
}
