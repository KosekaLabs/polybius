//! How long each of an agent's sessions may run, in its row of the Agents card (the admin only): 1, 2, 3, 6, 12 or 24
//! hours, or unlimited, picked from a menu and saved at once. The server applies it at once, to the sessions running
//! too.

use polybius_protocol::{Id, SESSION_HOURS, SessionLimit};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    menu::{Choice, Look, menu},
    store::Store,
};

/// A number of hours, in words.
fn hours_in_words(hours: u32) -> String {
    if hours == 1 { "1 hour".to_owned() } else { format!("{hours} hours") }
}

/// The choices: each number of hours offered, then no limit.
fn choices() -> Vec<Choice<Option<u32>>> {
    SESSION_HOURS
        .iter()
        .map(|hours| Choice::new(Some(*hours), hours_in_words(*hours)))
        .chain(std::iter::once(Choice::new(None, "Unlimited")))
        .collect()
}

/// The agent `agent`'s session limit, as a menu.
pub fn limit_menu(store: Store, agent: Id) -> View {
    let limit = create_signal(None::<SessionLimit>);
    let path = move || format!("/api/agents/{agent}/session-limit");
    spawn_local(async move {
        match api::get::<SessionLimit>(&path()).await {
            Ok(got) if limit.is_alive() => limit.set(Some(got)),
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    // Shown at once, saved; the server's answer (or, if it refuses, what it keeps) follows.
    let set = move |hours: Option<u32>| {
        let before = limit.get_untracked();
        let wanted = SessionLimit { hours };
        if before == Some(wanted) {
            return;
        }
        limit.set(Some(wanted));
        spawn_local(async move {
            match api::put::<SessionLimit>(&path(), &wanted).await {
                Ok(saved) if limit.is_alive() => limit.set(Some(saved)),
                Ok(_) => {}
                Err(e) => {
                    store.fail(e);
                    if limit.is_alive() {
                        limit.set(before);
                    }
                }
            }
        });
    };
    let look = Look { name: "Session limit", icon: Some("hourglass-line"), placeholder: "…", class: "" };
    menu(choices(), move || limit.get().map(|l| l.hours), set, look)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_limit_offered_has_its_words() {
        let words: Vec<String> = choices().into_iter().map(|c| c.label).collect();
        assert_eq!(words, ["1 hour", "2 hours", "3 hours", "6 hours", "12 hours", "24 hours", "Unlimited"]);
        assert_eq!(choices().last().map(|c| c.value), Some(None));
    }
}
