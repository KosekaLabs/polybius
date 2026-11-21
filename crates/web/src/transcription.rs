//! How voice messages are transcribed, in the settings (the admins): the speech-to-text model the server runs (Whisper:
//! off, tiny, base or small), with what it stands at (downloading, on the disk, in memory) and the last problem; and the
//! graphics card: whether it may be used, the file whose presence keeps it off the card, and where the last voice
//! message was transcribed. Saved at once; while a model downloads, its progress is read again every two seconds.

use polybius_protocol::{CardUse, SpeechModel, Transcription, TranscriptionCard};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{tr, trf},
    store::Store,
    ui::icon,
};

/// A model's name, as the choice says it.
fn model_name(model: SpeechModel) -> &'static str {
    match model {
        SpeechModel::Off => tr("Off"),
        SpeechModel::Tiny => tr("Tiny"),
        SpeechModel::Base => tr("Base"),
        SpeechModel::Small => tr("Small"),
        SpeechModel::Medium => tr("Medium"),
        SpeechModel::Turbo => tr("Large (Turbo)"),
    }
}

/// What the chosen model stands at, in words.
fn standing(t: &Transcription) -> String {
    if t.command {
        return tr("A command of the server's transcribes voice messages (POLYBIUS_TRANSCRIBE): the model here is not used.")
            .to_owned();
    }
    let size = |bytes: u64| crate::attachments::size_text(i64::try_from(bytes).unwrap_or(i64::MAX));
    match (t.model, t.downloading) {
        (SpeechModel::Off, _) => tr("Voice messages arrive without a transcript; their senders can write one.").to_owned(),
        (_, Some((model, done, total))) if model == t.model => {
            let percent = done.saturating_mul(100).checked_div(total).unwrap_or(0).min(100);
            trf("Downloading… {percent} % of {size}.", &[("percent", &percent.to_string()), ("size", &size(total))])
        }
        (model, _) if t.loaded == Some(model) => tr("Ready, in memory.").to_owned(),
        (model, _) if t.downloaded.contains(&model) => {
            tr("On the server: it loads with the next voice message, and stays in memory.").to_owned()
        }
        (model, _) => trf("Not downloaded yet ({size}).", &[("size", &size(model.size()))]),
    }
}

/// Where the last voice message was transcribed, in words.
fn card_words(card: &TranscriptionCard) -> String {
    if !card.built {
        return tr("This server's Polybius was built without CUDA: voice messages are transcribed on the processor.")
            .to_owned();
    }
    match &card.last {
        None => tr("No voice message has been transcribed since the server started.").to_owned(),
        Some(CardUse::Card) => tr("The last voice message was transcribed on the graphics card.").to_owned(),
        Some(CardUse::Off) => {
            tr("The last voice message was transcribed on the processor: the graphics card is off.").to_owned()
        }
        Some(CardUse::Busy) => {
            tr("The last voice message was transcribed on the processor: the busy file was there.").to_owned()
        }
        Some(CardUse::Memory { free, need }) => trf(
            "The last voice message was transcribed on the processor: the graphics card had {free} MiB free, {need} needed.",
            &[("free", free), ("need", need)],
        ),
        Some(CardUse::NoCard) => {
            tr("The last voice message was transcribed on the processor: no graphics card answered.").to_owned()
        }
        Some(CardUse::Failed { problem }) => trf(
            "The last voice message was transcribed on the processor: the graphics card failed ({problem}).",
            &[("problem", problem)],
        ),
    }
}

/// The card.
pub fn transcription_card(store: Store) -> View {
    let info = create_signal(None::<Transcription>);
    // Read again, every two seconds while a download is under way.
    let read = move || {
        spawn_local(async move {
            loop {
                match api::get::<Transcription>("/api/transcription").await {
                    Ok(got) if info.is_alive() => {
                        let downloading = got.downloading.is_some();
                        info.set(Some(got));
                        if !downloading {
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
    let pick = move |model: SpeechModel| {
        let Some(before) = info.get_clone_untracked() else { return };
        if before.model == model {
            return;
        }
        info.set(Some(Transcription { model, ..before.clone() }));
        spawn_local(async move {
            match api::put::<Transcription>("/api/transcription", &Transcription { model, ..Transcription::default() }).await {
                Ok(_) if info.is_alive() => read(),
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
    // The graphics card's choices, saved as they change (the model sent as it is).
    let set_card = move |change: &dyn Fn(&mut TranscriptionCard)| {
        let Some(before) = info.get_clone_untracked() else { return };
        let Some(mut card) = before.card.clone() else { return };
        change(&mut card);
        if before.card.as_ref() == Some(&card) {
            return;
        }
        info.set(Some(Transcription { card: Some(card.clone()), ..before.clone() }));
        let form = Transcription { model: before.model, card: Some(card), ..Transcription::default() };
        spawn_local(async move {
            match api::put::<Transcription>("/api/transcription", &form).await {
                Ok(got) if info.is_alive() => info.set(Some(got)),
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
    let busy_file = create_signal(String::new());
    create_effect(move || {
        if let Some(file) = info.with(|i| i.as_ref().and_then(|i| i.card.as_ref()).map(|c| c.busy_file.clone())) {
            busy_file.set(file);
        }
    });
    let save_busy_file = move || {
        let file = busy_file.get_clone_untracked().trim().to_owned();
        set_card(&|card| card.busy_file.clone_from(&file));
    };
    let card_rows = move || {
        let Some(card) = info.with(|i| i.as_ref().and_then(|i| i.card.clone())) else { return view! {} };
        if !card.built {
            return view! { p(class="text-sm text-muted") { (card_words(&card)) } };
        }
        let switch = crate::ui::switch(
            move || info.with(|i| i.as_ref().and_then(|i| i.card.as_ref()).is_some_and(|c| c.on)),
            move |on| set_card(&|card| card.on = on),
            tr("Use the graphics card"),
        );
        view! {
            ul(class="divide-y divide-border") {
                li(class="setting-row py-1/2") {
                    span {
                        span(class="block") { (tr("Use the graphics card")) }
                        span(class="block text-xs text-faint") {
                            (tr("Many times faster. Each voice message takes it only while it is transcribed, and only when the model leaves 1.2 GB free beside it; else the processor does."))
                        }
                    }
                    (switch)
                }
                li(class="py-1/2 space-y-1/2") {
                    span {
                        span(class="block") { (tr("Busy file")) }
                        span(class="block text-xs text-faint") {
                            (tr("A path on the server: while this file is there, voice messages stay off the graphics card (a training's marker, say). If it names a process (a line `pid` and its number), it counts only while that process runs."))
                        }
                    }
                    input(
                        class="field font-mono text-sm",
                        aria-label=tr("Busy file"),
                        placeholder=tr("None"),
                        autocapitalize="off",
                        autocomplete="off",
                        bind:value=busy_file,
                        on:change=move |_| save_busy_file(),
                    )
                }
            }
            p(class="text-sm text-muted") { (card_words(&card)) }
        }
    };
    let options = SpeechModel::ALL.into_iter().map(|m| (m, model_name(m).to_owned())).collect::<Vec<_>>();
    let content = view! {
        div(class="space-y-1") {
            (crate::ui::choice(options.clone(), move || info.with(|i| i.as_ref().map(|i| i.model)), pick, "", tr("Model"), tr("Model")))
            p(class="hint") {
                (tr("Whisper, run on the server itself, so no recording leaves it. Tiny is the fastest; each size after it is slower and more accurate, Large (Turbo) the most accurate (French included), Medium slower than it and less accurate. A model is downloaded once from Hugging Face, then kept in memory while voice messages come, and let go of after a quarter of an hour without one."))
            }
            (move || match info.get_clone() {
                None => view! { p(class="hint") { (tr("Looking…")) } },
                Some(t) => {
                    let problem = t.problem.clone().map(|p| view! {
                        p(class="merge-note conflict") { (icon("danger-triangle", "h-4 w-4 shrink-0")) (p) }
                    }).unwrap_or_default();
                    view! {
                        p(class="text-sm text-muted") { (standing(&t)) }
                        (problem)
                    }
                }
            })
            (card_rows)
        }
    };
    crate::settings::card(tr("Transcription"), tr("How voice messages get their transcripts."), content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_model_stands_at() {
        let t = |model, downloaded: Vec<SpeechModel>, loaded, downloading| Transcription {
            model,
            downloaded,
            loaded,
            downloading,
            ..Transcription::default()
        };
        use SpeechModel::*;
        assert!(standing(&t(Off, vec![], None, None)).starts_with("Voice messages arrive without"));
        assert_eq!(standing(&t(Base, vec![], None, Some((Base, 145_000_000, 290_000_000)))), "Downloading… 50 % of 276.6 MB.");
        assert_eq!(standing(&t(Base, vec![Base], Some(Base), None)), "Ready, in memory.");
        assert!(standing(&t(Small, vec![Base, Small], Some(Base), None)).starts_with("On the server"));
        assert!(standing(&t(Small, vec![], None, None)).starts_with("Not downloaded yet"));
        let command = Transcription { command: true, ..t(Base, vec![], None, None) };
        assert!(standing(&command).starts_with("A command of the server's"));
    }
}
