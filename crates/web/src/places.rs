//! The "Agents at work" card of the server's settings (the admins only): how many agents may be at work at once on the
//! server, all its workspaces together: Unlimited (the default) or a number. Saved as it is picked, it applies at once;
//! lowered, it stops no work under way, and an agent asked meanwhile waits for a place, saying so.

use polybius_protocol::{AGENTS_AT_ONCE, AgentsAtOnce, EditAgentsAtOnce};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    builds::setting,
    i18n::{plural, tr},
    menu::{Choice, Look, menu},
    settings::card,
    store::Store,
};

/// How often how many agents are at work is read again while the card shows, in a page in sight (milliseconds).
const AT_WORK_EVERY_MS: u32 = 10_000;

/// What its menu offers: Unlimited, then each number, with the one set now among them if it is not one of them (set
/// elsewhere).
fn offered(now: Option<u32>) -> Vec<Option<u32>> {
    let mut numbers = AGENTS_AT_ONCE.to_vec();
    if let Some(now) = now.filter(|n| !numbers.contains(n)) {
        numbers.push(now);
        numbers.sort_unstable();
    }
    std::iter::once(None).chain(numbers.into_iter().map(Some)).collect()
}

/// A limit, in words.
fn limit_in_words(limit: Option<u32>) -> String {
    match limit {
        None => tr("Unlimited").to_owned(),
        Some(n) => plural(n, "{n} agent", "{n} agents"),
    }
}

/// The card (the admins only).
pub fn places_card(store: Store) -> View {
    let info = create_signal(None::<AgentsAtOnce>);
    // (Each answer applied only if nothing was picked since it was asked, and while a pick is being saved, only how many
    // are at work: a late one never undoes a later pick.)
    let asked = create_signal(0_u32);
    let saving = create_signal(0_u32);
    // (`report`: a failure is said; the count's own reading now and then fails quietly, as during a restart.)
    let read = move |report: bool| {
        let question = asked.get_untracked();
        spawn_local(async move {
            match api::get::<AgentsAtOnce>("/api/agents/at-once").await {
                Ok(got) if info.is_alive() && asked.get_untracked() == question => {
                    if saving.get_untracked() > 0 {
                        info.update(|i| {
                            if let Some(i) = i {
                                i.at_work = got.at_work;
                            }
                        });
                    } else {
                        info.set(Some(got));
                    }
                }
                Ok(_) => {}
                Err(e) if report => store.fail(e),
                Err(_) => {}
            }
        });
    };
    read(true);
    // How many are at work now, read again now and then, only while the card shows (the server's settings are built
    // from the page's start, whatever shows) in a page in sight.
    let count_line = create_node_ref();
    spawn_local(async move {
        loop {
            gloo_timers::future::TimeoutFuture::new(AT_WORK_EVERY_MS).await;
            if !info.is_alive() {
                return;
            }
            let in_sight = web_sys::window()
                .and_then(|w| w.document())
                .is_some_and(|d| d.visibility_state() == web_sys::VisibilityState::Visible);
            // (A view or a side kept out of sight is inert, see `ui::inert`.)
            let shows = count_line
                .try_get()
                .and_then(|n| wasm_bindgen::JsCast::dyn_into::<web_sys::Element>(n).ok())
                .is_some_and(|line| line.closest("[inert]").ok().flatten().is_none());
            if in_sight && shows {
                read(false);
            }
        }
    });
    let limit = create_selector(move || info.with(|i| i.map(|i| i.limit)));
    // Shown at once, saved; the server's answer follows (refused, what it keeps is read again).
    let pick = move |value: Option<u32>| {
        let Some(before) = info.get_untracked().filter(|i| i.limit != value) else { return };
        let question = asked.get_untracked().wrapping_add(1);
        asked.set(question);
        info.set(Some(AgentsAtOnce { limit: value, ..before }));
        saving.update(|n| *n += 1);
        spawn_local(async move {
            let answer = api::put::<AgentsAtOnce>("/api/agents/at-once", &EditAgentsAtOnce { limit: value }).await;
            if !info.is_alive() {
                return;
            }
            saving.update(|n| *n = n.saturating_sub(1));
            if asked.get_untracked() != question {
                return;
            }
            match answer {
                Ok(saved) => info.set(Some(saved)),
                Err(e) => {
                    store.fail(e);
                    read(true);
                }
            }
        });
    };
    // (Rebuilt only when what it offers changes, not when a value is picked, which would close it.)
    let choices_now = create_selector(move || limit.get().map(offered));
    let limit_menu = move || {
        let Some(values) = choices_now.get_clone() else { return view! {} };
        let choices = values.into_iter().map(|v| Choice::new(v, limit_in_words(v))).collect();
        let look = Look { name: tr("Agents at work at once"), icon: Some("users-group-rounded"), placeholder: "…", class: "" };
        menu(choices, move || limit.get(), pick, look)
    };
    let row = setting(
        tr("Agents at work at once"),
        tr("All workspaces together. Lowered, it stops no work under way: an agent asked meanwhile waits for a place, and says so."),
        view! { (limit_menu) },
    );
    let at_work = move || {
        info.with(|i| i.map(|i| plural(i.at_work, "{n} agent at work now.", "{n} agents at work now."))).unwrap_or_default()
    };
    let content = view! {
        p(r#ref=count_line, class="text-sm text-muted") { (at_work) }
        ul(class="divide-y divide-border") { (row) }
    };
    card(tr("Agents at work"), "", content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unlimited_comes_first_and_a_limit_set_elsewhere_is_offered() {
        assert_eq!(offered(None).first(), Some(&None));
        assert_eq!(offered(None).len(), AGENTS_AT_ONCE.len() + 1);
        let with_five = offered(Some(5));
        assert!(with_five.contains(&Some(5)));
        assert_eq!(with_five.len(), AGENTS_AT_ONCE.len() + 2);
        assert_eq!(limit_in_words(None), "Unlimited");
        assert_eq!(limit_in_words(Some(1)), "1 agent");
        assert_eq!(limit_in_words(Some(3)), "3 agents");
    }
}
