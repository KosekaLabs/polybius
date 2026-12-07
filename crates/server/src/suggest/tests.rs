use std::{sync::Arc, time::Instant};

use polybius_protocol::{DraftUpdate, EditProfile, NewMessage, User, Via};
use serde_json::{Value, json};

use super::*;
use crate::ids::{c, f, m};

const ADA: Id = crate::ids::PARTY[0];
const BO: Id = crate::ids::PARTY[1];
const CY: Id = crate::ids::PARTY[2];
const AGENT: Id = crate::ids::PARTY[3];
/// The channels the tests number 10, 11 and 12 (see `c`).
const TEAM: i64 = 10;
const DESIGN: i64 = 11;
const ELSEWHERE: i64 = 12;

/// The message the tests number `n` (posted at the moment `n`: the order of their numbers) of `author`'s in `channel`,
/// with its voice messages' transcripts.
fn message(n: i64, author: Id, channel: Id, body: &str, transcripts: &[&str]) -> Message {
    let attachments: Vec<Value> = transcripts
        .iter()
        .enumerate()
        .map(|(i, t)| {
            json!({ "id": f(n * 100 + i as i64), "name": "voice.webm", "mime": "audio/webm", "size": 1, "kind": "voice",
                    "duration_ms": 1000, "transcript": t })
        })
        .collect();
    serde_json::from_value(json!({
        "id": m(n), "channel_id": channel, "author_id": author, "thread_root": null, "body": body, "created_at": n,
        "edited_at": null, "reply_count": 0, "attachments": attachments,
    }))
    .unwrap()
}

/// Counts learned from `messages` (number, place, text), as `learn` would read them.
fn counts(messages: &[(i64, Id, &str)]) -> Counts {
    Counts::of(written(messages), false, LEARN_TOKENS)
}

/// The message the tests number `n` (posted at the moment `n`), in `channel` (in the thread `thread`, if given), as
/// learned.
fn learnt(n: i64, channel_id: Id, thread: Option<i64>, text: &str) -> Written {
    Written { id: m(n), at: n, channel_id, thread_root: thread.map(m), text: text.into() }
}

/// `messages` (number, place, text) as `learn` reads them: the newest first.
fn written(messages: &[(i64, Id, &str)]) -> Vec<Written> {
    messages.iter().rev().map(|&(n, channel_id, text)| learnt(n, channel_id, None, text)).collect()
}

/// The messages learned, the oldest first.
fn learned_in(counts: &Counts) -> Vec<Id> {
    counts.order.values().copied().collect()
}

/// Every word suggested after `text` in `channel`, from the counts alone, the likeliest first.
fn choices(counts: &Counts, channel: Id, text: &str) -> Vec<SuggestedWord> {
    Asked::new(text, &[], &[]).map_or(Vec::new(), |asked| answer(counts, channel, &asked))
}

/// What the likeliest word suggested after `text` in `channel` adds, from the counts alone (empty: nothing).
fn after(counts: &Counts, channel: Id, text: &str) -> String {
    choices(counts, channel, text).first().map_or(String::new(), |c| c.rest.clone())
}

/// What the likeliest word suggested to `user` after `text` in `channel` adds, with the drafts `here` and `elsewhere`.
fn ask(words: &mut Words<'_>, user: Id, channel: Id, text: &str, here: &[String], elsewhere: &[String]) -> String {
    Asked::new(text, here, elsewhere)
        .map_or(Vec::new(), |asked| words.suggest(user, channel, &asked))
        .first()
        .map_or(String::new(), |c| c.rest.clone())
}

/// Holds `user`'s counts, as a request learning them would.
fn hold(words: &mut Words<'_>, user: Id, counts: Counts) {
    assert!(words.begin(user).is_some());
    words.hold(user, counts, &HashMap::new());
}

/// Bo's counts held, learned from nothing yet (in the workspace numbered 1).
fn learned() -> Learned {
    let mut learned = Learned::new(HELD_GRAMS);
    hold(&mut learned.space(1), BO, Counts::new(LEARN_TOKENS));
    learned
}

fn posted(message: Message) -> Event {
    Event::MessagePosted { message, root: None }
}

/// A moment `seconds` ago.
fn ago(seconds: u64) -> Instant {
    Instant::now().checked_sub(Duration::from_secs(seconds)).unwrap()
}

#[test]
fn a_text_is_words_and_sentences() {
    let text = "Hi Ada. Let's ship v1.2 at 10:30, see https://example.com and `cargo test`\n> their words\nDone!";
    let found = tokens(text);
    use Token::{Break as B, Number as N, Start as S, Word as W};
    // (A link and code break the run of words, but begin no sentence; a line's end does.)
    assert_eq!(found, vec![S, W("Hi"), W("Ada"), S, W("Let's"), W("ship"), W("v1.2"), W("at"), N, N, W("see"), B, W("and"), S, W("Done"), S]);
    assert_eq!(tokens("thanks @ada, l’équipe e-mail"), vec![S, W("thanks"), W("@ada"), W("l’équipe"), W("e-mail")]);
    // Code blocks, a backtick left open, a file's mark.
    assert_eq!(tokens("see ```\nlet x = 1;\n``` ok"), vec![S, W("see"), B, W("ok")]);
    assert_eq!(tokens("a ` b"), vec![S, W("a"), W("b")]);
    assert_eq!(tokens("a \u{FFFC} b"), vec![S, W("a"), W("b")]);
    // A link right after a start keeps the words after it from beginning the sentence.
    assert_eq!(tokens("Ok. HTTPS://example.com now"), vec![S, W("Ok"), S, B, W("now")]);
    // Long runs of letters and digits mixed are numbers (a hash, an id); short ones are words.
    assert_eq!(tokens("commit f730f5b9 of 550e8400-e29b-41d4 in v12b"), vec![S, W("commit"), N, W("of"), N, W("in"), W("v12b")]);
    // An accent written apart, and a vowel sign, are part of their word.
    assert_eq!(tokens("cafe\u{301} ok"), vec![S, W("cafe\u{301}"), W("ok")]);
    assert_eq!(tokens("हिन्दी भाषा"), vec![S, W("हिन्दी"), W("भाषा")]);
    // Every apostrophe is one, and a word's key is composed.
    assert_eq!(key_of("L’Équipe"), "l'équipe");
    assert_eq!(key_of("lʼété"), "l'été");
    assert_eq!(key_of("l‘été"), "l'été");
    assert_eq!(key_of("CAFE\u{301}"), "café");
    // (A long text of letters with no ASCII is read in one pass.)
    let long = "한국어 ".repeat(20_000);
    let started = Instant::now();
    assert_eq!(tokens(&long).len(), 20_001);
    assert!(started.elapsed().as_secs() < 2, "{:?}", started.elapsed());
}

#[test]
fn the_longest_run_wins_and_the_place_comes_first() {
    let counts = counts(&[
        (1, c(TEAM), "I think we should ship it."),
        (2, c(TEAM), "I think we should ship it."),
        (3, c(DESIGN), "I think we could ship it."),
        (4, c(DESIGN), "I think we could ship it."),
        (5, c(DESIGN), "I think we could ship it."),
        (6, c(DESIGN), "So we will go. So we will go. So we will go. So we will go. So we will go."),
    ]);
    // After "think we": in each place its own, and elsewhere the most counted everywhere.
    assert_eq!(after(&counts, c(TEAM), "I think we "), "should");
    assert_eq!(after(&counts, c(DESIGN), "I think we "), "could");
    assert_eq!(after(&counts, c(ELSEWHERE), "I think we "), "could");
    // No run of three known: after "we" alone, the place first.
    assert_eq!(after(&counts, c(TEAM), "and then we "), "should");
    assert_eq!(after(&counts, c(DESIGN), "and then we "), "will");
    assert_eq!(after(&counts, c(ELSEWHERE), "and then we "), "will");
    // Nothing known after the last word: nothing (a word alone is suggested only when begun).
    assert_eq!(after(&counts, c(TEAM), "Lunch "), "");
}

#[test]
fn a_word_under_way_is_finished_and_one_written_whole_is_followed() {
    let counts = counts(&[
        (1, c(TEAM), "I think we should ship it."),
        (2, c(TEAM), "Lunch at noon, at the station."),
        (3, c(TEAM), "Thanks @ada."),
    ]);
    assert_eq!(after(&counts, c(TEAM), "I think we sh"), "ould");
    // (As typed: a capital kept; begun in capitals, finished in capitals.)
    assert_eq!(after(&counts, c(TEAM), "I think we Sh"), "ould");
    assert_eq!(after(&counts, c(TEAM), "I think we SH"), "OULD");
    // After the words before it, else the most frequent word it begins.
    assert_eq!(after(&counts, c(TEAM), "Meet me by the stat"), "ion");
    assert_eq!(after(&counts, c(TEAM), "Come at no"), "on");
    assert_eq!(after(&counts, c(TEAM), "Pick a sta"), "tion");
    // A word written whole: the next one, after a space.
    assert_eq!(after(&counts, c(TEAM), "I think"), " we");
    // A sentence just ended, or a comma: after a space.
    assert_eq!(after(&counts, c(TEAM), "Ok."), " I");
    assert_eq!(after(&counts, c(TEAM), "Done, "), "");
    // A mention begun.
    assert_eq!(after(&counts, c(TEAM), "Thanks @"), "ada");
    assert_eq!(after(&counts, c(TEAM), "thanks @a"), "da");
    // A number under way, or nothing known: nothing.
    assert_eq!(after(&counts, c(TEAM), "at 10"), "");
    assert_eq!(after(&counts, c(TEAM), "I think we zz"), "");
    // Nothing before (asked by an API client: the message box asks only once it holds words): the first word the
    // person writes most.
    assert_eq!(after(&counts, c(TEAM), ""), "I");
}

#[test]
fn three_words_at_most_the_likeliest_first_then_those_further_back() {
    let known = counts(&[
        (1, c(TEAM), "We should ship it. We should ship it. We should ship it."),
        (2, c(TEAM), "We could go. We could go."),
        (3, c(DESIGN), "We would see. We would see. We wait."),
    ]);
    let shown = |text: &str| choices(&known, c(TEAM), text).into_iter().map(|c| (c.word, c.rest)).collect::<Vec<_>>();
    let pair = |word: &str, rest: &str| (word.to_owned(), rest.to_owned());
    // After "We": the place's words, the most counted first, then everywhere's, never one twice.
    assert_eq!(shown("We "), vec![pair("should", "should"), pair("could", "could"), pair("would", "would")]);
    // A word under way, finished (as typed, its rest what taking it adds): after the words before it, then the most
    // frequent words it begins.
    assert_eq!(shown("We w"), vec![pair("would", "ould"), pair("wait", "ait"), pair("we", "e")]);
    assert_eq!(shown("We W"), vec![pair("Would", "ould"), pair("Wait", "ait"), pair("We", "e")]);
    // The word typed whole, when it is not the likeliest, is none of them, and three others still show.
    let more = counts(&[(1, c(TEAM), "Going home. Going home. Going home. We go. We go. All gone. A goal. A gong.")]);
    let finished = |text: &str| choices(&more, c(TEAM), text).into_iter().map(|c| c.word).collect::<Vec<_>>();
    assert_eq!(finished("I go"), vec!["going", "goal", "gone"]);
    // A word written whole and likeliest: the next words, after a space.
    assert_eq!(shown("We should"), vec![pair("ship", " ship")]);
    // After a word, the next words need a space before them.
    assert_eq!(shown("Ok. We"), vec![pair("should", " should"), pair("could", " could"), pair("would", " would")]);
    // Nothing known: none.
    assert!(shown("Lunch ").is_empty());
}

#[test]
fn a_word_is_finished_after_any_apostrophe_and_accents_written_apart() {
    let counts = counts(&[(1, c(TEAM), "C’est l’été, et l’été est beau."), (2, c(TEAM), "Un café noir. Un café noir.")]);
    for typed in ["Puis l’", "Puis l'", "Puis lʼ", "Puis l‘"] {
        assert_eq!(after(&counts, c(TEAM), typed), "été", "{typed}");
    }
    assert_eq!(after(&counts, c(TEAM), "Puis l’é"), "té");
    // An accent written apart (as some keyboards do): the same word, followed, or finished.
    assert_eq!(after(&counts, c(TEAM), "Un cafe\u{301}"), " noir");
    assert_eq!(after(&counts, c(TEAM), "Un caf"), "é");
}

#[test]
fn a_link_or_code_breaks_the_run_of_words() {
    let counts = counts(&[(1, c(TEAM), "Hi. Read https://example.com now, read `cargo test` again.")]);
    // Nothing follows a link or code: the word after them was not counted after "read".
    assert_eq!(after(&counts, c(TEAM), "so read "), "");
    // Nor after the link itself; begun, a word is still found.
    assert_eq!(after(&counts, c(TEAM), "see https://example.com "), "");
    assert_eq!(after(&counts, c(TEAM), "see https://example.com ag"), "ain");
    // The word after a link begins no sentence: only "Hi" and "Read" did.
    assert_eq!(counts.starts, (2, 0));
    assert_eq!(counts.forms[counts.ids["now"] as usize][0].at_start, 0);
}

#[test]
fn words_show_as_the_person_writes_them() {
    let model = counts(&[
        (1, c(TEAM), "Thanks for it. Polybius works."),
        (2, c(TEAM), "We use Polybius, thanks."),
        (3, c(TEAM), "Ok. Sure thing."),
        (4, c(TEAM), "Fine. Fine. fine. Fine done."),
    ]);
    let none = Asked::new("", &[], &[]).unwrap();
    assert_eq!(form_of(&model, &none, "thanks", true), "Thanks");
    assert_eq!(form_of(&model, &none, "thanks", false), "thanks");
    assert_eq!(form_of(&model, &none, "polybius", true), "Polybius");
    assert_eq!(form_of(&model, &none, "polybius", false), "Polybius");
    // Never written at a start: with a capital there, as this person begins sentences.
    assert_eq!(form_of(&model, &none, "thing", true), "Thing");
    // Only at a start, with a capital: kept, unless the person writes it in lowercase somewhere.
    assert_eq!(form_of(&model, &none, "sure", false), "Sure");
    assert_eq!(form_of(&model, &none, "fine", false), "fine");
    // One who begins in lowercase keeps it.
    let lower = counts(&[(1, c(TEAM), "ok then. sure thing. fine.")]);
    assert_eq!(form_of(&lower, &none, "thing", true), "thing");
}

#[test]
fn a_single_capital_and_a_name_keep_theirs() {
    let counts = counts(&[(1, c(TEAM), "I agree. Paris is far. I think so. Paris it is.")]);
    // ("I" and "Paris" were only ever written at a sentence's start, never in lowercase: within one, as written.)
    assert_eq!(after(&counts, c(TEAM), "so we go to Par"), "is");
    assert_eq!(after(&counts, c(TEAM), "so we go to PAR"), "IS");
    let none = Asked::new("", &[], &[]).unwrap();
    assert_eq!(form_of(&counts, &none, "i", false), "I");
    assert_eq!(form_of(&counts, &none, "paris", false), "Paris");
    // A capital alone is no word in capitals: finished as written.
    assert_eq!(after(&counts, c(TEAM), "so we go to P"), "aris");
}

#[test]
fn equal_counts_go_alphabetically_whatever_the_order_learned() {
    let texts = [(1, c(TEAM), "we sail today"), (2, c(TEAM), "we ride today"), (3, c(TEAM), "we go today")];
    let forward = counts(&texts);
    let mut reversed = texts;
    reversed.reverse();
    let backward = counts(&reversed);
    assert_eq!(after(&forward, c(TEAM), "so we "), "go");
    assert_eq!(after(&backward, c(TEAM), "so we "), "go");
    assert_eq!(after(&forward, c(TEAM), "so we r"), "ide");
}

#[test]
fn only_their_own_words_are_learned() {
    let mut learned = learned();
    let mut w = learned.space(1);
    w.heard(&posted(message(1, BO, c(TEAM), "we sail today", &[])));
    assert_eq!(ask(&mut w, BO, c(TEAM), "so we ", &[], &[]), "sail");
    // An agent's words, a message an agent wrote in Bo's name, a card: none of them.
    w.heard(&posted(message(2, AGENT, c(TEAM), "we fly. we fly. we fly.", &[])));
    let mut via = message(3, BO, c(TEAM), "we drive. we drive. we drive.", &[]);
    via.via = Some(Via { agent_id: AGENT, asked_in: None, asked_thread: None });
    w.heard(&posted(via));
    let mut notice = message(4, BO, c(TEAM), "we stopped. we stopped. we stopped.", &[]);
    notice.by_polybius = true;
    w.heard(&posted(notice));
    assert_eq!(ask(&mut w, BO, c(TEAM), "so we ", &[], &[]), "sail");
    // Nor for anyone without counts held, nor an agent; nor in another workspace.
    assert_eq!(ask(&mut w, ADA, c(TEAM), "so we ", &[], &[]), "");
    assert_eq!(ask(&mut w, AGENT, c(TEAM), "so we ", &[], &[]), "");
    assert_eq!(ask(&mut learned.space(2), BO, c(TEAM), "so we ", &[], &[]), "");
}

#[test]
fn edits_transcripts_and_deletions_change_the_counts() {
    let mut learned = learned();
    let mut w = learned.space(1);
    w.heard(&posted(message(1, BO, c(TEAM), "we sail today", &[])));
    w.heard(&Event::MessageEdited(message(1, BO, c(TEAM), "we row today", &[])));
    assert_eq!(ask(&mut w, BO, c(TEAM), "so we ", &[], &[]), "row");
    // Its voice message's transcript counts too (and posted again, it counts once).
    let heard = message(1, BO, c(TEAM), "we row today", &["we sing loudly. we sing loudly."]);
    w.heard(&Event::MessageEdited(heard.clone()));
    w.heard(&posted(heard));
    assert_eq!(ask(&mut w, BO, c(TEAM), "so we ", &[], &[]), "sing");
    // A reply in its thread, then the thread deleted: nothing left, not even the words it knew.
    let mut reply = message(2, BO, c(TEAM), "we hike. we hike. we hike.", &[]);
    reply.thread_root = Some(m(1));
    w.heard(&posted(reply));
    assert_eq!(ask(&mut w, BO, c(TEAM), "so we ", &[], &[]), "hike");
    w.heard(&Event::MessageDeleted { channel_id: c(TEAM), id: m(1), root: None });
    assert_eq!(ask(&mut w, BO, c(TEAM), "so we ", &[], &[]), "");
    let counts = &w.here().held[&BO].counts;
    assert!(counts.grams.is_empty() && counts.learned.is_empty() && counts.replies.is_empty() && counts.tokens == 0, "{:?}", counts.grams);
    assert_eq!((counts.ids.len(), counts.keys.len()), (3, 3), "{:?}", counts.ids);
    let freed = counts.free.len();
    // (A word let go gives its number to the next new one.)
    w.heard(&posted(message(3, BO, c(DESIGN), "we paint", &[])));
    assert_eq!(w.here().held[&BO].counts.free.len(), freed - 2);
    // A conversation deleted takes its words with it.
    w.forget_place(c(DESIGN));
    assert_eq!(ask(&mut w, BO, c(TEAM), "so we ", &[], &[]), "");
}

#[test]
fn a_place_with_many_messages_is_forgotten_at_once() {
    let mut counts = Counts::new(LEARN_TOKENS);
    for id in 1..=20_000 {
        let thread = (id % 3 == 0).then_some(id - 1);
        counts.learn(&learnt(id, if id % 2 == 0 { c(TEAM) } else { c(DESIGN) }, thread, "we sail today. we row then."));
    }
    let started = Instant::now();
    counts.forget_place(c(TEAM));
    assert!(started.elapsed().as_secs() < 2, "{:?}", started.elapsed());
    assert_eq!(counts.learned.len(), 10_000);
    assert!(counts.learned.values().all(|learnt| learnt.at % 2 == 1));
    assert!(counts.replies.values().flatten().all(|reply| counts.learned.contains_key(reply)));
    assert_eq!(after(&counts, c(TEAM), "so we "), "row");
    counts.forget_place(c(DESIGN));
    assert!(counts.grams.is_empty() && counts.tokens == 0 && counts.replies.is_empty());
}

#[test]
fn the_box_and_the_drafts_count() {
    let mut learned = learned();
    let mut w = learned.space(1);
    w.heard(&posted(message(1, BO, c(TEAM), "we sail today", &[])));
    // What the box holds: "we sing" already there, the word under way not.
    assert_eq!(ask(&mut w, BO, c(TEAM), "We sing. We sing. Then we s", &[], &[]), "ing");
    assert_eq!(ask(&mut w, BO, c(TEAM), "We s", &[], &[]), "ail");
    // A draft in the place counts as the place's; one elsewhere, everywhere.
    let here = ["we jump. we jump.".to_owned()];
    let elsewhere = ["we swim. we swim. we swim.".to_owned()];
    assert_eq!(ask(&mut w, BO, c(TEAM), "so we ", &here, &elsewhere), "jump");
    assert_eq!(ask(&mut w, BO, c(TEAM), "so we ", &[], &elsewhere), "sail");
    assert_eq!(ask(&mut w, BO, c(DESIGN), "so we ", &[], &elsewhere), "swim");
}

#[test]
fn what_is_heard_while_learning_is_taken_in_once_learned() {
    let mut learned = Learned::new(HELD_GRAMS);
    let mut w = learned.space(1);
    assert!(w.begin(BO).is_some());
    // (Another request meanwhile: not ready yet.)
    assert!(w.begin(BO).is_none());
    // Learned from the database: messages 1 and 2. Meanwhile a third is posted, the first edited, the second deleted.
    let read = Counts::of(written(&[(1, c(TEAM), "we sail today"), (2, c(TEAM), "we row. we row. we row.")]), false, LEARN_TOKENS);
    w.heard(&posted(message(3, BO, c(TEAM), "we hike now", &[])));
    w.heard(&Event::MessageEdited(message(1, BO, c(TEAM), "we swim today", &[])));
    w.heard(&Event::MessageDeleted { channel_id: c(TEAM), id: m(2), root: None });
    w.heard(&posted(message(4, ADA, c(TEAM), "we fly. we fly. we fly. we fly.", &[])));
    w.hold(BO, read, &HashMap::new());
    assert!(w.begin(BO).is_none());
    let counts = &w.here().held[&BO].counts;
    assert_eq!(learned_in(counts), vec![m(1), m(3)]);
    assert_eq!(ask(&mut w, BO, c(TEAM), "so we s", &[], &[]), "wim");
    assert_eq!(ask(&mut w, BO, c(TEAM), "so we r", &[], &[]), "");
    // Turned off while learned: not held.
    assert!(w.begin(CY).is_some());
    w.let_go(CY);
    w.hold(CY, Counts::new(LEARN_TOKENS), &HashMap::new());
    assert!(!w.here().held.contains_key(&CY));
}

#[test]
fn a_learning_that_ends_early_is_given_up() {
    let live = Live::new();
    assert!(live.words(|w| w.begin(BO)).is_some());
    // (Its task panics while it learns.)
    let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _learning = Learning { live: live.clone(), user: BO, held: false };
        panic!("the database went away");
    }));
    assert!(ended.is_err());
    assert!(live.words(|w| w.begin(BO)).is_some());
    live.words(|w| w.given_up(BO));
}

#[test]
fn a_renamed_party_is_mentioned_by_the_handle_it_has_now() {
    let mut learned = Learned::new(HELD_GRAMS);
    let mut w = learned.space(1);
    let handles = HashMap::from([(ADA, "Ada".to_owned()), (CY, "cy".to_owned())]);
    let user = |id: Id, username: &str| -> User {
        serde_json::from_value(json!({ "id": id, "username": username, "display_name": username })).unwrap()
    };
    for who in [BO, AGENT] {
        assert!(w.begin(who).is_some());
        w.hold(who, counts(&[(1, c(TEAM), if who == BO { "Thanks @Ada." } else { "Thanks @cy." })]), &handles);
    }
    // Cy renamed: only the counts that mention them go (learned again at the next request).
    w.heard(&Event::UserUpdated(user(CY, "cyril")));
    assert!(w.here().held.contains_key(&BO) && !w.here().held.contains_key(&AGENT));
    // Renamed while the counts are learned: they are not held, and learned again.
    assert!(w.begin(BO).is_none());
    w.let_go(BO);
    assert!(w.begin(BO).is_some());
    w.heard(&Event::UserUpdated(user(ADA, "adele")));
    w.hold(BO, counts(&[(1, c(TEAM), "Thanks @Ada.")]), &handles);
    assert!(!w.here().held.contains_key(&BO) && w.begin(BO).is_some());
    // A name changed, the handle kept: nothing goes.
    w.hold(BO, counts(&[(1, c(TEAM), "Thanks @adele.")]), &HashMap::from([(ADA, "adele".to_owned())]));
    w.heard(&Event::UserUpdated(user(ADA, "adele")));
    assert!(w.here().held.contains_key(&BO));
}

#[test]
fn the_counts_held_stay_bounded_and_those_in_use_stay() {
    let big = || counts(&[(1, c(TEAM), &(0..100).map(|i| format!("w{i} ")).collect::<String>())]);
    let size = big().size();
    let mut learned = Learned::new(size * 5 / 2);
    // Room for two, in two workspaces: the budget is the installation's.
    hold(&mut learned.space(1), ADA, big());
    hold(&mut learned.space(2), BO, big());
    // Both in use: a third is not held, and not tried again at once.
    hold(&mut learned.space(1), CY, big());
    assert!(!learned.space(1).here().held.contains_key(&CY));
    assert!(learned.space(1).begin(CY).is_none());
    assert_eq!(ask(&mut learned.space(1), CY, c(TEAM), "w", &[], &[]), "");
    // A while later, Ada's out of use: they go to make room.
    learned.space(1).here().held.get_mut(&ADA).unwrap().used = ago(IN_USE.as_secs() + 1);
    learned.space(1).here().refused.insert(CY, ago(RETRY.as_secs() + 1));
    hold(&mut learned.space(1), CY, big());
    assert!(learned.total() <= learned.budget, "{}", learned.total());
    assert!(!learned.space(1).here().held.contains_key(&ADA) && learned.space(1).here().held.contains_key(&CY));
    assert!(learned.space(2).here().held.contains_key(&BO));
    // Grown past the budget with every one in use: the counts that grew go.
    learned.budget = learned.total();
    learned.space(2).heard(&posted(message(9, BO, c(TEAM), "fresh words here", &[])));
    assert!(!learned.space(2).here().held.contains_key(&BO) && learned.space(1).here().held.contains_key(&CY));
}

#[test]
fn the_counts_slide_past_their_limit() {
    // (Each message: a start, three words, a start: five words.)
    let mut counts = Counts::new(12);
    counts.learn(&learnt(1, c(TEAM), None, "we sail today."));
    counts.learn(&learnt(2, c(TEAM), None, "we row again."));
    assert_eq!((counts.tokens, counts.oldest), (10, 0));
    counts.learn(&learnt(3, c(TEAM), None, "we hike then."));
    // Past twelve: the oldest let go, and its words with it; it is not learned again, edited.
    assert_eq!(learned_in(&counts), vec![m(2), m(3)]);
    assert_eq!((counts.tokens, counts.oldest), (10, 2));
    assert!(!counts.knows("sail") && counts.knows("row"));
    counts.learn(&learnt(1, c(TEAM), None, "we sail today."));
    assert!(!counts.knows("sail"));
    assert_eq!(after(&counts, c(TEAM), "and we s"), "");
    // Learned at once, newest first: the same.
    let read = written(&[(1, c(TEAM), "we sail today."), (2, c(TEAM), "we row again."), (3, c(TEAM), "we hike then.")]);
    let at_once = Counts::of(read, false, 12);
    assert_eq!(learned_in(&at_once), vec![m(2), m(3)]);
    assert_eq!((at_once.tokens, at_once.oldest), (10, 2));
    assert_eq!(at_once.grams.len(), counts.grams.len());
    assert_eq!(after(&at_once, c(TEAM), "so we "), "hike");
    assert_eq!(after(&counts, c(TEAM), "so we "), "hike");
    // Read up to the newest only: nothing before the oldest read is learned.
    let read = written(&[(5, c(TEAM), "we fly."), (6, c(TEAM), "we run.")]);
    let newest = Counts::of(read, true, 100);
    assert_eq!(newest.oldest, 5);
}

/// How long learning a person who wrote much takes, and asking after it (`cargo test suggest -- --nocapture` shows it).
/// The machine's pace now: how long a fixed piece of work of the suggestions' kind takes (counting words in a map, as
/// learning does), taken as the slowest of a few tries, so a test build on a busy machine bounds its timings by it.
fn pace(vocabulary: &[String]) -> std::time::Duration {
    (0..3)
        .map(|_| {
            let started = Instant::now();
            let mut counted: std::collections::HashMap<&str, u32> = std::collections::HashMap::new();
            for i in 0..50_000usize {
                *counted.entry(vocabulary[(i * 7919) % vocabulary.len()].as_str()).or_default() += 1;
            }
            std::hint::black_box(&counted);
            started.elapsed()
        })
        .max()
        .unwrap_or_default()
}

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
    let places: Vec<Id> = (0..20).map(c).collect();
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
        words += length;
        written.push(learnt(id, places[(id % 20) as usize], None, &format!("{}.", text.join(" "))));
    }
    written.reverse();
    let started = Instant::now();
    let counts = Counts::of(written, true, LEARN_TOKENS);
    let learning = started.elapsed();
    let mut learned = Learned::new(HELD_GRAMS);
    let mut w = learned.space(1);
    hold(&mut w, BO, counts);
    let size = w.here().held[&BO].counts.size();
    let asked = ["ta0 mo1 ", "ta0 mo1 r", "", "ke3 s", "pa5 ", "zz "];
    let drafts: Vec<String> = (0..MAX_DRAFTS / 2).map(|_| "ta0 mo1 ri2 ke3 su4 pa5. ".repeat(40)).collect();
    let started = Instant::now();
    let rounds = 200;
    for round in 0..rounds {
        ask(&mut w, BO, places[round % 20], asked[round % asked.len()], &drafts, &drafts);
    }
    let each = started.elapsed() / u32::try_from(rounds).unwrap();
    let pace = pace(&vocabulary);
    eprintln!("Learned {words} words in {learning:?} ({size} counts); a suggestion in {each:?}; the machine's pace {pace:?}.");
    // (Bounds for a test build on a busy machine, a release build being many times quicker: 20 ms, or more on a machine
    // slowed down meanwhile, as its pace says: a suggestion takes about a quarter of it, so half of it leaves room.)
    let bound = std::time::Duration::from_millis(20).max(pace / 2);
    assert!(each < bound, "{each:?} (at most {bound:?})");
    assert!(size < HELD_GRAMS, "{size}");
}

// ---------------------------------------------------------------------------------------------------------------------
// Through the API.

async fn ask_api(state: &AppState, me: &User, channel: Id, text: &str) -> ApiResult<String> {
    let form = SuggestFor { thread_root: None, text: text.into() };
    suggest(State(state.clone()), CurrentUser(me.clone()), Path(polybius_protocol::Named::Id(channel)), Json(form))
        .await
        .map(|Json(s)| s.choices.first().map_or(String::new(), |c| c.rest.clone()))
}

async fn post(state: &AppState, me: &User, channel: Id, body: &str) -> Message {
    let form = NewMessage { body: body.into(), thread_root: None, attachments: Vec::new(), anchor: None };
    crate::chat::post_as(state, channel, me, form).await.unwrap().0
}

async fn turn(state: &AppState, me: &User, off: bool) -> ApiResult<Suggestions> {
    let form = EditSuggestions { off_for_me: Some(off) };
    edit(State(state.clone()), CurrentUser(me.clone()), Json(form)).await.map(|Json(s)| s)
}

/// Writes into the database, unannounced, a message of `author`'s (a push's record if `push`), with a voice message
/// whose transcript is `transcript` if given.
async fn record(state: &AppState, channel: Id, author: Id, body: &str, push: bool, transcript: Option<&str>) {
    let conn = state.db.conn().await;
    let id = crate::ids::new();
    conn.execute(
        "INSERT INTO messages (id, channel_id, author_id, body, created_at, push)
         VALUES (?1, ?2, ?3, ?4, (SELECT COALESCE(MAX(created_at), 0) + 1 FROM messages), ?5)",
        (id, channel, author, body, push.then_some("{}")),
    )
    .await
    .unwrap();
    if let Some(transcript) = transcript {
        conn.execute(
            "INSERT INTO attachments (id, message_id, uploader_id, name, mime, size, kind, duration_ms, transcript, created_at)
             VALUES (?1, ?2, ?3, 'voice.webm', 'audio/webm', 1, 'voice', 1000, ?4, 0)",
            (crate::ids::new(), id, author, transcript),
        )
        .await
        .unwrap();
    }
}

/// Bo's counts as held in `state`'s workspace: the messages learned, and the oldest that may be.
fn held_of(state: &AppState, user: Id) -> Option<(Vec<Id>, Timestamp)> {
    state.live.words(|w| w.here().held.get(&user).map(|h| (learned_in(&h.counts), h.counts.oldest)))
}

#[tokio::test]
async fn suggestions_come_from_ones_own_words_place_first() {
    let (state, data, users) = crate::agent_tools::tests::workspace("suggestions").await;
    let (ada, bo, cy, agent) = (&users[0], &users[1], &users[2], &users[3]);
    // #general (1): Ada, Bo, the agent; #team (3): Bo, Cy, the agent; Bo and Cy's conversation (4).
    let (general, team, direct) = (c(1), c(3), c(4));
    post(&state, bo, team, "Shall we meet at noon?").await;
    // Before Bo first asks: a voice message of Bo's (its transcript counts); an agent's message, one an agent wrote in
    // Bo's name and a push of Bo's (none of them counts, however often they say it).
    record(&state, team, bo.id, "", false, Some("Bo hums a tune.")).await;
    post(&state, agent, team, "Bo dances. Bo dances. Bo dances.").await;
    let via = Via { agent_id: agent.id, asked_in: None, asked_thread: None };
    let form = NewMessage { body: "Bo sings. Bo sings. Bo sings.".into(), thread_root: None, attachments: Vec::new(), anchor: None };
    crate::chat::post_via(&state, general, bo, form, via).await.unwrap();
    record(&state, team, bo.id, "Bo pushes. Bo pushes. Bo pushes.", true, None).await;
    // On from the start, from what Bo wrote before (learned from the database at the first request).
    assert_eq!(ask_api(&state, bo, team, "Shall we ").await.unwrap(), "meet");
    assert_eq!(ask_api(&state, bo, team, "So Bo ").await.unwrap(), "hums");
    // (Of Bo's: the two the workspace began with, the question and the voice message.)
    assert_eq!(held_of(&state, bo.id).unwrap().0.len(), 4);
    // Then kept current as Bo writes: each place its own first, then everywhere.
    post(&state, bo, direct, "Shall we go? Shall we go?").await;
    assert_eq!(ask_api(&state, bo, team, "Shall we ").await.unwrap(), "meet");
    assert_eq!(ask_api(&state, bo, direct, "Shall we ").await.unwrap(), "go");
    assert_eq!(ask_api(&state, bo, general, "Shall we ").await.unwrap(), "go");
    assert_eq!(ask_api(&state, bo, team, "Lunch at no").await.unwrap(), "on");
    // Never the agents' words, nor what an agent wrote in Bo's name, heard live either.
    post(&state, agent, team, "Shall we dance? Shall we dance? Shall we dance?").await;
    let form = NewMessage { body: "Shall we sing? Shall we sing? Shall we sing?".into(), thread_root: None, attachments: Vec::new(), anchor: None };
    crate::chat::post_via(&state, general, bo, form, via).await.unwrap();
    assert_eq!(ask_api(&state, bo, general, "Shall we ").await.unwrap(), "go");
    // Bo's drafts elsewhere count.
    let body = "Shall we swim? Shall we swim? Shall we swim?".into();
    let draft = DraftUpdate { body, ..DraftUpdate::empty_in((general, None)) };
    crate::drafts::take(&state, 1, bo.id, draft, Arc::<[Id]>::from(vec![ada.id, bo.id, agent.id])).await;
    assert_eq!(ask_api(&state, bo, direct, "Shall we ").await.unwrap(), "go");
    assert_eq!(ask_api(&state, bo, team, "So we sw").await.unwrap(), "im");
    // (The draft in the place asked about is the box itself.)
    assert_eq!(ask_api(&state, bo, general, "So we sw").await.unwrap(), "");
    // Edited, and deleted.
    let first = crate::chat::messages_in(&state.db, team, None, None).await.unwrap();
    let mine = first.iter().find(|m| m.body == "Shall we meet at noon?").unwrap().id;
    let form = polybius_protocol::EditMessage { body: "Shall we eat at noon?".into(), attachments: Vec::new(), remove: Vec::new() };
    let _ = crate::chat::edit_message(State(state.clone()), CurrentUser(bo.clone()), Path(polybius_protocol::Named::Id(mine)), Json(form)).await.unwrap();
    assert_eq!(ask_api(&state, bo, team, "Shall we ").await.unwrap(), "eat");
    crate::chat::delete_message(State(state.clone()), CurrentUser(bo.clone()), Path(polybius_protocol::Named::Id(mine))).await.unwrap();
    // (Nothing left of the place's: everywhere, the draft elsewhere first.)
    assert_eq!(ask_api(&state, bo, team, "Shall we ").await.unwrap(), "swim");
    // A party mentioned, then renamed: mentioned by the handle it has now.
    post(&state, bo, general, "Thanks @ada.").await;
    assert_eq!(ask_api(&state, bo, general, "Thanks @").await.unwrap(), "ada");
    let rename = EditProfile { username: Some("adele".into()), ..EditProfile::default() };
    let _ = crate::profile::edit(State(state.clone()), CurrentUser(ada.clone()), Json(rename)).await.unwrap();
    assert_eq!(ask_api(&state, bo, general, "Thanks @").await.unwrap(), "adele");
    // Turned off by Bo, for Bo alone, on every device of theirs; on again.
    let mut heard = state.live.listen();
    assert!(turn(&state, bo, true).await.unwrap().off_for_me);
    let told = Event::SuggestionsChanged(Suggestions { off_for_me: true });
    assert!(heard.drain().iter().any(|(to, e)| *to == Some(vec![bo.id]) && *e == told));
    assert_eq!(ask_api(&state, bo, team, "Shall we ").await.unwrap(), "");
    assert!(held_of(&state, bo.id).is_none());
    let Json(seen) = view(State(state.clone()), CurrentUser(bo.clone())).await.unwrap();
    assert!(seen.off_for_me);
    assert!(!turn(&state, bo, false).await.unwrap().off_for_me);
    assert_eq!(ask_api(&state, bo, direct, "Shall we ").await.unwrap(), "go");
    // Empty, whitespace-only, stray zero-width anchor, and file-only prompts never return suggestions from the API.
    for blank in ["", " ", "   \t\n\u{00a0}", "\u{200b}", "\u{200b}  ", "\u{fffc}", "\u{fffc} "] {
        assert_eq!(ask_api(&state, bo, team, blank).await.unwrap(), "", "api suggested for {blank:?}");
    }
    // Cy has words of their own; never in a place one is not in; an agent has none.
    assert_eq!(ask_api(&state, cy, team, "Shall we ").await.unwrap(), "");
    assert!(ask_api(&state, cy, general, "Shall we ").await.is_err());
    assert_eq!(ask_api(&state, agent, team, "Shall we ").await.unwrap(), "");
    assert!(matches!(turn(&state, agent, true).await, Err(ApiError::Forbidden(_))));
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
}

#[tokio::test]
async fn the_newest_are_learned_in_batches_and_the_window_slides() {
    let (state, data, users) = crate::agent_tools::tests::workspace("suggestions-window").await;
    let (bo, cy) = (&users[1], &users[2]);
    let team = c(3);
    // (Twelve words at most, read two messages at a time; each message here is five: a start, three words, a start.)
    state.live.words(|w| w.set_limits(Limits { tokens: 12, batch: 2 }));
    let mut posted = Vec::new();
    for word in ["row", "sail", "hike", "swim", "run", "fly"] {
        posted.push(post(&state, bo, team, &format!("Shall we {word}?")).await);
    }
    let ids: Vec<Id> = posted.iter().map(|m| m.id).collect();
    // Read from the newest, two at a time, until twelve words (by spaces: four messages); then the oldest let go past
    // twelve counted: the two newest stay.
    assert_eq!(ask_api(&state, bo, team, "Shall we r").await.unwrap(), "un");
    assert_eq!(ask_api(&state, bo, team, "Shall we sw").await.unwrap(), "");
    assert_eq!(held_of(&state, bo.id), Some((vec![ids[4], ids[5]], posted[3].created_at + 1)));
    // Bo writes on: the window slides, the oldest let go.
    let dive = post(&state, bo, team, "Shall we dive?").await;
    assert_eq!(held_of(&state, bo.id), Some((vec![ids[5], dive.id], posted[4].created_at + 1)));
    assert_eq!(ask_api(&state, bo, team, "Shall we r").await.unwrap(), "");
    assert_eq!(ask_api(&state, bo, team, "Shall we d").await.unwrap(), "ive");
    // A message from before the window, edited, stays out.
    let form = polybius_protocol::EditMessage { body: "Shall we zoom?".into(), attachments: Vec::new(), remove: Vec::new() };
    let _ = crate::chat::edit_message(State(state.clone()), CurrentUser(bo.clone()), Path(polybius_protocol::Named::Id(ids[2])), Json(form)).await.unwrap();
    assert_eq!(ask_api(&state, bo, team, "Shall we z").await.unwrap(), "");
    // Fewer words than the limit, over several batches: all of them (with the one Cy began with), nothing left out.
    for word in ["Yes.", "Sure.", "Fine."] {
        post(&state, cy, team, word).await;
    }
    assert_eq!(ask_api(&state, cy, team, "Su").await.unwrap(), "re");
    let (learned, oldest) = held_of(&state, cy.id).unwrap();
    assert_eq!((learned.len(), oldest), (4, 0));
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
}

#[tokio::test]
async fn the_models_choice_goes_and_ones_own_stays() {
    let data = std::env::temp_dir().join(format!("polybius-suggest-migration-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir_all(&data).unwrap();
    let path = data.join("workspace.db").to_string_lossy().into_owned();
    let version = crate::db::MIGRATIONS.iter().position(|m| m.sql().contains("messages_by_author")).unwrap() + 1;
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
    assert!(off_for(&db, crate::ids::u(2)).await);
    drop(db);
    let _ = std::fs::remove_dir_all(&data);
}
