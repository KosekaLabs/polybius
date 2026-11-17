//! The Providers card of the settings (heads, and admins for the shared ones): where the agents working through
//! OpenCode get their models. Each provider shows its kind, name, address and a hint of its key (the key itself never
//! comes back from the server), whether every workspace shares it, and which agents work with it; a head replaces its
//! key or removes it (not while an agent works with it). A form adds one: its kind (the address comes with it unless
//! another is given), a name, the key, and, for an admin, whether every workspace shares it. Below, what each agent
//! asked of each provider through the gateway in the last 30 days.

use polybius_protocol::{EditProvider, NewProvider, Provider, ProviderKind, Providers};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{plural, tr, trf},
    menu::{Choice, Look, menu},
    settings::card,
    store::Store,
    ui::icon,
};

/// A count of tokens, short (`1.2M`, `34k`, `850`).
pub fn tokens(n: u64) -> String {
    match n {
        n if n >= 1_000_000 => format!("{:.1}M", n as f64 / 1_000_000.0),
        n if n >= 10_000 => format!("{}k", n / 1000),
        n if n >= 1000 => format!("{:.1}k", n as f64 / 1000.0),
        n => n.to_string(),
    }
}

/// A kind's name, as the server lists it.
fn kind_label(kinds: &[ProviderKind], id: &str) -> String {
    kinds.iter().find(|k| k.id == id).map_or_else(|| id.to_owned(), |k| k.label.clone())
}

/// One provider's row: its name, kind and address, its key's hint, who works with it, and what may be done with it.
fn row(provider: &Provider, kinds: &[ProviderKind], may: bool, info: Signal<Option<Providers>>, store: Store) -> View {
    let id = provider.id;
    let name = provider.name.clone();
    let about = format!("{} · {}", kind_label(kinds, &provider.kind), provider.url);
    let title = provider.url.clone();
    let key =
        provider.key_hint.clone().map(|hint| trf("Key {hint}", &[("hint", &hint)])).unwrap_or_else(|| tr("No key").to_owned());
    let shared = provider.shared.then(|| view! { span(class="role-tag") { (tr("shared")) } });
    let used = if provider.used_by.is_empty() {
        String::new()
    } else {
        let who = provider.used_by.iter().map(|u| format!("@{u}")).collect::<Vec<_>>().join(", ");
        trf("Used by {agents}", &[("agents", &who)])
    };
    let replacing = create_signal(false);
    let new_key = create_signal(String::new());
    let busy = create_signal(false);
    let replace = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        let form = EditProvider { key: Some(new_key.get_clone()), ..EditProvider::default() };
        busy.set(true);
        spawn_local(async move {
            let saved = api::put::<Providers>(&format!("/api/providers/{id}"), &form).await;
            if !busy.is_alive() {
                return;
            }
            busy.set(false);
            match saved {
                Ok(providers) => {
                    new_key.set(String::new());
                    replacing.set(false);
                    info.set(Some(providers));
                }
                Err(e) => store.fail(e),
            }
        });
    };
    let remove = move |_| {
        busy.set(true);
        spawn_local(async move {
            let removed = api::delete::<Providers>(&format!("/api/providers/{id}")).await;
            if !busy.is_alive() {
                return;
            }
            busy.set(false);
            match removed {
                Ok(providers) => info.set(Some(providers)),
                Err(e) => store.fail(e),
            }
        });
    };
    let actions = if may {
        view! {
            div(class="flex shrink-0 items-center gap-1/2") {
                button(r#type="button", class="btn btn-glass", disabled=move || busy.get(), on:click=move |_| replacing.set(!replacing.get())) {
                    (icon("key-minimalistic", "h-[18px] w-[18px]")) (tr("Replace the key"))
                }
                button(r#type="button", class="btn btn-danger", disabled=move || busy.get(), on:click=remove) {
                    (icon("trash-bin-minimalistic", "h-[18px] w-[18px]")) (tr("Remove"))
                }
            }
        }
    } else {
        view! {}
    };
    view! {
        li(class="space-y-1/2 py-1") {
            div(class="flex flex-wrap items-center justify-between gap-1") {
                span(class="min-w-0 leading-tight") {
                    span(class="inline-flex items-center gap-1/2") { (name) (shared) }
                    span(class="block truncate text-xs text-faint", title=title) { (about) }
                    span(class="block text-xs text-faint") { (key) (if used.is_empty() { String::new() } else { format!(" · {used}") }) }
                }
                (actions)
            }
            (move || if replacing.get() {
                view! {
                    form(class="flex items-end gap-1/2", on:submit=replace) {
                        label(class="block min-w-0 flex-1") {
                            span(class="label") { (tr("New key")) }
                            input(class="field", r#type="password", autocomplete="off", bind:value=new_key)
                        }
                        button(r#type="submit", class="btn btn-primary h-11", disabled=move || busy.get()) { (tr("Save")) }
                    }
                }
            } else {
                view! {}
            })
        }
    }
}

/// The form that adds a provider.
fn adding(info: Signal<Option<Providers>>, store: Store) -> View {
    let kind = create_signal(None::<String>);
    let name = create_signal(String::new());
    let url = create_signal(String::new());
    let key = create_signal(String::new());
    let shared = create_signal(false);
    let busy = create_signal(false);
    let kinds = create_selector(move || info.with(|i| i.as_ref().map(|i| i.kinds.clone()).unwrap_or_default()));
    let chosen = move || kind.get_clone().and_then(|id| kinds.with(|k| k.iter().find(|k| k.id == id).cloned()));
    let pick = move |id: String| {
        // A name to start from: the kind's.
        if name.with(|n| n.trim().is_empty()) {
            name.set(kinds.with(|k| kind_label(k, &id)));
        }
        kind.set(Some(id));
    };
    let add = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        let Some(id) = kind.get_clone() else { return };
        let given = |s: Signal<String>| Some(s.get_clone()).filter(|v| !v.trim().is_empty());
        let form = NewProvider { kind: id, name: name.get_clone(), url: given(url), key: given(key), shared: shared.get() };
        busy.set(true);
        spawn_local(async move {
            let added = api::post::<Providers>("/api/providers", &form).await;
            if !busy.is_alive() {
                return;
            }
            busy.set(false);
            match added {
                Ok(providers) => {
                    for field in [name, url, key] {
                        field.set(String::new());
                    }
                    kind.set(None);
                    shared.set(false);
                    info.set(Some(providers));
                }
                Err(e) => store.fail(e),
            }
        });
    };
    let kind_menu = move || {
        let choices = kinds.get_clone().into_iter().map(|k| Choice::new(k.id, k.label)).collect();
        let look = Look { name: tr("Kind"), icon: Some("server-square"), placeholder: tr("Choose its kind"), class: "" };
        menu(choices, move || kind.get_clone(), pick, look)
    };
    let may_share = create_selector(move || info.with(|i| i.as_ref().is_some_and(|i| i.share)));
    let may_manage = create_selector(move || info.with(|i| i.as_ref().is_some_and(|i| i.manage)));
    // An admin who is no head adds only shared ones.
    create_effect(move || {
        if may_share.get() && !may_manage.get() {
            shared.set(true);
        }
    });
    let share_row = move || {
        if may_share.get() && may_manage.get() {
            let switch = crate::ui::switch(move || shared.get(), move |on| shared.set(on), tr("Every workspace"));
            view! {
                div(class="setting-row") {
                    span {
                        span(class="block") { (tr("Every workspace")) }
                        span(class="block text-xs text-faint") { (tr("Shared by the installation's workspaces; only an admin changes it.")) }
                    }
                    (switch)
                }
            }
        } else {
            view! {}
        }
    };
    let url_hint = move || chosen().and_then(|k| k.url).unwrap_or_else(|| tr("Its address, with /v1").to_owned());
    let key_hint = move || if chosen().is_some_and(|k| k.needs_key) { tr("API key") } else { tr("API key, if it needs one") };
    view! {
        form(class="space-y-1", on:submit=add) {
            h3(class="text-sm font-semibold") { (tr("Add a provider")) }
            div(class="flex flex-wrap items-center gap-1/2") { (kind_menu) }
            div(class="grid gap-1 sm:grid-cols-2") {
                label(class="block min-w-0") {
                    span(class="label") { (tr("Name")) }
                    input(class="field", autocomplete="off", maxlength="64", bind:value=name)
                }
                label(class="block min-w-0") {
                    span(class="label") { (tr("Address")) }
                    input(class="field", autocomplete="off", inputmode="url", placeholder=url_hint, bind:value=url)
                }
            }
            label(class="block") {
                span(class="label") { (key_hint) }
                input(class="field", r#type="password", autocomplete="off", bind:value=key)
            }
            (share_row)
            button(r#type="submit", class="btn btn-primary", disabled=move || busy.get() || kind.with(Option::is_none) || name.with(|n| n.trim().is_empty())) {
                (icon("add-circle", "h-[18px] w-[18px]"))
                (move || if busy.get() { tr("Adding…") } else { tr("Add") })
            }
        }
    }
}

/// The Providers card.
pub fn providers_card(store: Store) -> View {
    let info = create_signal(None::<Providers>);
    spawn_local(async move {
        match api::get::<Providers>("/api/providers").await {
            Ok(providers) if info.is_alive() => info.set(Some(providers)),
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    let listing = move || match info.get_clone() {
        None => view! { p(class="hint mt-0") { (tr("Loading…")) } },
        Some(providers) if providers.providers.is_empty() => {
            view! { p(class="text-sm text-muted") { (tr("No provider yet. Add one for an agent to work through OpenCode.")) } }
        }
        Some(providers) => {
            let rows = providers
                .providers
                .iter()
                .map(|p| row(p, &providers.kinds, if p.shared { providers.share } else { providers.manage }, info, store))
                .collect::<Vec<_>>();
            let usage = providers
                .usage
                .iter()
                .map(|u| {
                    let provider = providers.providers.iter().find(|p| p.id == u.provider).map_or("?", |p| p.name.as_str());
                    let requests = plural(u32::try_from(u.requests).unwrap_or(u32::MAX), "{n} request", "{n} requests");
                    let line = trf(
                        "@{agent} with {provider}: {requests}, {input} tokens in, {output} out",
                        &[
                            ("agent", &u.agent),
                            ("provider", &provider),
                            ("requests", &requests),
                            ("input", &tokens(u.input_tokens)),
                            ("output", &tokens(u.output_tokens)),
                        ],
                    );
                    view! { li(class="text-sm text-muted") { (line) } }
                })
                .collect::<Vec<_>>();
            let usage = if usage.is_empty() {
                view! {}
            } else {
                view! {
                    div(class="space-y-1/3") {
                        h3(class="text-sm font-semibold") { (tr("The last 30 days")) }
                        ul(class="space-y-1/3") { (usage) }
                    }
                }
            };
            view! {
                ul(class="divide-y divide-border") { (rows) }
                (usage)
            }
        }
    };
    let form = adding(info, store);
    let content = view! {
        div(class="space-y-2") {
            (listing)
            (form)
            p(class="hint") { (tr("Keys stay on the server, sealed: an agent's container never holds one. Its harness reaches the provider through Polybius, with a token valid only for its session.")) }
        }
    };
    card(
        tr("Providers"),
        tr("Where agents working through OpenCode get their models: an API, or a server on this machine."),
        content,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_read_short() {
        assert_eq!(tokens(850), "850");
        assert_eq!(tokens(1234), "1.2k");
        assert_eq!(tokens(34_567), "34k");
        assert_eq!(tokens(1_250_000), "1.2M");
    }
}
