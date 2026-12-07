//! Choosing an icon of the Solar set (a channel's, a file's or a folder's): never the whole set of some 1,500 icons, but
//! the handful that fit what one describes ("a rocket", "money", "the team"), found among the icons' names, their
//! categories and the words people use for them.

use std::{cell::RefCell, rc::Rc};

use serde::Deserialize;
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::tr,
    ui::{icon, input_value},
};

/// The icon set's list (`public/icons/solar/manifest.json`): each icon's name and category.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Manifest {
    pub icons: Vec<(String, String)>,
}

thread_local! {
    static MANIFEST: RefCell<Option<Rc<Manifest>>> = const { RefCell::new(None) };
}

/// The icon set's list, loaded once.
pub async fn manifest() -> Option<Rc<Manifest>> {
    if let Some(manifest) = MANIFEST.with(|m| m.borrow().clone()) {
        return Some(manifest);
    }
    let manifest = Rc::new(api::get::<Manifest>("/icons/solar/manifest.json").await.ok()?);
    MANIFEST.with(|m| *m.borrow_mut() = Some(Rc::clone(&manifest)));
    Some(manifest)
}

/// The styles offered.
const STYLES: [&str; 4] = ["linear", "bold", "bold-duotone", "broken"];

/// A style's name, in the language shown.
fn style_name(id: &str) -> &'static str {
    match id {
        "bold" => tr("Bold"),
        "bold-duotone" => tr("Duotone"),
        "broken" => tr("Broken"),
        _ => tr("Linear"),
    }
}
/// How many icons a search offers at most.
const OFFERED: usize = 30;

/// The words people use for what an icon shows, and the words in the icons' names that show it.
const SYNONYMS: &[(&str, &[&str])] = &[
    ("money", &["wallet", "banknote", "dollar", "euro", "bill", "money", "card"]),
    ("finance", &["chart", "graph", "wallet", "banknote", "dollar", "bill"]),
    ("budget", &["wallet", "calculator", "pie", "banknote"]),
    ("price", &["tag", "dollar", "sale"]),
    ("document", &["document", "file", "notes", "clipboard"]),
    ("doc", &["document", "file", "notes"]),
    ("docs", &["document", "book", "notes"]),
    ("documentation", &["book", "document", "notebook"]),
    ("paper", &["document", "file", "notes"]),
    ("note", &["notes", "notebook", "document", "pen"]),
    ("idea", &["lightbulb", "magic", "stars"]),
    ("ideas", &["lightbulb", "magic", "stars"]),
    ("plan", &["map", "route", "calendar", "checklist", "flag"]),
    ("roadmap", &["map", "route", "flag", "signpost"]),
    ("strategy", &["target", "map", "chess", "route"]),
    ("goal", &["target", "flag", "cup"]),
    ("task", &["checklist", "check", "clipboard"]),
    ("tasks", &["checklist", "check", "clipboard"]),
    ("ticket", &["checklist", "check", "clipboard"]),
    ("tickets", &["checklist", "check", "clipboard"]),
    ("todo", &["checklist", "check", "clipboard"]),
    ("team", &["users", "group", "user"]),
    ("people", &["users", "group", "user"]),
    ("members", &["users", "group"]),
    ("person", &["user"]),
    ("profile", &["user", "id"]),
    ("design", &["palette", "brush", "pen", "ruler", "pipette"]),
    ("art", &["palette", "brush", "gallery"]),
    ("code", &["code", "programming", "terminal", "braces"]),
    ("development", &["code", "programming", "terminal"]),
    ("programming", &["code", "programming", "terminal"]),
    ("software", &["code", "programming", "window"]),
    ("issue", &["bug", "danger"]),
    ("test", &["test", "bug", "checklist"]),
    ("launch", &["rocket"]),
    ("release", &["rocket", "tag", "box"]),
    ("ship", &["rocket", "delivery", "box"]),
    ("version", &["tag", "branch", "history"]),
    ("meeting", &["users", "calendar", "chat"]),
    ("talk", &["chat", "dialog", "microphone"]),
    ("discussion", &["chat", "dialog"]),
    ("message", &["chat", "letter"]),
    ("email", &["letter", "mailbox"]),
    ("mail", &["letter", "mailbox"]),
    ("security", &["shield", "lock", "key"]),
    ("secure", &["shield", "lock", "key"]),
    ("private", &["lock", "incognito", "shield"]),
    ("password", &["password", "key", "lock"]),
    ("config", &["settings", "tuning"]),
    ("configuration", &["settings", "tuning"]),
    ("preferences", &["settings", "tuning"]),
    ("data", &["database", "server", "chart"]),
    ("infrastructure", &["server", "cloud", "cpu"]),
    ("infra", &["server", "cloud", "cpu"]),
    ("ai", &["bot", "magic", "stars", "cpu", "atom"]),
    ("agent", &["bot", "magic", "stars"]),
    ("robot", &["bot"]),
    ("science", &["atom", "test", "telescope", "dna"]),
    ("research", &["magnifier", "test", "atom", "telescope", "book"]),
    ("learn", &["book", "academic", "notebook", "diploma"]),
    ("learning", &["book", "academic", "notebook", "diploma"]),
    ("school", &["academic", "book", "backpack"]),
    ("education", &["academic", "book", "diploma"]),
    ("course", &["academic", "book", "presentation"]),
    ("photo", &["gallery", "camera", "image"]),
    ("picture", &["gallery", "image", "camera"]),
    ("image", &["gallery", "image"]),
    ("film", &["video", "clapperboard", "videocamera"]),
    ("movie", &["video", "clapperboard", "videocamera"]),
    ("travel", &["plane", "map", "suitcase", "globe"]),
    ("trip", &["plane", "map", "suitcase"]),
    ("house", &["home"]),
    ("medical", &["health", "medical", "stethoscope", "pill"]),
    ("recipe", &["chef", "plate", "cup"]),
    ("cooking", &["chef", "plate", "whisk"]),
    ("fitness", &["dumbbell", "running", "dumbbells"]),
    ("sport", &["football", "running", "dumbbell", "cup"]),
    ("plant", &["leaf", "flame"]),
    ("schedule", &["calendar", "clock", "alarm"]),
    ("deadline", &["hourglass", "alarm", "calendar"]),
    ("time", &["clock", "hourglass", "stopwatch"]),
    ("event", &["calendar", "ticket", "confetti"]),
    ("party", &["confetti", "gift", "balloon"]),
    ("award", &["cup", "medal", "crown", "star"]),
    ("win", &["cup", "medal", "crown"]),
    ("success", &["cup", "medal", "check"]),
    ("favorite", &["star", "heart", "bookmark"]),
    ("important", &["star", "flag", "danger", "bookmark"]),
    ("warning", &["danger", "bell", "shield"]),
    ("alert", &["danger", "bell", "siren"]),
    ("question", &["question", "help"]),
    ("faq", &["question", "help"]),
    ("information", &["info"]),
    ("find", &["magnifier", "search"]),
    ("website", &["global", "globe", "window", "link"]),
    ("web", &["global", "globe", "link", "window"]),
    ("internet", &["global", "globe", "wi"]),
    ("world", &["globe", "earth", "global"]),
    ("mobile", &["smartphone"]),
    ("app", &["smartphone", "widget", "window"]),
    ("computer", &["monitor", "laptop"]),
    ("desktop", &["monitor", "display"]),
    ("store", &["shop", "cart", "bag"]),
    ("sales", &["sale", "chart", "cart", "tag"]),
    ("customer", &["user", "hand", "shake"]),
    ("client", &["user", "hand", "shake"]),
    ("contract", &["document", "pen", "diploma"]),
    ("legal", &["scale", "document", "diploma"]),
    ("law", &["scale", "document"]),
    ("report", &["chart", "graph", "document", "presentation"]),
    ("analytics", &["chart", "graph", "pie"]),
    ("stats", &["chart", "graph", "pie"]),
    ("metrics", &["chart", "graph", "speedometer"]),
    ("slides", &["presentation"]),
    ("old", &["archive", "box", "history"]),
    ("log", &["history", "notebook", "list"]),
    ("journal", &["notebook", "book", "pen"]),
    ("diary", &["notebook", "book", "pen"]),
    ("draft", &["pen", "pencil", "document"]),
    ("sketch", &["pen", "ruler", "palette"]),
    ("whiteboard", &["pen", "ruler", "presentation"]),
    ("board", &["pen", "kanban", "presentation"]),
    ("canvas", &["pen", "palette", "presentation"]),
    ("scratchpad", &["pen", "notes"]),
    ("base", &["home", "book", "info"]),
    ("overview", &["home", "info", "widget"]),
    ("readme", &["book", "info", "document"]),
    ("intro", &["book", "info", "home"]),
    ("marketing", &["speaker", "chart", "like", "share"]),
    ("social", &["share", "like", "users", "chat"]),
    ("brand", &["palette", "crown", "star"]),
    ("write", &["pen", "notebook", "document"]),
    ("writing", &["pen", "notebook", "document"]),
    ("edit", &["pen", "pen-new"]),
    ("read", &["book", "eye"]),
    ("reading", &["book", "eye"]),
    ("company", &["buildings", "case", "city"]),
    ("office", &["buildings", "case", "chair"]),
    ("business", &["case", "chart", "buildings"]),
    ("work", &["case", "laptop", "checklist"]),
    ("job", &["case"]),
    ("hiring", &["user", "plus"]),
    ("pdf", &["document", "file"]),
    ("api", &["plug", "link", "code"]),
    ("integration", &["plug", "link"]),
    ("deploy", &["rocket", "server", "cloud"]),
    ("backup", &["archive", "cloud", "database", "safe"]),
    ("storage", &["database", "box", "archive", "cloud"]),
    ("music", &["music", "note", "headphones"]),
    ("sound", &["volume", "soundwave", "speaker"]),
    ("voice", &["microphone", "soundwave"]),
    ("game", &["gamepad"]),
    ("fun", &["gamepad", "confetti", "smile"]),
    ("happy", &["smile", "emoji"]),
    ("love", &["heart"]),
    ("food", &["chef", "plate", "cup"]),
    ("coffee", &["cup", "mug"]),
    ("energy", &["bolt", "lightning", "battery"]),
    ("power", &["bolt", "power", "battery"]),
    ("fast", &["bolt", "rocket", "speedometer"]),
    ("speed", &["speedometer", "bolt", "rocket"]),
    ("growth", &["graph", "chart", "leaf"]),
    ("location", &["map", "point", "gps"]),
    ("place", &["map", "point"]),
    ("tool", &["tools", "toolbox", "settings"]),
    ("tools", &["toolbox", "settings", "tuning"]),
];

/// The words a text is made of, lowercase, the little ones aside.
fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| {
            w.len() >= 2
                && !matches!(*w, "an" | "the" | "of" | "for" | "and" | "with" | "it" | "is" | "to" | "in" | "on" | "my" | "our")
        })
        .map(str::to_owned)
        .collect()
}

/// A file's name as a description: without its extension (`Roadmap.md` is a roadmap).
pub fn name_hint(name: &str) -> String {
    name.rsplit_once('.').map_or(name, |(stem, _)| stem).to_owned()
}

/// The icons that fit a description best, most fitting first: a word naming an icon (or a part of its name, or its
/// category) counts most, a word people use for it counts less, and simpler icons come before their variants. With
/// `typing`, a word being typed also matches the names it begins (`calen` finds calendars).
pub fn search(manifest: &Manifest, description: &str, typing: bool) -> Vec<String> {
    let asked = words(description);
    if asked.is_empty() {
        return Vec::new();
    }
    let mut wanted: Vec<(String, f64)> = Vec::new();
    for word in &asked {
        // A plural, read as its singular too (and its synonyms looked up either way).
        let single = word
            .strip_suffix("es")
            .filter(|s| s.len() >= 3 && s.ends_with(['s', 'x', 'h']))
            .or_else(|| word.strip_suffix('s'))
            .filter(|s| s.len() >= 3);
        wanted.push((word.clone(), 1.0));
        if let Some(single) = single {
            wanted.push((single.to_owned(), 0.9));
        }
        for form in std::iter::once(word.as_str()).chain(single) {
            if let Some((_, said)) = SYNONYMS.iter().find(|(w, _)| *w == form) {
                wanted.extend(said.iter().map(|s| ((*s).to_owned(), 0.6)));
            }
        }
    }
    let mut scored: Vec<(f64, &String)> = manifest
        .icons
        .iter()
        .filter_map(|(name, category)| {
            let parts: Vec<&str> = name.split('-').collect();
            let mut score = 0.0;
            for (word, weight) in &wanted {
                let fit = if parts.contains(&word.as_str()) {
                    10.0
                } else if typing && word.len() >= 4 && parts.iter().any(|p| p.starts_with(word.as_str())) {
                    4.0
                } else {
                    0.0
                };
                // An icon of the category named counts more (notes before music notes).
                let kind = if category == word { 4.0 } else { 0.0 };
                score += (fit + kind) * weight;
            }
            if score <= 0.0 {
                return None;
            }
            // The plain icon before its variants (`-minimalistic`, `-2`, and the like).
            let variants = parts
                .iter()
                .filter(|p| {
                    matches!(**p, "minimalistic" | "square" | "circle" | "round" | "rounded") || p.parse::<u8>().is_ok()
                })
                .count();
            Some((score - parts.len() as f64 * 0.3 - variants as f64 * 0.5, name))
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    scored.into_iter().take(OFFERED).map(|(_, name)| name.clone()).collect()
}

/// Picks an icon (`style/name`) into `selected`: a field where one describes it, and the icons that fit; before
/// anything is typed, those that fit `hint` (a file's name, a channel's). With `styles`, the style is chosen too
/// (else it is linear, as the files' icons are).
pub fn icon_picker(selected: Signal<Option<String>>, styles: bool, hint: String) -> View {
    // None while it loads; then the set, or nothing if it could not be loaded.
    let all = create_signal(None::<Option<Rc<Manifest>>>);
    let load = move || {
        all.set(None);
        spawn_local(async move {
            let loaded = manifest().await;
            if all.is_alive() {
                all.set(Some(loaded));
            }
        });
    };
    load();
    let query = create_signal(String::new());
    let style = create_signal(
        selected
            .with_untracked(|s| s.as_ref().and_then(|s| s.split_once('/').map(|(st, _)| st.to_owned())))
            .filter(|_| styles)
            .unwrap_or_else(|| "linear".into()),
    );
    let found = create_memo(move || {
        let asked = query.get_clone();
        all.with(|m| {
            let Some(Some(m)) = m else { return (false, Vec::new()) };
            if asked.trim().is_empty() { (true, search(m, &hint, false)) } else { (false, search(m, &asked, true)) }
        })
    });
    let pick = move |name: String| selected.set(Some(format!("{}/{name}", style.get_clone_untracked())));
    let style_choice = if styles {
        let segments = STYLES.iter().map(|id| crate::ui::Segment::new((*id).to_owned(), style_name(id))).collect();
        let choose = move |id: String| {
            style.set(id.clone());
            let current = selected.get_clone_untracked();
            if let Some((_, name)) = current.as_deref().and_then(|s| s.split_once('/')) {
                selected.set(Some(format!("{id}/{name}")));
            }
        };
        crate::ui::segmented(segments, move || Some(style.get_clone()), choose, "", tr("Style"))
    } else {
        view! {}
    };
    let results = move || {
        match all.with(|m| m.as_ref().map(Option::is_some)) {
            None => return view! { p(class="py-2 text-center text-sm text-faint") { (tr("Loading the icons…")) } },
            Some(false) => {
                return view! {
                    div(class="flex flex-col items-center gap-1 py-2 text-sm text-faint") {
                        p { (tr("The icons could not be loaded.")) }
                        button(r#type="button", class="btn btn-small btn-glass", on:click=move |_| load()) { (tr("Try again")) }
                    }
                };
            }
            Some(true) => {}
        }
        let (suggested, names) = found.get_clone();
        if names.is_empty() {
            let said = if query.with(|q| q.trim().is_empty()) {
                // (The icons are found by English words: another language's hint says so.)
                tr("Describe the icon you want: “a rocket”, “money”, “the team”…")
            } else {
                tr("No icon fits that: try other words.")
            };
            return view! { p(class="py-2 text-center text-sm text-faint") { (said) } };
        }
        let current_style = style.get_clone();
        let cells = names
            .into_iter()
            .map(|name| {
                let path = format!("{current_style}/{name}");
                let chosen = path.clone();
                let title = name.replace('-', " ");
                let label = title.clone();
                let glyph = icon(path, "h-5 w-5");
                view! {
                    button(
                        r#type="button",
                        class="icon-cell",
                        title=title,
                        aria-label=label,
                        aria-pressed=move || selected.with(|s| s.as_deref() == Some(chosen.as_str())).to_string(),
                        on:click=move |_| pick(name.clone()),
                    ) { (glyph) }
                }
            })
            .collect::<Vec<_>>();
        let heading = if suggested {
            view! { p(class="label") { (tr("Suggested")) } }
        } else {
            view! {}
        };
        view! {
            (heading)
            div(class="grid grid-cols-6 gap-1/3 sm:grid-cols-10") { (cells) }
        }
    };
    view! {
        div(class="space-y-1") {
            div(class="relative") {
                span(class="pointer-events-none absolute top-[50%] left-1 -translate-y-1/2 text-faint") { (icon("magnifier", "h-4 w-4")) }
                input(
                    class="field h-10 pl-4 text-sm",
                    placeholder=tr("Describe the icon…"),
                    aria-label=tr("Describe the icon"),
                    autocomplete="off",
                    on:input=move |e: web_sys::Event| query.set(input_value(&e)),
                )
            }
            (style_choice)
            (results)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptions_find_their_icons() {
        let manifest = Manifest {
            icons: [
                ("rocket", "it"),
                ("rocket-2", "it"),
                ("wallet", "money"),
                ("banknote", "money"),
                ("users-group-rounded", "users"),
                ("calendar", "time"),
                ("calendar-minimalistic", "time"),
                ("document-text", "files"),
            ]
            .iter()
            .map(|(n, c)| ((*n).to_owned(), (*c).to_owned()))
            .collect(),
        };
        assert_eq!(search(&manifest, "a rocket", true).first().map(String::as_str), Some("rocket"));
        let money = search(&manifest, "money", true);
        assert!(money.contains(&"wallet".to_owned()) && money.contains(&"banknote".to_owned()));
        assert_eq!(search(&manifest, "the team", true).first().map(String::as_str), Some("users-group-rounded"));
        assert_eq!(search(&manifest, "Calendars", true).first().map(String::as_str), Some("calendar"));
        assert_eq!(search(&manifest, "calen", true).first().map(String::as_str), Some("calendar"));
        assert!(search(&manifest, "calen", false).is_empty());
        assert_eq!(search(&manifest, &name_hint("Plan.md"), false).first().map(String::as_str), Some("calendar"));
        assert_eq!(search(&manifest, "documents", true).first().map(String::as_str), Some("document-text"));
        assert!(search(&manifest, "", true).is_empty());
    }
}
