use std::{sync::Arc, time::Instant};

use polybius_protocol::{DraftUpdate, NewMessage, User, Via};
use serde_json::{Value, json};

use super::*;

const ADA: Id = 1;
const BO: Id = 2;
const AGENT: Id = 4;
const TEAM: Id = 10;
const DESIGN: Id = 11;
const ELSEWHERE: Id = 12;

/// A message of `author`'s in `channel`, with its voice messages' transcripts.
fn message(id: Id, author: Id, channel: Id, body: &str, transcripts: &[&str]) -> Message {
    let attachments: Vec<Value> = transcripts
        .iter()
        .enumerate()
        .map(|(i, t)| {
            json!({ "id": id * 100 + i as Id, "name": "voice.webm", "mime": "audio/webm", "size": 1, "kind": "voice",
                    "duration_ms": 1000, "transcript": t })
        })
        .collect();
    serde_json::from_value(json!({
        "id": id, "channel_id": channel, "author_id": author, "thread_root": null, "body": body, "created_at": 0,
        "edited_at": null, "reply_count": 0, "attachments": attachments,
    }))
    .unwrap()
}

/// Counts learned from `messages` (id, place, text), as `learn` would read them.
fn model(messages: &[(Id, Id, &str)]) -> Model {
    Model::of(
        messages
            .iter()
            .rev()
            .map(|(id, channel_id, text)| Written { id: *id, channel_id: *channel_id, thread_root: None, text: (*text).into() })
            .collect(),
        false,
    )
}

/// What is suggested after `text` in `channel`, from the counts alone.
fn after(model: &Model, channel: Id, text: &str) -> String {
    next_words(model, channel, text, &[], &[])
}

/// Bo's counts held, learned from nothing yet.
fn learned() -> Learned {
    let mut learned = Learned::default();
    let ticket = learned.ticket(BO).unwrap();
    learned.hold(BO, Model::default(), ticket);
    learned
}

fn posted(message: Message) -> Event {
    Event::MessagePosted { message, root: None }
}

#[test]
fn a_text_is_words_and_sentences() {
    let text = "Hi Ada. Let's ship v1.2 at 10:30, see https://example.com and `cargo test`\n> their words\nDone!";
    let found = tokens(text);
    use Token::{Number as N, Start as S, Word as W};
    assert_eq!(
        found,
        vec![S, W("Hi"), W("Ada"), S, W("Let's"), W("ship"), W("v1.2"), W("at"), N, N, W("see"), S, W("and"), S, W("Done"), S]
    );
    assert_eq!(tokens("thanks @ada, l’équipe e-mail"), vec![S, W("thanks"), W("@ada"), W("l’équipe"), W("e-mail")]);
    // Code blocks, a backtick left open, a file's mark.
    assert_eq!(tokens("see ```\nlet x = 1;\n``` ok"), vec![S, W("see"), S, W("ok")]);
    assert_eq!(tokens("a ` b"), vec![S, W("a"), W("b")]);
    assert_eq!(tokens("a \u{FFFC} b"), vec![S, W("a"), W("b")]);
    assert_eq!(key_of("L’Équipe"), "l'équipe");
}

#[test]
fn the_longest_run_wins_and_the_place_comes_first() {
    let model = model(&[
        (1, TEAM, "I think we should ship it."),
        (2, TEAM, "I think we should ship it."),
        (3, DESIGN, "I think we could ship it."),
        (4, DESIGN, "I think we could ship it."),
        (5, DESIGN, "I think we could ship it."),
        (6, DESIGN, "So we will go. So we will go. So we will go. So we will go. So we will go."),
    ]);
    // After "think we": in each place its own, and elsewhere the most counted everywhere.
    assert_eq!(after(&model, TEAM, "I think we "), "should");
    assert_eq!(after(&model, DESIGN, "I think we "), "could");
    assert_eq!(after(&model, ELSEWHERE, "I think we "), "could");
    // No run of three known: after "we" alone, the place first.
    assert_eq!(after(&model, TEAM, "and then we "), "should");
    assert_eq!(after(&model, DESIGN, "and then we "), "will");
    assert_eq!(after(&model, ELSEWHERE, "and then we "), "will");
    // Nothing known after the last word: nothing (a word alone is suggested only when begun).
    assert_eq!(after(&model, TEAM, "Lunch "), "");
}

#[test]
fn a_word_under_way_is_finished_and_one_written_whole_is_followed() {
    let model = model(&[
        (1, TEAM, "I think we should ship it."),
        (2, TEAM, "Lunch at noon, at the station."),
        (3, TEAM, "Thanks @ada."),
    ]);
    assert_eq!(after(&model, TEAM, "I think we sh"), "ould");
    // (As typed: its capitals kept.)
    assert_eq!(after(&model, TEAM, "I think we SH"), "ould");
    // After the words before it, else the most frequent word it begins.
    assert_eq!(after(&model, TEAM, "Meet me by the stat"), "ion");
    assert_eq!(after(&model, TEAM, "Come at no"), "on");
    assert_eq!(after(&model, TEAM, "Pick a sta"), "tion");
    // A word written whole: the next one, after a space.
    assert_eq!(after(&model, TEAM, "I think"), " we");
    // A sentence just ended, or a comma: after a space.
    assert_eq!(after(&model, TEAM, "Ok."), " I");
    assert_eq!(after(&model, TEAM, "Done, "), "");
    // A mention begun.
    assert_eq!(after(&model, TEAM, "Thanks @"), "ada");
    assert_eq!(after(&model, TEAM, "thanks @a"), "da");
    // A number under way, or nothing known: nothing.
    assert_eq!(after(&model, TEAM, "at 10"), "");
    assert_eq!(after(&model, TEAM, "I think we zz"), "");
    // An empty box: the first word the person writes most.
    assert_eq!(after(&model, TEAM, ""), "I");
}

#[test]
fn words_show_as_the_person_writes_them() {
    let counts = model;
    let model = counts(&[
        (1, TEAM, "Thanks for it. Polybius works."),
        (2, TEAM, "We use Polybius, thanks."),
        (3, TEAM, "Ok. Sure thing."),
    ]);
    let around = Around { written: &[], here: &[], elsewhere: &[] };
    assert_eq!(form_of(&model, &around, "thanks", true), "Thanks");
    assert_eq!(form_of(&model, &around, "thanks", false), "thanks");
    assert_eq!(form_of(&model, &around, "polybius", true), "Polybius");
    assert_eq!(form_of(&model, &around, "polybius", false), "Polybius");
    // Never written at a start: with a capital there, as this person begins sentences; only at a start: without.
    assert_eq!(form_of(&model, &around, "thing", true), "Thing");
    assert_eq!(form_of(&model, &around, "sure", false), "sure");
    // One who begins in lowercase keeps it.
    let lower = counts(&[(1, TEAM, "ok then. sure thing. fine.")]);
    assert_eq!(form_of(&lower, &around, "thing", true), "thing");
}

#[test]
fn equal_counts_go_alphabetically_whatever_the_order_learned() {
    let texts = [(1, TEAM, "we sail today"), (2, TEAM, "we ride today"), (3, TEAM, "we go today")];
    let forward = model(&texts);
    let mut reversed = texts;
    reversed.reverse();
    let backward = model(&reversed);
    assert_eq!(after(&forward, TEAM, "so we "), "go");
    assert_eq!(after(&backward, TEAM, "so we "), "go");
    assert_eq!(after(&forward, TEAM, "so we r"), "ide");
}

#[test]
fn only_their_own_words_are_learned() {
    let mut learned = learned();
    learned.heard(&posted(message(1, BO, TEAM, "we sail today", &[])));
    assert_eq!(learned.suggest(BO, TEAM, "so we ", &[], &[]), "sail");
    // An agent's words, a message an agent wrote in Bo's name, a card: none of them.
    learned.heard(&posted(message(2, AGENT, TEAM, "we fly. we fly. we fly.", &[])));
    let mut via = message(3, BO, TEAM, "we drive. we drive. we drive.", &[]);
    via.via = Some(Via { agent_id: AGENT, asked_in: None, asked_thread: None });
    learned.heard(&posted(via));
    let mut notice = message(4, BO, TEAM, "we stopped. we stopped. we stopped.", &[]);
    notice.by_polybius = true;
    learned.heard(&posted(notice));
    assert_eq!(learned.suggest(BO, TEAM, "so we ", &[], &[]), "sail");
    // Nor for anyone without counts held, nor an agent.
    assert_eq!(learned.suggest(ADA, TEAM, "so we ", &[], &[]), "");
    assert_eq!(learned.suggest(AGENT, TEAM, "so we ", &[], &[]), "");
}

#[test]
fn edits_transcripts_and_deletions_change_the_counts() {
    let mut learned = learned();
    learned.heard(&posted(message(1, BO, TEAM, "we sail today", &[])));
    learned.heard(&Event::MessageEdited(message(1, BO, TEAM, "we row today", &[])));
    assert_eq!(learned.suggest(BO, TEAM, "so we ", &[], &[]), "row");
    // Its voice message's transcript counts too (and posted again, it counts once).
    let heard = message(1, BO, TEAM, "we row today", &["we sing loudly. we sing loudly."]);
    learned.heard(&Event::MessageEdited(heard.clone()));
    learned.heard(&posted(heard));
    assert_eq!(learned.suggest(BO, TEAM, "so we ", &[], &[]), "sing");
    // A reply in its thread, then the thread deleted: nothing left.
    let mut reply = message(2, BO, TEAM, "we hike. we hike. we hike.", &[]);
    reply.thread_root = Some(1);
    learned.heard(&posted(reply));
    assert_eq!(learned.suggest(BO, TEAM, "so we ", &[], &[]), "hike");
    learned.heard(&Event::MessageDeleted { channel_id: TEAM, id: 1, root: None });
    assert_eq!(learned.suggest(BO, TEAM, "so we ", &[], &[]), "");
    let model = &learned.held[&BO].model;
    assert!(model.grams.is_empty() && model.learned.is_empty() && model.tokens == 0, "{:?}", model.grams);
    // A conversation deleted takes its words with it.
    learned.heard(&posted(message(3, BO, DESIGN, "we paint", &[])));
    learned.forget_place(DESIGN);
    assert_eq!(learned.suggest(BO, TEAM, "so we ", &[], &[]), "");
}

#[test]
fn the_box_and_the_drafts_count() {
    let mut learned = learned();
    learned.heard(&posted(message(1, BO, TEAM, "we sail today", &[])));
    // What the box holds: "we sing" already there, the word under way not.
    assert_eq!(learned.suggest(BO, TEAM, "We sing. We sing. Then we s", &[], &[]), "ing");
    assert_eq!(learned.suggest(BO, TEAM, "We s", &[], &[]), "ail");
    // A draft in the place counts as the place's; one elsewhere, everywhere.
    let here = ["we jump. we jump.".to_owned()];
    let elsewhere = ["we swim. we swim. we swim.".to_owned()];
    assert_eq!(learned.suggest(BO, TEAM, "so we ", &here, &elsewhere), "jump");
    assert_eq!(learned.suggest(BO, TEAM, "so we ", &[], &elsewhere), "sail");
    assert_eq!(learned.suggest(BO, DESIGN, "so we ", &[], &elsewhere), "swim");
}

#[test]
fn a_change_heard_while_learning_is_learned_again() {
    let mut learned = Learned::default();
    let ticket = learned.ticket(BO).unwrap();
    // (Another request meanwhile: not ready yet.)
    assert!(learned.ticket(BO).is_none());
    learned.heard(&posted(message(1, BO, TEAM, "we sail", &[])));
    learned.hold(BO, Model::default(), ticket);
    assert!(learned.held[&BO].stale);
    let again = learned.ticket(BO).unwrap();
    learned.hold(BO, Model::default(), again);
    assert!(!learned.held[&BO].stale && learned.ticket(BO).is_none());
}

#[test]
fn the_counts_held_stay_bounded_and_the_least_used_go() {
    let big = || model(&[(1, TEAM, &(0..100).map(|i| format!("w{i} ")).collect::<String>())]);
    let mut learned = Learned { budget: big().size() * 5 / 2, ..Learned::default() };
    for user in [ADA, BO, 3] {
        let ticket = learned.ticket(user).unwrap();
        learned.hold(user, big(), ticket);
        learned.suggest(user, TEAM, "w", &[], &[]);
    }
    // (Room for two: the one used least lately goes.)
    let total: usize = learned.held.values().map(|h| h.model.size()).sum();
    assert!(total <= learned.budget, "{total}");
    assert!(!learned.held.contains_key(&ADA) && learned.held.contains_key(&BO) && learned.held.contains_key(&3));
    // Once its words grow well past what is learned, a person's are learned again (the newest only).
    let model = &mut learned.held.get_mut(&BO).unwrap().model;
    model.tokens = LEARN_TOKENS * 2;
    learned.heard(&posted(message(9, BO, TEAM, "w1 w2", &[])));
    assert!(learned.ticket(BO).is_some());
}

/// How long learning a person who wrote much takes, and asking after it (`cargo test suggest -- --nocapture` shows it).
#[test]
fn learning_and_suggesting_are_quick() {
    // About `LEARN_TOKENS` words in 20 places, of a vocabulary of 6000 words whose use falls off as in a language.
    let mut seed: u64 = 7;
    let mut random = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let vocabulary: Vec<String> = (0..6000).map(|i| format!("{}{}", ["ta", "mo", "ri", "ke", "su", "pa"][i % 6], i)).collect();
    let mut written = Vec::new();
    let mut words = 0;
    let mut id = 0;
    while words < LEARN_TOKENS {
        let length = 4 + (random() % 20) as usize;
        let text: Vec<&str> = (0..length)
            .map(|_| {
                // (A word's rank falls off as one over it: Zipf's law, roughly.)
                let r = (random() % 1_000_000) as f64 / 1_000_000.0;
                &*vocabulary[((6000f64).powf(r) as usize).min(5999)]
            })
            .collect();
        id += 1;
        words += length + 1;
        written.push(Written { id, channel_id: id % 20, thread_root: None, text: format!("{}.", text.join(" ")) });
    }
    written.reverse();
    let started = Instant::now();
    let model = Model::of(written, true);
    let learning = started.elapsed();
    let mut learned = Learned::default();
    let ticket = learned.ticket(BO).unwrap();
    learned.hold(BO, model, ticket);
    let size = learned.held[&BO].model.size();
    let asked = ["ta0 mo1 ", "ta0 mo1 r", "", "ke3 s", "pa5 ", "zz "];
    let drafts = ["ta0 mo1 ri2 ke3 su4 pa5. ".repeat(40)];
    let started = Instant::now();
    let rounds = 200;
    for round in 0..rounds {
        learned.suggest(BO, round % 20, asked[round as usize % asked.len()], &drafts, &drafts);
    }
    let each = started.elapsed() / u32::try_from(rounds).unwrap();
    eprintln!("Learned {words} words in {learning:?} ({size} counts); a suggestion in {each:?}.");
    // (Generous bounds, for a test build on a busy machine: a release build is many times quicker.)
    assert!(each.as_millis() < 20, "{each:?}");
    assert!(size < HELD_GRAMS, "{size}");
}

// ---------------------------------------------------------------------------------------------------------------------
// Through the API.

async fn ask(state: &AppState, me: &User, channel: Id, text: &str) -> ApiResult<String> {
    let form = SuggestFor { thread_root: None, text: text.into() };
    suggest(State(state.clone()), CurrentUser(me.clone()), Path(channel), Json(form)).await.map(|Json(s)| s.text)
}

async fn post(state: &AppState, me: &User, channel: Id, body: &str) -> Message {
    let form = NewMessage { body: body.into(), thread_root: None, attachments: Vec::new(), anchor: None };
    crate::chat::post_as(state, channel, me, form).await.unwrap().0
}

async fn turn(state: &AppState, me: &User, off: bool) -> ApiResult<Suggestions> {
    let form = EditSuggestions { off_for_me: Some(off) };
    edit(State(state.clone()), CurrentUser(me.clone()), Json(form)).await.map(|Json(s)| s)
}

#[tokio::test]
async fn suggestions_come_from_ones_own_words_place_first() {
    let (state, data, users) = crate::agent_tools::tests::workspace("suggestions").await;
    let (bo, cy, agent) = (&users[1], &users[2], &users[3]);
    // #general (1): Ada, Bo, the agent; #team (3): Bo, Cy, the agent; Bo and Cy's conversation (4).
    let (general, team, direct) = (1, 3, 4);
    post(&state, bo, team, "Shall we meet at noon?").await;
    // On from the start, from the messages Bo wrote before (learned from the database at the first request).
    assert_eq!(ask(&state, bo, team, "Shall we ").await.unwrap(), "meet");
    // Then kept current as Bo writes: each place its own first, then everywhere.
    post(&state, bo, direct, "Shall we go? Shall we go?").await;
    assert_eq!(ask(&state, bo, team, "Shall we ").await.unwrap(), "meet");
    assert_eq!(ask(&state, bo, direct, "Shall we ").await.unwrap(), "go");
    assert_eq!(ask(&state, bo, general, "Shall we ").await.unwrap(), "go");
    assert_eq!(ask(&state, bo, team, "Lunch at no").await.unwrap(), "on");
    // Never the agents' words, nor what an agent wrote in Bo's name.
    post(&state, agent, team, "Shall we dance? Shall we dance? Shall we dance?").await;
    let via = Via { agent_id: agent.id, asked_in: None, asked_thread: None };
    let form = NewMessage { body: "Shall we sing? Shall we sing? Shall we sing?".into(), thread_root: None, attachments: Vec::new(), anchor: None };
    crate::chat::post_via(&state, general, bo, form, via).await.unwrap();
    assert_eq!(ask(&state, bo, general, "Shall we ").await.unwrap(), "go");
    // Bo's drafts elsewhere count.
    let draft = DraftUpdate { channel_id: general, body: "Shall we swim? Shall we swim? Shall we swim?".into(), ..DraftUpdate::default() };
    crate::drafts::take(&state, 1, bo.id, draft, Arc::<[Id]>::from(vec![users[0].id, bo.id, agent.id])).await;
    assert_eq!(ask(&state, bo, direct, "Shall we ").await.unwrap(), "go");
    assert_eq!(ask(&state, bo, team, "So we sw").await.unwrap(), "im");
    // (The draft in the place asked about is the box itself.)
    assert_eq!(ask(&state, bo, general, "So we sw").await.unwrap(), "");
    // Edited, and deleted.
    let first = crate::chat::messages_in(&state.db, team, None, None).await.unwrap();
    let mine = first.iter().find(|m| m.body == "Shall we meet at noon?").unwrap().id;
    let form = polybius_protocol::EditMessage { body: "Shall we eat at noon?".into(), attachments: Vec::new(), remove: Vec::new() };
    let _ = crate::chat::edit_message(State(state.clone()), CurrentUser(bo.clone()), Path(mine), Json(form)).await.unwrap();
    assert_eq!(ask(&state, bo, team, "Shall we ").await.unwrap(), "eat");
    crate::chat::delete_message(State(state.clone()), CurrentUser(bo.clone()), Path(mine)).await.unwrap();
    // (Nothing left of the place's: everywhere, the draft elsewhere first.)
    assert_eq!(ask(&state, bo, team, "Shall we ").await.unwrap(), "swim");
    // Turned off by Bo, for Bo alone; on again.
    assert!(turn(&state, bo, true).await.unwrap().off_for_me);
    assert_eq!(ask(&state, bo, team, "Shall we ").await.unwrap(), "");
    let Json(seen) = view(State(state.clone()), CurrentUser(bo.clone())).await.unwrap();
    assert!(seen.off_for_me);
    assert!(!turn(&state, bo, false).await.unwrap().off_for_me);
    assert_eq!(ask(&state, bo, direct, "Shall we ").await.unwrap(), "go");
    // Cy has words of their own; never in a place one is not in; an agent has none.
    assert_eq!(ask(&state, cy, team, "Shall we ").await.unwrap(), "");
    assert!(ask(&state, cy, general, "Shall we ").await.is_err());
    assert_eq!(ask(&state, agent, team, "Shall we ").await.unwrap(), "");
    assert!(matches!(turn(&state, agent, true).await, Err(ApiError::Forbidden(_))));
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
}

#[tokio::test]
async fn the_models_choice_goes_and_ones_own_stays() {
    let data = std::env::temp_dir().join(format!("polybius-suggest-migration-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir_all(&data).unwrap();
    let path = data.join("workspace.db").to_string_lossy().into_owned();
    let version = crate::db::MIGRATIONS.iter().position(|m| m.contains("messages_by_author")).unwrap() + 1;
    let older = Db::open_before(&path, version).await.unwrap();
    older
        .conn()
        .await
        .execute_batch(
            "INSERT INTO settings (key, value) VALUES ('suggestions_on', '1'), ('suggestions_provider', '3'),
                 ('suggestions_model', 'small'), ('suggestions_off:2', '1');",
        )
        .await
        .unwrap();
    drop(older);
    let db = Db::open(&path).await.unwrap();
    for key in ["suggestions_on", "suggestions_provider", "suggestions_model"] {
        assert_eq!(setting(&db, key).await.unwrap(), None);
    }
    assert!(off_for(&db, 2).await);
    drop(db);
    let _ = std::fs::remove_dir_all(&data);
}
