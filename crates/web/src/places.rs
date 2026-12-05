//! The "Agents at work" card of the server's settings (the admins only): how many agents may be at work at once on the
//! server, all its workspaces together: Unlimited (the default) or a number. Saved as it is picked, it applies at once;
//! lowered, it stops no work under way, and an agent asked meanwhile waits for a place, saying so.

use polybius_protocol::{AgentsAtOnce, EditAgentsAtOnce};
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

/// The limit a menu's "A limit" starts at: as many as are at work now (at least one), so that nothing has to wait for
/// it at once.
fn first_limit(at_work: u32) -> u32 {
    at_work.max(1)
}

/// A number typed in its field: any from 1 up (0 and below read as 1); anything else, none.
fn typed_limit(typed: &str) -> Option<u32> {
    let n = typed.trim().parse::<i64>().ok()?;
    Some(u32::try_from(n.max(1)).unwrap_or(u32::MAX))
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
    // Unlimited, or a limit: then any number from 1 up, in the app's number field (`ui::stepper`) beside the menu.
    let limited = create_selector(move || limit.get().map(|l| l.is_some()));
    let limit_menu = move || {
        let Some(_) = limited.get() else { return view! {} };
        let choices = vec![Choice::new(false, tr("Unlimited").to_owned()), Choice::new(true, tr("A limit").to_owned())];
        let look = Look { name: tr("Agents at work at once"), icon: Some("users-group-rounded"), placeholder: "…", class: "" };
        let choose = move |on: bool| {
            let at_work = info.with_untracked(|i| i.map(|i| i.at_work)).unwrap_or(1);
            pick(on.then(|| first_limit(at_work)));
        };
        menu(choices, move || limited.get(), choose, look)
    };
    // What the field shows: the limit, or what is being typed until it is kept.
    let typed = create_signal(String::new());
    create_effect(move || typed.set(limit.get().flatten().map(|n| n.to_string()).unwrap_or_default()));
    let typed_in = move || match typed_limit(&typed.get_clone_untracked()) {
        Some(n) => {
            typed.set(n.to_string());
            pick(Some(n));
        }
        None => typed.set(limit.get_untracked().flatten().map(|n| n.to_string()).unwrap_or_default()),
    };
    let number = move || {
        if limited.get() != Some(true) {
            return view! {};
        }
        let current = move || limit.get().flatten();
        // (Named apart from the menu beside it, which says whether there is a limit at all.)
        crate::ui::stepper(
            tr("The limit of agents at work at once").into(),
            None,
            None,
            (tr("One more").into(), tr("One less").into()),
            typed,
            move || current().is_none(),
            move |up| current().is_some_and(|n| if up { n < u32::MAX } else { n > 1 }),
            move |up| {
                if let Some(n) = current() {
                    pick(Some(if up { n.saturating_add(1) } else { n.saturating_sub(1).max(1) }));
                }
            },
            typed_in,
        )
    };
    let row = setting(
        tr("Agents at work at once"),
        tr("All workspaces together. Lowered, it stops no work under way: an agent asked meanwhile waits for a place, and says so."),
        view! { div(class="flex items-center gap-2") { (number) (limit_menu) } },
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
    fn a_limit_starts_at_those_at_work_and_takes_any_number_from_one_up() {
        assert_eq!(first_limit(0), 1);
        assert_eq!(first_limit(5), 5);
        assert_eq!(typed_limit(" 7 "), Some(7));
        assert_eq!(typed_limit("0"), Some(1));
        assert_eq!(typed_limit("-3"), Some(1));
        assert_eq!(typed_limit("40"), Some(40), "no number above which it stops");
        assert_eq!(typed_limit("abc"), None);
        assert_eq!(typed_limit(""), None);
    }
}
