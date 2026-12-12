//! What an agent asks people for: the new versions of an `AGENTS.md` it proposes (the workspace's, or a channel's), its
//! commits attributed to someone else, which Polybius holds for the heads, and the questions it asks with answers to
//! pick; and, as they were decided, the cards of what it no longer asks (what it asked to do as it worked under a
//! permission mode, a read of a terminal). Their cards are only in the direct conversations between the agent and each
//! person it asks, where that person approves, denies or answers them (`access`), and then say who did, and when. A
//! card never expires: it waits at the end of the conversation, above the message box, until someone it waits for
//! decides it, and every copy of it changes as soon as one does. (Cards from before that rule may say they expired:
//! they stay so.)

use std::{cell::RefCell, collections::HashMap};

use polybius_protocol::{AnswerQuestions, Decide, HeldCommits, Id, OutdatedReason, PermissionRequest, PickAnswers, TerminalRead};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{Language, plural, pluralf, tr, trf},
    pulls::card_head,
    store::Store,
    ui::icon,
};

/// A request's card (it looks like a pull request's): what the agent wants to do, Approve and Deny for whoever may
/// decide (the workspace's `AGENTS.md` or held commits: the heads; a channel's `AGENTS.md`: its leads and the heads) for
/// as long as it waits, and whom it waits for; then who decided, and when. `author`: the agent who asks (the card's
/// message's author).
pub fn card(store: Store, request: PermissionRequest, author: Id) -> View {
    let id = request.id;
    let me = store.me.with_untracked(Clone::clone);
    // (A proposal for an `AGENTS.md`, shown as its diff: its cards from before kinds were said tell it by their tool,
    // and those from before heads say `admin`.)
    let proposal = matches!(request.kind.as_str(), "instructions" | "channel-instructions")
        || (request.terminal.is_none()
            && request.authorship.is_none()
            && (request.deciders == "admin" || request.tool == "AGENTS.md"));
    let leads = request.deciders == "leads";
    let pending = request.state == "pending";
    // (The server says whether the person it is shown to may decide it: the people it waits on, and the heads for
    // what is theirs. An agent never decides.)
    let may_decide = pending && request.may_decide && me.as_ref().is_some_and(|u| !u.is_agent);
    if request.kind == "questions" {
        return questions_card(store, request, may_decide);
    }
    let busy = create_signal(false);
    let decide = move |allow: bool| {
        busy.set(true);
        spawn_local(async move {
            let decided = api::post::<PermissionRequest>(&format!("/api/agent/requests/{id}"), &Decide { allow }).await;
            if busy.is_alive() {
                busy.set(false);
            }
            // (Everyone else's cards change when they are told; this page's at once.)
            match decided {
                Ok(request) => store.card_decided(&request),
                Err(e) => store.fail(e),
            }
        });
    };
    let (class, state_icon, state) = state_tag(&request.state);
    let buttons = if may_decide {
        view! {
            div(class="flex flex-wrap gap-1/2") {
                button(r#type="button", class="btn btn-small btn-primary", disabled=move || busy.get(), on:click=move |_| decide(true)) {
                    (icon("check-circle", "h-4 w-4")) (tr("Approve"))
                }
                button(r#type="button", class="btn btn-small btn-glass", disabled=move || busy.get(), on:click=move |_| decide(false)) {
                    (icon("close-circle", "h-4 w-4")) (tr("Deny"))
                }
            }
        }
    } else if request.state == "replaced"
        && let Some(newer) = request.replaced_by
    {
        view! {
            div(class="flex flex-wrap gap-1/2") {
                (crate::ui::go_there(tr("Open the newer proposal"), move || store.go_to_message(newer)))
            }
        }
    } else {
        view! {}
    };
    let state_tag = view! { span(class=class) { (icon(state_icon, "h-3.5 w-3.5")) (state) } };
    if let Some(read) = request.terminal.clone() {
        return terminal_card(store, &request, read, author, state_tag);
    }
    if let Some(held) = request.authorship.clone() {
        return held_card(store, &request, held, author, state_tag, buttons, leads);
    }
    let file = &request.tool;
    let (by, when) = decided_words(&request);
    let said = match request.state.as_str() {
        "allowed" if proposal => {
            trf("Approved by {name}{when}: {file} is updated.", &[("name", &by), ("when", &when), ("file", file)])
        }
        "denied" if proposal => {
            trf("Denied by {name}{when}: {file} stays as it was.", &[("name", &by), ("when", &when), ("file", file)])
        }
        "withdrawn" if proposal => {
            trf("Withdrawn by {name}{when}: {file} stays as it was.", &[("name", &by), ("when", &when), ("file", file)])
        }
        // (Cards from before requests waited until someone decided: they expired.)
        "expired" if proposal => trf("Nobody answered in time: {file} stays as it was.", &[("file", file)]),
        "outdated" if proposal => outdated_words(&request, || {
            trf("{file} changed since this was proposed, and the two clash, so nothing was written.", &[("file", file)])
        }),
        "outdated" => outdated_words(&request, retired_words),
        "replaced" if request.replaced_by_clashed => {
            trf("Replaced by a newer proposal for {file}; where the two clashed, the newer one stands.", &[("file", file)])
        }
        "replaced" => trf("Replaced by a newer proposal for {file}, which carries its changes.", &[("file", file)]),
        "expired" => tr("Nobody answered in time, so it was not allowed.").to_owned(),
        _ => settled_by(&request).unwrap_or_else(|| waiting_for(&request, leads)),
    };
    // A proposal reads as its diff; anything else, exactly as it would have run.
    let what = if request.summary.is_empty() {
        view! {}
    } else if proposal {
        let longest = request.summary.split(|c| c != '`').map(str::len).max().unwrap_or(0);
        let fence = "`".repeat(longest.max(2) + 1);
        let html = crate::markdown::render(&format!("{fence}diff\n{}{fence}\n", request.summary), &[], None);
        view! { div(class="message-body max-h-96 overflow-y-auto text-sm text-text", dangerously_set_inner_html=html) }
    } else {
        let summary = request.summary.clone();
        view! { div(class="message-body") { pre(class="max-h-60") { code { (summary) } } } }
    };
    let replaced_note = if proposal && request.replaces_waiting {
        let note = if request.replaced_clashed {
            tr("Replaces an earlier waiting proposal for this file; where the two clashed, this one stands.")
        } else {
            tr("Replaces an earlier waiting proposal for this file and carries its changes.")
        };
        view! {
            p(class="flex items-start gap-1/2 text-xs text-muted") {
                (icon("refresh-circle", "mt-px h-3.5 w-3.5 flex-none")) span { (note) }
            }
        }
    } else {
        view! {}
    };
    let tool = request.tool.clone();
    let head = card_head(request.action.clone(), state_tag);
    view! {
        div(class="pull-card") {
            (head)
            (replaced_note)
            (what)
            p(class="text-sm text-muted") { (said) " " span(class="text-xs text-faint") { "(" (tool) ")" } }
            (buttons)
        }
    }
}

/// Who decided or answered a request, and when, as every kind of card says it: their name (`someone` when it is not
/// known), and ` at 14:05` (it opens with its space), or nothing.
fn decided_words(request: &PermissionRequest) -> (String, String) {
    let by = request.decided_by.clone().unwrap_or_else(|| tr("someone").to_owned());
    let when = request.decided_at.map(|at| format!(" {}", crate::reads::when(at))).unwrap_or_default();
    (by, when)
}

/// Why a request no longer applies, as every kind of card says it: `changed`, the card's own sentence for what it is
/// about having changed since.
fn outdated_words(request: &PermissionRequest, changed: impl FnOnce() -> String) -> String {
    match request.outdated_reason {
        OutdatedReason::Changed => changed(),
        OutdatedReason::Retired => retired_words(),
        OutdatedReason::ChannelDeleted => tr("The channel it is about was deleted, so nothing came of it.").to_owned(),
        OutdatedReason::NoOneLeft => tr("No one is left who could decide it, so nothing came of it.").to_owned(),
    }
}

/// What a card of a kind agents no longer ask for says.
fn retired_words() -> String {
    tr("Retired: agents no longer ask for this, so nothing was done.").to_owned()
}

/// A request's state as every kind of card tags it: its class, its icon and its word. A copy someone replied to in its
/// thread stays, saying it is withdrawn, when its request is withdrawn (the others leave their conversations).
fn state_tag(state: &str) -> (&'static str, &'static str, &'static str) {
    match state {
        "allowed" => ("pull-state merged", "check-circle", tr("Approved")),
        "answered" => ("pull-state merged", "check-circle", tr("Answered")),
        "denied" => ("pull-state closed", "close-circle", tr("Denied")),
        "expired" => ("pull-state closed", "clock-circle", tr("Expired")),
        "outdated" => ("pull-state closed", "clock-circle", tr("Outdated")),
        "replaced" => ("pull-state closed", "refresh-circle", tr("Replaced")),
        "withdrawn" => ("pull-state closed", "undo-left", tr("Withdrawn")),
        _ => ("pull-state open", "shield-keyhole-minimalistic", tr("Waiting")),
    }
}

/// Who settled a request, and when, as every kind of card says it when it says no more: `None` while it waits, and for
/// a state whose card has its own sentence.
fn settled_by(request: &PermissionRequest) -> Option<String> {
    let (by, when) = decided_words(request);
    let values: [(&str, &dyn std::fmt::Display); 2] = [("name", &by), ("when", &when)];
    Some(match request.state.as_str() {
        "allowed" => trf("Approved by {name}{when}.", &values),
        "denied" => trf("Denied by {name}{when}.", &values),
        "answered" => trf("Answered by {name}{when}.", &values),
        "withdrawn" => trf("Withdrawn by {name}{when}.", &values),
        _ => return None,
    })
}

/// Whom a waiting request waits for, as every kind of card says it: the people it is shown to (each in their direct
/// conversation with the agent: "you" to the one reading, when it waits on them alone), or, on cards from before those
/// were said, who may decide.
fn waiting_for(request: &PermissionRequest, leads: bool) -> String {
    match request.targets.as_slice() {
        [] if leads => tr("Waiting for one of the channel's leads, or a head. It stays open until one decides.").to_owned(),
        [] => tr("Waiting for a head. It stays open until one decides.").to_owned(),
        [_] if request.waits_on_you => {
            tr("Waiting for you. It stays here, at the end of the conversation, until it is decided.").to_owned()
        }
        [one] => trf(
            "Waiting for {name}. It stays here, at the end of the conversation, until it is decided.",
            &[("name", one)],
        ),
        targets => trf(
            "Waiting for {names}. It stays here, at the end of the conversation, until one of them decides, for all.",
            &[("names", &names_in_words(targets))],
        ),
    }
}

/// A pick on a questions card on its way to the server, by its request and question: what was picked last, whether a
/// pick is being sent, and whether another was made meanwhile. One pick of a question is sent at a time, the latest
/// once the one on its way is taken, so that quick clicks reach the server in their order; and the card, made again
/// each time a copy of it changes (another person's pick, the server's echo of this one), shows what was picked here.
#[derive(Default)]
struct Unsent {
    picked: Vec<u32>,
    sending: bool,
    again: bool,
    /// The answers were sent from here after it was picked: carrying every pick, they make what this pick meets no
    /// longer matter (a refusal for being answered already included), unless another is picked after them (the
    /// answers refused, say).
    answered: bool,
}

thread_local! {
    static UNSENT: RefCell<HashMap<(Id, u32), Unsent>> = RefCell::new(HashMap::new());
}

/// What was picked here for a question and not yet taken by the server, if anything.
fn unsent(request: Id, question: u32) -> Option<Vec<u32>> {
    UNSENT.with(|u| u.borrow().get(&(request, question)).map(|e| e.picked.clone()))
}

/// Keeps a pick, and sends it unless one of the same question is on its way (it is sent once that one is taken).
fn keep_pick(store: Store, request: Id, question: u32, picked: Vec<u32>) {
    let send_now = UNSENT.with(|u| {
        let mut u = u.borrow_mut();
        let entry = u.entry((request, question)).or_default();
        entry.picked = picked;
        entry.again = entry.sending;
        entry.answered = false;
        !entry.sending
    });
    if send_now {
        send_pick(store, request, question);
    }
}

/// Sends the latest pick of a question, then the one made meanwhile, if any.
fn send_pick(store: Store, request: Id, question: u32) {
    let Some(picked) = UNSENT.with(|u| {
        let mut u = u.borrow_mut();
        let entry = u.get_mut(&(request, question))?;
        entry.sending = true;
        entry.again = false;
        Some(entry.picked.clone())
    }) else {
        return;
    };
    spawn_local(async move {
        let body = PickAnswers { question, picked };
        let sent = api::put::<PermissionRequest>(&format!("/api/agent/requests/{request}/picked"), &body).await;
        let (again, answered) = UNSENT.with(|u| {
            let mut u = u.borrow_mut();
            let Some(entry) = u.get(&(request, question)) else { return (false, true) };
            let seen = (entry.again, entry.answered);
            if !entry.again {
                u.remove(&(request, question));
            }
            seen
        });
        if let Err(e) = sent
            && !answered
        {
            store.fail(e);
        }
        // (A pick made meanwhile goes, even after a failure: it carries the whole of the question's picks.)
        if again {
            send_pick(store, request, question);
        }
    });
}

/// An agent's questions (or suggestions), each with its prepared answers: whoever it waits on picks theirs (kept as
/// they go, on every device, until they send them), then sends them all at once; the first to send answers for
/// everyone it was asked of, and every copy then shows who answered, and what.
fn questions_card(store: Store, request: PermissionRequest, may_answer: bool) -> View {
    let id = request.id;
    // (What this device picked and the server has not taken yet shows over what the server last said.)
    let picked = create_signal(
        request
            .questions
            .iter()
            .enumerate()
            .map(|(at, q)| unsent(id, at as u32).unwrap_or_else(|| q.picked.clone()))
            .collect::<Vec<Vec<u32>>>(),
    );
    let busy = create_signal(false);
    let pick = move |question: usize, choice: u32, multiple: bool| {
        let mut now = picked.get_clone_untracked();
        let Some(chosen) = now.get_mut(question) else { return };
        if multiple {
            if let Some(at) = chosen.iter().position(|c| *c == choice) {
                chosen.remove(at);
            } else {
                chosen.push(choice);
                chosen.sort_unstable();
            }
        } else {
            *chosen = vec![choice];
        }
        let chosen = chosen.clone();
        picked.set(now);
        keep_pick(store, id, question as u32, chosen);
    };
    let complete = move || picked.with(|p| p.iter().all(|chosen| !chosen.is_empty()));
    let send = move |_| {
        busy.set(true);
        // (The answers carry every pick: what a pick on its way meets is not shown after them. A pick waiting behind
        // it still goes, so that none is lost if the answers fail; and it stays known until it is taken, so that a
        // pick made after a failed answer waits its turn behind it.)
        UNSENT.with(|u| {
            let mut u = u.borrow_mut();
            u.retain(|(request, _), e| *request != id || e.sending);
            for ((request, _), entry) in u.iter_mut() {
                if *request == id {
                    entry.answered = true;
                }
            }
        });
        let body = AnswerQuestions { answers: picked.get_clone_untracked() };
        spawn_local(async move {
            let answered = api::post::<PermissionRequest>(&format!("/api/agent/requests/{id}/answer"), &body).await;
            if busy.is_alive() {
                busy.set(false);
            }
            match answered {
                Ok(request) => store.card_decided(&request),
                Err(e) => store.fail(e),
            }
        });
    };
    let (class, state_icon, state) = state_tag(&request.state);
    let questions = request
        .questions
        .iter()
        .enumerate()
        .map(|(at, question)| {
            let multiple = question.multiple;
            let recommended = question.recommended.clone();
            let hint = if multiple { tr("Pick any that apply.") } else { tr("Pick one.") };
            let choices = question
                .choices
                .iter()
                .enumerate()
                .map(|(n, words)| {
                    let n = n as u32;
                    let on = move || picked.with(|p| p.get(at).is_some_and(|chosen| chosen.contains(&n)));
                    let glyph = move || match (multiple, on()) {
                        (true, true) => "check-square",
                        (true, false) => "stop",
                        (false, true) => "record-circle",
                        (false, false) => "record",
                    };
                    let words = words.clone();
                    let mark = if recommended.contains(&n) {
                        view! { span(class="pull-state open") { (icon("star", "h-3.5 w-3.5")) (tr("Recommended")) } }
                    } else {
                        view! {}
                    };
                    view! {
                        button(
                            r#type="button",
                            class="btn btn-small btn-glass btn-option btn-toggle",
                            aria-pressed=move || on().to_string(),
                            disabled=move || !may_answer || busy.get(),
                            on:click=move |_| pick(at, n, multiple),
                        ) {
                            (move || icon(glyph(), "h-4 w-4 flex-none"))
                            span(class="min-w-0") { (words.clone()) }
                            (mark)
                        }
                    }
                })
                .collect::<Vec<_>>();
            let choices = View::from(choices);
            let text = question.text.clone();
            view! {
                div(class="request-question") {
                    p(class="text-sm font-medium text-text") { (text) }
                    (if may_answer { view! { p(class="text-xs text-muted") { (hint) } } } else { view! {} })
                    div(class="answer-choices") { (choices) }
                }
            }
        })
        .collect::<Vec<_>>();
    let questions = View::from(questions);
    let said = settled_by(&request).unwrap_or_else(|| waiting_for(&request, false));
    let foot = if may_answer {
        view! {
            div(class="flex flex-wrap items-center gap-1/2") {
                button(
                    r#type="button",
                    class="btn btn-small btn-primary",
                    disabled=move || busy.get() || !complete(),
                    on:click=send,
                ) {
                    (icon("check-circle", "h-4 w-4")) (tr("Send the answers"))
                }
            }
        }
    } else {
        view! {}
    };
    let state_tag = view! { span(class=class) { (icon(state_icon, "h-3.5 w-3.5")) (state) } };
    let head = card_head(request.action.clone(), state_tag);
    view! {
        div(class="pull-card") {
            (head)
            (questions)
            p(class="text-sm text-muted") { (said) }
            (foot)
        }
    }
}

/// A number as a sentence writes it in the language shown: `2,000` (`2 000` in French, with a narrow no-break space).
fn grouped(n: u32) -> String {
    let separator = match crate::i18n::current() {
        Language::English => ',',
        Language::French => '\u{202f}',
    };
    let digits = n.to_string();
    let mut out = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(separator);
        }
        out.push(digit);
    }
    out
}

/// A request to read one of the server's terminals, from when agents asked for those (an agent reads them now as an
/// admin lets it, with no card): the agent asking to read a terminal, why, which terminal and how many of its last
/// lines, and what was decided, and when.
fn terminal_card(store: Store, request: &PermissionRequest, read: TerminalRead, author: Id, state_tag: View) -> View {
    let agent = store
        .users
        .with_untracked(|users| users.iter().find(|u| u.id == author).map(|u| u.display_name.clone()))
        .unwrap_or_else(|| tr("The agent").to_owned());
    let title = trf("{name} asks to read a terminal on the server", &[("name", &agent)]);
    let lines = pluralf(read.lines, "Last line", "Last {count} lines", &[("count", &grouped(read.lines))]);
    let (by, when) = decided_words(request);
    let said = match request.state.as_str() {
        "allowed" => trf("Approved by {name}{when}, for one read-only snapshot.", &[("name", &by), ("when", &when)]),
        "denied" => trf("Denied by {name}{when}: nothing was read.", &[("name", &by), ("when", &when)]),
        // (Cards from before requests waited until someone decided: they expired.)
        "expired" => trf("Expired{when} without an answer: nothing was read.", &[("when", &when)]),
        _ => retired_words(),
    };
    let reason = request.summary.clone();
    let session = read.session;
    // (An ended terminal's: what it showed last, kept until an admin deletes it.)
    let ended = if read.ended {
        view! { span(class="text-faint") { (tr("ended")) } }
    } else {
        view! {}
    };
    let head = card_head(title, state_tag);
    view! {
        div(class="pull-card") {
            (head)
            p(class="whitespace-pre-wrap break-words text-sm text-text") { (reason) }
            div(class="flex flex-wrap gap-1/2") {
                span(class="request-fact") { (icon("programming", "h-3.5 w-3.5")) (session) (ended) }
                span(class="request-fact") { (icon("list", "h-3.5 w-3.5")) (lines) }
            }
            p(class="text-sm text-muted") { (said) }
        }
    }
}

/// Commits the agent made that are attributed to someone else than whom it worked for (or itself), which Polybius holds
/// on a branch of their own: whom they are attributed to, where and for whom, each commit (short hash, subject, author,
/// and committer when it is not the agent), and while it waits a warning of what approving does; Approve and Deny for
/// a head, then what was decided, when, and where they went.
fn held_card(
    store: Store,
    request: &PermissionRequest,
    held: HeldCommits,
    author: Id,
    state_tag: View,
    buttons: View,
    leads: bool,
) -> View {
    let agent = store
        .users
        .with_untracked(|users| users.iter().find(|u| u.id == author).map(|u| u.display_name.clone()))
        .unwrap_or_else(|| tr("The agent").to_owned());
    let n = held.commits.len() + held.more as usize;
    // Attributed to someone else; else made for someone who may not change the channel; else changing an `AGENTS.md`
    // alone; else for no one known.
    let files = names_in_words(&held.instructions);
    let title = if !held.attributed_to.is_empty() {
        let names = names_in_words(&held.attributed_to);
        pluralf(
            n,
            "{agent} made {n} commit attributed to {names}",
            "{agent} made {n} commits attributed to {names}",
            &[("agent", &agent), ("names", &names)],
        )
    } else if !held.not_allowed.is_empty() {
        let names = names_in_words(&held.not_allowed);
        pluralf(
            n,
            "{agent} made {n} commit for {names}, who may not change {channel}",
            "{agent} made {n} commits for {names}, who may not change {channel}",
            &[("agent", &agent), ("names", &names), ("channel", &held.channel)],
        )
    } else if leads && !held.instructions.is_empty() {
        pluralf(
            n,
            "{agent} made {n} commit changing {files}",
            "{agent} made {n} commits changing {files}",
            &[("agent", &agent), ("files", &files)],
        )
    } else {
        pluralf(
            n,
            "{agent} made {n} commit for no one known",
            "{agent} made {n} commits for no one known",
            &[("agent", &agent)],
        )
    };
    let (by, when) = decided_words(request);
    let branch = held.branch.clone();
    let said = match request.state.as_str() {
        "allowed" => {
            let approved = settled_by(request).unwrap_or_default();
            // (Where they went is the server's sentence, in its words.)
            match &held.outcome {
                Some(went) => format!("{approved} {went}"),
                None => approved,
            }
        }
        "denied" => {
            let values: [(&str, &dyn std::fmt::Display); 3] = [("name", &by), ("when", &when), ("branch", &branch)];
            if n + held.others as usize == 1 {
                trf("Denied by {name}{when}: it stays on the branch {branch}, not brought in.", &values)
            } else {
                trf("Denied by {name}{when}: they stay on the branch {branch}, not brought in.", &values)
            }
        }
        "withdrawn" => {
            let values: [(&str, &dyn std::fmt::Display); 3] = [("name", &by), ("when", &when), ("branch", &branch)];
            if n + held.others as usize == 1 {
                trf("Withdrawn by {name}{when}: it stays on the branch {branch}, not brought in.", &values)
            } else {
                trf("Withdrawn by {name}{when}: they stay on the branch {branch}, not brought in.", &values)
            }
        }
        "outdated" => outdated_words(request, || {
            trf("The branch {branch} changed since, so nothing came in.", &[("branch", &branch)])
        }),
        _ => settled_by(request).unwrap_or_else(|| waiting_for(request, leads)),
    };
    // (Held for their authorship, and changing an `AGENTS.md` too: said beside.)
    let also = if !leads && !held.instructions.is_empty() {
        let said = trf("The work also changes {files}.", &[("files", &files)]);
        view! { p(class="text-xs text-muted") { (said) } }
    } else {
        view! {}
    };
    let warning = if request.state == "pending" {
        let warned = if n == 1 {
            tr("Approved, it comes in as it is, under the name it carries.")
        } else {
            tr("Approved, they come in as they are, under the names they carry.")
        };
        view! {
            p(class="flex items-start gap-1/2 text-xs text-muted") {
                (icon("danger-triangle", "mt-px h-3.5 w-3.5 flex-none")) span { (warned) }
            }
        }
    } else {
        view! {}
    };
    let asked =
        held.asked_by.clone().map_or_else(|| tr("On its own").to_owned(), |who| trf("Asked by {name}", &[("name", &who)]));
    let commits: Vec<View> = held
        .commits
        .iter()
        .map(|commit| {
            let (id, subject) = (commit.id.clone(), commit.subject.clone());
            let by = match &commit.committer {
                Some(committer) => {
                    trf("by {author}, committed by {committer}", &[("author", &commit.author), ("committer", committer)])
                }
                None => trf("by {author}", &[("author", &commit.author)]),
            };
            view! {
                li(class="flex min-w-0 flex-wrap items-baseline gap-x-1 gap-y-0") {
                    code(class="font-mono text-xs text-muted") { (id) }
                    span(class="min-w-0 break-words text-text") { (subject) }
                    span(class="min-w-0 break-words text-xs text-muted") { (by) }
                }
            }
        })
        .collect();
    let more = match held.more {
        0 => view! {},
        more => view! { li(class="text-xs text-muted") { (trf("and {count} more", &[("count", &more)])) } },
    };
    let others = match held.others {
        0 => view! {},
        others => {
            let said = if n == 1 {
                plural(
                    others,
                    "{n} more commit of the same work waits with it.",
                    "{n} more commits of the same work wait with it.",
                )
            } else {
                plural(
                    others,
                    "{n} more commit of the same work waits with them.",
                    "{n} more commits of the same work wait with them.",
                )
            };
            view! { p(class="text-xs text-muted") { (said) } }
        }
    };
    let channel = held.channel.clone();
    let head = card_head(title, state_tag);
    view! {
        div(class="pull-card") {
            (head)
            div(class="flex flex-wrap gap-1/2") {
                span(class="request-fact") { (icon("hashtag", "h-3.5 w-3.5")) (channel.trim_start_matches('#').to_owned()) }
                span(class="request-fact") { (icon("user-circle", "h-3.5 w-3.5")) (asked) }
                span(class="request-fact") { (icon("git-branch", "h-3.5 w-3.5")) (branch.clone()) }
            }
            ul(class="space-y-1/3 text-sm") { (commits) (more) }
            (others)
            (also)
            (warning)
            p(class="text-sm text-muted") { (said) }
            (buttons)
        }
    }
}

/// People, in words: `A`, `A and B`, `A, B and C`, `A, B, C and 2 more`.
fn names_in_words(names: &[String]) -> String {
    match names {
        [] => tr("someone else").to_owned(),
        [one] => one.clone(),
        [first @ .., last] if names.len() <= 4 => trf("{names} and {last}", &[("names", &first.join(", ")), ("last", last)]),
        _ => trf("{names} and {count} more", &[("names", &names[..3].join(", ")), ("count", &(names.len() - 3))]),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn people_are_named_in_words() {
        let names = |n: &[&str]| super::names_in_words(&n.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
        assert_eq!(names(&["Bo (bo@example.com)"]), "Bo (bo@example.com)");
        assert_eq!(names(&["A", "B"]), "A and B");
        assert_eq!(names(&["A", "B", "C", "D"]), "A, B, C and D");
        assert_eq!(names(&["A", "B", "C", "D", "E"]), "A, B, C and 2 more");
    }

    #[test]
    fn numbers_are_grouped() {
        assert_eq!(super::grouped(1), "1");
        assert_eq!(super::grouped(200), "200");
        assert_eq!(super::grouped(2000), "2,000");
        assert_eq!(super::grouped(1_234_567), "1,234,567");
    }

    #[test]
    fn sentences_that_say_when_are_whole() {
        // `when` opens with its space, so each sentence reads with it or without it.
        let said = super::trf("Approved by {name}{when}.", &[("name", &"Ada"), ("when", &" at 14:05")]);
        assert_eq!(said, "Approved by Ada at 14:05.");
        assert_eq!(
            super::trf("Expired{when} without an answer: nothing was read.", &[("when", &"")]),
            "Expired without an answer: nothing was read."
        );
    }
}
