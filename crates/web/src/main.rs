//! The Polybius web client: a Sycamore app compiled to WebAssembly, installable as a PWA.

mod activity;
mod agent_access;
mod api;
mod app;
mod appearance;
mod approvals;
mod archive;
mod archived_reading;
mod attachments;
mod bash_ceiling;
mod browser_tabs;
mod builds;
mod calls;
mod channels;
mod chat;
mod clock;
mod code;
mod commits;
mod composer;
mod context_window;
mod crash;
mod data_folder;
mod devices;
mod doc_links;
mod drafts;
mod edit;
mod error_log;
mod highlight;
mod i18n;
mod icons;
mod instructions;
mod keep;
mod keyboard;
mod live;
mod local_time;
mod manage;
mod markdown;
mod memory;
mod menu;
mod message_history;
mod mirror;
mod monitor;
mod note_folders;
mod note_tools;
mod notes;
mod notify;
mod open_folders;
mod page;
mod parties;
mod passkeys;
mod pictures;
mod player;
mod previews;
mod profile;
mod providers;
mod rail;
mod pulls;
mod quick_search;
mod reads;
mod record_key;
mod resolve;
mod rich;
mod review;
mod running;
mod self_notes;
mod search;
mod sending;
mod server;
mod server_read;
mod session_limit;
mod settings;
mod sidebar_width;
mod stillness;
mod store;
mod subagents;
mod suggestions;
mod terminal;
mod time;
mod transition;
mod ui;
mod updates;
mod usage;
mod transcription;
mod version;
mod waiting;
mod wakeups;
mod welcome;
mod whereabouts;
mod workspaces;

fn main() {
    // First, so that a bug anywhere after shows rather than silently stopping the page.
    crash::show_on_panic();
    // Before anything shows: the words are made in the language chosen, and the workspace shown is known.
    i18n::start();
    api::start_workspace();
    appearance::register_service_worker();
    // What index.html shows while the app loads goes: the app takes its place (its own "Connecting…" first).
    if let Some(boot) = web_sys::window().and_then(|w| w.document()).and_then(|d| d.get_element_by_id("boot")) {
        boot.remove();
    }
    sycamore::render(app::App);
}
