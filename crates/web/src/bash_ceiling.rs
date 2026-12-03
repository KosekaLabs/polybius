//! The longest one of an agent's shell commands runs in the foreground, in its row of the Agents card (the heads only):
//! 10 or 30 seconds, 1, 2, 5 or 10 minutes, picked from a menu and saved at once. What is known to take long, and every
//! wait, goes to the background whatever it is; this bounds the rest, from the agent's next command.

use polybius_protocol::{BASH_CEILING_SECONDS, BashCeiling, OldId};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::plural,
    menu::{Choice, Look, menu},
    store::Store,
};

/// A ceiling, in words: seconds under a minute, minutes from one.
fn in_words(seconds: u32) -> String {
    if seconds < 60 { plural(seconds, "{n} second", "{n} seconds") } else { plural(seconds / 60, "{n} minute", "{n} minutes") }
}

/// The choices: each ceiling offered.
fn choices() -> Vec<Choice<u32>> {
    BASH_CEILING_SECONDS.iter().map(|seconds| Choice::new(*seconds, in_words(*seconds))).collect()
}

/// The agent `agent`'s ceiling, as a menu.
pub fn ceiling_menu(store: Store, agent: OldId) -> View {
    let ceiling = create_signal(None::<u32>);
    let path = move || format!("/api/agents/{agent}/bash-ceiling");
    spawn_local(async move {
        match api::get::<BashCeiling>(&path()).await {
            Ok(got) if ceiling.is_alive() => ceiling.set(Some(got.seconds)),
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    // Shown at once, saved; the server's answer (or, if it refuses, what it keeps) follows.
    let set = move |seconds: u32| {
        let before = ceiling.get_untracked();
        if before == Some(seconds) {
            return;
        }
        ceiling.set(Some(seconds));
        spawn_local(async move {
            match api::put::<BashCeiling>(&path(), &BashCeiling { seconds }).await {
                Ok(saved) if ceiling.is_alive() => ceiling.set(Some(saved.seconds)),
                Ok(_) => {}
                Err(e) => {
                    store.fail(e);
                    if ceiling.is_alive() {
                        ceiling.set(before);
                    }
                }
            }
        });
    };
    let look =
        Look { name: crate::i18n::tr("Foreground commands"), icon: Some("hourglass-line"), placeholder: "…", class: "" };
    menu(choices(), move || ceiling.get(), set, look)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_ceiling_offered_has_its_words() {
        let words: Vec<String> = choices().into_iter().map(|c| c.label).collect();
        assert_eq!(words, ["10 seconds", "30 seconds", "1 minute", "2 minutes", "5 minutes", "10 minutes"]);
    }
}
