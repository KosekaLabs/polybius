//! The suggestions in the message box (see the server's `suggest`): one's own switch among one's settings. They are on
//! for everyone until one turns them off.

use polybius_protocol::{EditSuggestions, Suggestions};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{api, i18n::tr, settings::card, store::Store};

const PATH: &str = "/api/suggestions";

/// One's own switch.
pub fn own_card(store: Store) -> View {
    let switch = crate::ui::switch(
        move || !store.suggestions_off.get(),
        move |on| {
            let form = EditSuggestions { off_for_me: Some(!on) };
            spawn_local(async move {
                match api::put::<Suggestions>(PATH, &form).await {
                    Ok(saved) => store.suggestions_off.set(saved.off_for_me),
                    Err(e) => store.fail(e),
                }
            });
        },
        tr("Suggestions"),
    );
    let content = view! {
        div(class="flex flex-wrap items-center justify-between gap-1") {
            span(class="label mb-0") { (tr("Suggest as I write")) }
            (switch)
        }
    };
    card(
        tr("Suggestions"),
        tr("Up to three words above the message box once it holds words: the word under way finished, or your next word, as you write it most, counted on the server from your own messages and drafts. A tap takes one; Tab takes the likeliest."),
        content,
    )
}
