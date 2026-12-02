//! How voice messages are transcribed, in the settings (the admins): one switch, and a line saying where it stands
//! (downloading the model, loading it, ready and how much memory it holds, or why not), saved at once and read again
//! every two seconds while something is under way; the hints weighed as every transcript is decoded (words or phrases
//! to expect, one a line); and the corrections applied to every transcript (a wrong spelling, then what it should be,
//! one a line), both saved with their button.

use polybius_protocol::{Standing, Transcription, corrections_text, hints_text, parse_corrections, parse_hints};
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
        Standing::Downloading { done, total } => {
            let percent = done.saturating_mul(100).checked_div(*total).unwrap_or(0).min(100);
            trf("Downloading the model… {percent} % of {size}.", &[("percent", &percent.to_string()), ("size", &size(*total))])
        }
        Standing::Loading => tr("Loading the model…").to_owned(),
        Standing::Ready { held } => trf("Ready, holding {held} MiB of memory.", &[("held", held)]),
        Standing::Busy => trf(
            "Waiting: while {path} is there, the model is not loaded, and voice messages wait for it.",
            &[("path", &t.busy_file)],
        ),
        Standing::Failed { problem } => {
            trf("The model failed ({problem}): tried again in a minute.", &[("problem", problem)])
        }
    }
}

/// A problem with the corrections, in the language shown: the protocol's sentences (`check_corrections`, in English)
/// each matched to their own words, any other as it is.
fn correction_problem(problem: &'static str) -> &'static str {
    known_correction_problem(problem).unwrap_or(problem)
}

fn known_correction_problem(problem: &str) -> Option<&'static str> {
    Some(match problem {
        "Each line is a correction: what the model writes, then => and what it should be." => {
            tr("Each line is a correction: what the model writes, then => and what it should be.")
        }
        "500 corrections at most." => tr("500 corrections at most."),
        "Each side of a correction holds a word at least." => tr("Each side of a correction holds a word at least."),
        "Each side of a correction is 100 characters at most." => tr("Each side of a correction is 100 characters at most."),
        "Each wrong spelling is corrected once." => tr("Each wrong spelling is corrected once."),
        _ => return None,
    })
}

/// A problem with the hints, in the language shown, as for the corrections (`check_hints`).
fn hint_problem(problem: &'static str) -> &'static str {
    known_hint_problem(problem).unwrap_or(problem)
}

fn known_hint_problem(problem: &str) -> Option<&'static str> {
    Some(match problem {
        "200 hints at most." => tr("200 hints at most."),
        "Each hint holds a word at least." => tr("Each hint holds a word at least."),
        "Each hint is 100 characters at most." => tr("Each hint is 100 characters at most."),
        "Each hint is given once." => tr("Each hint is given once."),
        _ => return None,
    })
}

/// The fields of the card, as `came` numbers them: the corrections, the hints.
const CORRECTIONS: usize = 0;
const HINTS: usize = 1;

/// Whether the line may change by itself soon, and is read again.
fn under_way(t: &Transcription) -> bool {
    matches!(t.stands, Standing::Downloading { .. } | Standing::Loading | Standing::Failed { .. } | Standing::Busy)
}

/// The card.
pub fn transcription_card(store: Store) -> View {
    let info = create_signal(None::<Transcription>);
    // The corrections as written in their field, and as last saved (unchanged while they are the same).
    let corrections = create_signal(String::new());
    let saved = create_signal(String::new());
    // The hints, the same way.
    let hints = create_signal(String::new());
    let saved_hints = create_signal(String::new());
    let problem = create_signal(None::<&'static str>);
    let saving = create_signal(false);
    // (What the server keeps comes into each field, unless something not saved yet is being written there; and into
    // the field just saved (`CORRECTIONS` or `HINTS`), whatever it holds.)
    let fields = move |got: &Transcription| {
        [(corrections, saved, corrections_text(&got.corrections)), (hints, saved_hints, hints_text(&got.hints))]
    };
    let came = move |got: &Transcription, just_saved: Option<usize>| {
        for (index, (field, kept, text)) in fields(got).into_iter().enumerate() {
            if just_saved == Some(index) || field.get_clone_untracked() == kept.get_clone_untracked() {
                field.set(text.clone());
            }
            kept.set(text);
        }
    };
    // Read again, every two seconds while something is under way.
    let read = move || {
        spawn_local(async move {
            loop {
                match api::get::<Transcription>("/api/transcription").await {
                    Ok(got) if info.is_alive() => {
                        let again = under_way(&got);
                        came(&got, None);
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
                    // (The model follows in a moment.)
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
    let differs = |field: Signal<String>, kept: Signal<String>| field.with(|now| kept.with(|kept| now.trim() != kept.trim()));
    let save = move |_| {
        problem.set(None);
        // (Each field that changed, both checked before either is sent.)
        let new_hints = match differs(hints, saved_hints).then(|| parse_hints(&hints.get_clone_untracked())).transpose() {
            Ok(list) => list,
            Err(why) => {
                problem.set(Some(hint_problem(why)));
                return;
            }
        };
        let new_corrections =
            match differs(corrections, saved).then(|| parse_corrections(&corrections.get_clone_untracked())).transpose() {
                Ok(list) => list,
                Err(why) => {
                    problem.set(Some(correction_problem(why)));
                    return;
                }
            };
        saving.set(true);
        spawn_local(async move {
            // (The hints first: once kept, they are shown as kept, whatever then becomes of the corrections.)
            let mut failed = None;
            if let Some(list) = new_hints {
                match api::put::<Transcription>("/api/transcription/hints", &list).await {
                    Ok(got) if info.is_alive() => {
                        came(&got, Some(HINTS));
                        info.set(Some(got));
                    }
                    Ok(_) => return,
                    Err(e) => failed = Some(e),
                }
            }
            if let Some(list) = new_corrections
                && failed.is_none()
            {
                match api::put::<Transcription>("/api/transcription/corrections", &list).await {
                    Ok(got) if info.is_alive() => {
                        came(&got, Some(CORRECTIONS));
                        info.set(Some(got));
                    }
                    Ok(_) => return,
                    Err(e) => failed = Some(e),
                }
            }
            if !info.is_alive() {
                return;
            }
            saving.set(false);
            if let Some(e) = failed {
                store.fail(e);
            }
        });
    };
    let changed = create_memo(move || differs(corrections, saved) || differs(hints, saved_hints));
    let content = view! {
        div(class="space-y-1") {
            div(class="setting-row") {
                span {
                    span(class="block") { (tr("Transcribe speech")) }
                    span(class="block text-xs text-faint") {
                        (tr("Voice messages get their transcript as they arrive. Agents transcribe audio and video files when asked, and Polybius keeps nothing of those: the text is theirs to write where it is needed."))
                    }
                    span(class="block text-xs text-faint") {
                        (tr("Parakeet Redux, on the server's processor: no recording leaves the server."))
                    }
                }
                (crate::ui::switch(move || info.with(|i| i.as_ref().is_some_and(|i| i.on)), set, tr("Transcribe speech")))
            }
            (move || match info.get_clone() {
                None => view! { p(class="hint") { (tr("Looking…")) } },
                Some(t) => view! { p(class="text-sm text-muted") { (standing(&t)) } },
            })
            label(class="block") {
                span(class="label") { (tr("Hints")) }
                textarea(
                    class="field font-mono text-xs",
                    rows="4",
                    "spellcheck"="false",
                    autocapitalize="off",
                    placeholder="Polybius",
                    bind:value=hints,
                )
                p(class="hint") {
                    (tr("One a line: a word or phrase to expect (a name, a product, jargon, a number as it is written). The model leans towards them as it hears, whatever their case."))
                }
            }
            label(class="block") {
                span(class="label") { (tr("Corrections")) }
                textarea(
                    class="field font-mono text-xs",
                    rows="4",
                    "spellcheck"="false",
                    autocapitalize="off",
                    placeholder="Polybus => Polybius",
                    bind:value=corrections,
                )
                p(class="hint") {
                    (tr("One a line: what the model writes wrongly, then => and what it should be (a name it does not know, say). Applied to every transcript as it is made, whole words whatever their case."))
                }
            }
            (move || match problem.get() {
                Some(why) => view! { p(class="hint text-record") { (why) } },
                None => view! {},
            })
            div(class="flex justify-end") {
                button(r#type="button", class="btn btn-primary", disabled=move || !changed.get() || saving.get(), on:click=save) {
                    (tr("Save"))
                }
            }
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
    fn every_problem_with_the_corrections_has_its_words() {
        // The protocol's sentences, each matched (a sentence it changes would show untranslated).
        let long = "x".repeat(101);
        let many: String = (0..501).map(|i| format!("w{i} => r\n")).collect();
        for text in ["Bo", "Bo => ", &format!("Bo => {long}"), "Bo => Beau\nbo => Bow", &many] {
            let problem = parse_corrections(text).unwrap_err();
            assert_eq!(known_correction_problem(problem), Some(problem), "{problem:?}");
        }
        assert_eq!(parse_corrections("\n Polybus => Polybius \n\n").unwrap().len(), 1);
    }

    #[test]
    fn every_problem_with_the_hints_has_its_words() {
        let long = "x".repeat(101);
        let many: String = (0..201).map(|i| format!("w{i}\n")).collect();
        for text in ["...", &long, "Bo Cy\nbo  cy", &many] {
            let problem = parse_hints(text).unwrap_err();
            assert_eq!(known_hint_problem(problem), Some(problem), "{problem:?}");
        }
        assert_eq!(parse_hints("\n Polybius \n\n100 000\nL’homme\n").unwrap(), ["Polybius", "100 000", "L'homme"]);
    }

    #[test]
    fn where_it_stands() {
        let t = |stands| Transcription { on: true, stands, busy_file: "/data/busy.marker".into(), ..Transcription::default() };
        assert!(standing(&t(Standing::Off)).starts_with("Off: voice messages arrive without"));
        assert_eq!(
            standing(&t(Standing::Downloading { done: 809_000_000, total: 1_618_000_000 })),
            "Downloading the model… 50 % of 1.5 GB."
        );
        assert_eq!(standing(&t(Standing::Ready { held: 900 })), "Ready, holding 900 MiB of memory.");
        assert!(standing(&t(Standing::Busy)).contains("/data/busy.marker"));
        assert!(under_way(&t(Standing::Loading)) && !under_way(&t(Standing::Ready { held: 1 })));
    }
}
