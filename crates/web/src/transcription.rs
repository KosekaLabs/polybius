//! How voice messages are transcribed, in the settings (the admins): one switch, and a line saying where it stands
//! (downloading the model, loading it onto the graphics card, ready there and how much of it it holds, or why not).
//! Saved at once; read again every two seconds while something is under way.

use polybius_protocol::{Standing, Transcription};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{tr, trf},
    store::Store,
};

/// Where transcription stands, in words.
fn standing(t: &Transcription) -> String {
    let size = |bytes: u64| crate::attachments::size_text(i64::try_from(bytes).unwrap_or(i64::MAX));
    match &t.stands {
        Standing::Off => tr("Off: voice messages arrive without a transcript (their senders can write one), and agents cannot transcribe files.").to_owned(),
        Standing::Command => {
            tr("A command of the server's transcribes voice messages (POLYBIUS_TRANSCRIBE).").to_owned()
        }
        Standing::NotBuilt => {
            tr("This server's Polybius was built without CUDA: it cannot run the model.").to_owned()
        }
        Standing::Downloading { done, total } => {
            let percent = done.saturating_mul(100).checked_div(*total).unwrap_or(0).min(100);
            trf("Downloading the model… {percent} % of {size}.", &[("percent", &percent.to_string()), ("size", &size(*total))])
        }
        Standing::NoCard => tr("No graphics card answered.").to_owned(),
        Standing::Loading { card } => trf("Loading onto graphics card {card}…", &[("card", card)]),
        Standing::Ready { card, held } => {
            trf("Ready on graphics card {card}, holding {held} MiB of it.", &[("card", card), ("held", held)])
        }
        Standing::Busy => trf(
            "Waiting: while {path} is there, the model stays off the graphics card, and voice messages wait for it.",
            &[("path", &t.busy_file)],
        ),
        Standing::Failed { problem } => {
            trf("The graphics card failed ({problem}): tried again in a minute.", &[("problem", problem)])
        }
    }
}

/// Whether the line may change by itself soon, and is read again.
fn under_way(t: &Transcription) -> bool {
    matches!(t.stands, Standing::Downloading { .. } | Standing::Loading { .. } | Standing::Failed { .. } | Standing::Busy)
}

/// The card.
pub fn transcription_card(store: Store) -> View {
    let info = create_signal(None::<Transcription>);
    // Read again, every two seconds while something is under way.
    let read = move || {
        spawn_local(async move {
            loop {
                match api::get::<Transcription>("/api/transcription").await {
                    Ok(got) if info.is_alive() => {
                        let again = under_way(&got);
                        info.set(Some(got));
                        if !again {
                            return;
                        }
                    }
                    Ok(_) => return,
                    Err(e) => {
                        store.fail(e);
                        return;
                    }
                }
                gloo_timers::future::TimeoutFuture::new(2_000).await;
            }
        });
    };
    read();
    let set = move |on: bool| {
        let Some(before) = info.get_clone_untracked() else { return };
        if before.on == on {
            return;
        }
        info.set(Some(Transcription { on, ..before.clone() }));
        spawn_local(async move {
            match api::put::<Transcription>("/api/transcription", &Transcription { on, ..Transcription::default() }).await {
                Ok(_) if info.is_alive() => {
                    // (The card follows in a moment.)
                    gloo_timers::future::TimeoutFuture::new(500).await;
                    read();
                }
                Ok(_) => {}
                Err(e) => {
                    store.fail(e);
                    if info.is_alive() {
                        info.set(Some(before));
                    }
                }
            }
        });
    };
    let content = view! {
        div(class="space-y-1") {
            div(class="setting-row") {
                span {
                    span(class="block") { (tr("Transcribe speech")) }
                    span(class="block text-xs text-faint") {
                        (tr("Voice messages get their transcript as they arrive. Agents transcribe audio and video files when asked, and Polybius keeps nothing of those: the text is theirs to write where it is needed."))
                    }
                    span(class="block text-xs text-faint") {
                        (tr("Whisper large v3 turbo, on the server's graphics card: no recording leaves the server."))
                    }
                }
                (crate::ui::switch(move || info.with(|i| i.as_ref().is_some_and(|i| i.on)), set, tr("Transcribe speech")))
            }
            (move || match info.get_clone() {
                None => view! { p(class="hint") { (tr("Looking…")) } },
                Some(t) => view! { p(class="text-sm text-muted") { (standing(&t)) } },
            })
        }
    };
    crate::settings::card(
        tr("Transcription"),
        tr("How voice messages get their transcripts, and agents transcribe audio and video files."),
        content,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn where_it_stands() {
        let t = |stands| Transcription { on: true, stands, busy_file: "/data/alone.active".into() };
        assert!(standing(&t(Standing::Off)).starts_with("Off: voice messages arrive without"));
        assert_eq!(
            standing(&t(Standing::Downloading { done: 809_000_000, total: 1_618_000_000 })),
            "Downloading the model… 50 % of 1.5 GB."
        );
        assert_eq!(standing(&t(Standing::Ready { card: 0, held: 2400 })), "Ready on graphics card 0, holding 2400 MiB of it.");
        assert!(standing(&t(Standing::Busy)).contains("/data/alone.active"));
        assert!(under_way(&t(Standing::Loading { card: 0 })) && !under_way(&t(Standing::Ready { card: 0, held: 1 })));
    }
}
