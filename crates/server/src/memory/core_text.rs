//! The core of an agent's memory, written for each session (and shown by its `memory_core` tool, and to the heads in
//! the settings): about `CORE_TOKENS` at most, of what the agent may recall for whom it works, in this order:
//!
//! 1. the workspace's pinned facts;
//! 2. the pinned facts of the channel it works in;
//! 3. what it knows of whom it works for (their private facts, pinned first, then the newest);
//! 4. the commitments now due, for them or for no one in particular;
//! 5. its own pinned facts;
//! 6. the last five episodes of the conversation it works in;
//!
//! then a line saying how many more `recall` can find. Over budget, the facts confirmed longest ago go first (then the
//! oldest episodes). A preview for someone else than the person it would work for counts that person's private
//! memories without showing them.

use std::collections::HashSet;

use polybius_protocol::{
    Channel, ChannelKind, Id, User,
    memory::{Audience, CORE_TOKENS, Memory, MemoryCore, MemoryKind},
};

use super::{Viewer, recalls};

/// The longest a memory is shown in the core, in characters: `recall` gives it whole.
const LINE: usize = 300;
/// How many episodes of the conversation the core shows.
const EPISODES: usize = 5;
/// How many of the asker's own facts the core considers at most (pinned first, then the newest).
const OWN_FACTS: usize = 40;

/// About how many tokens a text holds (four characters each).
pub fn tokens(text: &str) -> usize {
    text.chars().count().div_ceil(4)
}

/// What a core is written from.
pub struct Given<'a> {
    /// Whom the agent works for.
    pub asker: &'a User,
    pub viewer: &'a Viewer,
    /// The conversation it works in (and the thread in it), if any.
    pub place: Option<(&'a Channel, Option<polybius_protocol::Id>)>,
    /// Every memory of the agent's.
    pub memories: &'a [Memory],
    pub users: &'a [User],
    pub now: i64,
    /// Whether the asker's private memories are shown (only to themselves, and to the agent working for them).
    pub private_shown: bool,
}

/// One line of the core, in its section.
struct Item {
    id: Id,
    section: usize,
    line: String,
    /// When it was last written: the oldest facts go first when the core is too long.
    written: i64,
    episode: bool,
}

/// A time as the core says it, in UTC, to the minute.
fn at(ms: i64) -> String {
    format!("{} UTC", &crate::db::utc(ms)[..16])
}

/// A memory's text on one line, cut to `LINE` characters.
fn one_line(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= LINE {
        return flat;
    }
    let cut: String = flat.chars().take(LINE - 1).collect();
    format!("{}…", cut.trim_end())
}

/// Someone's name, as the core says it.
fn name_of(users: &[User], id: Option<Id>) -> Option<String> {
    let id = id?;
    users.iter().find(|u| u.id == id).map(|u| u.display_name.clone())
}

/// A fact's line: `- [k3j9x0aq2m7b] release.day: We release on Fridays. (about Bo) (due …)`.
fn fact_line(memory: &Memory, users: &[User], asker: Id) -> String {
    let key = memory.key.as_deref().map(|k| format!("{k}: ")).unwrap_or_default();
    let about = match memory.subject_id {
        Some(subject) if subject != asker => {
            name_of(users, Some(subject)).map(|name| format!(" (about {name})")).unwrap_or_default()
        }
        _ => String::new(),
    };
    let due = memory.due_at.map(|due| format!(" (due {})", at(due))).unwrap_or_default();
    format!("- [{}] {key}{}{about}{due}", memory.id, one_line(&memory.text))
}

/// An episode's line: `- [p0w2c8e1s5ta] 2026-11-16 14:02 UTC: Bo shipped the build.`
fn episode_line(memory: &Memory) -> String {
    format!("- [{}] {}: {}", memory.id, at(memory.created_at), one_line(&memory.text))
}

/// The core for `given`, at most about `CORE_TOKENS` long.
pub fn render(given: &Given<'_>) -> MemoryCore {
    let asker = given.asker;
    let recalled: Vec<&Memory> = given.memories.iter().filter(|m| recalls(m, given.viewer)).collect();
    let channel = given.place.map(|(c, _)| c);
    let in_channel = channel.filter(|c| c.kind == ChannelKind::Channel);
    let facts = |m: &&&Memory| m.kind == MemoryKind::Fact;
    let mut items: Vec<Item> = Vec::new();
    let mut taken: HashSet<Id> = HashSet::new();
    let mut hidden = 0_u32;
    let push = |items: &mut Vec<Item>, taken: &mut HashSet<Id>, section: usize, memory: &Memory| {
        if taken.insert(memory.id) {
            let episode = memory.kind == MemoryKind::Episode;
            let line = if episode { episode_line(memory) } else { fact_line(memory, given.users, asker.id) };
            items.push(Item { id: memory.id, section, line, written: memory.updated_at, episode });
        }
    };
    // 1, 2: pinned, the workspace's and the channel's.
    for memory in recalled.iter().filter(facts).filter(|m| m.pinned && m.audience == Audience::Workspace) {
        push(&mut items, &mut taken, 0, memory);
    }
    if let Some(channel) = in_channel {
        for memory in recalled
            .iter()
            .filter(facts)
            .filter(|m| m.pinned && m.audience == Audience::Channel && m.audience_id == Some(channel.id))
        {
            push(&mut items, &mut taken, 1, memory);
        }
    }
    // 3: the asker's own, pinned first, then the newest.
    let private = |m: &Memory| m.audience == Audience::Member && m.audience_id == Some(asker.id);
    let mut own: Vec<&&Memory> = recalled.iter().filter(facts).filter(|m| private(m)).collect();
    own.sort_by_key(|m| (!m.pinned, -m.updated_at));
    for memory in own.into_iter().take(OWN_FACTS) {
        if given.private_shown {
            push(&mut items, &mut taken, 2, memory);
        } else if taken.insert(memory.id) {
            hidden += 1;
        }
    }
    // 4: due now, for them or for no one in particular.
    let mut due: Vec<&&Memory> = recalled
        .iter()
        .filter(facts)
        .filter(|m| m.due_at.is_some_and(|d| d <= given.now) && m.subject_id.is_none_or(|s| s == asker.id))
        .collect();
    due.sort_by_key(|m| m.due_at);
    for memory in due {
        if private(memory) && !given.private_shown {
            if taken.insert(memory.id) {
                hidden += 1;
            }
        } else {
            push(&mut items, &mut taken, 3, memory);
        }
    }
    // 5: its own, pinned.
    for memory in recalled.iter().filter(facts).filter(|m| m.pinned && m.audience == Audience::Agent) {
        push(&mut items, &mut taken, 4, memory);
    }
    // 6: the last episodes here.
    if let Some(channel) = channel {
        let mut here: Vec<&&Memory> = recalled
            .iter()
            .filter(|m| m.kind == MemoryKind::Episode && m.source_channel == Some(channel.id))
            .filter(|m| given.private_shown || !private(m))
            .collect();
        here.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| crate::ids::fixed_order(&a.id, &b.id)));
        let skip = here.len().saturating_sub(EPISODES);
        for memory in here.into_iter().skip(skip) {
            push(&mut items, &mut taken, 5, memory);
        }
    }
    let place = match (given.place, channel) {
        (Some(_), Some(c)) if c.kind == ChannelKind::Channel => format!("#{}", c.name),
        (Some(_), Some(_)) => format!("your direct conversation with {}", asker.display_name),
        _ => "work on your own".to_owned(),
    };
    let titles = [
        "The workspace".to_owned(),
        in_channel.map(|c| format!("#{}", c.name)).unwrap_or_default(),
        format!("About {} (private to them)", asker.display_name),
        "Due now".to_owned(),
        "Your own notes".to_owned(),
        "Lately here".to_owned(),
    ];
    // (The core the agent's one session begins with is its own, the same whoever asks and wherever: no place, and the
    // agent itself as whom it is for. `memory_core` gives the core for a request, with its place and its person.)
    let header = if given.place.is_none() && asker.is_agent {
        "# Your memory\n\nPolybius keeps your memory. This is its core for your one session, the same whoever asks and \
         wherever, as it was when this session began: what is pinned for the workspace, what is due and your own notes. \
         It is read only: `recall` looks up the rest, `remember` keeps what you learn (a fact or a skill written again \
         under its key replaces the one before), `forget` drops what is wrong, and `memory_core` shows the core for the \
         request you act for (with what belongs to its place and its person) as it is now."
            .to_owned()
    } else {
        format!(
            "# Your memory\n\nPolybius keeps your memory. This is its core for {place}, working for {asker}, as it is \
             now: what is pinned, what you know of {asker}, what is due and the latest of what happened here. It is read \
             only: `recall` looks up the rest, `remember` keeps what you learn (a fact or a skill written again under its \
             key replaces the one before), `forget` drops what is wrong, and `memory_core` shows this core as it is now.",
            asker = asker.display_name
        )
    };
    let hidden_line = (hidden > 0).then(|| {
        let facts = if hidden == 1 { "private memory" } else { "private memories" };
        format!("({hidden} {facts} of {}'s left out: only they see them.)", asker.display_name)
    });
    let write = |items: &[Item]| -> String {
        let mut text = header.clone();
        for (section, title) in titles.iter().enumerate() {
            let lines: Vec<&str> = items.iter().filter(|i| i.section == section).map(|i| i.line.as_str()).collect();
            let hidden_here = (section == 2).then_some(hidden_line.as_deref()).flatten();
            if lines.is_empty() && hidden_here.is_none() {
                continue;
            }
            text.push_str(&format!("\n\n## {title}\n"));
            text.push_str(&lines.join("\n"));
            if let Some(hidden) = hidden_here {
                text.push_str(if lines.is_empty() { "" } else { "\n" });
                text.push_str(hidden);
            }
        }
        // What `recall` finds besides.
        let shown: HashSet<Id> = items.iter().map(|i| i.id).collect();
        let more: Vec<&&Memory> =
            recalled.iter().filter(|m| !shown.contains(&m.id) && (given.private_shown || !private(m))).collect();
        let count = |kind: MemoryKind| more.iter().filter(|m| m.kind == kind).count();
        let kinds = [
            (count(MemoryKind::Fact), "fact", "facts"),
            (count(MemoryKind::Episode), "episode", "episodes"),
            (count(MemoryKind::Skill), "skill", "skills"),
        ];
        let said: Vec<String> = kinds
            .iter()
            .filter(|(n, _, _)| *n > 0)
            .map(|(n, one, many)| format!("{n} {}", if *n == 1 { one } else { many }))
            .collect();
        text.push_str("\n\n");
        text.push_str(&match said.len() {
            0 if items.is_empty() => "Nothing is kept yet that you may recall here.".to_owned(),
            0 => "`recall` finds nothing more here.".to_owned(),
            _ => format!("`recall` finds {} more here.", in_words(&said)),
        });
        text.push('\n');
        text
    };
    // Over budget: the facts written longest ago go first, then the oldest episodes.
    let mut text = write(&items);
    while tokens(&text) > CORE_TOKENS && !items.is_empty() {
        let oldest = |episodes: bool| {
            items.iter().enumerate().filter(|(_, i)| i.episode == episodes).min_by_key(|(_, i)| i.written).map(|(at, _)| at)
        };
        let Some(at) = oldest(false).or_else(|| oldest(true)) else { break };
        items.remove(at);
        text = write(&items);
    }
    let count = u32::try_from(tokens(&text)).unwrap_or(u32::MAX);
    MemoryCore { text, tokens: count, hidden }
}

/// A list in words: `a`, `a and b`, `a, b and c`.
fn in_words(parts: &[String]) -> String {
    match parts {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{c, memory as memory_id, u};
    use crate::memory::tests::{memory, viewers};
    use polybius_protocol::Role;

    fn person(n: i64, name: &str) -> User {
        User {
            id: u(n),
            username: name.to_lowercase(),
            display_name: name.to_owned(),
            role: if n == 1 { Role::Head } else { Role::Member },
            is_agent: false,
            avatar: None,
            may_update: false,
            github_login: None,
            github_id: None,
            bio: String::new(),
            removed: false,
        }
    }

    fn channel(id: polybius_protocol::Id, name: &str, members: &[Id]) -> Channel {
        Channel {
            id,
            kind: ChannelKind::Channel,
            name: name.into(),
            display_name: String::new(),
            topic: String::new(),
            members: members.to_vec(),
            icon: None,
            created_by: u(1),
            repository: None,
            leads: Vec::new(),
            picture: None,
            archived_at: None,
            versioning: Default::default(),
        }
    }

    #[test]
    fn the_core_holds_what_is_pinned_the_askers_own_what_is_due_and_the_latest_here() {
        let (_, bo_viewer, _) = viewers();
        let users = [person(1, "Ada"), person(2, "Bo"), person(3, "Cy")];
        let team = channel(c(3), "team", &[u(2), u(3)]);
        let mut memories = vec![
            Memory { pinned: true, ..memory(1, MemoryKind::Fact, Audience::Workspace, None, "We release on Fridays.") },
            memory(2, MemoryKind::Fact, Audience::Workspace, None, "Not pinned: only recall finds it."),
            Memory { pinned: true, ..memory(3, MemoryKind::Fact, Audience::Channel, Some(c(3)), "Lunch is at noon.") },
            Memory { pinned: true, ..memory(4, MemoryKind::Fact, Audience::Channel, Some(c(2)), "Another channel's.") },
            memory(5, MemoryKind::Fact, Audience::Member, Some(u(2)), "Bo prefers French."),
            memory(6, MemoryKind::Fact, Audience::Member, Some(u(3)), "Cy's own: never shown to Bo."),
            Memory { due_at: Some(500), ..memory(7, MemoryKind::Fact, Audience::Workspace, None, "Tell Bo the build passed.") },
            Memory { pinned: true, ..memory(8, MemoryKind::Fact, Audience::Agent, None, "Build with nice -n 19.") },
            memory(9, MemoryKind::Skill, Audience::Workspace, None, "How to release."),
        ];
        for id in 10..17 {
            memories.push(Memory {
                source_channel: Some(c(3)),
                ..memory(id, MemoryKind::Episode, Audience::Channel, Some(c(3)), &format!("Episode {id}."))
            });
        }
        let core = render(&Given {
            asker: &users[1],
            viewer: &bo_viewer,
            place: Some((&team, None)),
            memories: &memories,
            users: &users,
            now: 1_000,
            private_shown: true,
        });
        let text = &core.text;
        assert!(text.contains(&format!("[{}] k1: We release on Fridays.", memory_id(1))), "{text}");
        assert!(!text.contains(&format!("[{}]", memory_id(2))), "not pinned");
        assert!(text.contains(&format!("## #team\n- [{}] k3: Lunch is at noon.", memory_id(3))));
        assert!(!text.contains("Another channel's"));
        assert!(text.contains(&format!("## About Bo (private to them)\n- [{}] k5: Bo prefers French.", memory_id(5))));
        assert!(!text.contains("Cy's own"), "never another member's private memory");
        assert!(text.contains(&format!("## Due now\n- [{}]", memory_id(7))));
        assert!(text.contains(&format!("## Your own notes\n- [{}]", memory_id(8))));
        // The last five episodes here, oldest first.
        assert!(!text.contains("Episode 10.") && !text.contains("Episode 11."));
        assert!(text.contains("Episode 12.") && text.contains("Episode 16."));
        assert!(text.find("Episode 12.") < text.find("Episode 16."));
        assert!(text.contains("`recall` finds 1 fact, 2 episodes and 1 skill more here."), "{text}");
        assert_eq!(core.hidden, 0);
    }

    #[test]
    fn the_core_a_session_begins_with_is_the_agents_own_whoever_asks() {
        let (_, bo_viewer, _) = viewers();
        let agent = User { is_agent: true, ..person(4, "Claude") };
        let users = [person(1, "Ada"), person(2, "Bo"), agent.clone()];
        let memories = [
            Memory { pinned: true, ..memory(1, MemoryKind::Fact, Audience::Workspace, None, "We release on Fridays.") },
            Memory { pinned: true, ..memory(8, MemoryKind::Fact, Audience::Agent, None, "Build with nice -n 19.") },
        ];
        let core = render(&Given {
            asker: &agent,
            viewer: &bo_viewer,
            place: None,
            memories: &memories,
            users: &users,
            now: 1_000,
            private_shown: false,
        });
        let text = &core.text;
        assert!(text.contains("This is its core for your one session, the same whoever asks and wherever"), "{text}");
        assert!(!text.contains("working for Claude") && !text.contains("work on your own"), "{text}");
        assert!(text.contains(&format!("[{}] k1: We release on Fridays.", memory_id(1))), "{text}");
        assert!(text.contains(&format!("## Your own notes\n- [{}]", memory_id(8))), "{text}");
    }

    #[test]
    fn a_preview_for_someone_else_hides_the_askers_private_memories() {
        let (_, bo_viewer, _) = viewers();
        let users = [person(1, "Ada"), person(2, "Bo")];
        let memories = vec![memory(5, MemoryKind::Fact, Audience::Member, Some(u(2)), "Bo prefers French.")];
        let core = render(&Given {
            asker: &users[1],
            viewer: &bo_viewer,
            place: None,
            memories: &memories,
            users: &users,
            now: 0,
            private_shown: false,
        });
        assert!(!core.text.contains("French"));
        assert!(core.text.contains("(1 private memory of Bo's left out: only they see them.)"));
        assert_eq!(core.hidden, 1);
    }

    #[test]
    fn over_budget_the_facts_written_longest_ago_go_first() {
        let (_, bo_viewer, _) = viewers();
        let users = [person(1, "Ada"), person(2, "Bo")];
        let long = "word ".repeat(55);
        let memories: Vec<Memory> = (1..=60)
            .map(|id| Memory { pinned: true, ..memory(id, MemoryKind::Fact, Audience::Workspace, None, &long) })
            .collect();
        let core = render(&Given {
            asker: &users[1],
            viewer: &bo_viewer,
            place: None,
            memories: &memories,
            users: &users,
            now: 0,
            private_shown: true,
        });
        assert!(tokens(&core.text) <= CORE_TOKENS, "{} tokens", tokens(&core.text));
        assert_eq!(core.tokens as usize, tokens(&core.text));
        let shown = |n: i64| core.text.contains(&format!("[{}]", memory_id(n)));
        assert!(shown(60), "the newest stays");
        assert!(!shown(1), "the oldest went");
        assert!(core.text.contains("facts more here."));
    }

    #[test]
    fn an_empty_memory_says_so() {
        let (_, bo_viewer, _) = viewers();
        let users = [person(2, "Bo")];
        let core = render(&Given {
            asker: &users[0],
            viewer: &bo_viewer,
            place: None,
            memories: &[],
            users: &users,
            now: 0,
            private_shown: true,
        });
        assert!(core.text.contains("Nothing is kept yet that you may recall here."));
    }
}
