//! A channel's versions: each repository follows a versioning scheme, chosen as its channel is made and changed by those
//! who run it, Phased Versioning (the default) or Semantic Versioning, and Polybius cuts its releases by that scheme's
//! rules, so no one (no agent) writes a version by hand. The rules are those of Oyo,
//! the Phased Versioning tool, done here on the channel's own repository:
//!
//! - **Phased Versioning** (`vN-phase.i`): `generation` cuts the next version branch (`v1`, `v2`…) from the main branch
//!   (`dev`); `phase NAME` opens a phase on a version branch (its latest unless one is named), tagging its tip
//!   `vN-name.0`, the name's first letter following the last phase's (`a` first, and after `z`, `a` again);
//!   `revision` tags it `vN-phase.i+1`.
//! - **Semantic Versioning** (`X.Y.Z`): `major`, `minor` and `patch` tag the main branch's tip `vX.Y.Z`, one more than
//!   the highest such tag.
//!
//! Before it tags, Polybius brings the repository's version metadata in line in a commit of its own on that branch
//! (`chore: Bump the version to …`), on which the tag goes: the `[package]` version of the root `Cargo.toml` (Phased
//! Versioning's SemVer projection: generation, the phase's ordinal in its generation, revision) with its `Cargo.lock`
//! entry, and every version written in the files `.oyo.toml` lists (`version-files = ["src/main.rs"]`). A commit
//! already tagged is never tagged again. Each move is said in the channel as any change to its repository is.

use std::{collections::HashSet, path::Path as FsPath};

use polybius_protocol::{Channel, User, Versioning};
use regex::Regex;
use serde::Serialize;

use crate::{
    AppState,
    error::{ApiError, ApiResult},
    repos::Identity,
};

/// A release to cut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// The next version branch (or the one numbered).
    Generation(Option<u64>),
    /// A new phase, on the version branch named (else the latest).
    Phase { name: String, branch: Option<String> },
    /// The next revision, on the version branch named (else the latest).
    Revision { branch: Option<String> },
    Major,
    Minor,
    Patch,
}

impl Step {
    /// The step named (`generation`, `phase`, `revision`, `major`, `minor`, `patch`), with its name, number or branch.
    pub fn parse(action: &str, name: Option<&str>, number: Option<u64>, branch: Option<&str>) -> Result<Self, String> {
        let branch = branch.map(str::trim).filter(|b| !b.is_empty()).map(str::to_owned);
        Ok(match action.trim() {
            "generation" => Step::Generation(number),
            "phase" => {
                let name = name.map(str::trim).filter(|n| !n.is_empty()).ok_or("Say the new phase's name (`name`).")?;
                Step::Phase { name: name.to_owned(), branch }
            }
            "revision" => Step::Revision { branch },
            "major" => Step::Major,
            "minor" => Step::Minor,
            "patch" => Step::Patch,
            other => return Err(format!("{other} is not a release: generation, phase or revision (Phased Versioning); major, minor or patch (Semantic Versioning).")),
        })
    }

    fn scheme(&self) -> Versioning {
        match self {
            Step::Generation(_) | Step::Phase { .. } | Step::Revision { .. } => Versioning::Phased,
            Step::Major | Step::Minor | Step::Patch => Versioning::Semantic,
        }
    }
}

/// What a release made (or, tried, would make).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Released {
    /// The version (`vN-phase.i`, `vX.Y.Z`), or the version branch cut (`vN`).
    pub version: String,
    /// Its SemVer projection (`1.2.5`), for a tag.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub semver: Option<String>,
    /// The branch it is on, and the commit tagged (or the branch's start).
    pub branch: String,
    pub commit: Option<String>,
    /// The files its metadata commit changed.
    pub files: Vec<String>,
    /// Only tried (`dry_run`): nothing was made.
    pub dry_run: bool,
}

fn phased_tag(generation: u64) -> Regex {
    Regex::new(&format!(r"^v{generation}-([a-z]+)\.(0|[1-9]\d*)$")).expect("a valid pattern")
}

fn semantic_tag() -> Regex {
    Regex::new(r"^v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$").expect("a valid pattern")
}

/// The version branches (`vN`), by number.
fn generations(branches: &[String]) -> Vec<u64> {
    let pattern = Regex::new(r"^v([1-9]\d*)$").expect("a valid pattern");
    let mut found: Vec<u64> = branches.iter().filter_map(|b| pattern.captures(b)?[1].parse().ok()).collect();
    found.sort_unstable();
    found
}

/// The next version branch: the one numbered (never 0, never one there is), else one more than the highest (`v1` first).
fn next_generation(branches: &[String], number: Option<u64>) -> Result<String, String> {
    let have = generations(branches);
    let next = match number {
        Some(0) => {
            return Err("Generations start at 1: until v1 exists, the main branch is the zeroth generation.".into());
        }
        Some(n) => n,
        None => have.last().map_or(1, |n| n + 1),
    };
    if have.contains(&next) {
        return Err(format!("v{next} exists already."));
    }
    Ok(format!("v{next}"))
}

/// The tags of generation `generation`, oldest first, as `(phase, revision)`.
fn phases_of(tags: &[String], generation: u64) -> Vec<(String, u64)> {
    let pattern = phased_tag(generation);
    tags.iter().filter_map(|t| pattern.captures(t).map(|c| (c[1].to_owned(), c[2].parse().unwrap_or(0)))).collect()
}

/// How many phases a generation's tags hold (each phase once): the next phase's ordinal, the MINOR of its projection.
fn distinct_phases(tagged: &[(String, u64)]) -> usize {
    tagged.iter().map(|(p, _)| p.as_str()).collect::<HashSet<_>>().len()
}

/// A new phase `name` after the generation's tags (`tagged`, oldest first): its version and projection.
fn next_phase(generation: u64, tagged: &[(String, u64)], name: &str) -> Result<(String, String), String> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_lowercase()) {
        return Err(format!("{name} cannot name a phase: only lowercase letters, a to z."));
    }
    let first = name.chars().next().unwrap_or('a');
    match tagged.last() {
        Some((previous, _)) => {
            let last = previous.chars().next().unwrap_or('a');
            let expected = if last == 'z' { 'a' } else { char::from(last as u8 + 1) };
            if first != expected {
                return Err(format!(
                    "After {previous}, a phase's name starts with {expected} (looped alphabetic progression), not {first}."
                ));
            }
        }
        None if first != 'a' => {
            return Err(format!("v{generation} has no phase yet: its first phase's name starts with a, not {first}."));
        }
        None => {}
    }
    Ok((format!("v{generation}-{name}.0"), format!("{generation}.{}.0", distinct_phases(tagged))))
}

/// The next revision after the generation's tags: its version and projection.
fn next_revision(generation: u64, tagged: &[(String, u64)]) -> Result<(String, String), String> {
    let (phase, revision) =
        tagged.last().ok_or_else(|| format!("v{generation} has no phase yet: open one before a revision."))?;
    let minor = distinct_phases(tagged).saturating_sub(1);
    Ok((format!("v{generation}-{phase}.{}", revision + 1), format!("{generation}.{minor}.{}", revision + 1)))
}

/// The next `vX.Y.Z` after the highest there is (`v0.0.0` before any).
fn next_semantic(tags: &[String], step: &Step) -> (String, String) {
    let pattern = semantic_tag();
    let highest = tags
        .iter()
        .filter_map(|t| {
            let c = pattern.captures(t)?;
            Some((c[1].parse::<u64>().ok()?, c[2].parse::<u64>().ok()?, c[3].parse::<u64>().ok()?))
        })
        .max()
        .unwrap_or((0, 0, 0));
    let (x, y, z) = highest;
    let (x, y, z) = match step {
        Step::Major => (x + 1, 0, 0),
        Step::Minor => (x, y + 1, 0),
        _ => (x, y, z + 1),
    };
    (format!("v{x}.{y}.{z}"), format!("{x}.{y}.{z}"))
}

/// `Cargo.toml` with its `[package]` version set to `semver`, and the crate's name; none when it has no such version.
fn manifest_with(content: &str, semver: &str) -> Option<(String, String)> {
    let section = Regex::new(r"(?m)^\[package\][ \t]*\r?$").expect("a valid pattern");
    let start = section.find(content)?.end();
    let end = Regex::new(r"(?m)^\[").expect("a valid pattern").find_at(content, start).map_or(content.len(), |m| m.start());
    let part = &content[start..end];
    let version = Regex::new(r#"(?m)^(version[ \t]*=[ \t]*")[^"]*(")"#).expect("a valid pattern");
    let name = Regex::new(r#"(?m)^name[ \t]*=[ \t]*"([^"]+)""#).expect("a valid pattern");
    version.find(part)?;
    let crate_name = name.captures(part)?[1].to_owned();
    let changed = version.replace(part, format!("${{1}}{semver}${{2}}")).into_owned();
    Some((format!("{}{changed}{}", &content[..start], &content[end..]), crate_name))
}

/// `Cargo.lock` with the crate's own entry at `semver`.
fn lockfile_with(content: &str, crate_name: &str, semver: &str) -> String {
    let entry = Regex::new(&format!(r#"(?m)^(name = "{}"\r?\nversion = ")[^"]*(")"#, regex::escape(crate_name)))
        .expect("a valid pattern");
    entry.replace(content, format!("${{1}}{semver}${{2}}")).into_owned()
}

/// The files `.oyo.toml` lists under `version-files`.
fn version_files(config: &str) -> Vec<String> {
    let array = Regex::new(r"(?s)version-files[ \t]*=[ \t]*\[(.*?)\]").expect("a valid pattern");
    let file = Regex::new(r#""([^"]+)""#).expect("a valid pattern");
    array.captures(config).map(|c| file.captures_iter(&c[1]).map(|f| f[1].to_owned()).collect()).unwrap_or_default()
}

/// A file's text with every Phased Versioning version in it set to `version`; an error when it holds none.
fn versions_set(path: &str, content: &str, version: &str) -> Result<String, String> {
    let pattern = Regex::new(r"\bv(0|[1-9]\d*)-[a-z]+\.(0|[1-9]\d*)").expect("a valid pattern");
    if !pattern.is_match(content) {
        return Err(format!("{path}, listed in .oyo.toml, holds no version to set."));
    }
    Ok(pattern.replace_all(content, version).into_owned())
}

/// The channel's repository, as a release sees it.
struct Repo<'a> {
    state: &'a AppState,
    path: &'a FsPath,
}

impl Repo<'_> {
    async fn git(&self, args: &[&str]) -> ApiResult<String> {
        let ran = self.state.git.run(self.path, args, None, 4 * 1024 * 1024).await?;
        if !ran.ok {
            tracing::warn!("git {} failed: {}", args.join(" "), ran.stderr);
            return Err(ApiError::Internal);
        }
        Ok(ran.text())
    }

    async fn branches(&self) -> ApiResult<Vec<String>> {
        Ok(self.git(&["for-each-ref", "--format=%(refname:short)", "refs/heads"]).await?.lines().map(str::to_owned).collect())
    }

    /// The tags, oldest first.
    async fn tags(&self) -> ApiResult<Vec<String>> {
        let listed = self.git(&["for-each-ref", "--sort=creatordate", "--format=%(refname:short)", "refs/tags"]).await?;
        Ok(listed.lines().map(str::to_owned).collect())
    }

    async fn tip(&self, branch: &str) -> ApiResult<Option<String>> {
        let ran = self.state.git.run(self.path, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}^{{commit}}")], None, 1024).await?;
        let tip = ran.text().trim().to_owned();
        Ok((ran.ok && crate::repos::is_object_id(&tip)).then_some(tip))
    }

    async fn file(&self, commit: &str, path: &str) -> ApiResult<Option<String>> {
        let ran = self.state.git.run(self.path, &["cat-file", "-p", &format!("{commit}:{path}")], None, 16 * 1024 * 1024).await?;
        Ok(ran.ok.then(|| ran.text()))
    }

    /// The metadata files' new texts for `version` (`semver` its projection) at `commit`: only those that change.
    async fn metadata(&self, commit: &str, version: &str, semver: &str, phased: bool) -> Result<Vec<(String, String)>, ApiError> {
        let mut changed = Vec::new();
        if let Some(manifest) = self.file(commit, "Cargo.toml").await?
            && let Some((updated, crate_name)) = manifest_with(&manifest, semver)
        {
            if updated != manifest {
                changed.push(("Cargo.toml".to_owned(), updated));
            }
            if let Some(lock) = self.file(commit, "Cargo.lock").await? {
                let updated = lockfile_with(&lock, &crate_name, semver);
                if updated != lock {
                    changed.push(("Cargo.lock".to_owned(), updated));
                }
            }
        }
        if phased && let Some(config) = self.file(commit, ".oyo.toml").await? {
            for path in version_files(&config) {
                let content = self.file(commit, &path).await?.ok_or_else(|| {
                    ApiError::BadRequest(format!("{path}, listed in .oyo.toml, is not in the repository.").into())
                })?;
                let updated = versions_set(&path, &content, version).map_err(|e| ApiError::BadRequest(e.into()))?;
                if updated != content {
                    changed.push((path, updated));
                }
            }
        }
        Ok(changed)
    }
}

/// Cuts a release of `channel`'s repository at `path` (`dry_run`: only says what it would be), made by `who` (an agent
/// says for whom, `for_whom`): who may change the channel is checked before.
pub async fn release(
    state: &AppState,
    channel: &Channel,
    path: &FsPath,
    step: Step,
    dry_run: bool,
    who: &User,
    for_whom: Option<&User>,
) -> ApiResult<Released> {
    if step.scheme() != channel.versioning {
        let (asked, follows) = (scheme_name(step.scheme()), scheme_name(channel.versioning));
        return Err(ApiError::BadRequest(
            format!("#{} follows {follows}, not {asked}: those who run it change that in its settings.", channel.name).into(),
        ));
    }
    let repo = Repo { state, path };
    let _lock = tokio::time::timeout(std::time::Duration::from_secs(30), state.git.push_lock(channel.id).lock_owned())
        .await
        .map_err(|_| ApiError::Conflict("Someone is changing this repository: try again in a moment.".into()))?;
    let before = state.git.refs(path).await?;
    let branches = repo.branches().await?;
    let tags = repo.tags().await?;
    let main = repo.git(&["symbolic-ref", "--short", "HEAD"]).await?.trim().to_owned();
    let refused = |e: String| ApiError::BadRequest(e.into());

    if let Step::Generation(number) = step {
        let branch = next_generation(&branches, number).map_err(refused)?;
        let start = repo.tip(&main).await?.ok_or_else(|| refused(format!("{main} has no commit yet.")))?;
        if !dry_run {
            let reference = format!("refs/heads/{branch}");
            repo.git(&["update-ref", "-m", &format!("Cut {branch}"), &reference, &start, ""]).await?;
            settle(state, channel, path, &before, who).await;
        }
        return Ok(Released { version: branch.clone(), semver: None, branch, commit: Some(start), files: Vec::new(), dry_run });
    }

    // Where the tag goes, and what it is.
    let (branch, version, semver) = match &step {
        Step::Phase { branch, .. } | Step::Revision { branch } => {
            let have = generations(&branches);
            let generation = match branch {
                Some(named) => generations(std::slice::from_ref(named))
                    .first()
                    .copied()
                    .filter(|n| have.contains(n))
                    .ok_or_else(|| refused(format!("{named} is not a version branch of #{}.", channel.name)))?,
                None => *have.last().ok_or_else(|| refused("There is no version branch yet: cut v1 first (`generation`).".into()))?,
            };
            let tagged = phases_of(&tags, generation);
            let (version, semver) = match &step {
                Step::Phase { name, .. } => next_phase(generation, &tagged, name),
                _ => next_revision(generation, &tagged),
            }
            .map_err(refused)?;
            (format!("v{generation}"), version, semver)
        }
        _ => {
            let (version, semver) = next_semantic(&tags, &step);
            (main.clone(), version, semver)
        }
    };
    if tags.contains(&version) {
        return Err(refused(format!("{version} exists already.")));
    }
    let tip = repo.tip(&branch).await?.ok_or_else(|| refused(format!("{branch} has no commit yet.")))?;
    let on_tip = repo.git(&["tag", "--points-at", &tip]).await?;
    if !on_tip.trim().is_empty() {
        return Err(refused(format!(
            "{branch}'s last commit is tagged already ({}): a version needs a commit of its own.",
            on_tip.split_whitespace().collect::<Vec<_>>().join(", ")
        )));
    }
    let changed = repo.metadata(&tip, &version, &semver, step.scheme() == Versioning::Phased).await?;
    let files: Vec<String> = changed.iter().map(|(p, _)| p.clone()).collect();
    if dry_run {
        return Ok(Released { version, semver: Some(semver), branch, commit: Some(tip), files, dry_run });
    }
    let author = for_whom.unwrap_or(who);
    let identity = Identity::of(author, &state.public_origin);
    let message = format!("chore: Bump the version to {version}.");
    let commit = if changed.is_empty() {
        tip
    } else {
        let mut added = Vec::new();
        for (file, content) in &changed {
            let blob = state.git.write_blob(path, content.clone().into_bytes()).await?;
            let mode = crate::folders::mode_of(&state.git, path, &tip, file).await?.unwrap_or_else(|| "100644".to_owned());
            added.push((mode, blob, file));
        }
        let message = match for_whom {
            Some(asker) => format!("{message}\n\nReleased by {} for {}.", who.display_name, asker.display_name),
            None => message.clone(),
        };
        crate::folders::commit_on(&state.git, path, &format!("refs/heads/{branch}"), &tip, &added, &message, &identity).await?
    };
    let tagged = state
        .git
        .run_as(path, &["tag", "-a", &version, "-m", &version, &commit], None, 1024, Some(&identity))
        .await?;
    if !tagged.ok {
        tracing::warn!("git tag failed: {}", tagged.stderr);
        return Err(ApiError::Internal);
    }
    settle(state, channel, path, &before, who).await;
    Ok(Released { version, semver: Some(semver), branch, commit: Some(commit), files, dry_run })
}

/// Says the release in the channel, as any change to its repository (and so in its log).
async fn settle(state: &AppState, channel: &Channel, path: &FsPath, before: &crate::repos::Refs, who: &User) {
    crate::announce::said_in_channel(state, who, channel.id, &channel.name, path, before).await;
}

/// The scheme in words.
pub fn scheme_name(scheme: Versioning) -> &'static str {
    match scheme {
        Versioning::Phased => "Phased Versioning",
        Versioning::Semantic => "Semantic Versioning",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::c;

    fn owned(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn generations_follow_each_other() {
        assert_eq!(next_generation(&owned(&["dev"]), None).unwrap(), "v1");
        assert_eq!(next_generation(&owned(&["dev", "v1", "v2", "design/x"]), None).unwrap(), "v3");
        assert_eq!(next_generation(&owned(&["dev", "v1"]), Some(4)).unwrap(), "v4");
        assert!(next_generation(&owned(&["dev", "v1"]), Some(1)).is_err());
        assert!(next_generation(&owned(&["dev"]), Some(0)).is_err());
    }

    #[test]
    fn phases_follow_the_alphabet_and_revisions_count() {
        let tags = owned(&["v1-alameda.0", "v1-alameda.1", "v1-bravo.0", "v2-atlas.0", "v1.2.3"]);
        let tagged = phases_of(&tags, 1);
        assert_eq!(tagged.len(), 3);
        assert_eq!(next_phase(1, &tagged, "cyrus").unwrap(), ("v1-cyrus.0".into(), "1.2.0".into()));
        assert!(next_phase(1, &tagged, "delta").is_err(), "b → d skips c");
        assert!(next_phase(1, &tagged, "Cyrus").is_err());
        assert_eq!(next_revision(1, &tagged).unwrap(), ("v1-bravo.1".into(), "1.1.1".into()));
        assert_eq!(next_phase(3, &[], "atlas").unwrap(), ("v3-atlas.0".into(), "3.0.0".into()));
        assert!(next_phase(3, &[], "bravo").is_err());
        assert!(next_revision(3, &[]).is_err());
        // After z, a again, the ordinal still counting.
        let looped = vec![("zulu".to_owned(), 4)];
        assert_eq!(next_phase(1, &looped, "atlas").unwrap().0, "v1-atlas.0");
    }

    #[test]
    fn semantic_versions_count_from_the_highest() {
        let tags = owned(&["v1.2.3", "v1.10.0", "v0.9.9", "v1-alameda.0"]);
        assert_eq!(next_semantic(&tags, &Step::Patch).0, "v1.10.1");
        assert_eq!(next_semantic(&tags, &Step::Minor).0, "v1.11.0");
        assert_eq!(next_semantic(&tags, &Step::Major), ("v2.0.0".into(), "2.0.0".into()));
        assert_eq!(next_semantic(&[], &Step::Minor).0, "v0.1.0");
    }

    #[test]
    fn the_metadata_follows_the_version() {
        let manifest = "[package]\nname = \"tool\"\nversion = \"0.1.0\"\n\n[dependencies]\nversion = \"x\"\n";
        let (updated, name) = manifest_with(manifest, "1.2.5").unwrap();
        assert_eq!(name, "tool");
        assert!(updated.contains("version = \"1.2.5\"\n\n[dependencies]\nversion = \"x\""));
        assert!(manifest_with("[workspace]\nmembers = []\n", "1.0.0").is_none());
        let lock = "[[package]]\nname = \"tool\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"other\"\nversion = \"0.1.0\"\n";
        let lock = lockfile_with(lock, "tool", "1.2.5");
        assert!(lock.contains("name = \"tool\"\nversion = \"1.2.5\"") && lock.contains("name = \"other\"\nversion = \"0.1.0\""));
        assert_eq!(version_files("version-files = [\"src/main.rs\", \"README.md\"]"), ["src/main.rs", "README.md"]);
        assert_eq!(versions_set("a", "const V: &str = \"v1-alpha.0\";", "v1-bravo.0").unwrap(), "const V: &str = \"v1-bravo.0\";");
        assert!(versions_set("a", "nothing", "v1-bravo.0").is_err());
    }

    #[tokio::test]
    async fn releases_are_cut_on_the_channels_repository() {
        let (state, _data, users) = crate::agent_tools::tests::workspace("release").await;
        let ada = &users[0];
        let general = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
        crate::repos::establish(&state, general.id).await.unwrap();
        let path = state.git.path_of(general.id);
        let git = |args: Vec<String>| {
            let (state, path) = (state.clone(), path.clone());
            async move {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                state.git.run(&path, &args, None, 1 << 20).await.unwrap().text().trim().to_owned()
            }
        };
        let main = git(vec!["symbolic-ref".into(), "--short".into(), "HEAD".into()]).await;
        let identity = Identity::of(ada, &state.public_origin);
        let commit = |branch: String, files: Vec<(&'static str, &'static str)>| {
            let (state, path, identity) = (state.clone(), path.clone(), identity.clone());
            async move {
                let tip = state.git.run(&path, &["rev-parse", &format!("refs/heads/{branch}")], None, 1024).await.unwrap().text();
                let names: Vec<String> = files.iter().map(|(p, _)| (*p).to_owned()).collect();
                let mut added = Vec::new();
                for ((_, text), name) in files.iter().zip(&names) {
                    let blob = state.git.write_blob(&path, text.as_bytes().to_vec()).await.unwrap();
                    added.push(("100644".to_owned(), blob, name));
                }
                let full = format!("refs/heads/{branch}");
                crate::folders::commit_on(&state.git, &path, &full, tip.trim(), &added, "feat: more", &identity).await.unwrap()
            }
        };
        commit(
            main.clone(),
            vec![
                ("Cargo.toml", "[package]\nname = \"tool\"\nversion = \"0.0.0\"\n"),
                ("Cargo.lock", "[[package]]\nname = \"tool\"\nversion = \"0.0.0\"\n"),
                (".oyo.toml", "version-files = [\"src/main.rs\"]\n"),
                ("src/main.rs", "const VERSION: &str = \"v1-alpha.0\";\n"),
            ],
        )
        .await;
        let cut = |step: Step, dry_run: bool| {
            let (state, path, general, ada) = (state.clone(), path.clone(), general.clone(), ada.clone());
            async move { release(&state, &general, &path, step, dry_run, &ada, None).await }
        };

        assert!(cut(Step::Revision { branch: None }, false).await.is_err(), "no version branch yet");
        let tried = cut(Step::Generation(None), true).await.unwrap();
        assert_eq!((tried.version.as_str(), tried.dry_run), ("v1", true));
        assert!(git(vec!["branch".into(), "--list".into(), "v1".into()]).await.is_empty(), "a dry run makes nothing");
        assert_eq!(cut(Step::Generation(None), false).await.unwrap().branch, "v1");
        assert!(cut(Step::Generation(Some(1)), false).await.is_err());

        assert!(cut(Step::Phase { name: "bravo".into(), branch: None }, false).await.is_err(), "the first phase starts with a");
        let phase = cut(Step::Phase { name: "alameda".into(), branch: None }, false).await.unwrap();
        assert_eq!((phase.version.as_str(), phase.semver.as_deref()), ("v1-alameda.0", Some("1.0.0")));
        assert_eq!(phase.files, ["Cargo.toml", "Cargo.lock", "src/main.rs"]);
        let shown = |what: &str| git(vec!["show".into(), what.to_owned()]);
        assert!(shown("v1-alameda.0:Cargo.toml").await.contains("version = \"1.0.0\""));
        assert!(shown("v1-alameda.0:Cargo.lock").await.contains("version = \"1.0.0\""));
        assert!(shown("v1-alameda.0:src/main.rs").await.contains("\"v1-alameda.0\""));
        assert_eq!(git(vec!["log".into(), "-1".into(), "--format=%s".into(), "v1".into()]).await, "chore: Bump the version to v1-alameda.0.");
        assert!(shown(&format!("{main}:Cargo.toml")).await.contains("0.0.0"), "the main branch is never touched");

        assert!(cut(Step::Revision { branch: None }, false).await.is_err(), "its last commit is tagged already");
        commit("v1".into(), vec![("fix.txt", "fixed")]).await;
        let revision = cut(Step::Revision { branch: Some("v1".into()) }, false).await.unwrap();
        assert_eq!((revision.version.as_str(), revision.semver.as_deref()), ("v1-alameda.1", Some("1.0.1")));
        assert!(cut(Step::Patch, false).await.is_err(), "the channel follows Phased Versioning");

        // Semantic Versioning, on the main branch.
        state.db.conn().await.execute("UPDATE channels SET versioning = 'semantic' WHERE id = ?1", [crate::ids::c(1)]).await.unwrap();
        let general = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
        let patch = release(&state, &general, &path, Step::Minor, false, ada, None).await.unwrap();
        assert_eq!((patch.version.as_str(), patch.branch.as_str()), ("v0.1.0", main.as_str()));
        assert!(shown("v0.1.0:Cargo.toml").await.contains("version = \"0.1.0\""));
        assert!(shown("v0.1.0:src/main.rs").await.contains("v1-alpha.0"), ".oyo.toml's files hold Phased versions only");
        assert!(release(&state, &general, &path, Step::Revision { branch: None }, false, ada, None).await.is_err());
    }

    #[test]
    fn steps_are_named() {
        assert_eq!(Step::parse("phase", Some("bravo"), None, Some("v1")).unwrap(), Step::Phase { name: "bravo".into(), branch: Some("v1".into()) });
        assert!(Step::parse("phase", None, None, None).is_err());
        assert_eq!(Step::parse("generation", None, Some(2), None).unwrap(), Step::Generation(Some(2)));
        assert!(Step::parse("bump", None, None, None).is_err());
    }
}
