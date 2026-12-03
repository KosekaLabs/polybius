//! The languages the server says Polybius's own words in, for what it tells each person alone: their notifications,
//! which no page of theirs is there to translate. The translations are the web client's (`crates/web/locales/<code>.json`,
//! a map from each English sentence to its translation), built in, so one file serves both; a person's language is
//! the one they chose in their profile (`language:<id>`), English when they let the browser choose, which the server
//! cannot see.

use std::{collections::HashMap, sync::LazyLock};

use polybius_protocol::{OldId, words::Language};

use crate::db::Db;

/// The languages the server knows besides English, each with its file (the web client's).
const FILES: [(&str, &str); 1] = [("fr", include_str!("../../web/locales/fr.json"))];

/// Each language's translations, read once.
static TABLES: LazyLock<HashMap<&'static str, HashMap<String, String>>> = LazyLock::new(|| {
    FILES
        .iter()
        .map(|(code, source)| {
            let table = serde_json::from_str(source).unwrap_or_else(|e| {
                tracing::error!("The {code} translations cannot be read: {e}");
                HashMap::new()
            });
            (*code, table)
        })
        .collect()
});

/// A language Polybius's words are said in: English, or one with translations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Spoken {
    English,
    /// A language known by its code (`fr`), with its translations.
    Translated(&'static str),
}

impl Spoken {
    /// The language a code names (`fr`, `fr-CA`), English if the server has none for it.
    pub fn from_code(code: &str) -> Spoken {
        let primary = code.trim().split(['-', '_']).next().unwrap_or_default().to_ascii_lowercase();
        FILES.iter().find(|(c, _)| *c == primary).map_or(Spoken::English, |(c, _)| Spoken::Translated(c))
    }

    /// The language `user` chose for Polybius, English if they chose none.
    pub async fn of(db: &Db, user: OldId) -> Spoken {
        let chosen = crate::db::setting(db, &crate::profile::language_key(user)).await.ok().flatten();
        chosen.as_deref().map_or(Spoken::English, Spoken::from_code)
    }
}

impl Language for Spoken {
    fn translate<'a>(&self, english: &'a str) -> &'a str {
        match self {
            Spoken::English => english,
            Spoken::Translated(code) => match TABLES.get(code).and_then(|t| t.get(english)) {
                // (The tables live as long as the server.)
                Some(translated) => translated.as_str(),
                None => english,
            },
        }
    }

    fn singular(&self, n: i64) -> bool {
        match self {
            // French counts 0 as one, as the web client does.
            Spoken::Translated("fr") => (0..=1).contains(&n),
            _ => n == 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use polybius_protocol::words::{counted, words};

    use super::*;

    #[test]
    fn the_server_says_polybiuss_words_in_each_language() {
        let fr = Spoken::from_code("fr-CA");
        assert_eq!(fr, Spoken::Translated("fr"));
        assert_eq!(Spoken::from_code("de"), Spoken::English);
        let said = words("{name} replied in {channel}").with("name", "Ada").with("channel", "design");
        assert_eq!(said.render(&Spoken::English), "Ada replied in design");
        assert_eq!(said.render(&fr), "Ada a répondu dans design");
        let counted = counted(0, "{n} conversation", "{n} conversations");
        assert_eq!(
            (counted.render(&Spoken::English), counted.render(&fr)),
            ("0 conversations".into(), "0 conversation".into())
        );
    }
}
