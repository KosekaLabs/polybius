//! The suggestions in the message box (see the server's `suggest`): the Suggestions card of the workspace's settings
//! (the heads: on or off, the provider and the model that write them), and one's own switch among one's settings,
//! shown while a head has them on.

use polybius_protocol::{Choice, EditSuggestions, ProviderModels, Suggestions};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{tr, trf},
    settings::card,
    store::Store,
};

const PATH: &str = "/api/suggestions";

/// Sends a change; the answer is shown (and one's own switch follows it).
fn change(store: Store, info: Signal<Option<Suggestions>>, form: EditSuggestions) {
    spawn_local(async move {
        match api::put::<Suggestions>(PATH, &form).await {
            Ok(saved) => {
                store.suggestions_off.set(saved.off_for_me);
                if info.is_alive() {
                    info.set(Some(saved));
                }
            }
            Err(e) => store.fail(e),
        }
    });
}

/// The Suggestions card (the heads).
pub fn suggestions_card(store: Store) -> View {
    let info = create_signal(None::<Suggestions>);
    let model_text = create_signal(String::new());
    let listed = create_signal(Vec::<Choice>::new());
    let listed_for = create_signal(None::<String>);
    let problem = create_signal(None::<String>);
    spawn_local(async move {
        match api::get::<Suggestions>(PATH).await {
            Ok(got) if info.is_alive() => {
                model_text.set(got.model.clone().unwrap_or_default());
                info.set(Some(got));
            }
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    // The provider's models, asked once for each provider chosen, offered as the model's name is typed.
    create_effect(move || {
        let Some(provider) = info.with(|i| i.as_ref().and_then(|i| i.provider.clone())) else { return };
        if listed_for.get_clone_untracked().as_ref() == Some(&provider) {
            return;
        }
        listed_for.set(Some(provider.clone()));
        listed.set(Vec::new());
        problem.set(None);
        spawn_local(async move {
            let answer = api::get::<ProviderModels>(&format!("/api/providers/{provider}/models")).await;
            if !listed.is_alive() || listed_for.get_clone_untracked().as_deref() != Some(provider.as_str()) {
                return;
            }
            match answer {
                Ok(models) => {
                    listed.set(models.models);
                    problem.set(models.problem);
                }
                Err(e) => store.fail(e),
            }
        });
    });
    let body = move || {
        let Some(now) = info.get_clone() else { return view! {} };
        if now.providers.is_empty() {
            return view! {};
        }
        let on = now.on;
        let switch = crate::ui::switch(
            move || on,
            move |on| change(store, info, EditSuggestions { on: Some(on), ..EditSuggestions::default() }),
            tr("Suggestions"),
        );
        let options = now.providers.iter().map(|p| (p.id.clone(), p.label.clone())).collect();
        let current = now.provider.clone();
        let providers = crate::ui::choice(
            options,
            move || current.clone(),
            move |id: String| {
                change(store, info, EditSuggestions { provider: Some(id), ..EditSuggestions::default() });
            },
            "",
            tr("Provider"),
            tr("Provider"),
        );
        let offered = move || listed.get_clone().into_iter().map(|m| view! { option(value=m.id) { (m.label) } }).collect::<Vec<_>>();
        let listing = move || match problem.get_clone() {
            Some(problem) => {
                let said = trf("Its models could not be listed: {problem}.", &[("problem", &problem)]);
                view! { p(class="hint") { (said) } }
            }
            None => view! {},
        };
        view! {
            div(class="space-y-1/2") {
                div(class="flex flex-wrap items-center justify-between gap-1") {
                    span(class="label mb-0") { (tr("Suggest as people write")) }
                    (switch)
                }
                p(class="hint") { (tr("Grey words after the caret say how a message might go on: Tab or → takes them, a tap on a phone. Each person can turn them off for themselves.")) }
            }
            div {
                span(class="label") { (tr("Provider")) }
                div(class="flex flex-wrap gap-1/2") { (providers) }
                p(class="hint") { (tr("What is written in the box, the conversation's latest messages and the person's own recent ones are sent to it. A provider on the server (Ollama, llama.cpp) keeps every word on the server.")) }
            }
            div {
                span(class="label") { (tr("Model")) }
                form(class="flex items-end gap-1/2", on:submit=move |e: web_sys::SubmitEvent| {
                    e.prevent_default();
                    change(store, info, EditSuggestions { model: Some(model_text.get_clone()), ..EditSuggestions::default() });
                }) {
                    label(class="block min-w-0 flex-1") {
                        input(class="field", placeholder=tr("The model's name…"), list="suggestion-models", autocomplete="off", bind:value=model_text)
                        datalist(id="suggestion-models") { (offered) }
                    }
                    button(r#type="submit", class="btn btn-primary h-11") { (tr("Use this model")) }
                }
                (listing)
                p(class="hint") { (tr("A small, quick model without thinking: it answers as each pause in typing comes.")) }
            }
        }
    };
    // (Shown only once there is a model provider to write them: before, there is nothing to set here.)
    let card = card(
        tr("Suggestions"),
        tr("Suggestions in the message box, written by a model as people write. It is no party: it shows nowhere and posts nothing."),
        view! { div(class="space-y-2") { (body) } },
    );
    view! {
        div(class=move || if info.with(|i| i.as_ref().is_some_and(|i| !i.providers.is_empty())) { "" } else { "hidden" }) { (card) }
    }
}

/// One's own switch (everyone, while a head has the suggestions on).
pub fn own_card(store: Store) -> View {
    let shown = create_selector(move || store.space.with(|s| s.suggestions));
    view! {
        (move || if shown.get() {
            let switch = crate::ui::switch(
                move || !store.suggestions_off.get(),
                move |on| change(store, create_signal(None), EditSuggestions { off_for_me: Some(!on), ..EditSuggestions::default() }),
                tr("Suggestions"),
            );
            let content = view! {
                div(class="flex flex-wrap items-center justify-between gap-1") {
                    span(class="label mb-0") { (tr("Suggest as I write")) }
                    (switch)
                }
            };
            card(tr("Suggestions"), tr("Grey words after the caret say how your message might go on: Tab or → takes them, a tap on a phone."), content)
        } else {
            view! {}
        })
    }
}
