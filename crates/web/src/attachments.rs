//! What messages carry besides their text: images shown in the conversation, files to download, and voice messages
//! (played at 1× to 3× in the app's one player, from where one last stopped, with a transcript hidden by default and
//! correctable by its sender). Also the recorder that makes a voice message, which can be paused and resumed as often
//! as needed before it is sent or thrown away. It records in pieces of a second, each kept on this device as it comes
//! (`keep.rs`), so a recording cut by a reload comes back as a voice message in its place's draft; one whose message
//! box goes away waits there too.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use gloo_timers::callback::Interval;
use polybius_protocol::{Attachment, AttachmentKind, EditTranscript, Id, Message, VOICE_SPEEDS};
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::{JsFuture, spawn_local};

use crate::{
    api,
    player::{Loaded, Player},
    store::{DraftKey, Store},
};

pub fn file_url(attachment: &Attachment) -> String {
    format!("/api/files/{}", attachment.id)
}

pub fn size_text(bytes: i64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let b = bytes as f64;
    if b < 1024.0 {
        format!("{bytes} B")
    } else if b < 1024.0 * 1024.0 {
        format!("{:.0} KB", b / 1024.0)
    } else if b < 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1} MB", b / 1024.0 / 1024.0)
    } else {
        format!("{:.1} GB", b / 1024.0 / 1024.0 / 1024.0)
    }
}

fn clock_text(seconds: f64) -> String {
    let s = if seconds.is_finite() && seconds > 0.0 { seconds.round() as i64 } else { 0 };
    format!("{}:{:02}", s / 60, s % 60)
}

fn speed_text(speed: f64) -> String {
    if (speed - speed.round()).abs() < f64::EPSILON { format!("{speed:.0}×") } else { format!("{speed}×") }
}

/// A message's attachments, as the conversation shows them.
pub fn attachments_view(store: Store, message: &Message, current: ReadSignal<Option<Message>>) -> View {
    if message.attachments.is_empty() {
        return view! {};
    }
    let sender_or_admin = store.me.with_untracked(|me| me.as_ref().is_some_and(|u| u.id == message.author_id || u.is_admin));
    let place = (message.channel_id, message.author_id);
    let items = message
        .attachments
        .iter()
        .cloned()
        .map(|attachment| match attachment.kind {
            AttachmentKind::Image => picture(&attachment),
            AttachmentKind::File => file_chip(&attachment),
            AttachmentKind::Voice => voice_player(store, attachment, place, sender_or_admin, current),
        })
        .collect::<Vec<_>>();
    view! { div(class="mt-1/3 flex flex-col gap-1") { (items) } }
}

/// A picture sent with a message, opening in a tab of its own.
fn picture(attachment: &Attachment) -> View {
    let url = file_url(attachment);
    let href = url.clone();
    let name = attachment.name.clone();
    view! {
        a(href=href, target="_blank", rel="noopener", class="block w-fit") {
            img(src=url, alt=name, loading="lazy", class="max-h-72 max-w-full rounded shadow-[var(--glass-lift)]")
        }
    }
}

/// A file sent with a message: a chip with its name and size, which downloads it.
fn file_chip(attachment: &Attachment) -> View {
    let url = file_url(attachment);
    let name = attachment.name.clone();
    let download = name.clone();
    let size = size_text(attachment.size);
    view! {
        a(href=url, download=download, class="glass-chip flex w-fit max-w-full items-center gap-1 rounded-full py-1/2 pr-2 pl-1/2 transition-transform hover:-translate-y-px") {
            span(class="channel-badge h-8 w-8") { (crate::ui::icon("document-text", "h-4 w-4")) }
            span(class="truncate text-sm text-text") { (name) }
            span(class="shrink-0 text-xs text-faint") { (size) }
        }
    }
}

/// The files of someone's draft, as they will show once it is sent (a draft holds pictures and files; a voice message
/// is sent as it is recorded).
pub fn draft_files(files: Vec<Attachment>) -> View {
    if files.is_empty() {
        return view! {};
    }
    let items = files
        .iter()
        .map(|attachment| match attachment.kind {
            AttachmentKind::Image => picture(attachment),
            AttachmentKind::File | AttachmentKind::Voice => file_chip(attachment),
        })
        .collect::<Vec<_>>();
    view! { div(class="mt-1/3 flex flex-col gap-1") { (items) } }
}

/// A voice message: play and pause, a bar whose knob one drags to seek, the speed (1× to 3×), and the transcript. It
/// plays in the app's one player (`player.rs`), so it goes on while the person looks elsewhere, and it starts where they
/// last stopped (`channel` and `author` are its message's).
fn voice_player(
    store: Store,
    attachment: Attachment,
    (channel, author): (Id, Id),
    can_edit: bool,
    current: ReadSignal<Option<Message>>,
) -> View {
    let player = use_context::<Player>();
    let id = attachment.id;
    player.shown(id, channel);
    #[allow(clippy::cast_precision_loss)]
    let recorded = attachment.duration_ms.map_or(0.0, |ms| ms as f64 / 1000.0);
    // While the player holds it, what it says; else where the person stopped.
    let held = create_selector(move || player.holds(id));
    let playing = create_selector(move || held.get() && player.playing.get());
    let position = create_selector(move || if held.get() { player.position.get() } else { player.place(id) });
    let duration = create_selector(move || {
        let read = if held.get() { player.duration.get() } else { 0.0 };
        if read > 0.0 { read } else { recorded }
    });
    let chosen_speed = create_signal(player.speed_for(id));
    let speed = create_selector(move || if held.get() { player.speed.get() } else { chosen_speed.get() });
    let show_text = create_signal(false);
    let editing = create_signal(false);
    let attachment_id = attachment.id;
    // Live: a transcript that arrives (or is corrected) shows without rebuilding the player, which keeps playing.
    let transcript = create_selector(move || {
        current.with(|m| {
            m.as_ref().and_then(|m| m.attachments.iter().find(|a| a.id == attachment_id)).and_then(|a| a.transcript.clone())
        })
    });
    let draft = create_signal(String::new());

    let toggle = move |_| {
        if playing.get_untracked() {
            player.pause();
        } else {
            player.play(Loaded { attachment: id, channel, author }, duration.get_untracked(), speed.get_untracked());
        }
    };
    let next_speed = move |_| {
        let next = (speed.get_untracked() + 1) % VOICE_SPEEDS.len();
        chosen_speed.set(next);
        if held.get_untracked() {
            player.set_speed(next);
        }
    };
    // Seeking: the bar's knob follows a finger or the mouse, pressed anywhere on the bar and dragged, and the arrow keys.
    let dragging = create_signal(false);
    let seek_to = move |seconds: f64| {
        let total = duration.get_untracked();
        if total > 0.0 {
            player.seek(id, seconds.clamp(0.0, total));
        }
    };
    let seek_at = move |e: &web_sys::PointerEvent| {
        let Some(bar) = e.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) else { return };
        let rect = bar.get_bounding_client_rect();
        let fraction = ((f64::from(e.client_x()) - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
        seek_to(fraction * duration.get_untracked());
    };
    let grab = move |e: web_sys::PointerEvent| {
        if e.button() != 0 {
            return;
        }
        if let Some(bar) = e.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) {
            let _ = bar.set_pointer_capture(e.pointer_id());
        }
        dragging.set(true);
        seek_at(&e);
    };
    let drag = move |e: web_sys::PointerEvent| {
        if dragging.get_untracked() {
            seek_at(&e);
        }
    };
    let release = move |_: web_sys::PointerEvent| dragging.set(false);
    let step = move |e: web_sys::KeyboardEvent| {
        let now = position.get_untracked();
        let to = match e.key().as_str() {
            "ArrowLeft" | "ArrowDown" => now - 5.0,
            "ArrowRight" | "ArrowUp" => now + 5.0,
            "Home" => 0.0,
            "End" => duration.get_untracked(),
            _ => return,
        };
        e.prevent_default();
        seek_to(to);
    };
    let save = move |_| {
        let form = EditTranscript { transcript: draft.get_clone() };
        editing.set(false);
        spawn_local(async move {
            if let Err(e) = api::patch::<Message>(&format!("/api/attachments/{id}"), &form).await {
                store.fail(e);
            }
        });
    };
    let fraction = move || {
        let total = duration.get();
        if total > 0.0 { (position.get() / total).clamp(0.0, 1.0) } else { 0.0 }
    };
    let progress = move || format!("width: {:.1}%", fraction() * 100.0);
    let knob_at = move || format!("left: {:.1}%", fraction() * 100.0);
    let small = "btn btn-small";

    view! {
        div(class="w-full max-w-md") {
            div(class="glass-chip flex items-center gap-1 rounded-full py-1/2 pr-1/2 pl-1/2") {
                button(
                    r#type="button",
                    class="btn btn-primary btn-icon",
                    aria-label=move || if playing.get() { "Pause" } else { "Play" },
                    on:click=toggle,
                ) { (if playing.get() { crate::ui::icon("bold/pause", "h-4 w-4") } else { crate::ui::icon("bold/play", "h-4 w-4") }) }
                div(
                    class="flex h-8 min-w-0 flex-1 cursor-pointer touch-none select-none items-center",
                    role="slider",
                    tabindex="0",
                    aria-label="Position in the voice message",
                    aria-valuemin="0",
                    aria-valuemax=move || format!("{:.0}", duration.get()),
                    aria-valuenow=move || format!("{:.0}", position.get()),
                    aria-valuetext=move || clock_text(position.get()),
                    on:pointerdown=grab,
                    on:pointermove=drag,
                    on:pointerup=release,
                    on:pointercancel=release,
                    on:keydown=step,
                ) {
                    div(class="pointer-events-none relative h-1.5 w-full rounded-full bg-[var(--hover)]") {
                        div(class="absolute inset-y-0 left-0 rounded-full bg-gradient-to-r from-[var(--pulse-a)] to-[var(--pulse-b)]", style=progress)
                        div(
                            class=move || format!(
                                "absolute top-[50%] -translate-x-1/2 -translate-y-1/2 rounded-full bg-text shadow transition-[width,height] duration-150 {}",
                                if dragging.get() { "h-4 w-4" } else { "h-3 w-3" },
                            ),
                            style=knob_at,
                        )
                    }
                }
                span(class="shrink-0 text-xs tabular-nums text-muted") {
                    (format!("{} / {}", clock_text(position.get()), clock_text(duration.get())))
                }
                button(r#type="button", class="btn btn-small min-w-[3rem] tabular-nums", title="Playback speed", on:click=next_speed) {
                    (speed_text(VOICE_SPEEDS[speed.get()]))
                }
            }
            div(class="mt-1/3 flex gap-1/3 pl-1/3") {
                button(r#type="button", class=small, on:click=move |_| show_text.set(!show_text.get())) {
                    (if show_text.get() { "Hide transcript" } else { "Transcript" })
                }
            }
            (if show_text.get() {
                if editing.get() {
                    view! {
                        div(class="mt-1/3 space-y-1") {
                            textarea(class="field text-sm", rows="4", bind:value=draft)
                            div(class="flex gap-1/3") {
                                button(r#type="button", class=small, on:click=save) { "Save" }
                                button(r#type="button", class=small, on:click=move |_| editing.set(false)) { "Cancel" }
                            }
                        }
                    }
                } else {
                    let shown = transcript.get_clone();
                    view! {
                        div(class="mt-1/3 space-y-1/3") {
                            (match shown.clone() {
                                Some(text) if !text.is_empty() => view! { p(class="whitespace-pre-wrap text-sm text-text") { (text) } },
                                _ => view! { p(class="text-sm text-faint") { "No transcript yet." } },
                            })
                            (if can_edit {
                                view! { button(r#type="button", class=small, on:click=move |_| { draft.set(transcript.get_clone_untracked().unwrap_or_default()); editing.set(true); }) { "Correct it" } }
                            } else {
                                view! {}
                            })
                        }
                    }
                }
            } else {
                view! {}
            })
        }
    }
}

/// The callbacks the recorder calls, kept alive as long as the recording.
type RecorderCallbacks = (Closure<dyn FnMut(web_sys::BlobEvent)>, Closure<dyn FnMut()>);

/// How long each piece of a recording is, in milliseconds.
const PIECE_MS: i32 = 1_000;

/// How a recording ends: sent, kept in its place's draft (its message box went away), or thrown away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Send,
    Keep,
    Discard,
}

/// A recording's pieces kept on this device, until it is safe elsewhere (sent, or kept in its draft).
pub struct Pieces {
    place: DraftKey,
    id: u64,
}

impl Pieces {
    pub fn forget(&self) {
        crate::keep::forget_recording(self.place, self.id);
    }
}

thread_local! {
    /// The recordings stopping: kept until the recorder says it stopped (its callbacks must outlive the composer).
    static ENDING: RefCell<Vec<Rc<Recording>>> = const { RefCell::new(Vec::new()) };
}

/// The type the browser records in, known once recording started (Chrome reports none before), else the recorded
/// data's own, else WebM (what Chrome and Firefox record).
fn recorded_type(recorder: &web_sys::MediaRecorder, sample: Option<&web_sys::Blob>) -> String {
    Some(recorder.mime_type())
        .filter(|m| !m.is_empty())
        .or_else(|| sample.map(web_sys::Blob::type_).filter(|m| !m.is_empty()))
        .unwrap_or_else(|| "audio/webm".to_owned())
}

/// How long a recording has run, counting only the time it was not paused.
#[derive(Default)]
struct Clock {
    /// Milliseconds recorded before the current stretch.
    banked: f64,
    /// When the current stretch started (none while paused).
    since: Option<f64>,
}

impl Clock {
    fn total_ms(&self) -> f64 {
        self.banked + self.since.map_or(0.0, |since| js_sys::Date::now() - since)
    }
}

/// A recording under way.
struct Recording {
    /// Which one: its pieces are kept under it.
    id: u64,
    recorder: web_sys::MediaRecorder,
    stream: web_sys::MediaStream,
    end: Rc<Cell<End>>,
    clock: Rc<RefCell<Clock>>,
    _ticker: Interval,
    _closures: RecorderCallbacks,
}

impl Recording {
    fn pause(&self) -> bool {
        let mut clock = self.clock.borrow_mut();
        if clock.since.is_none() || self.recorder.pause().is_err() {
            return false;
        }
        clock.banked = clock.total_ms();
        clock.since = None;
        true
    }

    fn resume(&self) -> bool {
        let mut clock = self.clock.borrow_mut();
        if clock.since.is_some() || self.recorder.resume().is_err() {
            return false;
        }
        clock.since = Some(js_sys::Date::now());
        true
    }

    fn stop(self: &Rc<Self>, end: End) {
        self.end.set(end);
        ENDING.with(|ending| ending.borrow_mut().push(Rc::clone(self)));
        let _ = self.recorder.stop();
        for track in self.stream.get_tracks().iter() {
            if let Ok(track) = track.dyn_into::<web_sys::MediaStreamTrack>() {
                track.stop();
            }
        }
    }
}

/// The recorder's state, shared between the composer's buttons. When the composer goes away (another conversation is
/// opened, the thread is closed), the recording stops and waits in the place's draft, and the microphone is released.
#[derive(Clone, Copy)]
pub struct Recorder {
    session: Signal<Option<Rc<Recording>>>,
    /// Whether the microphone is being asked for (a second click then does nothing).
    starting: Signal<bool>,
    /// Seconds recorded so far (paused stretches not counted).
    pub elapsed: Signal<f64>,
    /// Whether the recording is paused.
    pub paused: Signal<bool>,
    /// Whether the recording was thrown away (or sent) while the microphone was still being asked for.
    abandoned: Signal<bool>,
}

impl Recorder {
    pub fn new() -> Self {
        let recorder = Self {
            session: create_signal(None),
            starting: create_signal(false),
            elapsed: create_signal(0.0),
            paused: create_signal(false),
            abandoned: create_signal(false),
        };
        let session = recorder.session;
        on_cleanup(move || {
            if session.is_alive()
                && let Some(recording) = session.get_clone_untracked()
            {
                recording.stop(End::Keep);
            }
        });
        recorder
    }

    /// Asks for the microphone and starts recording in `place`; `done` receives the recording, its length in
    /// milliseconds, whether it is to be sent (else kept in the draft), and its pieces kept on this device, to forget
    /// once it is safe.
    pub fn start(self, store: Store, place: DraftKey, done: impl Fn(web_sys::Blob, i64, bool, Pieces) + 'static) {
        if self.starting.get_untracked() || self.session.with_untracked(Option::is_some) {
            return;
        }
        self.starting.set(true);
        self.elapsed.set(0.0);
        self.paused.set(false);
        self.abandoned.set(false);
        spawn_local(async move {
            let result = self.begin(place, done).await.map(Rc::new);
            // The composer may be gone by now (the microphone prompt can take a while): then nothing is kept.
            if !self.session.is_alive() {
                if let Ok(recording) = result {
                    recording.stop(End::Discard);
                }
                return;
            }
            self.starting.set(false);
            match result {
                // Discarded while the microphone was asked for: it stops at once, nothing recorded.
                Ok(recording) if self.abandoned.get_untracked() => recording.stop(End::Discard),
                Ok(recording) => {
                    self.elapsed.set(0.0);
                    self.paused.set(false);
                    self.session.set(Some(recording));
                }
                Err(_) => store.notice.set(Some(
                    "The microphone is not available. Allow it for this site (it needs HTTPS) and try again.".into(),
                )),
            }
        });
    }

    async fn begin(
        self,
        place: DraftKey,
        done: impl Fn(web_sys::Blob, i64, bool, Pieces) + 'static,
    ) -> Result<Recording, JsValue> {
        let window = web_sys::window().ok_or(JsValue::NULL)?;
        let devices = window.navigator().media_devices()?;
        let constraints = web_sys::MediaStreamConstraints::new();
        constraints.set_audio(&JsValue::TRUE);
        let stream: web_sys::MediaStream =
            JsFuture::from(devices.get_user_media_with_constraints(&constraints)?).await?.dyn_into()?;
        let release = |stream: &web_sys::MediaStream| {
            for track in stream.get_tracks().iter() {
                if let Ok(track) = track.dyn_into::<web_sys::MediaStreamTrack>() {
                    track.stop();
                }
            }
        };
        let recorder = match web_sys::MediaRecorder::new_with_media_stream(&stream) {
            Ok(recorder) => recorder,
            Err(e) => {
                release(&stream);
                return Err(e);
            }
        };
        let chunks: Rc<RefCell<Vec<web_sys::Blob>>> = Rc::default();
        let end = Rc::new(Cell::new(End::Send));
        let clock = Rc::new(RefCell::new(Clock { banked: 0.0, since: Some(js_sys::Date::now()) }));
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let id = js_sys::Date::now() as u64;

        // Each piece is kept on this device as it comes, with the recording's type and length so far.
        let on_data = {
            let chunks = Rc::clone(&chunks);
            let clock = Rc::clone(&clock);
            let recorder = recorder.clone();
            Closure::<dyn FnMut(web_sys::BlobEvent)>::new(move |e: web_sys::BlobEvent| {
                let Some(data) = e.data() else { return };
                let seq = u32::try_from(chunks.borrow().len()).unwrap_or(u32::MAX);
                let mime = recorded_type(&recorder, Some(&data));
                #[allow(clippy::cast_possible_truncation)]
                let ms = clock.borrow().total_ms() as i64;
                crate::keep::keep_piece(place, id, seq, &mime, ms, &data);
                chunks.borrow_mut().push(data);
            })
        };
        let on_stop = {
            let chunks = Rc::clone(&chunks);
            let end = Rc::clone(&end);
            let clock = Rc::clone(&clock);
            let recorder = recorder.clone();
            let session = self.session;
            Closure::<dyn FnMut()>::new(move || {
                // This closure belongs to the recording being cleared: it is dropped after it returns, not now.
                let finished = ENDING.with(|ending| {
                    let mut ending = ending.borrow_mut();
                    ending.iter().position(|r| r.id == id).map(|index| ending.remove(index))
                });
                let current = if session.is_alive() {
                    let current = session.get_clone_untracked();
                    session.set(None);
                    current
                } else {
                    None
                };
                spawn_local(async move { drop((finished, current)) });
                let pieces = Pieces { place, id };
                if end.get() == End::Discard {
                    pieces.forget();
                    return;
                }
                let parts = js_sys::Array::new();
                for chunk in chunks.borrow().iter() {
                    parts.push(chunk);
                }
                let mime = recorded_type(&recorder, chunks.borrow().first());
                let options = web_sys::BlobPropertyBag::new();
                options.set_type(&mime);
                match web_sys::Blob::new_with_blob_sequence_and_options(&parts, &options) {
                    #[allow(clippy::cast_possible_truncation)]
                    Ok(blob) => done(blob, clock.borrow().total_ms() as i64, end.get() == End::Send, pieces),
                    Err(_) => pieces.forget(),
                }
            })
        };
        recorder.set_ondataavailable(Some(on_data.as_ref().unchecked_ref()));
        recorder.set_onstop(Some(on_stop.as_ref().unchecked_ref()));
        if let Err(e) = recorder.start_with_time_slice(PIECE_MS) {
            release(&stream);
            return Err(e);
        }
        let elapsed = self.elapsed;
        let ticking = Rc::clone(&clock);
        let ticker = Interval::new(250, move || {
            if elapsed.is_alive() {
                elapsed.set(ticking.borrow().total_ms() / 1000.0);
            }
        });
        Ok(Recording { id, recorder, stream, end, clock, _ticker: ticker, _closures: (on_data, on_stop) })
    }

    /// Pauses the recording (the microphone stays open), or resumes it.
    pub fn toggle_pause(&self) {
        let Some(recording) = self.session.get_clone_untracked() else { return };
        if self.paused.get_untracked() {
            if recording.resume() {
                self.paused.set(false);
            }
        } else if recording.pause() {
            self.paused.set(true);
        }
    }

    /// Whether a recording is under way (paused or not), past the microphone's asking. Not tracked.
    pub fn started(&self) -> bool {
        self.session.with_untracked(Option::is_some)
    }

    /// The recording under way is being sent with words or files (`draft`): they are kept with its pieces on this
    /// device until it is sent (`keep.rs`).
    pub fn send_with(&self, place: DraftKey, draft: &crate::store::Draft) {
        if let Some(recording) = self.session.get_clone_untracked() {
            crate::keep::send_with_recording(place, recording.id, draft);
        }
    }

    /// Whether a recording is starting (the microphone being asked for) or under way.
    pub fn busy(&self) -> bool {
        (self.starting.get() && !self.abandoned.get()) || self.session.with(Option::is_some)
    }

    /// Stops and sends (or, with `cancel`, throws the recording away). Before the recording has started (the
    /// microphone still being asked for), there is nothing to send: it will not start.
    pub fn stop(&self, cancel: bool) {
        match self.session.get_clone_untracked() {
            Some(recording) => recording.stop(if cancel { End::Discard } else { End::Send }),
            None if self.starting.get_untracked() => self.abandoned.set(true),
            None => {}
        }
    }

    pub fn elapsed_text(&self) -> String {
        clock_text(self.elapsed.get())
    }
}
