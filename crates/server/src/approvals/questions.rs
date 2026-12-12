//! Questions an agent asks people (its `ask` tool), each with its prepared answers, on a card of their own: one copy in
//! the agent's direct conversation with each person it names, every copy one request, as the other cards are. Any of
//! them answers, from any device: the answers picked so far are kept for the request (`request_picks`), so every copy
//! shows the same ones as they change (`pick`), and the first full answer is the answer (`answer`): every copy says who
//! answered and what, no one answers it again, and the agent is told, woken for it if idle. Questions never go out of
//! date and are never replaced: they wait until someone answers.
//!
//! What a card asks is kept as its summary, `{"title": …, "questions": [{"text", "choices", "multiple"}]}`, and its
//! answer, once given, as its result: the places of the answers picked, question by question (`[[0], [1, 2]]`).

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{AnswerQuestions, Id, PermissionRequest, PickAnswers, RequestQuestion, User};
use serde::{Deserialize, Serialize};

use super::{ANSWERED, Card, Place, QUESTIONS, THE_PEOPLE, card_for, decided_already, late, post_copies, resolve, retell};
use crate::{
    AppState,
    auth::CurrentUser,
    db::{Db, RowIds, now},
    error::{ApiError, ApiResult, to_completion},
};

/// How many people one card asks at most.
pub(crate) const MAX_PEOPLE: usize = 20;
/// How many questions one card asks at most.
pub(crate) const MAX_QUESTIONS: usize = 10;
/// How many prepared answers one question offers at most (and at least two).
pub(crate) const MAX_CHOICES: usize = 10;
/// How long a card's title is at most, in characters.
pub(crate) const MAX_TITLE: usize = 200;
/// How long a question is at most, in characters.
pub(crate) const MAX_QUESTION: usize = 1_000;
/// How long a prepared answer is at most, in characters.
pub(crate) const MAX_CHOICE: usize = 300;

/// What a card asks: its title and its questions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Asked {
    pub title: String,
    pub questions: Vec<Question>,
}

/// One question: its words, its prepared answers, whether more than one may be picked, and the answers the agent
/// recommends (by their places in `choices`; none on cards from before recommendations): they are picked for its
/// people as the card is posted, and each card marks them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Question {
    pub text: String,
    pub choices: Vec<String>,
    #[serde(default)]
    pub multiple: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recommended: Vec<u32>,
}

impl Asked {
    /// What a card asks, from its summary (none if it is not one).
    pub(crate) fn kept(summary: &str) -> Option<Asked> {
        serde_json::from_str(summary).ok()
    }

    /// Why it cannot be asked, if it cannot: a title, between one and `MAX_QUESTIONS` questions, each with words and
    /// between two and `MAX_CHOICES` distinct answers, none empty, none too long.
    pub(crate) fn refused(&self) -> Option<String> {
        let long = |text: &str, max: usize| text.chars().count() > max;
        if self.title.trim().is_empty() {
            return Some("Give the card a `title`.".into());
        }
        if long(&self.title, MAX_TITLE) {
            return Some(format!("The `title` is {MAX_TITLE} characters at most."));
        }
        if self.questions.is_empty() || self.questions.len() > MAX_QUESTIONS {
            return Some(format!("Ask between 1 and {MAX_QUESTIONS} `questions`."));
        }
        for (i, question) in self.questions.iter().enumerate() {
            let n = i + 1;
            if question.text.trim().is_empty() {
                return Some(format!("Question {n} has no `text`."));
            }
            if long(&question.text, MAX_QUESTION) {
                return Some(format!("Question {n}'s `text` is {MAX_QUESTION} characters at most."));
            }
            if question.choices.len() < 2 || question.choices.len() > MAX_CHOICES {
                return Some(format!("Question {n} needs between 2 and {MAX_CHOICES} `choices`."));
            }
            for (j, choice) in question.choices.iter().enumerate() {
                if choice.trim().is_empty() {
                    return Some(format!("Question {n}'s choice {} is empty.", j + 1));
                }
                if long(choice, MAX_CHOICE) {
                    return Some(format!("Question {n}'s choice {} is {MAX_CHOICE} characters at most.", j + 1));
                }
                if question.choices[..j].iter().any(|other| other.trim() == choice.trim()) {
                    return Some(format!("Question {n} offers \"{}\" twice.", choice.trim()));
                }
            }
            let recommended = &question.recommended;
            if recommended.iter().any(|&r| usize::try_from(r).map_or(true, |r| r >= question.choices.len())) {
                return Some(format!("Question {n} recommends an answer it does not offer."));
            }
            if recommended.iter().enumerate().any(|(k, r)| recommended[..k].contains(r)) {
                return Some(format!("Question {n} recommends an answer twice."));
            }
            if !question.multiple && recommended.len() > 1 {
                return Some(format!("Question {n} takes one answer: recommend one at most."));
            }
        }
        None
    }

    /// Why `picked` cannot be the answers picked to question `question` (by their places), if it cannot: a question it
    /// asks, answers it offers, each once, and one at most where only one may be picked.
    fn refused_pick(&self, question: u32, picked: &[u32]) -> Option<String> {
        let Some(asked) = usize::try_from(question).ok().and_then(|q| self.questions.get(q)) else {
            return Some(format!("There is no question {question}: they are numbered from 0."));
        };
        if picked.iter().any(|&p| usize::try_from(p).map_or(true, |p| p >= asked.choices.len())) {
            return Some(format!("Question {question} offers {} answers, numbered from 0.", asked.choices.len()));
        }
        if picked.iter().enumerate().any(|(i, p)| picked[..i].contains(p)) {
            return Some("An answer is picked once.".into());
        }
        if !asked.multiple && picked.len() > 1 {
            return Some(format!("Question {question} takes one answer."));
        }
        None
    }

    /// Why `answers` cannot be the answer, if it cannot: one per question, in order, each a pick it allows, and none
    /// left without one (exactly one where only one may be picked, at least one where several may).
    fn refused_answers(&self, answers: &[Vec<u32>]) -> Option<String> {
        if answers.len() != self.questions.len() {
            return Some(format!("Answer every question: {} answers, one per question, in order.", self.questions.len()));
        }
        for (i, picked) in answers.iter().enumerate() {
            let question = u32::try_from(i).unwrap_or(u32::MAX);
            if let Some(refused) = self.refused_pick(question, picked) {
                return Some(refused);
            }
            if picked.is_empty() {
                return Some(format!("Question {question} has no answer."));
            }
        }
        None
    }

    /// The answers picked to question `i` (by their places), in words.
    pub(crate) fn picked_words(&self, i: usize, picked: &[u32]) -> Vec<String> {
        let choices = self.questions.get(i).map(|q| q.choices.as_slice()).unwrap_or_default();
        picked.iter().filter_map(|&p| usize::try_from(p).ok().and_then(|p| choices.get(p))).cloned().collect()
    }

    /// What every copy of the card says, in Markdown: its title and its questions, each with its answers.
    fn body(&self) -> String {
        let mut body = format!("**{}**\n", self.title.trim());
        for (i, question) in self.questions.iter().enumerate() {
            let pick = if question.multiple { "one or more" } else { "one" };
            body.push_str(&format!("\n{}. {} ({pick})\n", i + 1, question.text.trim()));
            for (j, choice) in question.choices.iter().enumerate() {
                let recommended = if question.recommended.contains(&(j as u32)) { " (recommended)" } else { "" };
                body.push_str(&format!("   - {}{recommended}\n", choice.trim()));
            }
        }
        body
    }

    /// What every copy says once `by` answered, in Markdown: each question with its answer.
    fn answered(&self, by: &User, answers: &[Vec<u32>]) -> String {
        let mut said = format!("Answered by {}:", by.display_name);
        for (i, question) in self.questions.iter().enumerate() {
            let picked = self.picked_words(i, answers.get(i).map(Vec::as_slice).unwrap_or_default());
            said.push_str(&format!("\n{}. {} **{}**", i + 1, question.text.trim(), picked.join("; ")));
        }
        said
    }
}

/// Posts questions (`asked`, checked already) for `people` (each a person, at least one) to answer: one copy in the
/// agent's direct conversation with each of them, every copy one request, the first answer the answer. (`place`: where
/// the work was asked, where the agent is told the answer.) Answers the request's id.
pub(crate) async fn ask(state: &AppState, place: &Place, people: &[User], asked: &Asked) -> ApiResult<Id> {
    let summary = serde_json::to_string(asked).map_err(|_| ApiError::Internal)?;
    // What the agent recommends starts picked, by it, on every copy as it goes out: one click sends it, and any other
    // pick replaces it.
    let picked = asked
        .questions
        .iter()
        .enumerate()
        .filter(|(_, question)| !question.recommended.is_empty())
        .map(|(n, question)| Ok((n as u32, serde_json::to_string(&question.recommended).map_err(|_| ApiError::Internal)?)))
        .collect::<ApiResult<Vec<(u32, String)>>>()?;
    let card = Card {
        kind: QUESTIONS,
        tool: "ask",
        action: asked.title.trim(),
        summary: &summary,
        deciders: THE_PEOPLE,
        shown: String::new(),
        proposal: None,
        replaces_waiting: false,
        replaced_clashed: false,
        by_polybius: false,
        subject: None,
        picked: &picked,
    };
    let who = if people.len() == 1 { "You are".to_owned() } else { format!("{} people are", people.len()) };
    let body = format!("{}\n{who} asked, each here: whoever answers first answers for all.", asked.body());
    Ok(post_copies(state, place, people, &body, &card).await?.0)
}

/// The questions a card shows, from its summary (their picks filled in after, see `fill_picked`).
pub(super) fn shown(summary: &str) -> Vec<RequestQuestion> {
    let Some(asked) = Asked::kept(summary) else { return Vec::new() };
    asked
        .questions
        .into_iter()
        .map(|q| RequestQuestion {
            text: q.text,
            choices: q.choices,
            multiple: q.multiple,
            picked: Vec::new(),
            recommended: q.recommended,
        })
        .collect()
}

/// The answers picked so far to the questions of `requests`: each request, question, picks and who picked them last.
pub(crate) async fn picks_of(db: &Db, requests: &[Id]) -> ApiResult<Vec<(Id, u32, Vec<u32>, Id)>> {
    if requests.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = vec!["?"; requests.len()].join(", ");
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            format!(
                "SELECT request_id, question, picked, picked_by FROM request_picks WHERE request_id IN ({placeholders})
                 ORDER BY request_id, question"
            ),
            turso::params_from_iter(requests.iter().copied()),
        )
        .await?;
    let mut picks = Vec::new();
    while let Some(row) = rows.next().await? {
        let picked: String = row.get(2)?;
        let question = u32::try_from(row.get::<i64>(1)?).unwrap_or(u32::MAX);
        picks.push((row.id(0)?, question, serde_json::from_str(&picked).unwrap_or_default(), row.id(3)?));
    }
    Ok(picks)
}

/// Fills in a questions card's picks: its answer once answered (`result`), else the answers picked so far.
pub(super) fn fill_picked(request: &mut PermissionRequest, result: Option<&str>, picks: &[(Id, u32, Vec<u32>, Id)]) {
    let answers: Option<Vec<Vec<u32>>> = result.and_then(|r| serde_json::from_str(r).ok());
    for (i, question) in request.questions.iter_mut().enumerate() {
        question.picked = match &answers {
            Some(answers) => answers.get(i).cloned().unwrap_or_default(),
            None => picks
                .iter()
                .find(|(r, q, _, _)| *r == request.id && usize::try_from(*q).ok() == Some(i))
                .map(|(_, _, picked, _)| picked.clone())
                .unwrap_or_default(),
        };
    }
}

/// The questions request `id` (any of its cards, or itself) for `me` to answer: its id and what it asks, if `me` is one
/// of its people and it still waits; else why not.
async fn for_answer(db: &Db, me: &User, id: Id) -> ApiResult<(Id, Asked)> {
    let found = resolve(db, id).await?.ok_or_else(|| ApiError::NotFound("This request does not exist.".into()))?;
    if found.kind != QUESTIONS {
        return Err(ApiError::BadRequest("This card asks no questions: approve or deny it instead.".into()));
    }
    let id = found.request;
    if me.is_agent {
        return Err(ApiError::Forbidden("An agent never answers an agent's questions on a card.".into()));
    }
    let (summary, state_now): (String, String) = {
        let conn = db.conn().await;
        let mut rows = conn.query("SELECT summary, state FROM agent_requests WHERE request_id = ?1 LIMIT 1", [id]).await?;
        let Some(row) = rows.next().await? else { return Err(ApiError::Internal) };
        (row.get(0)?, row.get(1)?)
    };
    // (Settled first: withdrawn, its copies are gone, so its people are no longer known by them; a pick or an answer
    // from a page that still showed it is told why it is too late.)
    if state_now != "pending" {
        return Err(decided_already(db, id).await);
    }
    if !super::targets(db, id).await?.iter().any(|&(person, _)| person == me.id) {
        return Err(ApiError::Forbidden("Only the people these questions were asked of can answer them.".into()));
    }
    Ok((id, Asked::kept(&summary).ok_or(ApiError::Internal)?))
}

/// Whether the request `id` still waits.
async fn still_waiting(db: &Db, id: Id) -> ApiResult<bool> {
    let conn = db.conn().await;
    let mut rows = conn.query("SELECT 1 FROM agent_requests WHERE request_id = ?1 AND state = 'pending' LIMIT 1", [id]).await?;
    Ok(rows.next().await?.is_some())
}

/// `PUT /api/agent/requests/{id}/picked`: one of a questions card's people picks answers to one of its questions, not
/// answering yet (none picked: the pick is taken back). The picks are the request's, so every copy shows them, on every
/// device of each of its people, until the card is answered. Answers the card, as `me` sees it.
pub async fn pick(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<PickAnswers>,
) -> ApiResult<Json<PermissionRequest>> {
    to_completion(async move {
        let (id, asked) = for_answer(&state.db, &me, id).await?;
        if let Some(refused) = asked.refused_pick(form.question, &form.picked) {
            return Err(ApiError::BadRequest(refused.into()));
        }
        // (Only while the questions wait: an answer given between the check above and this keeps what it answered.)
        let waiting = "EXISTS (SELECT 1 FROM agent_requests WHERE request_id = ?1 AND state = 'pending')";
        let changed = {
            let conn = state.db.conn().await;
            if form.picked.is_empty() {
                conn.execute(
                    format!("DELETE FROM request_picks WHERE request_id = ?1 AND question = ?2 AND {waiting}"),
                    (id, i64::from(form.question)),
                )
                .await?
            } else {
                let picked = serde_json::to_string(&form.picked).map_err(|_| ApiError::Internal)?;
                conn.execute(
                    format!(
                        "INSERT OR REPLACE INTO request_picks (request_id, question, picked, picked_by, at)
                         SELECT ?1, ?2, ?3, ?4, ?5 WHERE {waiting}"
                    ),
                    (id, i64::from(form.question), picked, me.id, now()),
                )
                .await?
            }
        };
        if changed == 0 && !still_waiting(&state.db, id).await? {
            return Err(decided_already(&state.db, id).await);
        }
        retell(&state, id).await;
        card_for(&state, id, &me).await
    })
    .await
}

/// `POST /api/agent/requests/{id}/answer`: one of a questions card's people answers every question. The first answer
/// is the answer, for every copy: each says who answered and what, the picks are dropped, the log says it, and the
/// agent is told, woken for it if idle. Answers the card, as `me` sees it.
pub async fn answer(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<AnswerQuestions>,
) -> ApiResult<Json<PermissionRequest>> {
    to_completion(async move { answer_with(&state, &me, id, &form.answers).await }).await
}

/// `answer`, by `me`.
pub(crate) async fn answer_with(state: &AppState, me: &User, id: Id, answers: &[Vec<u32>]) -> ApiResult<Json<PermissionRequest>> {
    let (id, asked) = for_answer(&state.db, me, id).await?;
    if let Some(refused) = asked.refused_answers(answers) {
        return Err(ApiError::BadRequest(refused.into()));
    }
    let result = serde_json::to_string(answers).map_err(|_| ApiError::Internal)?;
    let said = asked.answered(me, answers);
    if !super::settle_saying(&state.db, id, ANSWERED, Some(me), Some(said.clone()), Some(&result)).await? {
        return Err(decided_already(&state.db, id).await);
    }
    {
        let conn = state.db.conn().await;
        conn.execute("DELETE FROM request_picks WHERE request_id = ?1", [id]).await?;
    }
    tracing::info!("{} answered the agent's questions {id}", me.username);
    retell(state, id).await;
    super::write_down(state, None, me, format!("{} answered card {id} ({QUESTIONS}).", me.display_name)).await;
    let told = format!(
        "{} answered your questions (request {id}), \"{}\". {}",
        me.display_name,
        asked.title.trim(),
        answered_in_words(&asked, answers)
    );
    late::note(state, id, &told, late::Wake::Yes).await;
    card_for(state, id, me).await
}

/// The answers, in words, for the agent: each question with what was picked.
pub(crate) fn answered_in_words(asked: &Asked, answers: &[Vec<u32>]) -> String {
    asked
        .questions
        .iter()
        .enumerate()
        .map(|(i, q)| {
            let picked = asked.picked_words(i, answers.get(i).map(Vec::as_slice).unwrap_or_default());
            format!("{}. {} Answer: {}.", i + 1, q.text.trim(), picked.join("; "))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use axum::{
        Json,
        extract::{Path, State},
    };
    use polybius_protocol::{AnswerQuestions, Id, Message, Named, PickAnswers, User};

    use super::super::{WITHDRAWN, decide_with, for_viewer, late, waiting};
    use super::*;
    use crate::ids::{c, u};

    /// A workspace in `data` with Ada (a head), Bo and Cy (members) and the agent Claude, all in #general; and Bo and
    /// Cy asked, by Claude working for Bo in #general, where and with whom to lunch.
    async fn asked(data: &std::path::Path) -> (AppState, [User; 4], Id) {
        let _ = std::fs::remove_dir_all(data);
        std::fs::create_dir_all(data).unwrap();
        let state = crate::open_workspace(crate::layout::Layout::within(data)).await.unwrap();
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO users (id, username, display_name, role, is_agent, created_at)
                 VALUES ('{u1}', 'ada', 'Ada', 'head', 0, 1), ('{u2}', 'bo', 'Bo', 'member', 0, 2),
                        ('{u3}', 'cy', 'Cy', 'member', 0, 3), ('{u4}', 'claude', 'Claude', 'agent', 1, 4);
                 INSERT INTO channels (id, kind, name, created_by, created_at) VALUES ('{c1}', 'channel', 'general', '{u1}', 0);
                 INSERT INTO members (channel_id, user_id, joined_at)
                 VALUES ('{c1}', '{u1}', 0), ('{c1}', '{u2}', 0), ('{c1}', '{u3}', 0), ('{c1}', '{u4}', 0);",
                c1 = c(1),
                u1 = u(1),
                u2 = u(2),
                u3 = u(3),
                u4 = u(4),
            ))
            .await
            .unwrap();
        let users = crate::auth::all_users(&state.db).await.unwrap();
        let [ada, bo, cy, claude] = [users[0].clone(), users[1].clone(), users[2].clone(), users[3].clone()];
        let general = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
        let place = Place { channel: general, thread_root: None, asker: bo.clone(), agent: claude.clone() };
        let id = ask(&state, &place, &[bo.clone(), cy.clone()], &lunch()).await.unwrap();
        (state, [ada, bo, cy, claude], id)
    }

    /// Two questions: one answer to the first, one or more to the second.
    fn lunch() -> Asked {
        Asked {
            title: "Lunch".into(),
            questions: vec![
                Question {
                    text: "Where?".into(),
                    choices: vec!["Here".into(), "There".into()],
                    multiple: false,
                    recommended: Vec::new(),
                },
                Question {
                    text: "With?".into(),
                    choices: vec!["Ada".into(), "Bo".into(), "Cy".into()],
                    multiple: true,
                    recommended: Vec::new(),
                },
            ],
        }
    }

    /// The card of request `id` in `who`'s conversation with `agent`, as `who` sees it there.
    async fn card_of(state: &AppState, who: &User, agent: &User, id: Id) -> Message {
        let direct = crate::chat::direct_of(&state.db, agent.id, who.id).await.unwrap().unwrap();
        let mut all = crate::chat::messages_in(&state.db, direct.id, None, None).await.unwrap();
        all.retain(|m| m.permission.as_ref().is_some_and(|p| p.id == id));
        for_viewer(&state.db, &mut all, who).await.unwrap();
        assert_eq!(all.len(), 1, "one card of it in each conversation");
        all.remove(0)
    }

    /// The cards waiting in the conversation `channel`, as `who` asks for them.
    async fn waiting_in(state: &AppState, who: &User, channel: Id) -> ApiResult<Json<Vec<Message>>> {
        waiting(State(state.clone()), CurrentUser(who.clone()), Path(Named::Id(channel))).await
    }

    async fn pick_as(state: &AppState, who: &User, id: Id, question: u32, picked: &[u32]) -> ApiResult<Json<PermissionRequest>> {
        let form = PickAnswers { question, picked: picked.to_vec() };
        pick(State(state.clone()), CurrentUser(who.clone()), Path(id), Json(form)).await
    }

    async fn answer_as(state: &AppState, who: &User, id: Id, answers: &[&[u32]]) -> ApiResult<Json<PermissionRequest>> {
        let form = AnswerQuestions { answers: answers.iter().map(|a| a.to_vec()).collect() };
        answer(State(state.clone()), CurrentUser(who.clone()), Path(id), Json(form)).await
    }

    #[test]
    fn what_cannot_be_asked_is_refused() {
        assert_eq!(lunch().refused(), None);
        let with = |change: fn(&mut Asked)| {
            let mut asked = lunch();
            change(&mut asked);
            asked.refused().unwrap_or_default()
        };
        assert!(with(|a| a.title = " ".into()).contains("title"));
        assert!(with(|a| a.title = "t".repeat(MAX_TITLE + 1)).contains("title"));
        assert!(with(|a| a.questions.clear()).contains("questions"));
        assert!(with(|a| a.questions = vec![a.questions[0].clone(); MAX_QUESTIONS + 1]).contains("questions"));
        assert!(with(|a| a.questions[1].text = String::new()).starts_with("Question 2 has no"));
        assert!(with(|a| a.questions[0].text = "q".repeat(MAX_QUESTION + 1)).starts_with("Question 1's `text`"));
        assert!(with(|a| a.questions[0].choices.truncate(1)).contains("between 2 and"));
        assert!(with(|a| a.questions[0].choices = vec!["x".into(); MAX_CHOICES + 1]).contains("between 2 and"));
        assert!(with(|a| a.questions[1].choices[2] = " ".into()).ends_with("choice 3 is empty."));
        assert!(with(|a| a.questions[1].choices[2] = "c".repeat(MAX_CHOICE + 1)).contains("choice 3 is"));
        assert!(with(|a| a.questions[1].choices[2] = "Bo ".into()).ends_with("offers \"Bo\" twice."));
        // What it recommends is among its answers, each once, one at most where one is taken.
        assert_eq!(with(|a| a.questions[1].recommended = vec![0, 2]), "");
        assert!(with(|a| a.questions[1].recommended = vec![3]).contains("does not offer"));
        assert!(with(|a| a.questions[1].recommended = vec![1, 1]).contains("twice"));
        assert!(with(|a| a.questions[0].recommended = vec![0, 1]).contains("recommend one at most"));
    }

    #[tokio::test]
    async fn what_the_agent_recommends_is_marked_and_picked_until_someone_picks_otherwise() {
        let data = std::env::temp_dir().join(format!("polybius-questions-recommended-{}", std::process::id()));
        let (state, [_ada, bo, cy, claude], _) = asked(&data).await;
        let general = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
        let place = Place { channel: general, thread_root: None, asker: bo.clone(), agent: claude.clone() };
        let mut recommending = lunch();
        recommending.questions[0].recommended = vec![1];
        recommending.questions[1].recommended = vec![0, 2];
        let id = ask(&state, &place, &[bo.clone(), cy.clone()], &recommending).await.unwrap();
        let card = card_of(&state, &cy, &claude, id).await;
        assert!(card.body.contains("   - Here\n   - There (recommended)\n"), "{}", card.body);
        let shown = card.permission.unwrap();
        assert_eq!((shown.questions[0].recommended.as_slice(), shown.questions[1].recommended.as_slice()), (&[1][..], &[0, 2][..]));
        // Picked to start with, on every copy: sent as it is, or picked otherwise first.
        assert_eq!((shown.questions[0].picked.as_slice(), shown.questions[1].picked.as_slice()), (&[1][..], &[0, 2][..]));
        assert_eq!(pick_as(&state, &bo, id, 0, &[0]).await.unwrap().0.questions[0].picked, [0]);
        let Json(answered) = answer_as(&state, &cy, id, &[&[0], &[0, 2]]).await.unwrap();
        assert_eq!(answered.questions[1].recommended, [0, 2], "an answered card still says what was recommended");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_card_still_waiting_deleted_withdraws_its_request_and_an_answered_one_stays_until_deleted() {
        let data = std::env::temp_dir().join(format!("polybius-questions-withdrawn-{}", std::process::id()));
        let (state, [ada, bo, cy, claude], id) = asked(&data).await;
        let delete_as = |who: &User, card: Id| {
            let (state, who) = (state.clone(), who.clone());
            async move { crate::chat::delete_message(State(state), CurrentUser(who), Path(Named::Id(card))).await }
        };
        let cys = card_of(&state, &cy, &claude, id).await;
        // Only who may delete it as a message: Cy's copy is the agent's, not Cy's or Bo's.
        assert!(matches!(delete_as(&cy, cys.id).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(delete_as(&bo, cys.id).await, Err(ApiError::Forbidden(_) | ApiError::NotFound(_))));
        // Bo replied under his copy, in its thread.
        let bos = card_of(&state, &bo, &claude, id).await;
        let reply = {
            let conn = state.db.conn().await;
            let mut row = crate::chat::NewRow::new(bos.channel_id, bo.id, "Asking Cy first.");
            row.thread_root = Some(bos.id);
            crate::chat::insert_message(&conn, row).await.unwrap()
        };
        // The agent deletes one copy: the request is withdrawn, and no one answers it any more. Cy's copy goes; Bo's
        // stays, with his reply, saying it was withdrawn.
        delete_as(&claude, cys.id).await.unwrap();
        let cys_direct = crate::chat::direct_of(&state.db, claude.id, cy.id).await.unwrap().unwrap();
        let all = crate::chat::messages_in(&state.db, cys_direct.id, None, None).await.unwrap();
        assert!(all.iter().all(|m| m.permission.is_none()), "Cy's copy gone");
        let kept = card_of(&state, &bo, &claude, id).await;
        assert_eq!((kept.id, kept.permission.as_ref().unwrap().state.as_str()), (bos.id, WITHDRAWN));
        assert!(crate::chat::message_by_id(&state.db, reply).await.unwrap().is_some(), "Bo's reply stays");
        for who in [&bo, &cy] {
            let direct = crate::chat::direct_of(&state.db, claude.id, who.id).await.unwrap().unwrap();
            assert!(waiting_in(&state, who, direct.id).await.unwrap().0.is_empty());
        }
        assert!(matches!(answer_as(&state, &bo, id, &[&[0], &[0]]).await, Err(ApiError::Conflict(_))));
        // Cy, whose copy went, picking or answering from a page that still showed it, is told why it is too late, not
        // that it was never asked of him.
        let late = answer_as(&state, &cy, id, &[&[0], &[0]]).await;
        assert!(matches!(&late, Err(ApiError::Conflict(said)) if said.english() == "Claude withdrew it."), "{late:?}");
        let late = pick_as(&state, &cy, id, 0, &[0]).await;
        assert!(matches!(&late, Err(ApiError::Conflict(said)) if said.english() == "Claude withdrew it."), "{late:?}");
        // Its record stays, withdrawn by the agent, for its `requests`.
        let kept = late::of_agent(&state.db, claude.id, Some(id), 1).await.unwrap();
        assert_eq!((kept[0].state.as_str(), kept[0].decided_by.as_deref()), (WITHDRAWN, Some("Claude")));
        assert_eq!(super::super::recorded(&state.db, id).await.unwrap().map(|(s, _)| s).as_deref(), Some(WITHDRAWN));
        // An answered card stays in the conversation, as any message, until someone deletes it: then that copy alone.
        let general = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
        let place = Place { channel: general, thread_root: None, asker: bo.clone(), agent: claude.clone() };
        let second = ask(&state, &place, &[bo.clone(), cy.clone()], &lunch()).await.unwrap();
        let _answered = answer_as(&state, &bo, second, &[&[0], &[1]]).await.unwrap();
        let bos = card_of(&state, &bo, &claude, second).await;
        assert_eq!(bos.permission.as_ref().unwrap().state, ANSWERED);
        delete_as(&claude, bos.id).await.unwrap();
        assert_eq!(card_of(&state, &cy, &claude, second).await.permission.unwrap().state, ANSWERED, "Cy's copy stays");
        assert_eq!(super::super::recorded(&state.db, second).await.unwrap().map(|(s, _)| s).as_deref(), Some(ANSWERED));
        // A head deletes a waiting card in their own conversation with the agent the same way: withdrawn, by them.
        let third = ask(&state, &place, std::slice::from_ref(&ada), &lunch()).await.unwrap();
        delete_as(&ada, third).await.unwrap();
        let kept = late::of_agent(&state.db, claude.id, Some(third), 1).await.unwrap();
        assert_eq!((kept[0].state.as_str(), kept[0].decided_by.as_deref()), (WITHDRAWN, Some("Ada")));
        // The agent is told, as of a decision, since it was not the one who deleted it (and was not told of its own).
        let request = format!("request {third}");
        let told = late::told_in_tests().iter().find(|t| t.said.contains(&request)).cloned().expect("told");
        assert!(told.said.starts_with("Ada deleted your card \"Lunch\" while it waited"), "{}", told.said);
        assert_eq!((told.agent, told.wake), (claude.id, late::Wake::Yes));
        let first = format!("request {id}");
        assert!(!late::told_in_tests().iter().any(|t| t.said.contains(&first) && t.said.contains("deleted your card")));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn questions_go_to_each_person_asked_and_the_first_answer_answers_for_all() {
        let data = std::env::temp_dir().join(format!("polybius-questions-{}", std::process::id()));
        let (state, [ada, bo, cy, claude], id) = asked(&data).await;

        // One copy in Bo's and in Cy's own conversation with the agent, none in #general, all one request.
        let (bos, cys) = (card_of(&state, &bo, &claude, id).await, card_of(&state, &cy, &claude, id).await);
        assert_eq!(bos.id, id);
        assert_ne!(cys.id, id);
        let in_general = crate::chat::messages_in(&state.db, c(1), None, None).await.unwrap();
        assert!(in_general.iter().all(|m| m.permission.is_none()));
        assert!(bos.body.starts_with("**Lunch**\n\n1. Where? (one)\n   - Here\n   - There\n"), "{}", bos.body);
        assert!(bos.body.ends_with("2 people are asked, each here: whoever answers first answers for all."), "{}", bos.body);
        assert!(!bos.body.contains('@'));
        let card = bos.permission.unwrap();
        assert_eq!(
            (card.kind.as_str(), card.tool.as_str(), card.action.as_str(), card.deciders.as_str(), card.state.as_str()),
            (QUESTIONS, "ask", "Lunch", THE_PEOPLE, "pending")
        );
        assert_eq!(card.targets, ["Bo", "Cy"]);
        assert_eq!(card.questions.len(), 2);
        assert_eq!((card.questions[1].choices.len(), card.questions[1].multiple), (3, true));
        assert!(card.questions.iter().all(|q| q.picked.is_empty()));
        assert!(card.may_decide && cys.permission.unwrap().may_decide);
        // Only its people answer it: neither a head nor the agent, and it is not approved or denied.
        let direct = cys.channel_id;
        let Json(waits) = waiting_in(&state, &cy, direct).await.unwrap();
        assert_eq!((waits.len(), waits[0].id), (1, cys.id));
        assert!(matches!(decide_with(&state, &bo, id, true).await, Err(ApiError::BadRequest(_))));
        assert!(matches!(pick_as(&state, &ada, id, 0, &[0]).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(pick_as(&state, &claude, id, 0, &[0]).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(answer_as(&state, &ada, id, &[&[0], &[0]]).await, Err(ApiError::Forbidden(_))));
        let mut as_ada = vec![card_of(&state, &cy, &claude, id).await];
        for_viewer(&state.db, &mut as_ada, &ada).await.unwrap();
        assert!(!as_ada[0].permission.as_ref().unwrap().may_decide);

        // Picks are shared by every copy, from any copy, as they change, and checked.
        let Json(picked) = pick_as(&state, &bo, cys.id, 1, &[2, 0]).await.unwrap();
        assert_eq!(picked.questions[1].picked, [2, 0]);
        let seen = card_of(&state, &cy, &claude, id).await.permission.unwrap();
        assert_eq!((seen.questions[0].picked.as_slice(), seen.questions[1].picked.as_slice()), (&[][..], &[2, 0][..]));
        assert_eq!(pick_as(&state, &cy, id, 0, &[1]).await.unwrap().0.questions[0].picked, [1]);
        assert_eq!(pick_as(&state, &cy, id, 0, &[]).await.unwrap().0.questions[0].picked, Vec::<u32>::new());
        for (question, picked) in [(2, &[0][..]), (0, &[0, 1]), (0, &[2]), (1, &[1, 1]), (1, &[3])] {
            assert!(matches!(pick_as(&state, &cy, id, question, picked).await, Err(ApiError::BadRequest(_))), "{picked:?}");
        }
        // As are answers: one per question, exactly one where one is taken, at least one where several may be.
        for answers in [&[&[0][..]][..], &[&[0], &[]], &[&[0, 1], &[0]], &[&[0], &[0], &[0]], &[&[2], &[0]]] {
            assert!(matches!(answer_as(&state, &cy, id, answers).await, Err(ApiError::BadRequest(_))), "{answers:?}");
        }
        assert_eq!(card_of(&state, &bo, &claude, id).await.permission.unwrap().state, "pending");

        // Cy answers, from their copy: it is answered for all, every copy saying who answered and what.
        let Json(answered) = answer_as(&state, &cy, cys.id, &[&[1], &[1, 2]]).await.unwrap();
        assert_eq!((answered.state.as_str(), answered.decided_by.as_deref()), (ANSWERED, Some("Cy")));
        assert!(answered.decided_at.is_some() && !answered.may_decide);
        assert_eq!((answered.questions[0].picked.as_slice(), answered.questions[1].picked.as_slice()), (&[1][..], &[1, 2][..]));
        for who in [&bo, &cy] {
            let card = card_of(&state, who, &claude, id).await;
            assert!(card.body.ends_with("Answered by Cy:\n1. Where? **There**\n2. With? **Bo; Cy**"), "{}", card.body);
            let card = card.permission.unwrap();
            assert_eq!((card.state.as_str(), card.decided_by.as_deref(), card.may_decide), (ANSWERED, Some("Cy"), false));
            assert_eq!(card.questions[1].picked, [1, 2]);
        }
        assert!(waiting_in(&state, &cy, direct).await.unwrap().0.is_empty());
        // No one answers it again, or picks.
        assert!(matches!(answer_as(&state, &bo, id, &[&[0], &[0]]).await, Err(ApiError::Conflict(_))));
        assert!(matches!(pick_as(&state, &bo, id, 0, &[0]).await, Err(ApiError::Conflict(_))));
        // The agent is told the answer in words, where it was asked, woken for it.
        let request = format!("(request {id})");
        let told = late::told_in_tests().iter().find(|t| t.said.contains(&request)).cloned().expect("told");
        assert_eq!((told.agent, told.place, told.person, told.wake), (claude.id, (c(1), None), bo.id, late::Wake::Yes));
        assert!(
            told.said.starts_with(&format!(
                "Cy answered your questions (request {id}), \"Lunch\". 1. Where? Answer: There. 2. With? Answer: Bo; Cy."
            )),
            "{}",
            told.said
        );
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_waiting_cards_of_a_conversation_are_read_as_its_messages_are() {
        let data = std::env::temp_dir().join(format!("polybius-questions-waiting-{}", std::process::id()));
        let (state, [ada, bo, cy, claude], first) = asked(&data).await;
        let general = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
        let place = Place { channel: general, thread_root: None, asker: bo.clone(), agent: claude.clone() };
        let second = ask(&state, &place, std::slice::from_ref(&bo), &lunch()).await.unwrap();
        let third = ask(&state, &place, std::slice::from_ref(&bo), &lunch()).await.unwrap();
        let _answered = answer_as(&state, &bo, third, &[&[0], &[0]]).await.unwrap();
        let direct = crate::chat::direct_of(&state.db, claude.id, bo.id).await.unwrap().unwrap().id;
        // Those still waiting, oldest first, as Bo may answer them; the agent sees them too, deciding none.
        let Json(cards) = waiting_in(&state, &bo, direct).await.unwrap();
        assert_eq!(cards.iter().map(|m| m.id).collect::<Vec<_>>(), [first, second]);
        assert!(cards.iter().all(|m| m.permission.as_ref().is_some_and(|p| p.may_decide && p.state == "pending")));
        let Json(cards) = waiting_in(&state, &claude, direct).await.unwrap();
        assert!(cards.len() == 2 && cards.iter().all(|m| !m.permission.as_ref().unwrap().may_decide));
        // Nobody else reads the conversation's, and one that does not exist is not found.
        assert!(matches!(waiting_in(&state, &ada, direct).await, Err(ApiError::Forbidden(_) | ApiError::NotFound(_))));
        assert!(matches!(waiting_in(&state, &cy, direct).await, Err(ApiError::Forbidden(_) | ApiError::NotFound(_))));
        assert!(matches!(waiting_in(&state, &bo, c(99)).await, Err(ApiError::NotFound(_))));
        // The agent is reminded of them as it writes to Bo, or takes Bo's request; of none where none waits.
        let note = late::waiting_on(&state.db, claude.id, &bo).await.unwrap().unwrap();
        let first_said = format!("Your requests still waiting on Bo: request {first} (questions: Lunch), waiting since ");
        assert!(note.starts_with(&first_said), "{note}");
        assert!(note.contains(&format!("; request {second} (questions: Lunch)")) && !note.contains(&third.to_string()), "{note}");
        assert!(late::waiting_on(&state.db, claude.id, &ada).await.unwrap().is_none());
        let message = crate::chat::message_by_id(&state.db, first).await.unwrap().unwrap();
        let told = crate::work::ask_for(&state, &bo, &claude, (direct, None), &message, false, false).await;
        assert!(told.contains(&note), "{told}");
        // So it is as it writes to Bo, and as it edits what it wrote in their conversation.
        let writes = crate::agent_tools::tests::caller(&[ada.clone(), bo.clone(), cy.clone(), claude.clone()], 1);
        let calls = crate::agent_tools::Calls::default();
        let post = serde_json::json!({ "to": "@bo", "text": "About lunch." });
        let posted = crate::agent_tools::call(&state, &writes, &calls, "post", &post).await.unwrap();
        assert!(posted["note"].as_str().is_some_and(|said| said.starts_with(&first_said)), "{posted}");
        let edit = serde_json::json!({ "message": posted["id"], "text": "About lunch, again." });
        let edited = crate::agent_tools::call(&state, &writes, &calls, "edit", &edit).await.unwrap();
        let said = edited["note"].as_str().unwrap_or_default();
        assert!(said.starts_with("Edited:") && said.contains(&first_said), "{edited}");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
