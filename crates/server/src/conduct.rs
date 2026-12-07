//! Polybius's default rules for agents (`conduct/default.md`), and how a workspace's `AGENTS.md` follows them.
//!
//! Rules of behaviour are each workspace's own, in its `AGENTS.md` (the workspace's instructions, which its heads
//! approve: see `instructions`); Polybius tells its agents how Polybius works (see `manual`). Polybius also ships
//! default rules, general good practice for any workspace, which a workspace may follow: its file then holds two parts,
//! the default first, then a line (`MARK`), then the workspace's own rules. The default part is Polybius's: each update
//! that brings a new version of it writes that version in, as the server starts (`settle`), and the own part stays as
//! it is. The heads change only the own part (in the settings, or approving an agent's proposal), and choose there
//! whether the file follows the default at all: turned off, the file holds the own part alone (the default's text is
//! not copied into it). A file without the line is the workspace's own alone, which Polybius never touches; so is a
//! workspace with no file. A new workspace's file begins as the default alone (`seed`).
//!
//! A file from before the default was followed that begins with a version Polybius shipped (`BEFORE`, `DEFAULT`) is
//! split once, at the next start (`adopt`): that version becomes the default followed, as it is now, and what follows
//! it the file's own part (see `split` for how a version a workspace amended is still known, and look-alikes are not).
//! A line of such a version that mostly matches a rule of today's default (`ALIKE`) is taken as that rule, in the
//! default's words: what its own words added is not kept in the file, but the file before stays in the instructions'
//! history, and the workspace's log names each line so taken, for its heads to check. Any other file is left as it
//! is, its whole text the workspace's own.
//!
//! Polybius once gave every agent an "agents' conduct" first, a text the heads set apart from `AGENTS.md` (Polybius's
//! default, their own, or none), kept in each workspace's settings (`agent_conduct`: `edited`, `off`, or none for the
//! default; `agent_conduct_text`: the heads' own), and once in the installation's. It is gone: as the server starts,
//! `into_instructions` puts the text each workspace gave at the head of its `AGENTS.md`, once, unless that file holds it
//! already (the default given: the file follows the default), then forgets the settings.

use crate::{AppState, db::Db, error::ApiResult, layout::Layout};

/// Polybius's default rules for agents: the default part of a workspace's `AGENTS.md` that follows it.
pub const DEFAULT: &str = include_str!("conduct/default.md");

/// The line between the default part of a workspace's `AGENTS.md` and its own. Polybius finds the parts by it: it never
/// changes.
pub const MARK: &str =
    "<!-- Above: Polybius's default rules, kept current by its updates. Below: this workspace's own rules. -->";

/// Every version of the default Polybius shipped before the current one (`DEFAULT`), oldest first, as it was shipped:
/// a file from before the default was followed that begins with one of them is split once (see `adopt`). When
/// `default.md` changes, the version it was goes here as the next file (a test says so).
const BEFORE: [&str; 11] = [
    include_str!("conduct/shipped/01.md"),
    include_str!("conduct/shipped/02.md"),
    include_str!("conduct/shipped/03.md"),
    include_str!("conduct/shipped/04.md"),
    include_str!("conduct/shipped/05.md"),
    include_str!("conduct/shipped/06.md"),
    include_str!("conduct/shipped/07.md"),
    include_str!("conduct/shipped/08.md"),
    include_str!("conduct/shipped/09.md"),
    include_str!("conduct/shipped/10.md"),
    include_str!("conduct/shipped/11.md"),
];

/// A file that follows no default, split after the version of the default Polybius shipped it begins with (see
/// `split`): what follows that version, its own part; and the lines of the version, as the workspace amended it, that
/// were taken as a rule of today's default though their words were not that rule's (none for a version as shipped).
#[derive(Debug, PartialEq, Eq)]
struct Split<'a> {
    own: &'a str,
    taken: Vec<&'a str>,
}

/// The own part of `text`, a file that follows no default, when it begins with a version of the default Polybius
/// shipped (see `split`).
fn shipped_own(text: &str) -> Option<&str> {
    split(text).map(|split| split.own)
}

/// `text`, a file that follows no default, split after the version of the default Polybius shipped it begins with:
/// what follows that version (its own part), and the lines of that version taken as rules of today's default. None
/// when it begins with none (a file of the workspace's own, or a look-alike: it stays as it is).
///
/// The version as it was shipped, else as a workspace amended it before the default could be followed (a copy whose
/// rules its heads brought up to date by hand, from later versions): amended only in its rules, every line it adds a
/// rule (`- **Title.** …`, or a numbered step) that the default of now holds under that title, in nearly its words
/// (`ALIKE`: two thirds of their words shared), every rule it drops changed so (a line under its title nearer the rule
/// of now than the one dropped), no heading added or dropped, its other lines as shipped. Each line so added is taken
/// as the rule of now under its title, in the default's words: a few words of the workspace's own in it (a name, a
/// date, a clause) are not kept in the file, and are named in `taken` (the workspace's log says them, see `adopt`).
/// Anything else (a rule of its own, a rule of the default in words mostly its own, a section, other lines) makes it
/// no version, and the file stays whole its own. An amended version ends before a heading (the first one at which the
/// text before is that version), or at the end; one as shipped, at its end.
fn split(text: &str) -> Option<Split<'_>> {
    let versions = || std::iter::once(DEFAULT).chain(BEFORE.iter().rev().copied());
    for version in versions() {
        if let Some(rest) = text.strip_prefix(version.trim_end())
            && (rest.is_empty() || rest.starts_with(['\n', '\r']))
        {
            return Some(Split { own: rest.trim_start_matches(['\n', '\r']), taken: Vec::new() });
        }
    }
    let rules: Vec<(&str, &str)> = DEFAULT.lines().filter_map(|line| Some((title(line)?, line))).collect();
    let ends = text.match_indices('\n').map(|(at, _)| at + 1).filter(|&at| text[at..].starts_with('#')).chain([text.len()]);
    for end in ends {
        if let Some(taken) = versions().find_map(|version| amended(&text[..end], version, &rules)) {
            return Some(Split { own: text[end..].trim_start_matches(['\n', '\r']), taken });
        }
    }
    None
}

/// If `head` is `version` amended only in its rules, toward the default of now (`rules`: its rules, by title; see
/// `split`), the lines it added that are not word for word the rule of now they are taken as. Blank lines and spaces at
/// the ends of lines do not count.
fn amended<'a>(head: &'a str, version: &str, rules: &[(&str, &str)]) -> Option<Vec<&'a str>> {
    fn lines(text: &str) -> Vec<&str> {
        text.lines().map(str::trim_end).filter(|line| !line.is_empty()).collect()
    }
    // How alike a line is to the rule of now under its title, if it is a rule the default of now holds.
    fn to_now<'a>(line: &'a str, rules: &[(&str, &str)]) -> Option<(&'a str, usize)> {
        let title = title(line)?;
        rules.iter().find(|(held, _)| *held == title).map(|(_, rule)| (title, alike(line, rule)))
    }
    let (shipped, now) = (lines(version), lines(head));
    if shipped.first() != now.first() {
        return None;
    }
    let stays = crate::instructions::matched(&shipped, &now);
    let mut kept = vec![false; now.len()];
    for &at in stays.iter().flatten() {
        kept[at] = true;
    }
    // Every line added is a rule of now, in nearly its words…
    let added: Option<Vec<(&str, &str, usize)>> = now
        .iter()
        .zip(&kept)
        .filter(|&(_, &kept)| !kept)
        .map(|(line, _)| to_now(line, rules).filter(|&(_, alike)| alike >= ALIKE).map(|(title, alike)| (*line, title, alike)))
        .collect();
    let added = added?;
    // …and every line dropped a rule one of those brings nearer the rule of now (a rule brought up to date; never one
    // put in other words, or dropped).
    let changed = shipped.iter().zip(&stays).filter(|(_, stays)| stays.is_none()).all(|(line, _)| {
        to_now(line, rules).is_some_and(|(title, was)| added.iter().any(|&(_, changed, alike)| changed == title && alike > was))
    });
    // (Those not word for word the rule of now: the workspace's own words in them are not kept.)
    let verbatim = |line: &str| rules.iter().any(|(_, rule)| rule.trim_end() == line);
    changed.then(|| added.iter().map(|&(line, _, _)| line).filter(|line| !verbatim(line)).collect())
}

/// How alike a rule added to a version must be to the rule of now under its title (see `alike`) to count as that rule:
/// two thirds of their words shared, in order.
const ALIKE: usize = 667;

/// How alike two lines are, by their words, in thousandths: twice the words they share in order, over all their words
/// (1000: the same words; 0: none shared).
fn alike(one: &str, other: &str) -> usize {
    let (one, other): (Vec<&str>, Vec<&str>) = (one.split_whitespace().collect(), other.split_whitespace().collect());
    let shared = crate::instructions::matched(&one, &other).iter().flatten().count();
    2000 * shared / (one.len() + other.len()).max(1)
}

/// The title of a rule, if `line` is one: a bullet, or a numbered step, that begins in bold (`- **Title.** …`).
fn title(line: &str) -> Option<&str> {
    let line = line.trim_start();
    let numbered = line.trim_start_matches(|c: char| c.is_ascii_digit());
    let rest = match line.strip_prefix("- **") {
        Some(rest) => rest,
        None if numbered.len() < line.len() => numbered.strip_prefix(". **")?,
        None => return None,
    };
    let (title, _) = rest.split_once("**")?;
    Some(title.trim()).filter(|title| !title.is_empty())
}

/// A workspace's `AGENTS.md`, in its two parts: the default's (none: it does not follow the default) and its own.
#[derive(Debug, PartialEq, Eq)]
pub struct Parts<'a> {
    pub default: Option<&'a str>,
    pub own: &'a str,
}

/// The parts of `text`, a workspace's `AGENTS.md`: split at the first line that is `MARK`, if one is.
pub fn parts(text: &str) -> Parts<'_> {
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        if line.trim() == MARK {
            let own = text[at + line.len()..].trim_start_matches(['\n', '\r']);
            return Parts { default: Some(text[..at].trim_end()), own };
        }
        at += line.len();
    }
    Parts { default: None, own: text }
}

/// A workspace's `AGENTS.md` that follows the default: the default as it is now, the line, then `own`.
pub fn compose(own: &str) -> String {
    let own = own.trim_start_matches(['\n', '\r']);
    match own.trim().is_empty() {
        true => format!("{}\n\n{MARK}\n", DEFAULT.trim_end()),
        false => format!("{}\n\n{MARK}\n\n{own}", DEFAULT.trim_end()),
    }
}

/// The own part an agent proposes (or a head writes) in `proposed`, for a file that follows the default, whose default
/// part is `default` (none: it follows none, and all of `proposed` is its own): what follows the line, if it holds it;
/// else what follows that default part, if it begins with it (the whole file, without the line); else all of it.
pub fn own_of<'a>(proposed: &'a str, default: Option<&str>) -> &'a str {
    let Some(default) = default else { return proposed };
    if let Parts { default: Some(_), own } = parts(proposed) {
        return own;
    }
    match proposed.strip_prefix(default.trim_end()) {
        Some(rest) if !default.trim().is_empty() && (rest.is_empty() || rest.starts_with('\n')) => {
            rest.trim_start_matches(['\n', '\r'])
        }
        _ => proposed,
    }
}

/// Whether `proposed`, a whole file proposed (or written) for one whose default part is `default` (none: it follows
/// none), changes that part: it holds the line, and its text above the line is not that default part. (`own_of` takes
/// such a proposal's own part alone: what it changed above the line is not taken.)
pub fn edits_default(proposed: &str, default: Option<&str>) -> bool {
    let Some(default) = default else { return false };
    matches!(parts(proposed), Parts { default: Some(above), .. } if above.trim() != default.trim())
}

/// `own` as the whole of a file that follows no default: without the line, which would make it follow one.
pub fn without_mark(own: &str) -> String {
    own.split_inclusive('\n').filter(|line| line.trim() != MARK).collect()
}

/// Which text was given (`edited`, `off`; none: the default).
const MODE: &str = "agent_conduct";
/// The heads' own text.
const TEXT: &str = "agent_conduct_text";

/// The text a workspace's (or the installation's) settings gave its agents, if any: `None` when nothing was ever set
/// there; `Some(None)` when it gave none (off, or empty).
async fn given(db: &Db) -> ApiResult<Option<Option<String>>> {
    let mode = crate::db::setting(db, MODE).await?;
    let text = crate::db::setting(db, TEXT).await?;
    Ok(match (mode.as_deref(), text) {
        (None, None) => None,
        (Some("off"), _) => Some(None),
        (Some("edited"), Some(text)) => Some(Some(text).filter(|t| !t.trim().is_empty())),
        _ => Some(Some(DEFAULT.to_owned())),
    })
}

/// `conduct` at the head of the instructions `now` (none: there is no file), unless they hold it already. The default
/// given: the file follows the default, its text as it was its own part (but for a version of the default it began
/// with, see `shipped_own`).
fn with_conduct(now: Option<&str>, conduct: &str) -> Option<String> {
    if conduct == DEFAULT {
        let now = now.unwrap_or_default();
        return (parts(now).default.is_none()).then(|| compose(shipped_own(now).unwrap_or(now)));
    }
    let conduct = conduct.trim();
    match now {
        Some(now) if now.contains(conduct) => None,
        Some(now) if now.trim().is_empty() => Some(format!("{conduct}\n")),
        Some(now) => Some(format!("{conduct}\n\n{}", now.trim_start())),
        None => Some(format!("{conduct}\n")),
    }
}

/// Writes `new` as the workspace's instructions in place of `now`, saying `what` if it fails.
fn rewrite(layout: &Layout, now: Option<&str>, new: &str, what: &str) -> ApiResult<()> {
    crate::instructions::write(layout, now, new, crate::db::now()).map_err(|e| {
        tracing::error!("{what}: {e:?}");
        crate::error::ApiError::Internal
    })
}

/// The workspace's instructions as they are, saying `what` could not be done if they cannot be read.
fn read(layout: &Layout, what: &str) -> ApiResult<Option<String>> {
    crate::instructions::current(layout).map_err(|e| {
        tracing::error!("The workspace's instructions could not be read {what}: {e}");
        crate::error::ApiError::Internal
    })
}

/// Puts the conduct `db`'s settings gave (the installation's `fallback` when the workspace's own never set one) at the
/// head of the workspace's `AGENTS.md`, unless it holds it already, then forgets the settings. A workspace whose
/// settings never said anything gave the default.
async fn move_one(db: &Db, layout: &Layout, fallback: Option<Option<String>>) -> ApiResult<()> {
    let own = given(db).await?;
    // (Done already: nothing left to move.)
    if own.is_none() && crate::db::setting(db, MOVED).await?.is_some() {
        return Ok(());
    }
    let conduct = own.or(fallback).unwrap_or_else(|| Some(DEFAULT.to_owned()));
    if let Some(conduct) = conduct {
        let now = read(layout, "to take in the agents' conduct")?;
        if let Some(new) = with_conduct(now.as_deref(), &conduct) {
            rewrite(layout, now.as_deref(), &new, "The agents' conduct could not be put into the workspace's instructions")?;
            tracing::info!("The agents' conduct is now at the head of the workspace's {}", crate::work::INSTRUCTIONS);
            crate::db::set_setting(db, UNTOLD, Some("1")).await?;
        }
    }
    crate::db::set_setting(db, MODE, None).await?;
    crate::db::set_setting(db, TEXT, None).await?;
    crate::db::set_setting(db, MOVED, Some("1")).await?;
    // (The default given is the default followed: nothing more to adopt.)
    crate::db::set_setting(db, ADOPTED, Some("1")).await?;
    Ok(())
}

/// That a workspace's conduct was moved into its instructions (so a later start does not move the default in again).
pub(crate) const MOVED: &str = "agent_conduct_moved";

/// That a workspace's instructions were looked at once for a version of the default they begin with (see `adopt`), so
/// a file its heads made their own later is never taken for the default.
const ADOPTED: &str = "instructions_default_adopted";

/// As the server starts: each workspace's agents' conduct, once kept apart, goes at the head of its `AGENTS.md`, once
/// (see the module's words). Nothing to do once done. A workspace whose conduct cannot be moved is said in the server's
/// log, and the others go on: its turn comes again at the next start, the installation's conduct kept for it until then.
async fn into_instructions(install: &crate::workspaces::Installation) {
    let fallback = match given(&install.accounts).await {
        Ok(fallback) => fallback,
        Err(e) => {
            tracing::error!("The installation's agents' conduct could not be read (the next start tries again): {e:?}");
            return;
        }
    };
    let mut all = true;
    for state in install.all() {
        if let Err(e) = move_one(&state.db, &state.layout, fallback.clone()).await {
            tracing::error!(
                "Workspace {}'s agents' conduct could not be moved into its instructions (the next start tries again): {e:?}",
                state.workspace.id
            );
            all = false;
        }
    }
    if all {
        for key in [MODE, TEXT] {
            if let Err(e) = crate::db::set_setting(&install.accounts, key, None).await {
                tracing::error!("The installation's agents' conduct could not be forgotten (the next start tries again): {e}");
            }
        }
    }
}

/// Once per workspace (at the first start that has it, so never a file its heads turned off since): a file that follows
/// no default but begins with a version of the default Polybius shipped (see `split`) follows the default from now on,
/// as it is now, what came after that version its own part. Any other is left as it is. The version before stays in the
/// instructions' history, and the workspace's log says the split (`settings`), with each line of the version taken as
/// a rule of today's default, so its heads can check that nothing of theirs was lost.
async fn adopt(state: &AppState) -> ApiResult<()> {
    let (db, layout) = (&state.db, &state.layout);
    if crate::db::setting(db, ADOPTED).await?.is_some() {
        return Ok(());
    }
    let now = read(layout, "to see whether they begin with the default")?;
    if let Some(now) = now.as_deref()
        && let Some((new, split)) = adopted(now)
    {
        rewrite(layout, Some(now), &new, "The workspace's instructions could not follow the default")?;
        tracing::info!(
            "The workspace's {} began with Polybius's default: it follows the default now, the rest its own part",
            crate::work::INSTRUCTIONS
        );
        let entry = crate::logbook::Entry::new(crate::logbook::kind::SETTINGS, "Polybius", split_said(&split.taken));
        crate::logbook::write_workspace(state, entry).await;
        crate::db::set_setting(db, UNTOLD, Some("1")).await?;
    }
    crate::db::set_setting(db, ADOPTED, Some("1")).await
}

/// `now`, a workspace's file, as `adopt` would write it: when it follows no default and begins with a version of the
/// default Polybius shipped (see `split`), the default followed and the rest its own part, with the split.
fn adopted(now: &str) -> Option<(String, Split<'_>)> {
    if parts(now).default.is_some() {
        return None;
    }
    let split = split(now)?;
    Some((compose(split.own), split))
}

/// What the workspace's log says of its file split after a version of the default (see `adopt`), `taken` the lines of
/// it taken as rules of today's default.
fn split_said(taken: &[&str]) -> String {
    let file = crate::work::INSTRUCTIONS;
    let mut said = format!(
        "The workspace's {file} began with a version of Polybius's default rules: it follows the default now, as it is \
         today, and what came after that version is the workspace's own part. The file before is kept in the \
         instructions' history."
    );
    if !taken.is_empty() {
        said.push_str(
            " Each of these lines of it mostly matched a rule of today's default, and was taken as that rule, in the \
             default's words (what its own words added is in the file before):\n",
        );
        for line in taken {
            said.push_str(&format!("\n{line}"));
        }
    }
    said
}

/// A workspace's `AGENTS.md` that follows the default gets the default as it is now (an update brought a new version),
/// its own part kept. One that follows none, or no file, is never touched. Answers whether it was written.
fn follow(layout: &Layout) -> ApiResult<bool> {
    let Some(now) = read(layout, "to bring in the default's new version")? else { return Ok(false) };
    let Some(new) = followed(&now) else { return Ok(false) };
    rewrite(layout, Some(&now), &new, "The default's new version could not be written into the workspace's instructions")?;
    tracing::info!("The workspace's {} has the default's new version", crate::work::INSTRUCTIONS);
    Ok(true)
}

/// `now`, a workspace's file, with the default as it is now, when it follows an older version of it (see `follow`).
fn followed(now: &str) -> Option<String> {
    let Parts { default: Some(default), own } = parts(now) else { return None };
    (default != DEFAULT.trim_end()).then(|| compose(own))
}

/// What a start of this version would do to a workspace's `AGENTS.md` (see `settle`), as the migration's rehearsal
/// says it of a copy of the real data, changing nothing.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Planned {
    /// The agents' conduct of before would be put at its head (see `into_instructions`).
    pub moved: bool,
    /// It would be split after the version of the default it begins with, and follow the default (see `adopt`): the
    /// lines of that version taken as rules of today's default, in the default's words, as the workspace's log would
    /// name them.
    pub split: Option<Vec<String>>,
    /// Its default part would be brought to this version's (see `follow`).
    pub followed: bool,
    /// Its own part after, in bytes and lines (none: there would be no file).
    pub own: Option<(usize, usize)>,
}

/// What `settle` would do to the file `now` (none: there is none) of the workspace whose database is `db`, the
/// installation's accounts being `accounts` (none: not known; the conduct of before is then the workspace's own, or the
/// default), in its order, changing nothing (see `Planned`).
pub async fn planned(db: &Db, accounts: Option<&Db>, now: Option<&str>) -> ApiResult<Planned> {
    let mut planned = Planned::default();
    let mut text = now.map(str::to_owned);
    let mut adopted_already = crate::db::setting(db, ADOPTED).await?.is_some();
    let own = given(db).await?;
    if own.is_some() || crate::db::setting(db, MOVED).await?.is_none() {
        let fallback = match accounts {
            Some(accounts) => given(accounts).await?,
            None => None,
        };
        if let Some(conduct) = own.or(fallback).unwrap_or_else(|| Some(DEFAULT.to_owned()))
            && let Some(new) = with_conduct(text.as_deref(), &conduct)
        {
            planned.moved = true;
            text = Some(new);
        }
        // (Moved, the default given is the default followed: nothing to adopt, see `move_one`.)
        adopted_already = true;
    }
    if !adopted_already {
        let split = text.as_deref().and_then(adopted).map(|(new, split)| {
            (new, split.taken.iter().map(|line| (*line).to_owned()).collect::<Vec<String>>())
        });
        if let Some((new, taken)) = split {
            planned.split = Some(taken);
            text = Some(new);
        }
    }
    if let Some(new) = text.as_deref().and_then(followed) {
        planned.followed = true;
        text = Some(new);
    }
    planned.own = text.as_deref().map(|text| {
        let own = parts(text).own;
        (own.len(), own.lines().count())
    });
    Ok(planned)
}

/// As the server starts (and before a command run on the workspaces themselves): the agents' conduct of before taken
/// in, once; a file that is a version of the default adopted as the default, once; then every file that follows the
/// default gets its version of now (the update's), each workspace's own part as it was. Its sessions read the file as
/// their processes start, after this; those kept through the restart are told to read it again once they are taken
/// back, when it was written (see `tell_sessions`).
///
/// Nothing here stops the start: a workspace whose file cannot be read or written (its disk full, say) is said in the
/// server's log, and the others are settled all the same. Its file stays as it was, the default part of before at worst
/// (harmless: the next start tries again).
pub async fn settle(install: &crate::workspaces::Installation) {
    into_instructions(install).await;
    for state in install.all() {
        if let Err(e) = settle_one(&state).await {
            tracing::error!(
                "Workspace {}'s instructions for agents could not be settled (the next start tries again): {e:?}",
                state.workspace.id
            );
        }
    }
}

/// Settles one workspace's file (see `settle`): adopted as the default, once, then the default's version of now.
async fn settle_one(state: &AppState) -> ApiResult<()> {
    adopt(state).await?;
    if follow(&state.layout)? {
        crate::db::set_setting(&state.db, UNTOLD, Some("1")).await?;
    }
    Ok(())
}

/// That a workspace's instructions were written as the server started (see `settle`), and the sessions kept through the
/// restart not told yet (see `tell_sessions`). Kept in its settings, so a file a command rewrote while the server was
/// stopped is told at its next start too.
const UNTOLD: &str = "instructions_default_untold";

/// Once the sessions kept through a restart are taken back: for each workspace whose instructions `settle` wrote (at
/// this start, or as a command ran while the server was stopped), every session of its agents under way is told to read
/// the file again, as when the heads change it (each process that starts later reads it anew); the other workspaces'
/// sessions are told nothing. Answers how many sessions it reached.
pub async fn tell_sessions(install: &crate::workspaces::Installation) -> usize {
    let mut reached = 0;
    for workspace in untold(install).await {
        reached += crate::work::tell_workspace_sessions(workspace, &renewed()).await;
    }
    reached
}

/// The workspaces whose instructions `settle` wrote and whose sessions were not told yet (see `UNTOLD`), each marked as
/// told now.
async fn untold(install: &crate::workspaces::Installation) -> Vec<polybius_protocol::Id> {
    let mut untold = Vec::new();
    for state in install.all() {
        match crate::db::setting(&state.db, UNTOLD).await {
            Ok(Some(_)) => match crate::db::set_setting(&state.db, UNTOLD, None).await {
                Ok(()) => untold.push(state.workspace.id),
                Err(e) => tracing::warn!("Workspace {}'s instructions could not be marked as told: {e:?}", state.workspace.id),
            },
            Ok(None) => {}
            Err(e) => {
                tracing::warn!("Whether workspace {}'s instructions changed could not be read: {e:?}", state.workspace.id)
            }
        }
    }
    untold
}

/// What the sessions are told once `settle` wrote the workspace's instructions: to read them again.
pub fn renewed() -> String {
    let shown = std::path::Path::new(crate::work::view::WORKSPACE).join(crate::work::INSTRUCTIONS);
    format!(
        "The workspace's {} changed as Polybius started (Polybius's default rules in it brought up to date): read {} \
         again.",
        crate::work::INSTRUCTIONS,
        shown.display()
    )
}

/// A new workspace's `AGENTS.md`: Polybius's default rules, followed (with no own part yet), unless it has one already.
/// (Its conduct is in it then: nothing to move or adopt later.)
pub async fn seed(db: &Db, layout: &Layout) -> ApiResult<()> {
    if read(layout, "for a new workspace")?.is_none() {
        rewrite(layout, None, &compose(""), "A new workspace's instructions could not be written")?;
    }
    crate::db::set_setting(db, MOVED, Some("1")).await?;
    crate::db::set_setting(db, ADOPTED, Some("1")).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_is_neutral_and_says_how_agents_speak() {
        assert!(DEFAULT.starts_with("# How you work here"));
        assert!(DEFAULT.contains("**Never write regular chat messages.**"));
        assert!(DEFAULT.contains("`draft`, `send`") && DEFAULT.contains("(`post`)"));
        assert!(DEFAULT.contains("**Answer at once.**"));
        assert!(DEFAULT.contains("**Times in the reader's own time.**") && DEFAULT.contains("`time` tool"));
        assert!(!DEFAULT.contains("never a swarm"));
        // No team's or company's own names: none of the repository's internal words (see `internal_words`), and in any
        // copy, no address or link.
        let lower = DEFAULT.to_lowercase();
        for word in crate::internal_words::words() {
            assert!(!crate::internal_words::holds(&lower, &word), "{word}");
        }
        assert!(!DEFAULT.contains("://"));
        assert!(DEFAULT.split_whitespace().all(|w| w.rsplit_once('@').is_none_or(|(_, domain)| !domain.contains('.'))));
    }

    #[test]
    fn the_default_holds_every_good_practice_and_every_version_is_known() {
        for rule in [
            "**Talk with the other agents, always.**",
            "**An agent's message is a person's.**",
            "**A list is done whole.**",
            "**Finished solutions, not patches.**",
            "**A temporary solution only when it is urgent, and asked first.**",
            "**Replace, don't accumulate.**",
            "**Record decisions.**",
            "## Before a change goes live",
            "**Speed against the live version:**",
            "**Migration rehearsal:**",
            "**Harmonization:**",
            "**After going live:**",
        ] {
            assert!(DEFAULT.contains(rule), "{rule}");
        }
        assert!(!DEFAULT.contains(MARK));
        // (The agents' manual names the line as it is.)
        assert!(include_str!("manual/agents.md").contains(MARK));
        // When default.md changes, its version before is kept (`BEFORE`), so a file that began with it is still known:
        // copy it from git into conduct/shipped/ as the next file, add it to BEFORE, and set this to the new fingerprint.
        let fingerprint = crate::ids::sha256_hex(DEFAULT.trim());
        assert_eq!(
            fingerprint, "b381aaf0e357962574dec2df492bc5a66952bcd8a71e41a2bb429bdfd5ecf601",
            "default.md changed: keep its version before in BEFORE"
        );
        for (i, version) in BEFORE.iter().enumerate() {
            assert!(version.starts_with("# How you work here") && !version.contains(MARK), "{i}");
            assert!(BEFORE[i + 1..].iter().chain([&DEFAULT]).all(|later| later.trim() != version.trim()), "{i}");
        }
    }

    #[test]
    fn a_file_that_follows_the_default_is_in_two_parts() {
        let file = compose("# Ours\n\nBe brief.\n");
        assert!(file.starts_with(DEFAULT.trim_end()) && file.ends_with(&format!("\n\n{MARK}\n\n# Ours\n\nBe brief.\n")));
        assert_eq!(parts(&file), Parts { default: Some(DEFAULT.trim_end()), own: "# Ours\n\nBe brief.\n" });
        // The default alone, with no own part.
        assert_eq!(parts(&compose("")), Parts { default: Some(DEFAULT.trim_end()), own: "" });
        assert_eq!(parts(&compose("\n\n")).own, "");
        // A file without the line is its own alone.
        assert_eq!(parts("# Ours\n"), Parts { default: None, own: "# Ours\n" });
        assert_eq!(parts(&format!("Old rules.\n{MARK}\nOurs.\n")), Parts { default: Some("Old rules."), own: "Ours.\n" });
        // What is proposed: the own part, whether the agent wrote the whole file, with or without the line, or its own
        // part alone.
        let default = Some(DEFAULT.trim_end());
        assert_eq!(own_of(&file, default), "# Ours\n\nBe brief.\n");
        assert_eq!(own_of(&format!("{}\n\n# Ours\n", DEFAULT.trim_end()), default), "# Ours\n");
        assert_eq!(own_of(DEFAULT, default), "");
        assert_eq!(own_of("# Ours\n", default), "# Ours\n");
        assert_eq!(own_of("# Ours\n", None), "# Ours\n");
        assert_eq!(own_of(DEFAULT, None), DEFAULT, "no default followed: all of it is its own");
        assert_eq!(own_of(&file, None), file);
        assert_eq!(without_mark(&format!("One.\n{MARK}\nTwo.\n")), "One.\nTwo.\n");
    }

    #[tokio::test]
    async fn a_workspace_whose_file_cannot_be_written_never_stops_the_others() {
        let (state, data, users) = crate::agent_tools::tests::workspace("conduct-unwritable").await;
        let second = crate::workspaces::create(&state.install(), Some(&users[0]), "Second").await.unwrap();
        let read = |state: &AppState| crate::instructions::current(&state.layout).unwrap();
        let old = format!("# Old rules\n\nBe slow.\n\n{MARK}\n\n# Ours\n");
        std::fs::write(state.layout.instructions(), &old).unwrap();
        std::fs::write(second.layout.instructions(), &old).unwrap();
        // The first one's version before cannot be kept (a file where its history's folder goes, as a full disk would
        // refuse it), nor its conduct of before moved in: it stays as it is, and the second gets the new version.
        std::fs::write(state.layout.instructions_history(), "in the way").unwrap();
        crate::db::set_setting(&state.install().accounts, TEXT, Some("Sing your answers.")).await.unwrap();
        crate::db::set_setting(&state.install().accounts, MODE, Some("edited")).await.unwrap();
        settle(&state.install()).await;
        assert_eq!(read(&state).as_deref(), Some(old.as_str()));
        assert_eq!(read(&second).as_deref(), Some(compose("# Ours\n").as_str()));
        // (The installation's conduct is kept for the workspace it could not be moved into.)
        let accounts = &state.install().accounts;
        assert_eq!(crate::db::setting(accounts, TEXT).await.unwrap().as_deref(), Some("Sing your answers."));
        // The next start, the way clear: it is settled too, the installation's conduct moved in and then forgotten.
        std::fs::remove_file(state.layout.instructions_history()).unwrap();
        settle(&state.install()).await;
        assert_eq!(read(&state).as_deref(), Some(compose("# Ours\n").as_str()));
        let kept = std::fs::read_dir(state.layout.instructions_history()).unwrap().flatten();
        assert!(kept.into_iter().any(|e| std::fs::read_to_string(e.path()).unwrap().starts_with("Sing your answers.")));
        assert_eq!(crate::db::setting(accounts, TEXT).await.unwrap(), None);
        assert_eq!(read(&second).as_deref(), Some(compose("# Ours\n").as_str()));
        drop((state, second));
        let _ = std::fs::remove_dir_all(&data);
    }

    /// Only the workspaces whose file a start wrote have their sessions told.
    #[tokio::test]
    async fn only_the_workspaces_whose_file_changed_are_told() {
        let (state, data, users) = crate::agent_tools::tests::workspace("conduct-told").await;
        let second = crate::workspaces::create(&state.install(), Some(&users[0]), "Second").await.unwrap();
        settle(&state.install()).await;
        untold(&state.install()).await;
        std::fs::write(second.layout.instructions(), format!("# Old rules\n\n{MARK}\n\n# Ours\n")).unwrap();
        settle(&state.install()).await;
        assert_eq!(untold(&state.install()).await, [second.workspace.id]);
        assert!(untold(&state.install()).await.is_empty(), "told once");
        drop((state, second));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn files_that_follow_the_default_get_its_new_version_and_others_are_never_touched() {
        let (state, data, _) = crate::agent_tools::tests::workspace("conduct-follows").await;
        let read = || crate::instructions::current(&state.layout).unwrap();
        let history = || std::fs::read_dir(state.layout.instructions_history()).map_or(0, Iterator::count);
        // (The conduct of before is moved: the default, followed, with no own part.)
        into_instructions(&state.install()).await;
        assert_eq!(read().as_deref(), Some(compose("").as_str()));
        // An update brings a new version of the default: the default part is written over, the own part kept.
        std::fs::write(state.layout.instructions(), format!("# Old rules\n\nBe slow.\n\n{MARK}\n\n# Ours\n")).unwrap();
        settle(&state.install()).await;
        assert_eq!(read().as_deref(), Some(compose("# Ours\n").as_str()));
        assert_eq!(history(), 1, "the version before is kept");
        // Its sessions kept through the restart are told, once they are taken back (and only once).
        assert!(crate::db::setting(&state.db, UNTOLD).await.unwrap().is_some());
        tell_sessions(&state.install()).await;
        assert_eq!(crate::db::setting(&state.db, UNTOLD).await.unwrap(), None);
        assert!(untold(&state.install()).await.is_empty());
        assert!(renewed().ends_with("read /workspace/AGENTS.md again."));
        // Current already: nothing is written, nothing to tell.
        settle(&state.install()).await;
        assert_eq!(history(), 1);
        assert_eq!(crate::db::setting(&state.db, UNTOLD).await.unwrap(), None);
        // A file of its own, without the line: never touched, even when it is the default as it is (adopted once only).
        std::fs::write(state.layout.instructions(), DEFAULT).unwrap();
        settle(&state.install()).await;
        assert_eq!(read().as_deref(), Some(DEFAULT));
        std::fs::write(state.layout.instructions(), "# Old rules\n").unwrap();
        settle(&state.install()).await;
        assert_eq!(read().as_deref(), Some("# Old rules\n"));
        // No file: none is made.
        std::fs::remove_file(state.layout.instructions()).unwrap();
        settle(&state.install()).await;
        assert_eq!(read(), None);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_file_that_is_a_shipped_default_becomes_the_default_once() {
        let (state, data, _) = crate::agent_tools::tests::workspace("conduct-adopted").await;
        let read = || crate::instructions::current(&state.layout).unwrap();
        crate::db::set_setting(&state.db, MOVED, Some("1")).await.unwrap();
        // A version shipped, as it is (here the current one, with the end of line the server once wrote): it follows the
        // default from now on.
        std::fs::write(state.layout.instructions(), format!("{}\n", DEFAULT.trim())).unwrap();
        settle(&state.install()).await;
        assert_eq!(read().as_deref(), Some(compose("").as_str()));
        // A version shipped, then rules of the workspace's own: the version becomes the default followed, the rest the
        // own part.
        crate::db::set_setting(&state.db, ADOPTED, None).await.unwrap();
        std::fs::write(state.layout.instructions(), format!("{}\n\n# Ours\n\nBe brief.\n", BEFORE[0].trim())).unwrap();
        settle(&state.install()).await;
        assert_eq!(read().as_deref(), Some(compose("# Ours\n\nBe brief.\n").as_str()));
        // Any other text stays the workspace's own, as it is.
        crate::db::set_setting(&state.db, ADOPTED, None).await.unwrap();
        let edited = DEFAULT.replacen("Short sentences", "Long sentences", 1);
        std::fs::write(state.layout.instructions(), &edited).unwrap();
        settle(&state.install()).await;
        assert_eq!(read().as_deref(), Some(edited.as_str()));
        // A new workspace's: the default, followed.
        std::fs::remove_file(state.layout.instructions()).unwrap();
        seed(&state.db, &state.layout).await.unwrap();
        assert_eq!(read().as_deref(), Some(compose("").as_str()));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// The rule of the default of now titled `title`.
    fn rule_now(title: &str) -> &'static str {
        DEFAULT.lines().find(|line| line.starts_with(&format!("- **{title}**"))).unwrap()
    }

    /// A version shipped (`BEFORE[3]`) as a workspace amended it by hand, from later versions: four rules added, one
    /// changed, each a rule the default of now holds, in nearly its words (with the workspace's own touches).
    fn amended_by_hand() -> String {
        let mut lines = Vec::new();
        for line in BEFORE[3].lines() {
            if line.starts_with("- **Subagents.**") {
                lines.push(rule_now("Subagents.").replacen(": give them", " (Ada, 2026-11-29). Give them", 1));
                continue;
            }
            lines.push(line.to_owned());
            if line.starts_with("- **Answer at once.**") {
                lines.push(format!("{} Ask Ada when in doubt.", rule_now("Stay reachable while you work.")));
                lines.push(format!("{} When Ada says to ask Bo, ask Bo first.", rule_now("Talk with the other agents, always.")));
                lines.push(format!("{} (Ada, 2026-11-29)", rule_now("An agent's message is a person's.")));
            }
            if line.starts_with("- **Speak to people, not about them.**") {
                lines.push(rule_now("Never name a message by its number.").replacen(", and link it in those words", "", 1));
            }
        }
        lines.join("\n") + "\n"
    }

    #[test]
    fn a_file_that_begins_with_a_version_shipped_is_split_after_it() {
        // Each version shipped, as it is, alone or before the workspace's own rules.
        for version in BEFORE.iter().chain([&DEFAULT]) {
            assert_eq!(shipped_own(version), Some(""));
            assert_eq!(shipped_own(&format!("{}\n", version.trim())), Some(""));
            let file = format!("{}\n\n## Our rules\n\n- **Be brief.** Always.\n", version.trim_end());
            assert_eq!(shipped_own(&file), Some("## Our rules\n\n- **Be brief.** Always.\n"));
        }
        // As shipped, then more rules without a heading: those are the own part.
        assert_eq!(shipped_own(&format!("{}\n- **Be kind.** Always.\n", DEFAULT.trim_end())), Some("- **Be kind.** Always.\n"));
        // A workspace's file of before: its copy of a version, its rules brought up to date by hand, then its own
        // instructions (the shape of a real one).
        let own = "# Our workspace\n\nThis is Ada's workspace in Polybius.\n\n## Who you work for\n\n- **Ada** is its admin; Bo and Cy work with her.\n";
        let amended = amended_by_hand();
        assert_ne!(amended.trim(), BEFORE[3].trim());
        assert_eq!(shipped_own(&format!("{amended}\n{own}")), Some(own));
        assert_eq!(shipped_own(&amended), Some(""));
        // Each line it added, with words of the workspace's own, is taken as the rule of now: they are named. (A
        // version as shipped has none.)
        let taken = split(&amended).unwrap().taken;
        assert_eq!(taken.len(), 5, "{taken:?}");
        assert!(taken.iter().all(|line| amended.lines().any(|l| l == *line) && !DEFAULT.lines().any(|l| l == *line)));
        assert!(taken.iter().any(|line| line.ends_with("Ask Ada when in doubt.")));
        assert_eq!(split(BEFORE[3]).unwrap().taken, Vec::<&str>::new());
        // A rule added word for word as the default of now has it is not named: nothing of the workspace's is lost.
        let verbatim = BEFORE[3].replacen(
            "- **Speak to people, not about them.**",
            &format!("{}\n- **Speak to people, not about them.**", rule_now("Never name a message by its number.")),
            1,
        );
        assert_eq!(split(&verbatim).map(|split| split.taken), Some(Vec::new()));
        // Look-alikes stay whole the workspace's own: a rule of its own among the default's…
        let novel = amended.replacen("- **No time estimates.**", "- **Sing your answers.** Always.\n- **No time estimates.**", 1);
        assert_eq!(shipped_own(&format!("{novel}\n{own}")), None);
        // …a rule dropped…
        let dropped: String = amended
            .lines()
            .filter(|line| !line.starts_with("- **Keep it short and plain.**"))
            .map(|line| format!("{line}\n"))
            .collect();
        assert_eq!(shipped_own(&format!("{dropped}\n{own}")), None);
        // …a section of its own inside…
        let section = amended.replacen("## Care", "## Our rules\n\nBe brief.\n\n## Care", 1);
        assert_eq!(shipped_own(&format!("{section}\n{own}")), None);
        // …a rule of the default's in words of its own, or one of the version's put in other words…
        let own_words = amended.replacen(
            &format!("{} When Ada says to ask Bo, ask Bo first.", rule_now("Talk with the other agents, always.")),
            "- **Talk with the other agents, always.** Ask Bo before you begin anything.",
            1,
        );
        assert_ne!(own_words, amended);
        assert_eq!(shipped_own(&format!("{own_words}\n{own}")), None);
        let reworded = DEFAULT.replacen("Short sentences", "Long sentences", 1);
        assert_eq!(shipped_own(&format!("{reworded}\n{own}")), None);
        // …other words, a heading of the default's renamed, or another file under its title.
        let words = amended.replacen("These are general rules of conduct", "These are our rules", 1);
        assert_eq!(shipped_own(&format!("{words}\n{own}")), None);
        let renamed = amended.replacen("## Care", "## Caution", 1);
        assert_eq!(shipped_own(&renamed), None);
        assert_eq!(shipped_own("# How you work here\n\nBe brief.\n"), None);
        assert_eq!(shipped_own(own), None);
        assert_eq!(shipped_own(""), None);
        // A rule's title: a bullet or a numbered step, in bold.
        assert_eq!(title("- **When a person says to talk to another agent,** even…"), Some("When a person says to talk to another agent,"));
        assert_eq!(title("1. **CI:** every check"), Some("CI:"));
        for not in ["- plain", "**Bold.** alone", "1. plain", "- ****", ". **x**"] {
            assert_eq!(title(not), None, "{not}");
        }
    }

    #[tokio::test]
    async fn a_file_of_before_that_began_with_the_default_follows_it_once_its_rest_its_own() {
        let (state, data, _) = crate::agent_tools::tests::workspace("conduct-split").await;
        let read = || crate::instructions::current(&state.layout).unwrap();
        crate::db::set_setting(&state.db, MOVED, Some("1")).await.unwrap();
        crate::db::set_setting(&state.db, ADOPTED, None).await.unwrap();
        let own = "# Our workspace\n\n- **Ada** is its admin.\n";
        let before = format!("{}\n{own}", amended_by_hand());
        std::fs::write(state.layout.instructions(), &before).unwrap();
        // What the migration's rehearsal says a start would do, changing nothing: the split, with the lines taken as the
        // log names them, and the own part's size.
        let taken: Vec<String> = split(&before).unwrap().taken.iter().map(|line| (*line).to_owned()).collect();
        assert!(!taken.is_empty());
        let plan = planned(&state.db, Some(&state.install().accounts), Some(&before)).await.unwrap();
        let expected = Planned { moved: false, split: Some(taken), followed: false, own: Some((own.len(), 3)) };
        assert_eq!(plan, expected);
        assert_eq!(read().as_deref(), Some(before.as_str()));
        settle(&state.install()).await;
        assert_eq!(read().as_deref(), Some(compose(own).as_str()));
        let history = std::fs::read_dir(state.layout.instructions_history()).map_or(0, Iterator::count);
        assert_eq!(history, 1, "the file before is kept");
        // The workspace's log says it, with each line taken as a rule of today's default.
        let kinds = [crate::logbook::kind::SETTINGS.to_owned()];
        let span = crate::logbook::Span { from: 0, to: i64::MAX, kinds: &kinds, last: 10 };
        let logged = crate::logbook::read(&state, &crate::logbook::Book::Workspace, &span, |_| true).await;
        assert_eq!(logged.len(), 1, "{logged:?}");
        assert_eq!(logged[0].who, "Polybius");
        assert!(logged[0].text.contains("is kept in the instructions' history"), "{}", logged[0].text);
        for line in split(&before).unwrap().taken {
            assert!(logged[0].text.contains(line), "{line}");
        }
        // Once: turned off since (the own part alone, though it began with a version), it stays so.
        let off = format!("{}\n\n{own}", DEFAULT.trim_end());
        std::fs::write(state.layout.instructions(), &off).unwrap();
        let plan = planned(&state.db, None, Some(&off)).await.unwrap();
        assert_eq!(plan, Planned { own: Some((off.len(), off.lines().count())), ..Planned::default() });
        settle(&state.install()).await;
        assert_eq!(read().as_deref(), Some(off.as_str()));
        // A file that follows an older default would get this version's; one with no conduct moved yet, the default at
        // its head; with no file and the conduct moved, none is made.
        let older = format!("# Old rules\n\n{MARK}\n\n{own}");
        let plan = planned(&state.db, None, Some(&older)).await.unwrap();
        assert_eq!(plan, Planned { followed: true, own: Some((own.len(), 3)), ..Planned::default() });
        assert_eq!(planned(&state.db, None, None).await.unwrap(), Planned::default());
        crate::db::set_setting(&state.db, MOVED, None).await.unwrap();
        let plan = planned(&state.db, None, Some("# Ours\n")).await.unwrap();
        assert_eq!(plan, Planned { moved: true, own: Some((7, 1)), ..Planned::default() });
        crate::db::set_setting(&state.db, MOVED, Some("1")).await.unwrap();
        // The conduct of before moved in, the default given: a version the file began with is not given twice.
        assert_eq!(with_conduct(Some(&before), DEFAULT), Some(compose(own)));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn the_conduct_goes_at_the_head_of_the_instructions_once() {
        assert_eq!(with_conduct(None, "Be kind.\n").as_deref(), Some("Be kind.\n"));
        assert_eq!(with_conduct(Some(""), "Be kind.").as_deref(), Some("Be kind.\n"));
        assert_eq!(with_conduct(Some("# Ours\n"), "Be kind.").as_deref(), Some("Be kind.\n\n# Ours\n"));
        assert_eq!(with_conduct(Some("# Ours\n\nBe kind.\n"), "Be kind."), None, "held already");
    }

    #[tokio::test]
    async fn each_workspace_takes_its_conduct_into_its_instructions_once() {
        let (state, data, _) = crate::agent_tools::tests::workspace("conduct-moved").await;
        let read = || crate::instructions::current(&state.layout).unwrap();
        // The heads' own text, given: at the head of the instructions there are.
        std::fs::write(state.layout.instructions(), "# Our rules\n").unwrap();
        crate::db::set_setting(&state.db, MODE, Some("edited")).await.unwrap();
        crate::db::set_setting(&state.db, TEXT, Some("Sing your answers.")).await.unwrap();
        into_instructions(&state.install()).await;
        assert_eq!(read().as_deref(), Some("Sing your answers.\n\n# Our rules\n"));
        assert_eq!(crate::db::setting(&state.db, TEXT).await.unwrap(), None);
        // Once: a later start changes nothing (not even the default, though the settings say nothing now).
        into_instructions(&state.install()).await;
        assert_eq!(read().as_deref(), Some("Sing your answers.\n\n# Our rules\n"));
        // Off: nothing moved.
        crate::db::set_setting(&state.db, crate::conduct::MOVED, None).await.unwrap();
        crate::db::set_setting(&state.db, MODE, Some("off")).await.unwrap();
        into_instructions(&state.install()).await;
        assert_eq!(read().as_deref(), Some("Sing your answers.\n\n# Our rules\n"));
        // The default, never set: the default rules, at the head.
        crate::db::set_setting(&state.db, crate::conduct::MOVED, None).await.unwrap();
        into_instructions(&state.install()).await;
        assert!(read().unwrap().starts_with("# How you work here"), "{:?}", read());
        assert!(read().unwrap().ends_with("Sing your answers.\n\n# Our rules\n"));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
