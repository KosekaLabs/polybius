use std::path::{Path, PathBuf};

use polybius_protocol::{EditCommits, User, mirror::Replacement};

use super::*;
use crate::ids::c;
use crate::signing::tests::git;

/// A workspace (Ada a head and an admin, Bo and Cy members, Claude its agent) with a channel `site` whose repository is
/// hosted, and the server's host.
async fn workspace(name: &str) -> (AppState, PathBuf, Vec<User>, Channel, String) {
    let (state, data, users) = crate::deploy::tests::people(&format!("mirror-{name}")).await;
    state
        .db
        .conn()
        .await
        .execute(
            "INSERT INTO channels (id, kind, name, created_by, created_at) VALUES (?1, 'channel', 'site', ?2, 0)",
            [c(1), users[0].id],
        )
        .await
        .unwrap();
    crate::repos::establish(&state, c(1)).await.unwrap();
    // (Without the first commit a new repository is given, its default .gitignore: these tests make their own history.)
    let repo = state.git.path_of(c(1));
    for branch in run(&repo, &["for-each-ref", "--format=%(refname)", "refs/heads"]).lines() {
        run(&repo, &["update-ref", "-d", branch]);
    }
    let channel = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
    let host = host_of(&state.public_origin);
    (state, data, users, channel, host)
}

/// The channel `site`, as a request's path names it.
fn site() -> axum::extract::Path<polybius_protocol::Named> {
    Path(polybius_protocol::Named::Id(c(1)))
}

/// Runs git in `dir`, as a test does, and answers what it printed (it must succeed).
fn run(dir: &Path, args: &[&str]) -> String {
    let out = git(dir, args);
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A clone of the channel's repository to work in, on `dev`.
fn clone(state: &AppState, data: &Path) -> PathBuf {
    let dir = data.join("work");
    run(data, &["clone", "--quiet", &state.git.path_of(c(1)).to_string_lossy(), "work"]);
    run(&dir, &["checkout", "--quiet", "-B", "dev"]);
    dir
}

/// Writes (or, with none, deletes) files, and commits them as `who` (`Name <address>`). Answers the commit.
fn commit(dir: &Path, files: &[(&str, Option<&str>)], message: &str, who: (&str, &str), sign: Option<&Path>) -> String {
    for (path, content) in files {
        let path = dir.join(path);
        match content {
            Some(content) => {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, content).unwrap();
            }
            None => {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    run(dir, &["add", "-A"]);
    let (name, email) = (format!("user.name={}", who.0), format!("user.email={}", who.1));
    let mut args = vec!["-c", &name, "-c", &email];
    let key;
    if let Some(sign) = sign {
        key = format!("user.signingkey={}", sign.display());
        args.extend(["-c", "gpg.format=ssh", "-c", &key, "commit", "--quiet", "-S", "-m", message]);
    } else {
        args.extend(["commit", "--quiet", "-m", message]);
    }
    run(dir, &args);
    run(dir, &["rev-parse", "HEAD"])
}

/// Pushes branches of the clone into the channel's repository.
fn push_in(dir: &Path, branches: &[&str]) {
    let mut args = vec!["push", "--quiet", "--force", "origin"];
    args.extend(branches);
    run(dir, &args);
}

/// A bare repository in the test's folder, standing for GitHub.
fn remote(data: &Path) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "polybius-mirror-remote-{}-{}",
        std::process::id(),
        data.file_name().unwrap().to_string_lossy()
    ));
    let _ = std::fs::remove_dir_all(&path);
    run(&std::env::temp_dir(), &["init", "--quiet", "--bare", &path.to_string_lossy()]);
    path
}

/// The standing of `user` now.
async fn standing(state: &AppState, user: &User) -> Standing {
    crate::access::standing(&state.db, user).await.unwrap()
}

/// The project: notes, code, a board, a commit that changes only notes, a `.internal`, branches `dev`, `v1` and
/// `feature`. Answers the commits, oldest first.
fn project(dir: &Path, host: &str) -> Vec<String> {
    let ada = ("Ada", format!("ada@{host}"));
    let c1 = commit(
        dir,
        &[
            ("README.md", Some("# Site\n")),
            ("Base.md", Some("Our notes.\n")),
            ("src/main.rs", Some("fn main() {}\n")),
            ("Development/plan.md", Some("The plan.\n")),
            ("board.excalidraw", Some("{}\n")),
        ],
        &format!("feat: start\n\nCo-Authored-By: Bo <bo@{host}>\n"),
        (ada.0, &ada.1),
        None,
    );
    let c2 = commit(dir, &[("Log.md", Some("Started.\n"))], "docs: log", (ada.0, &ada.1), None);
    let c3 = commit(
        dir,
        &[(".internal", Some("private/\n")), ("private/a.txt", Some("ours\n")), ("src/lib.rs", Some("pub fn x() {}\n"))],
        "feat: a library",
        (ada.0, &ada.1),
        None,
    );
    run(dir, &["branch", "v1"]);
    let c4 = commit(dir, &[("src/main.rs", Some("fn main() { x(); }\n"))], "feat: call it", ("Bo", "bo@example.com"), None);
    run(dir, &["branch", "feature"]);
    vec![c1, c2, c3, c4]
}

/// Sets the remote, as Ada.
async fn aim(state: &AppState, ada: &User, at: &Path) {
    let form = EditMirror { remote: Some(at.to_string_lossy().into_owned()), ..EditMirror::default() };
    change(state, c(1), &standing(state, ada).await, &form).await.unwrap();
}

#[tokio::test]
async fn the_copy_leaves_the_notes_out_and_rewrites_addresses() {
    let (state, data, users, channel, host) = workspace("filter").await;
    let ada = &users[0];
    let github = "UPDATE users SET github_login = 'ada-gh', github_id = 7 WHERE id = ?1";
    state.db.conn().await.execute(github, [crate::ids::u(1)]).await.unwrap();
    let work = clone(&state, &data);
    let commits = project(&work, &host);
    push_in(&work, &["dev", "v1", "feature"]);
    let public = remote(&data);
    aim(&state, ada, &public).await;

    let plan = dry_run(&state, &channel).await.unwrap();
    assert!(plan.first);
    assert_eq!(plan.branches.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), ["dev", "v1"]);
    // The commit that changed only notes has no twin: three commits go out.
    assert_eq!(plan.commits, 3, "{plan:?}");
    assert_eq!(plan.files_of.as_deref(), Some("dev"));
    assert_eq!(plan.files, ["README.md", "src/lib.rs", "src/main.rs"]);
    assert_eq!(plan.findings_total, 0, "{:?}", plan.findings);
    let dev = &plan.branches[0];
    assert_eq!((dev.from.as_deref(), dev.total), (None, 3));
    assert_eq!(
        dev.commits.iter().map(|c| c.summary.as_str()).collect::<Vec<_>>(),
        ["feat: call it", "feat: a library", "feat: start"]
    );

    let copy = state.layout.mirror_repository(&channel).unwrap();
    // No side branch.
    assert_eq!(run(&copy, &["for-each-ref", "--format=%(refname)", "refs/heads"]), "refs/heads/dev\nrefs/heads/v1");
    // Addresses rewritten: Ada's to GitHub's for her, Bo's (no GitHub) to the fallback; others kept.
    let log = run(&copy, &["log", "--format=%ae|%ce|%B", "dev"]);
    assert!(log.contains("7+ada-gh@users.noreply.github.com|7+ada-gh@users.noreply.github.com|feat: start"), "{log}");
    assert!(log.contains("Co-Authored-By: Bo <bo@users.noreply.invalid>"), "{log}");
    assert!(log.contains("bo@example.com|bo@example.com|feat: call it"), "{log}");
    assert!(!log.contains(&format!("@{host}")), "{log}");
    // The tree is the commit's but for what is left out: the same files, the same contents.
    let twin = &dev.to;
    let internal = run(&copy, &["ls-tree", "-r", &commits[3]]);
    let kept: Vec<&str> = internal
        .lines()
        .filter(|l| {
            !["Base.md", "Log.md", "Development/", "board.excalidraw", ".internal", "private/"]
                .iter()
                .any(|n| l.contains(&format!("\t{n}")))
        })
        .collect();
    assert_eq!(run(&copy, &["ls-tree", "-r", twin]), kept.join("\n"));
    // `.internal` leaves out what it names only from its commit on: before it, nothing was there to leave out.
    assert_eq!(run(&copy, &["ls-tree", "-r", "--name-only", "v1"]), "README.md\nsrc/lib.rs\nsrc/main.rs");

    // The same again from nothing: the same commits.
    std::fs::remove_dir_all(&copy).unwrap();
    let again = dry_run(&state, &channel).await.unwrap();
    assert_eq!(again.branches[0].to, *twin);
    assert_eq!(again.branches[1].to, plan.branches[1].to);
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&public);
}

#[tokio::test]
async fn what_a_later_internal_names_is_left_out_of_the_commits_before_it_too() {
    let (state, data, users, channel, host) = workspace("internal-later").await;
    let ada = ("Ada", format!("ada@{host}"));
    let work = clone(&state, &data);
    commit(
        &work,
        &[("src/a.rs", Some("fn a() {}\n")), ("HANDOFF.md", Some("Internal: never public.\n"))],
        "feat: start",
        (ada.0, &ada.1),
        None,
    );
    commit(
        &work,
        &[(".internal", Some("HANDOFF.md\n")), ("src/a.rs", Some("fn a() { }\n"))],
        "chore: a",
        (ada.0, &ada.1),
        None,
    );
    push_in(&work, &["dev"]);
    let public = remote(&data);
    aim(&state, &users[0], &public).await;
    dry_run(&state, &channel).await.unwrap();
    let copy = state.layout.mirror_repository(&channel).unwrap();
    // Neither commit goes out with it, the one made before `.internal` named it included.
    let files = run(&copy, &["log", "--format=", "--name-only", "dev"]);
    assert!(!files.contains("HANDOFF.md"), "{files}");
    assert_eq!(run(&copy, &["rev-list", "--count", "dev"]), "2");
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&public);
}

#[tokio::test]
async fn the_first_publication_is_confirmed_by_an_admin_then_it_goes_on_by_itself() {
    let (state, data, users, channel, host) = workspace("publish").await;
    let ada = &users[0];
    state.db.conn().await.execute("UPDATE users SET role = 'head' WHERE id = ?1", [crate::ids::u(3)]).await.unwrap();
    let cy = &crate::auth::user_by_id(&state.db, users[2].id).await.unwrap().unwrap();
    let work = clone(&state, &data);
    project(&work, &host);
    push_in(&work, &["dev", "v1", "feature"]);
    let public = remote(&data);
    aim(&state, ada, &public).await;

    assert!(publish(&state, &channel, By::CommandLine, true, None).await.unwrap_err().contains("off"));
    change(&state, c(1), &standing(&state, ada).await, &EditMirror { on: Some(true), ..EditMirror::default() }).await.unwrap();
    // Asked by no one who may confirm it, the first is refused; a head or an admin confirms it with the number of
    // commits.
    assert!(publish(&state, &channel, By::CommandLine, false, None).await.unwrap_err().contains("admin"));
    assert!(publish(&state, &channel, By::CommandLine, true, None).await.unwrap_err().contains("it pushes 3 commits"));
    assert!(publish(&state, &channel, By::CommandLine, true, Some(9)).await.unwrap_err().contains("look at the dry run again"));
    assert_eq!(run(&public, &["for-each-ref"]), "", "nothing went out yet");
    let said = publish(&state, &channel, By::CommandLine, true, Some(3)).await.unwrap();
    assert_eq!(said, format!("Published 3 commits to {} (dev, v1).", public.display()));
    let plan_tip = run(&state.layout.mirror_repository(&channel).unwrap(), &["rev-parse", "dev"]);
    assert_eq!(run(&public, &["for-each-ref", "--format=%(refname)"]), "refs/heads/dev\nrefs/heads/v1");
    assert_eq!(run(&public, &["rev-parse", "dev"]), plan_tip);
    let everything = run(&public, &["log", "--all", "--name-only", "--format=%ae %ce"]);
    for never in ["Base.md", "Log.md", "Development", "excalidraw", ".internal", "private/", &format!("@{host}")] {
        assert!(!everything.contains(never), "{never} went out: {everything}");
    }
    let published = published_of(&state, c(1)).await.unwrap();
    assert_eq!(published.branches.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), ["dev", "v1"]);

    // A change: published by itself (as it is once changes settle), only what is new, never forced.
    commit(
        &work,
        &[("README.md", Some("# Site\n\nMore.\n")), ("Log.md", Some("More.\n"))],
        "docs: more",
        ("Cy", &format!("cy@{host}")),
        None,
    );
    push_in(&work, &["dev"]);
    let twins_before = export::remembered(&state.layout.mirror_repository(&channel).unwrap()).len();
    by_itself(&state, c(1)).await;
    let tip = run(&public, &["rev-parse", "dev"]);
    assert_ne!(tip, plan_tip);
    assert_eq!(run(&public, &["rev-parse", "dev~1"]), plan_tip);
    assert_eq!(run(&public, &["log", "-1", "--format=%ae", "dev"]), "cy@users.noreply.invalid");
    assert_eq!(export::remembered(&state.layout.mirror_repository(&channel).unwrap()).len(), twins_before + 1);
    // Notes alone: nothing new goes out.
    commit(&work, &[("Log.md", Some("Even more.\n"))], "docs: log", ("Cy", &format!("cy@{host}")), None);
    push_in(&work, &["dev"]);
    assert!(publish(&state, &channel, By::CommandLine, false, None).await.unwrap().starts_with("Nothing new to publish"));
    assert_eq!(run(&public, &["rev-parse", "dev"]), tip);
    // Once published there, a head may publish again.
    assert!(publish(&state, &channel, By::CommandLine, false, None).await.is_ok());

    // Another repository, set by a head: off again, and its first publication is an admin's again.
    let elsewhere = remote(&data.join("elsewhere"));
    let form = EditMirror { remote: Some(elsewhere.to_string_lossy().into_owned()), ..EditMirror::default() };
    change(&state, c(1), &standing(&state, cy).await, &form).await.unwrap();
    assert!(!settings_of(&state, c(1)).await.on);
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&public);
    let _ = std::fs::remove_dir_all(&elsewhere);
}

#[tokio::test]
async fn a_branch_held_back_while_others_go_out_is_told_once() {
    let (state, data, users, channel, host) = workspace("partly").await;
    let ada = &users[0];
    let work = clone(&state, &data);
    project(&work, &host);
    push_in(&work, &["dev", "v1"]);
    let public = remote(&data);
    aim(&state, ada, &public).await;
    change(&state, c(1), &standing(&state, ada).await, &EditMirror { on: Some(true), ..EditMirror::default() })
        .await
        .unwrap();
    publish(&state, &channel, By::CommandLine, true, Some(3)).await.unwrap();
    // A leak on `v1` holds it back; `dev` goes on going out, a different number of commits each time.
    let who = ("Bo", "bo@example.com");
    run(&work, &["checkout", "--quiet", "v1"]);
    let token = format!("GITHUB_TOKEN=ghp_{}0123456789", "abcdefghij".repeat(2));
    commit(&work, &[("config.txt", Some(&format!("{token}\n")))], "chore: settings", who, None);
    push_in(&work, &["v1"]);
    run(&work, &["checkout", "--quiet", "dev"]);
    commit(&work, &[("README.md", Some("# Site\n\nOne.\n"))], "docs: one", who, None);
    push_in(&work, &["dev"]);
    by_itself(&state, c(1)).await;
    commit(&work, &[("README.md", Some("# Site\n\nTwo.\n"))], "docs: two", who, None);
    commit(&work, &[("README.md", Some("# Site\n\nThree.\n"))], "docs: three", who, None);
    push_in(&work, &["dev"]);
    by_itself(&state, c(1)).await;
    assert_eq!(run(&public, &["log", "-1", "--format=%s", "dev"]), "docs: three");
    let said = read::<MirrorRun>(&state, &last_key(c(1))).await.unwrap().said;
    assert!(said.starts_with("Published 2 commits") && said.contains("Held back: the scan found"), "{said}");
    let told = {
        let conn = state.db.conn().await;
        let mut rows = conn
            .query("SELECT COUNT(*) FROM messages WHERE body LIKE 'Polybius published only part of site''s code:%'", ())
            .await
            .unwrap();
        rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap()
    };
    assert_eq!(told, 1);
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&public);
}

#[tokio::test]
async fn the_scan_refuses_a_leak_and_the_heads_are_told() {
    let (state, data, users, channel, host) = workspace("scan").await;
    let ada = &users[0];
    let work = clone(&state, &data);
    project(&work, &host);
    push_in(&work, &["dev"]);
    let public = remote(&data);
    aim(&state, ada, &public).await;
    let admin = standing(&state, ada).await;
    change(&state, c(1), &admin, &EditMirror { on: Some(true), words: Some(vec!["Garden".into()]), ..EditMirror::default() })
        .await
        .unwrap();
    publish(&state, &channel, By::CommandLine, true, Some(3)).await.unwrap();
    let tip = run(&public, &["rev-parse", "dev"]);

    let token = format!("GITHUB_TOKEN=ghp_{}0123456789", "abcdefghij".repeat(2));
    commit(
        &work,
        &[("config.txt", Some(&format!("{token}\nask ada@{host}\n"))), ("garden/plan.md", Some("The garden plan.\n"))],
        "chore: settings",
        ("Bo", "bo@example.com"),
        None,
    );
    push_in(&work, &["dev"]);
    let plan = dry_run(&state, &channel).await.unwrap();
    let kinds: Vec<(FindingKind, Option<&str>)> = plan.findings.iter().map(|f| (f.kind, f.path.as_deref())).collect();
    assert!(kinds.contains(&(FindingKind::Secret, Some("config.txt"))), "{kinds:?}");
    assert!(kinds.contains(&(FindingKind::Address, Some("config.txt"))), "{kinds:?}");
    assert!(kinds.contains(&(FindingKind::Word, Some("garden"))), "{kinds:?}");
    assert!(kinds.contains(&(FindingKind::Word, Some("garden/plan.md"))), "{kinds:?}");
    assert!(plan.findings.iter().all(|f| !f.what.contains("ghp_")), "never the secret itself");
    // By itself, refused: nothing goes out, and the heads are told (once).
    by_itself(&state, c(1)).await;
    by_itself(&state, c(1)).await;
    assert_eq!(run(&public, &["rev-parse", "dev"]), tip);
    let told = {
        let conn = state.db.conn().await;
        let mut rows =
            conn.query("SELECT COUNT(*) FROM messages WHERE body LIKE 'Polybius did not publish site''s code: Nothing was published: the scan found%'", ()).await.unwrap();
        rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap()
    };
    assert_eq!(told, 1);
    // Let through by an admin, the file is not searched for secrets; the address still stops it.
    change(
        &state,
        c(1),
        &admin,
        &EditMirror { allow: Some(vec!["config.txt".into()]), words: Some(Vec::new()), ..EditMirror::default() },
    )
    .await
    .unwrap();
    let plan = dry_run(&state, &channel).await.unwrap();
    assert_eq!(plan.findings.iter().map(|f| f.kind).collect::<Vec<_>>(), [FindingKind::Address], "{:?}", plan.findings);
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&public);
}

#[tokio::test]
async fn twins_of_signed_commits_are_signed_again_and_verify() {
    let (state, data, users, channel, host) = workspace("signed").await;
    let ada = &users[0];
    let github = "UPDATE users SET github_login = 'ada-gh', github_id = 7 WHERE id = ?1";
    state.db.conn().await.execute(github, [crate::ids::u(1)]).await.unwrap();
    let ada = crate::auth::user_by_id(&state.db, ada.id).await.unwrap().unwrap();
    let key = crate::signing::ensure_key(&state, &ada).await.unwrap();
    let address = crate::signing::choices(&state, &ada).await.identity.address;
    assert_eq!(address, "7+ada-gh@users.noreply.github.com");
    let work = clone(&state, &data);
    commit(
        &work,
        &[("README.md", Some("# Site\n")), ("Base.md", Some("Notes.\n"))],
        "feat: start",
        ("Ada", &address),
        Some(&key),
    );
    commit(&work, &[("a.txt", Some("a\n"))], "feat: a", ("Bo", &format!("bo@{host}")), None);
    push_in(&work, &["dev"]);
    let public = remote(&data);
    aim(&state, &ada, &public).await;
    let plan = dry_run(&state, &channel).await.unwrap();
    let commits = &plan.branches[0].commits;
    assert_eq!(
        commits.iter().map(|c| (c.summary.as_str(), c.signed)).collect::<Vec<_>>(),
        [("feat: a", false), ("feat: start", true)]
    );
    let copy = state.layout.mirror_repository(&channel).unwrap();
    let signers = format!("gpg.ssh.allowedSignersFile={}", crate::signing::allowed_signers_file(&state.layout).display());
    let verified = git(&copy, &["-c", &signers, "verify-commit", &commits[1].id]);
    assert!(verified.status.success(), "{}", String::from_utf8_lossy(&verified.stderr));
    // The signature is over the twin, not the commit it copies (whose tree held the notes).
    assert!(!run(&copy, &["ls-tree", "--name-only", &commits[1].id]).contains("Base.md"));
    // Made again from nothing, signed again, the same.
    std::fs::remove_dir_all(&copy).unwrap();
    assert_eq!(dry_run(&state, &channel).await.unwrap().branches[0].to, plan.branches[0].to);
    // Someone who stopped signing: their commits' twins are not signed.
    crate::signing::tests::keep_for_tests(&state, &ada, &EditCommits { sign: Some(false), ..EditCommits::default() }).await;
    std::fs::remove_dir_all(&copy).unwrap();
    let unsigned = dry_run(&state, &channel).await.unwrap();
    assert!(unsigned.branches[0].commits.iter().all(|c| !c.signed));
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&public);
}

#[tokio::test]
async fn what_a_party_made_under_the_handle_their_account_was_made_with_stays_theirs_once_brought_in() {
    let (state, data, users, channel, host) = workspace("brought-in").await;
    let (ada, bo, claude) = (&users[0], &users[1], &users[3]);
    let mut keys = Vec::new();
    for user in [ada, bo, claude] {
        let user = crate::auth::user_by_id(&state.db, user.id).await.unwrap().unwrap();
        keys.push(crate::signing::ensure_key(&state, &user).await.unwrap());
    }
    // As a version before this table left them: Ada, Bo and Claude made two hours ago, with no row of which handle
    // each held; Bo renamed @bob an hour ago, which only that version's record of renames tells (kept 30 days).
    let now = crate::db::now();
    let (made, renamed, month) = (now - 2 * 3_600_000, now - 3_600_000, 30 * 24 * 3_600_000_i64);
    state
        .accounts
        .conn()
        .await
        .execute_batch(&format!(
            "DELETE FROM handle_history;
             UPDATE users SET created_at = {made} WHERE id IN ('{}', '{}', '{}');
             UPDATE users SET username = 'bob' WHERE id = '{}';
             INSERT INTO retired_handles (handle, user_id, workspace_id, until) VALUES ('bo', '{}', NULL, {});",
            ada.id,
            bo.id,
            claude.id,
            bo.id,
            bo.id,
            renamed + month
        ))
        .await
        .unwrap();
    crate::accounts::mirror_parties(&state.accounts, &state.db, state.workspace.id, Some(bo.id)).await.unwrap();
    // (Each person's GitHub account, which the published copy names them by.)
    for (user, login, id) in [(ada, "ada-gh", 7), (bo, "bo-gh", 8)] {
        let set = "UPDATE users SET github_login = ?2, github_id = ?3 WHERE id = ?1";
        state.db.conn().await.execute(set, (user.id, login, id)).await.unwrap();
    }
    // Each one's key made as they signed up (as a sign-up that signs makes it), under the handle their account was
    // made with: what tells it, where nothing was written.
    let folder = state.layout.signing_keys();
    for user in [ada, bo, claude] {
        let key = std::fs::File::options().write(true).open(folder.join(format!("{}.pub", user.id))).unwrap();
        key.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_millis((made + 5_000) as u64)).unwrap();
    }
    let signs = crate::handle_history::signs_in(&folder);
    assert_eq!(signs.len(), 3);
    let none = HashMap::new();
    // Without them, nothing tells which handle each account was made with: what was made before it was is no one's.
    assert!(crate::handle_history::reconcile(&state.accounts, &none, &HashMap::new(), &[], now).await.unwrap() > 0);
    let (owners, _) = people(&state).await;
    assert_eq!(owners.party(&format!("ada@{host}"), (now / 1000 - 86_400) * 1000), None);
    state.accounts.conn().await.execute("DELETE FROM handle_history", ()).await.unwrap();
    assert!(crate::handle_history::reconcile(&state.accounts, &none, &HashMap::new(), &signs, now).await.unwrap() > 0);
    crate::signing::write_allowed_signers(&state).await;
    // Each made a signed commit a day before, as `<handle>@host`, the handle their account was made with.
    let work = clone(&state, &data);
    let day_before = format!("@{} +0000", now / 1000 - 86_400);
    let mut made_then = Vec::new();
    for ((user, handle), key) in [(ada, "ada"), (bo, "bo"), (claude, "claude")].into_iter().zip(&keys) {
        std::fs::write(work.join(format!("{handle}.txt")), "theirs\n").unwrap();
        run(&work, &["add", "-A"]);
        let out = std::process::Command::new("git")
            .current_dir(&work)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_DATE", &day_before)
            .env("GIT_COMMITTER_DATE", &day_before)
            .args(["-c", &format!("user.name={}", user.display_name), "-c", &format!("user.email={handle}@{host}")])
            .args(["-c", "gpg.format=ssh", "-c", &format!("user.signingkey={}", key.display())])
            .args(["commit", "--quiet", "-S", "-m", &format!("feat: {handle}'s")])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        made_then.push((user.id, handle, run(&work, &["rev-parse", "HEAD"])));
    }
    // Credited to them (as the contributions and the mirror tell whose an address was), and signed by them.
    let (owners, _) = people(&state).await;
    let signers = format!("gpg.ssh.allowedSignersFile={}", crate::signing::allowed_signers_file(&state.layout).display());
    let then = (now / 1000 - 86_400) * 1000;
    for (id, handle, commit) in &made_then {
        assert_eq!(owners.party(&format!("{handle}@{host}"), then), Some(*id), "{handle}");
        assert_eq!(run(&work, &["-c", &signers, "log", "-1", "--format=%G? %GS", commit]), format!("G {handle}@{host}"));
    }
    // And the published copy rewrites each person's address to theirs.
    push_in(&work, &["dev"]);
    let public = remote(&data);
    let ada = crate::auth::user_by_id(&state.db, ada.id).await.unwrap().unwrap();
    aim(&state, &ada, &public).await;
    dry_run(&state, &channel).await.unwrap();
    let copy = state.layout.mirror_repository(&channel).unwrap();
    let log = run(&copy, &["log", "--format=%ae|%s", "dev"]);
    assert!(log.contains("7+ada-gh@users.noreply.github.com|feat: ada's"), "{log}");
    assert!(log.contains("8+bo-gh@users.noreply.github.com|feat: bo's"), "{log}");
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&public);
}

#[tokio::test]
async fn a_rule_kept_before_rules_named_their_party_names_whoever_has_the_username_at_the_next_start() {
    let (state, data, users, _, _) = workspace("parties").await;
    let ada = &users[0];
    let rule = |from: &str, to: &str| AddressRewrite { from: from.into(), to: to.into(), party: None };
    let kept = MirrorSettings {
        rewrites: vec![
            rule("ada@old.example", &format!("{GITHUB_OF}{}", ada.username)),
            rule("x@old.example", "github:nobody"),
            rule("y@old.example", GITHUB),
        ],
        ..defaults(&state)
    };
    write(&state, &settings_key(c(1)), &kept).await.unwrap();
    assert_eq!(name_parties(&state).await.unwrap(), 1);
    let named: Vec<Option<Id>> = settings_of(&state, c(1)).await.rewrites.iter().map(|r| r.party).collect();
    assert_eq!(named, [Some(ada.id), None, None]);
    // Named once: the next start has nothing more to do.
    assert_eq!(name_parties(&state).await.unwrap(), 0);
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
}

#[tokio::test]
async fn only_heads_set_it_and_a_head_or_an_admin_turns_it_on() {
    let (state, data, users, _, _) = workspace("rights").await;
    let (ada, bo, cy, claude) = (&users[0], &users[1], &users[2], &users[3]);
    state.db.conn().await.execute("UPDATE users SET role = 'head' WHERE id = ?1", [crate::ids::u(3)]).await.unwrap();
    let cy = &crate::auth::user_by_id(&state.db, cy.id).await.unwrap().unwrap();
    let github = EditMirror { remote: Some("git@github.com:Org/site.git".into()), ..EditMirror::default() };
    let on = EditMirror { on: Some(true), ..EditMirror::default() };
    // A member, or the agent, neither sees nor sets it, nor turns it on, nor makes its key.
    for who in [bo, claude] {
        let as_them = || async { Access { me: who.clone(), standing: standing(&state, who).await } };
        assert!(matches!(view(State(state.clone()), as_them().await, site()).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(new_key(State(state.clone()), as_them().await, site()).await, Err(ApiError::Forbidden(_))));
        for form in [&github, &on] {
            assert!(matches!(change(&state, c(1), &standing(&state, who).await, form).await, Err(ApiError::Forbidden(_))));
        }
    }
    // A head who is no admin sets where it goes and what is left out, and what was an admin's alone: lets something
    // through the scan, gives a host key, makes the deploy key and turns it on.
    let head = standing(&state, cy).await;
    assert!(!head.powers.admin);
    change(&state, c(1), &head, &github).await.unwrap();
    let as_cy = || Access { me: cy.clone(), standing: head };
    let Json(seen) = view(State(state.clone()), as_cy(), site()).await.unwrap();
    assert!(seen.may_set && seen.may_allow && seen.public_key.is_none() && !seen.settings.on);
    for form in [
        EditMirror { allow: Some(vec!["x".into()]), ..EditMirror::default() },
        EditMirror { host_key: Some(String::new()), ..EditMirror::default() },
    ] {
        change(&state, c(1), &head, &form).await.unwrap();
    }
    // It is turned on once the deploy key is made.
    assert!(matches!(change(&state, c(1), &head, &on).await, Err(ApiError::BadRequest(p)) if p.english().contains("deploy key")));
    let Json(seen) = new_key(State(state.clone()), as_cy(), site()).await.unwrap();
    let key = seen.public_key.unwrap();
    assert!(key.starts_with("ssh-ed25519 ") && key.ends_with(" polybius publishes site"), "{key}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(deploy_key(&state.layout, c(1))).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    change(&state, c(1), &head, &on).await.unwrap();
    assert!(settings_of(&state, c(1)).await.on);
    // An admin who is no head still turns it on or off and sees its key, and still sets nothing a head sets.
    let grant = "INSERT INTO grants (user_id, power, granted_at) VALUES (?1, 'admin', 0)";
    state.db.conn().await.execute(grant, [bo.id]).await.unwrap();
    let admin = standing(&state, bo).await;
    assert!(admin.powers.admin && !admin.head());
    let Json(seen) = view(State(state.clone()), Access { me: bo.clone(), standing: admin }, site()).await.unwrap();
    assert!(seen.settings.on && seen.may_allow && !seen.may_set && seen.public_key.as_deref() == Some(key.as_str()));
    change(&state, c(1), &admin, &EditMirror { on: Some(false), ..EditMirror::default() }).await.unwrap();
    change(&state, c(1), &admin, &on).await.unwrap();
    assert!(matches!(change(&state, c(1), &admin, &github).await, Err(ApiError::Forbidden(_))));
    // Someone both, as before.
    let both = standing(&state, ada).await;
    let Json(seen) = view(State(state.clone()), Access { me: ada.clone(), standing: both }, site()).await.unwrap();
    assert!(seen.settings.on && seen.may_allow && seen.may_set);
    // What is refused as set.
    for form in [
        EditMirror { remote: Some("https://github.com/Org/site".into()), ..EditMirror::default() },
        EditMirror { remote: Some(data.join("x.git").to_string_lossy().into_owned()), ..EditMirror::default() },
        EditMirror { branches: Some(Vec::new()), ..EditMirror::default() },
        EditMirror { exclude: Some(vec!["!keep".into()]), ..EditMirror::default() },
        EditMirror { fallback: Some("nobody".into()), ..EditMirror::default() },
        EditMirror { host_key: Some("just words".into()), ..EditMirror::default() },
    ] {
        assert!(matches!(change(&state, c(1), &both, &form).await, Err(ApiError::BadRequest(_))), "{form:?}");
    }
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
}

#[tokio::test]
async fn pushes_trust_only_the_known_host_key() {
    let (state, data, _, channel, _) = workspace("hosts").await;
    assert_eq!(remote_of(&state.layout, "git@github.com:Org/site.git"), Ok(Remote::Ssh("github.com".into())));
    assert_eq!(remote_of(&state.layout, "ssh://git@Host.example:2222/site.git"), Ok(Remote::Ssh("host.example".into())));
    assert!(remote_of(&state.layout, "https://github.com/Org/site").is_err());
    let mut settings = settings_of(&state, c(1)).await;
    assert!(ssh_command(&state.layout, c(1), "github.com", &settings).unwrap_err().contains("deploy key"));
    make_key(&state, &channel, "Ada").await.unwrap();
    let command = ssh_command(&state.layout, c(1), "github.com", &settings).unwrap();
    for part in ["-o IdentitiesOnly=yes", "-o StrictHostKeyChecking=yes", "-o BatchMode=yes", "-F /dev/null"] {
        assert!(command.contains(part), "{command}");
    }
    let hosts = state.layout.mirror_keys().join(format!("{}.known_hosts", c(1)));
    assert_eq!(std::fs::read_to_string(&hosts).unwrap(), format!("{GITHUB_HOST_KEY}\n"));
    // Elsewhere, only the key an admin gave.
    assert!(ssh_command(&state.layout, c(1), "host.example", &settings).unwrap_err().contains("no host key"));
    settings.host_key = "host.example ssh-ed25519 AAAAexample".into();
    ssh_command(&state.layout, c(1), "host.example", &settings).unwrap();
    assert_eq!(std::fs::read_to_string(&hosts).unwrap(), "host.example ssh-ed25519 AAAAexample\n");
    // The key pinned is GitHub's, as GitHub publishes its fingerprint.
    let pinned = data.join("github.pub");
    std::fs::write(&pinned, format!("{GITHUB_HOST_KEY}\n")).unwrap();
    let print = std::process::Command::new("ssh-keygen").arg("-lf").arg(&pinned).output().unwrap();
    assert!(String::from_utf8_lossy(&print.stdout).contains("SHA256:+DiY3wvvV6TuJJhbpZisF/zLDA0zPMSvHdkr4UvCOqU"));
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
}

#[tokio::test]
async fn texts_are_replaced_in_files_and_messages_and_the_unpublished_twins_follow() {
    let (state, data, users, channel, host) = workspace("replace").await;
    let ada = &users[0];
    let work = clone(&state, &data);
    let who = ("Ada", format!("ada@{host}"));
    commit(
        &work,
        &[
            ("README.md", Some("# Garden\n\nThe garden's code.\n")),
            ("logo.bin", Some("Garden\0binary")),
            ("src/main.rs", Some("fn main() {}\n")),
        ],
        "feat: the Garden starts",
        (who.0, &who.1),
        None,
    );
    commit(&work, &[("src/main.rs", Some("fn main() { garden(); }\n"))], "feat: call the garden", (who.0, &who.1), None);
    push_in(&work, &["dev"]);
    let public = remote(&data);
    aim(&state, ada, &public).await;
    let as_ada = standing(&state, ada).await;
    let before = dry_run(&state, &channel).await.unwrap().branches[0].to.clone();
    let replacements = vec![
        Replacement { from: "Garden".into(), to: "Orchard".into(), regex: false },
        Replacement { from: r"(?i)\bgarden\b".into(), to: "orchard".into(), regex: true },
    ];
    let form = EditMirror { replacements: Some(replacements), words: Some(vec!["garden".into()]), ..EditMirror::default() };
    change(&state, c(1), &as_ada, &form).await.unwrap();

    let plan = dry_run(&state, &channel).await.unwrap();
    assert_eq!(plan.findings_total, 0, "{:?}", plan.findings);
    let copy = state.layout.mirror_repository(&channel).unwrap();
    let tip = &plan.branches[0].to;
    assert_ne!(tip, &before, "nothing was published: the twins are made again with the replacements");
    assert_eq!(run(&copy, &["show", &format!("{tip}:README.md")]), "# Orchard\n\nThe orchard's code.");
    assert_eq!(run(&copy, &["show", &format!("{tip}:src/main.rs")]), "fn main() { orchard(); }");
    // A binary file is left as it is (and the scan does not read it either).
    assert_eq!(run(&copy, &["show", &format!("{tip}:logo.bin")]), "Garden\0binary");
    assert_eq!(run(&copy, &["log", "--format=%s", "dev"]), "feat: call the orchard\nfeat: the Orchard starts");
    // The same again from nothing: the same commits.
    std::fs::remove_dir_all(&copy).unwrap();
    assert_eq!(&dry_run(&state, &channel).await.unwrap().branches[0].to, tip);
    // What cannot be read is refused as it is set.
    let bad = EditMirror {
        replacements: Some(vec![Replacement { from: "(".into(), to: String::new(), regex: true }]),
        ..EditMirror::default()
    };
    assert!(matches!(change(&state, c(1), &as_ada, &bad).await, Err(ApiError::BadRequest(_))));
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&public);
}

#[tokio::test]
async fn what_a_branch_lets_through_the_scan_waits_for_an_admin_when_it_changes() {
    let (state, data, users, channel, host) = workspace("exempt").await;
    let ada = &users[0];
    state.db.conn().await.execute("UPDATE users SET role = 'head' WHERE id = ?1", [crate::ids::u(3)]).await.unwrap();
    let work = clone(&state, &data);
    let who = ("Bo", "bo@example.com");
    let token = format!("GITHUB_TOKEN=ghp_{}0123456789", "abcdefghij".repeat(2));
    commit(
        &work,
        &[
            ("NOTICE", Some("Copyright Garden Labs.\nWrite to ada@corp.example.\n")),
            ("src/secrets_test.rs", Some(&format!("// {token}\n"))),
            ("src/main.rs", Some("fn main() {}\n")),
            (".mirror-exempt", Some("# Ours.\nsrc/secrets_test.rs\ngarden: NOTICE\nada@*: NOTICE\n")),
        ],
        "feat: start",
        who,
        None,
    );
    push_in(&work, &["dev"]);
    let public = remote(&data);
    aim(&state, ada, &public).await;
    let admin = standing(&state, ada).await;
    let rewrite = vec![
        AddressRewrite { from: format!("*@{host}"), to: GITHUB.into(), party: None },
        AddressRewrite { from: "ada@*".into(), to: "github:ada".into(), party: None },
    ];
    let form =
        EditMirror { on: Some(true), words: Some(vec!["garden".into()]), rewrites: Some(rewrite), ..EditMirror::default() };
    change(&state, c(1), &admin, &form).await.unwrap();

    let plan = dry_run(&state, &channel).await.unwrap();
    assert_eq!(plan.findings_total, 0, "{:?}", plan.findings);
    assert_eq!(plan.exempt, ["src/secrets_test.rs", "garden: NOTICE", "ada@*: NOTICE"]);
    assert!(plan.exempt_new);
    assert_eq!(plan.files, ["NOTICE", "src/main.rs", "src/secrets_test.rs"], "the file itself never goes out");
    publish(&state, &channel, By::CommandLine, true, Some(1)).await.unwrap();
    assert!(!dry_run(&state, &channel).await.unwrap().exempt_new, "an admin published with it");

    // Elsewhere, the word and the address are still refused; and so is the token outside the files let through.
    commit(
        &work,
        &[
            ("README.md", Some(&format!("The garden. Ask ada@corp.example.\n{token}\n"))),
            ("src/main.rs", Some("fn main() { }\n")),
        ],
        "docs: a readme",
        who,
        None,
    );
    push_in(&work, &["dev"]);
    let kinds: Vec<FindingKind> = dry_run(&state, &channel).await.unwrap().findings.iter().map(|f| f.kind).collect();
    assert_eq!(kinds, [FindingKind::Address, FindingKind::Word, FindingKind::Secret], "{kinds:?}");
    run(&work, &["reset", "--quiet", "--hard", "HEAD~1"]);
    commit(&work, &[("README.md", Some("Read me.\n"))], "docs: a plainer readme", who, None);
    push_in(&work, &["dev"]);
    by_itself(&state, c(1)).await;
    let published = run(&public, &["rev-parse", "dev"]);
    assert_eq!(run(&public, &["log", "-1", "--format=%s", "dev"]), "docs: a plainer readme");

    // A branch lets more through: nothing goes out by itself, the heads are told, until an admin publishes by hand.
    commit(
        &work,
        &[(".mirror-exempt", Some("src/\n")), ("src/main.rs", Some("fn main() { more(); }\n"))],
        "chore: more",
        who,
        None,
    );
    push_in(&work, &["dev"]);
    by_itself(&state, c(1)).await;
    assert_eq!(run(&public, &["rev-parse", "dev"]), published);
    let said = read::<MirrorRun>(&state, &last_key(c(1))).await.unwrap().said;
    assert!(said.contains(".mirror-exempt") && said.contains("an admin"), "{said}");
    let plan = dry_run(&state, &channel).await.unwrap();
    assert_eq!((plan.exempt.as_slice(), plan.exempt_new), (&["src/".to_owned()][..], true));
    // (A member may not; a head who is no admin does, as an admin does.)
    let member = access::may(&standing(&state, &users[1]).await, Act::AllowMirror, None);
    assert!(!member && publish(&state, &channel, By::CommandLine, member, None).await.is_err());
    let cy = crate::auth::user_by_id(&state.db, users[2].id).await.unwrap().unwrap();
    assert!(!standing(&state, &cy).await.powers.admin);
    publish(&state, &channel, By::CommandLine, access::may(&standing(&state, &cy).await, Act::AllowMirror, None), None).await.unwrap();
    assert_ne!(run(&public, &["rev-parse", "dev"]), published);
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&public);
}

/// A folder standing for an organisation's place on a git host, with an empty repository there for each of `names`:
/// the folder, and its address as a base.
fn place(data: &Path, tag: &str, names: &[&str]) -> (PathBuf, String) {
    let path = std::env::temp_dir().join(format!(
        "polybius-mirror-base-{}-{}-{tag}",
        std::process::id(),
        data.file_name().unwrap().to_string_lossy()
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    for name in names {
        run(&path, &["init", "--quiet", "--bare", &format!("{name}.git")]);
    }
    let address = format!("{}/", path.display());
    (path, address)
}

/// What Ada, a head and an admin, sees of the channel's publication.
async fn seen_by(state: &AppState, ada: &User) -> Mirror {
    let access = Access { me: ada.clone(), standing: standing(state, ada).await };
    view(State(state.clone()), access, site()).await.unwrap().0
}

#[tokio::test]
async fn a_base_is_checked_as_a_repository_s_address_is() {
    let (state, data, _, _, _) = workspace("base-checked").await;
    let layout = &state.layout;
    // Up to where a repository's name starts: kept as given, a `/` added to one that ends in neither `/` nor `:`.
    for (given, kept) in [
        ("git@example.com:acme/", "git@example.com:acme/"),
        ("  git@example.com:acme ", "git@example.com:acme/"),
        ("ssh://git@example.com/acme/", "ssh://git@example.com/acme/"),
        ("ssh://git@example.com:2222/acme", "ssh://git@example.com:2222/acme/"),
        ("git@example.com:", "git@example.com:"),
        ("/srv/git", "/srv/git/"),
        ("", ""),
    ] {
        assert_eq!(clean_base(layout, given).unwrap(), kept, "{given}");
        // What is kept reads the same again, and a channel under it has an address a repository may have.
        assert_eq!(clean_base(layout, kept).unwrap(), kept);
        if !kept.is_empty() {
            assert_eq!(clean_remote(layout, &derived_remote(kept, "site")).unwrap(), format!("{kept}site.git"));
        }
    }
    // Refused, as a repository's address would be: not over SSH, no host, a blank or a control character inside, one of
    // Polybius's own folders; and one repository's address.
    let own = data.join("published").to_string_lossy().into_owned();
    for given in [
        "https://example.com/acme/",
        "example.com/acme",
        "git@example.com",
        "ssh:///acme/",
        "git@example.com:acme team/",
        "-oProxyCommand=x:acme/",
        "ext::sh -c x/",
        own.as_str(),
        "git@example.com:acme/site.git",
        "ssh://git@example.com/acme/site.git/",
    ] {
        assert!(clean_base(layout, given).is_err(), "{given}");
    }
    assert!(clean_base(layout, "git@example.com:acme/site.git").unwrap_err().english().contains("one repository's address"));
    // Kept only when it is good.
    assert!(matches!(set_base(&state, "https://example.com/acme/", COMMAND_LINE).await, Err(ApiError::BadRequest(_))));
    assert_eq!(base_of(&state).await, "");
    assert_eq!(set_base(&state, "git@example.com:acme", COMMAND_LINE).await.unwrap(), ("git@example.com:acme/".to_owned(), Vec::new()));
    assert_eq!(base_of(&state).await, "git@example.com:acme/");
    assert_eq!(crate::db::setting(&state.db, "mirror_base").await.unwrap().as_deref(), Some("git@example.com:acme/"));
    // From the command line, the same: said, set, and none.
    assert!(base_words(&state, None).await.unwrap().contains("git@example.com:acme/<its repository's name>.git"));
    assert!(base_words(&state, Some("https://example.com/acme/")).await.is_err());
    assert_eq!(
        base_words(&state, Some("ssh://git@example.com/acme/")).await.unwrap(),
        "The workspace's base is ssh://git@example.com/acme/ now."
    );
    assert_eq!(base_words(&state, Some("none")).await.unwrap(), "The workspace has no base any more.");
    assert_eq!(crate::db::setting(&state.db, "mirror_base").await.unwrap(), None);
    assert!(base_words(&state, None).await.unwrap().starts_with("The workspace has no base"));
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
}

#[tokio::test]
async fn with_a_base_every_channel_goes_under_it_by_its_repository_s_name() {
    let (state, data, users, channel, host) = workspace("base").await;
    let ada = &users[0];
    let head = standing(&state, ada).await;
    let work = clone(&state, &data);
    project(&work, &host);
    push_in(&work, &["dev", "v1", "feature"]);
    let on = EditMirror { on: Some(true), ..EditMirror::default() };
    // Without a base or an address, it goes nowhere, and cannot be turned on; nor is a repository's name taken.
    assert!(dry_run(&state, &channel).await.unwrap_err().contains("address first"));
    assert!(matches!(change(&state, c(1), &head, &on).await, Err(ApiError::BadRequest(_))));
    let name_only = EditMirror { repository: Some("site".into()), ..EditMirror::default() };
    assert!(
        matches!(change(&state, c(1), &head, &name_only).await, Err(ApiError::BadRequest(p)) if p.english().contains("whole address"))
    );
    let seen = seen_by(&state, ada).await;
    assert_eq!((seen.base.as_deref(), seen.destination().as_str()), (None, ""));

    // With a base: the base, the name its own name offers, `.git`.
    let (there, base) = place(&data, "one", &["site", "web"]);
    set_base(&state, &base, COMMAND_LINE).await.unwrap();
    let site = format!("{base}site.git");
    let seen = seen_by(&state, ada).await;
    assert_eq!((seen.base.as_deref(), seen.suggested.as_str()), (Some(base.as_str()), "site"));
    assert_eq!(seen.destination(), site);
    assert!(!seen.settings.on, "a base turns nothing on");
    let plan = dry_run(&state, &channel).await.unwrap();
    assert_eq!((plan.remote.as_str(), plan.first, plan.commits), (site.as_str(), true, 3));
    // Turned on, the name offered is kept (a rename never moves it); everything else as ever.
    change(&state, c(1), &head, &on).await.unwrap();
    assert_eq!(settings_of(&state, c(1)).await.repository, "site");
    by_itself(&state, c(1)).await;
    assert!(publish(&state, &channel, By::CommandLine, true, None).await.unwrap_err().contains(&format!("first publication to {site}")));
    assert_eq!(run(&there.join("site.git"), &["for-each-ref"]), "", "nothing went out yet");
    let said = publish(&state, &channel, By::CommandLine, true, Some(3)).await.unwrap();
    assert_eq!(said, format!("Published 3 commits to {site} (dev, v1)."));
    assert!(listing(&state).await.unwrap().contains(&format!("site ({}): on, to {site}; published", c(1))));

    // No address of its own under a base: only its repository's name, checked, and a new one turns it off.
    let own = EditMirror { remote: Some(remote(&data).to_string_lossy().into_owned()), ..EditMirror::default() };
    assert!(
        matches!(change(&state, c(1), &head, &own).await, Err(ApiError::BadRequest(p)) if p.english().contains("repository's name"))
    );
    let bad = EditMirror { repository: Some("a/b".into()), ..EditMirror::default() };
    assert!(matches!(change(&state, c(1), &head, &bad).await, Err(ApiError::BadRequest(_))));
    change(&state, c(1), &head, &EditMirror { repository: Some("web.git".into()), ..EditMirror::default() }).await.unwrap();
    let web = format!("{base}web.git");
    let seen = seen_by(&state, ada).await;
    assert_eq!((seen.destination(), seen.settings.repository.as_str(), seen.settings.on), (web.clone(), "web", false));
    let plan = dry_run(&state, &channel).await.unwrap();
    assert_eq!((plan.remote.as_str(), plan.first), (web.as_str(), true));

    // The base cleared: its repository under it becomes its whole address.
    assert_eq!(set_base(&state, "", COMMAND_LINE).await.unwrap().1, Vec::<Id>::new());
    let settings = settings_of(&state, c(1)).await;
    assert_eq!((settings.remote.as_str(), settings.repository.as_str()), (web.as_str(), ""));
    drop(state);
    for folder in [&data, &there] {
        let _ = std::fs::remove_dir_all(folder);
    }
}

#[tokio::test]
async fn a_change_of_the_base_turns_off_the_channels_under_it_until_confirmed_again() {
    let (state, data, users, channel, host) = workspace("base-change").await;
    let ada = &users[0];
    let head = standing(&state, ada).await;
    let work = clone(&state, &data);
    project(&work, &host);
    push_in(&work, &["dev", "v1", "feature"]);
    let on = EditMirror { on: Some(true), ..EditMirror::default() };
    // Another channel, published to an address of its own.
    state
        .db
        .conn()
        .await
        .execute(
            "INSERT INTO channels (id, kind, name, created_by, created_at) VALUES (?1, 'channel', 'docs', ?2, 0)",
            [c(2), ada.id],
        )
        .await
        .unwrap();
    crate::repos::establish(&state, c(2)).await.unwrap();
    let own = remote(&data);
    let own_address = own.to_string_lossy().into_owned();
    change(&state, c(2), &head, &EditMirror { remote: Some(own_address.clone()), on: Some(true), ..EditMirror::default() })
        .await
        .unwrap();

    let (first, first_base) = place(&data, "one", &["site", "docs"]);
    let (second, second_base) = place(&data, "two", &["site", "docs"]);
    // The first base: the channel with an address of its own goes under it too, by the name its own name offers (its
    // address elsewhere, it is turned off).
    let (_, off) = set_base(&state, &first_base, COMMAND_LINE).await.unwrap();
    assert_eq!(off, [c(2)]);
    let docs = settings_of(&state, c(2)).await;
    assert_eq!((docs.remote.as_str(), docs.repository.as_str(), docs.on), ("", "docs", false));
    change(&state, c(1), &head, &on).await.unwrap();
    publish(&state, &channel, By::CommandLine, true, Some(3)).await.unwrap();
    let tip = run(&first.join("site.git"), &["rev-parse", "dev"]);
    let Json(base) = base_view(State(state.clone()), Access { me: ada.clone(), standing: head }).await.unwrap();
    assert_eq!((base.base.as_str(), base.channels.as_slice()), (first_base.as_str(), &[c(1)][..]));
    // The same base again changes nothing.
    assert_eq!(set_base(&state, &first_base, COMMAND_LINE).await.unwrap().1, Vec::<Id>::new());
    assert!(settings_of(&state, c(1)).await.on);

    // Another base: the channel turned on under it is turned off, each keeping its repository's name.
    let (kept, off) = set_base(&state, &second_base, COMMAND_LINE).await.unwrap();
    assert_eq!((kept.as_str(), off.as_slice()), (second_base.as_str(), &[c(1)][..]));
    assert!(!settings_of(&state, c(1)).await.on);
    assert_eq!(settings_of(&state, c(2)).await.repository, "docs");
    commit(&work, &[("README.md", Some("# Site\n\nMore.\n"))], "docs: more", ("Cy", &format!("cy@{host}")), None);
    push_in(&work, &["dev"]);
    by_itself(&state, c(1)).await;
    assert!(read::<MirrorRun>(&state, &last_key(c(1))).await.unwrap().said.contains("off"));
    // Turned on again, its first publication to the new place is still confirmed, with what a dry run says.
    change(&state, c(1), &head, &on).await.unwrap();
    by_itself(&state, c(1)).await;
    assert!(read::<MirrorRun>(&state, &last_key(c(1))).await.unwrap().said.contains("to confirm"));
    let there = format!("{second_base}site.git");
    assert!(publish(&state, &channel, By::CommandLine, true, None).await.unwrap_err().contains(&format!("first publication to {there}")));
    assert_eq!(run(&second.join("site.git"), &["for-each-ref"]), "", "nothing went to the new place by itself");
    let plan = dry_run(&state, &channel).await.unwrap();
    assert_eq!((plan.remote.as_str(), plan.first, plan.commits), (there.as_str(), true, 4));
    publish(&state, &channel, By::CommandLine, true, Some(4)).await.unwrap();
    assert_eq!(run(&second.join("site.git"), &["rev-list", "--count", "dev"]), "4");
    assert_eq!(run(&first.join("site.git"), &["rev-parse", "dev"]), tip, "the place before is left as it was");

    // Even a base changed where nothing turns the channels off (the setting itself, written by hand): nothing goes to
    // a place by itself that was not published to last.
    crate::db::set_setting(&state.db, BASE, Some(&first_base)).await.unwrap();
    assert!(settings_of(&state, c(1)).await.on);
    commit(&work, &[("README.md", Some("# Site\n\nEven more.\n"))], "docs: even more", ("Cy", &format!("cy@{host}")), None);
    push_in(&work, &["dev"]);
    by_itself(&state, c(1)).await;
    assert!(read::<MirrorRun>(&state, &last_key(c(1))).await.unwrap().said.contains("to confirm"));
    assert_eq!(run(&first.join("site.git"), &["rev-parse", "dev"]), tip);
    assert_eq!(run(&second.join("site.git"), &["rev-list", "--count", "dev"]), "4");

    // No base any more: each keeps where it went, as its whole address, and stays on.
    crate::db::set_setting(&state.db, BASE, Some(&second_base)).await.unwrap();
    let said = base_words(&state, Some("none")).await.unwrap();
    assert_eq!(said, "The workspace has no base any more.");
    assert!(settings_of(&state, c(1)).await.on);
    assert_eq!(settings_of(&state, c(1)).await.remote, there);
    assert_eq!(settings_of(&state, c(2)).await.remote, format!("{second_base}docs.git"));
    let plan = dry_run(&state, &channel).await.unwrap();
    assert_eq!((plan.remote.as_str(), plan.first), (there.as_str(), false));
    drop(state);
    for folder in [&data, &first, &second, &own] {
        let _ = std::fs::remove_dir_all(folder);
    }
}

#[tokio::test]
async fn the_workspace_s_key_pushes_only_for_the_channels_under_the_base() {
    let (state, data, users, channel, _) = workspace("base-key").await;
    let ada = &users[0];
    let head = standing(&state, ada).await;
    let on = EditMirror { on: Some(true), ..EditMirror::default() };
    set_base(&state, "git@example.com:acme", COMMAND_LINE).await.unwrap();
    // While the workspace has no key, a channel under the base pushes with its own deploy key, as ever.
    assert_eq!(going(&state, &channel).await.key, Key::Channel);
    assert!(seen_by(&state, ada).await.workspace_key.is_none());
    assert!(matches!(change(&state, c(1), &head, &on).await, Err(ApiError::BadRequest(p)) if p.english().contains("deploy key")));
    // The workspace's key: made on request, kept as the deploy keys are, only its public half ever said.
    let said = key_words(&state, false).await.unwrap();
    let key = workspace_public_key(&state).unwrap();
    assert!(key.starts_with("ssh-ed25519 "), "{key}");
    assert!(key.ends_with(&format!(" polybius publishes for {}", state.workspace.slug())), "{key}");
    assert!(said.ends_with(&key) && !said.contains("PRIVATE"), "{said}");
    assert_eq!(workspace_key(&state).parent(), deploy_key(&state.layout, c(1)).parent());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(workspace_key(&state)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    assert!(key_words(&state, false).await.unwrap().ends_with(&key), "said again, not made again");
    // The channel under the base pushes with it, and needs no deploy key of its own.
    let under = going(&state, &channel).await;
    assert_eq!((under.key, under.settings.remote.as_str()), (Key::Workspace, "git@example.com:acme/site.git"));
    change(&state, c(1), &head, &on).await.unwrap();
    assert!(public_key(&state.layout, c(1)).is_none());
    let seen = seen_by(&state, ada).await;
    assert_eq!((seen.workspace_key.as_deref(), seen.public_key.as_deref()), (Some(key.as_str()), None));
    let said = shown(&state, c(1)).await.unwrap();
    assert!(said.contains(&format!("Workspace key (its account on the host writes to the repository): {key}")), "{said}");
    assert!(public_key(&state.layout, c(1)).is_none(), "showing it made no deploy key");

    // The host's key: no key is trusted that no one gave; the base's is trusted by the channels under it, with their
    // own, and the command pushes with the workspace's key alone.
    let with = workspace_key(&state);
    assert!(ssh_with(&state.layout, c(1), "example.com", &with, &under.settings.host_key).unwrap_err().contains("no host key"));
    assert!(base_host_key_words(&state, Some("just words")).await.is_err());
    base_host_key_words(&state, Some("example.com ssh-ed25519 AAAAbase")).await.unwrap();
    change(&state, c(1), &head, &EditMirror { host_key: Some("example.com ssh-ed25519 AAAAown".into()), ..EditMirror::default() })
        .await
        .unwrap();
    let under = going(&state, &channel).await;
    assert_eq!(under.settings.host_key, "example.com ssh-ed25519 AAAAown\nexample.com ssh-ed25519 AAAAbase");
    assert_eq!(settings_of(&state, c(1)).await.host_key, "example.com ssh-ed25519 AAAAown", "the base's is not kept as its own");
    let command = ssh_with(&state.layout, c(1), "example.com", &with, &under.settings.host_key).unwrap();
    assert!(command.contains(&format!("-i '{}'", with.display())) && command.contains("-o IdentitiesOnly=yes"), "{command}");
    let hosts = state.layout.mirror_keys().join(format!("{}.known_hosts", c(1)));
    assert_eq!(std::fs::read_to_string(&hosts).unwrap(), "example.com ssh-ed25519 AAAAown\nexample.com ssh-ed25519 AAAAbase\n");
    // GitHub's pinned key, for a base there, as for a repository there.
    ssh_with(&state.layout, c(1), "github.com", &with, "").unwrap();
    assert_eq!(std::fs::read_to_string(&hosts).unwrap(), format!("{GITHUB_HOST_KEY}\n"));

    // Without a base, a channel has its own address, its own deploy key and its own host key: neither the workspace's
    // key nor the base's host key is its.
    set_base(&state, "", COMMAND_LINE).await.unwrap();
    let own = EditMirror { remote: Some("git@other.example:ada/site.git".into()), ..EditMirror::default() };
    change(&state, c(1), &head, &own).await.unwrap();
    let apart = going(&state, &channel).await;
    assert_eq!((apart.key, apart.settings.remote.as_str()), (Key::Channel, "git@other.example:ada/site.git"));
    assert_eq!(apart.settings.host_key, "example.com ssh-ed25519 AAAAown");
    assert!(seen_by(&state, ada).await.workspace_key.is_none());
    assert!(matches!(change(&state, c(1), &head, &on).await, Err(ApiError::BadRequest(p)) if p.english().contains("deploy key")));
    assert!(ssh_command(&state.layout, c(1), "other.example", &apart.settings).unwrap_err().contains("deploy key"));
    // A new key replaces the one before.
    assert!(!key_words(&state, true).await.unwrap().ends_with(&key));
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
}

#[tokio::test]
async fn the_base_is_the_heads_and_a_head_publishes_by_hand() {
    let (state, data, users, _, host) = workspace("base-rights").await;
    let (ada, bo, cy, claude) = (&users[0], &users[1], &users[2], &users[3]);
    state.db.conn().await.execute("UPDATE users SET role = 'head' WHERE id = ?1", [crate::ids::u(3)]).await.unwrap();
    let cy = &crate::auth::user_by_id(&state.db, cy.id).await.unwrap().unwrap();
    let work = clone(&state, &data);
    project(&work, &host);
    push_in(&work, &["dev", "v1", "feature"]);
    let (there, base) = place(&data, "one", &["site"]);
    let as_who = |who: &User| {
        let (state, who) = (state.clone(), who.clone());
        async move { Access { standing: standing(&state, &who).await, me: who } }
    };
    let set = || Json(EditMirrorBase { base: Some(base.clone()), ..EditMirrorBase::default() });
    let confirmed = |commits| Json(PublishMirror { commits });
    // A member, or the agent: nothing of the workspace's publishing, nor of a channel's.
    for who in [bo, claude] {
        assert!(matches!(base_view(State(state.clone()), as_who(who).await).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(edit_base(State(state.clone()), as_who(who).await, set()).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(new_base_key(State(state.clone()), as_who(who).await).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(dry_run_now(State(state.clone()), as_who(who).await, site()).await, Err(ApiError::Forbidden(_))));
        let published = publish_by_hand(State(state.clone()), as_who(who).await, site(), confirmed(Some(3))).await;
        assert!(matches!(published, Err(ApiError::Forbidden(_))));
    }
    assert_eq!(base_of(&state).await, "");
    assert!(workspace_public_key(&state).is_none());

    // A head who is no admin: the base, its host key and the workspace's key; then a channel under it, turned on, its
    // first publication confirmed, and published by hand again.
    assert!(!standing(&state, cy).await.powers.admin);
    let form = EditMirrorBase { base: Some(base.clone()), host_key: Some("example.com ssh-ed25519 AAAAbase".into()) };
    let Json(seen) = edit_base(State(state.clone()), as_who(cy).await, Json(form)).await.unwrap();
    assert_eq!((seen.base.as_str(), seen.host_key.as_str()), (base.as_str(), "example.com ssh-ed25519 AAAAbase"));
    assert!(seen.public_key.is_none());
    // (Neither changes when one of the two is refused.)
    let bad = EditMirrorBase { base: Some("https://example.com/acme/".into()), host_key: Some(String::new()) };
    assert!(matches!(edit_base(State(state.clone()), as_who(cy).await, Json(bad)).await, Err(ApiError::BadRequest(_))));
    let Json(seen) = base_view(State(state.clone()), as_who(cy).await).await.unwrap();
    assert_eq!((seen.base.as_str(), seen.host_key.as_str()), (base.as_str(), "example.com ssh-ed25519 AAAAbase"));
    let Json(seen) = new_base_key(State(state.clone()), as_who(cy).await).await.unwrap();
    assert!(seen.public_key.is_some_and(|k| k.starts_with("ssh-ed25519 ")));
    let on = Json(EditMirror { on: Some(true), ..EditMirror::default() });
    let Json(seen) = edit(State(state.clone()), as_who(cy).await, site(), on).await.unwrap();
    assert!(seen.settings.on && seen.may_set && seen.may_allow);
    let Json(plan) = dry_run_now(State(state.clone()), as_who(cy).await, site()).await.unwrap();
    assert_eq!((plan.remote, plan.first, plan.commits), (format!("{base}site.git"), true, 3));
    let Json(seen) = publish_by_hand(State(state.clone()), as_who(cy).await, site(), confirmed(Some(3))).await.unwrap();
    assert!(seen.last.is_some_and(|l| l.ok && l.said.starts_with("Published 3 commits")));
    assert_eq!(run(&there.join("site.git"), &["rev-list", "--count", "dev"]), "3");
    let Json(seen) = publish_by_hand(State(state.clone()), as_who(cy).await, site(), confirmed(None)).await.unwrap();
    assert!(seen.last.is_some_and(|l| l.ok && l.said.starts_with("Nothing new to publish")));
    let Json(seen) = base_view(State(state.clone()), as_who(cy).await).await.unwrap();
    assert_eq!(seen.channels, [c(1)]);

    // An admin who is no head: a channel's publication still (on, off, by hand), never the workspace's base or key.
    let grant = "INSERT INTO grants (user_id, power, granted_at) VALUES (?1, 'admin', 0)";
    state.db.conn().await.execute(grant, [bo.id]).await.unwrap();
    let admin = standing(&state, bo).await;
    assert!(admin.powers.admin && !admin.head());
    assert!(matches!(base_view(State(state.clone()), as_who(bo).await).await, Err(ApiError::Forbidden(_))));
    assert!(matches!(edit_base(State(state.clone()), as_who(bo).await, set()).await, Err(ApiError::Forbidden(_))));
    assert!(matches!(new_base_key(State(state.clone()), as_who(bo).await).await, Err(ApiError::Forbidden(_))));
    let Json(seen) = publish_by_hand(State(state.clone()), as_who(bo).await, site(), confirmed(None)).await.unwrap();
    assert!(seen.may_allow && !seen.may_set && seen.base.is_some());
    // Someone both, as before.
    let Json(seen) = base_view(State(state.clone()), as_who(ada).await).await.unwrap();
    assert_eq!(seen.base, base);
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&there);
}

/// A dry run of a repository given, never pushed, said as `polybius mirror dry-run` says it: the bare repository
/// `POLYBIUS_MIRROR_REPOSITORY` (copied, never written), the settings in the JSON file `POLYBIUS_MIRROR_SETTINGS` (a
/// channel's publication settings; their remote and switch are not used), the server's address
/// `POLYBIUS_MIRROR_ORIGIN` (its host makes the people's addresses), and the people `POLYBIUS_MIRROR_PEOPLE`
/// (`username:github_login:github_id`, separated by commas; the login and number may be left empty). What it says goes
/// to the file `POLYBIUS_MIRROR_OUT`, or to the test's output.
#[tokio::test]
#[ignore = "run by hand, on a repository given"]
async fn a_given_repository_dry_run() {
    let given = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is needed"));
    let (mut state, data, _, channel, _) = workspace("given").await;
    state.public_origin = given("POLYBIUS_MIRROR_ORIGIN");
    for person in given("POLYBIUS_MIRROR_PEOPLE").split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let mut parts = person.split(':');
        let username = parts.next().unwrap_or_default().to_owned();
        let login = parts.next().filter(|l| !l.is_empty()).map(str::to_owned);
        let id = parts.next().and_then(|i| i.parse::<i64>().ok());
        let conn = state.db.conn().await;
        conn.execute(
            "INSERT INTO users (id, username, display_name, role, is_agent, created_at)
             SELECT ?2, ?1, ?1, 'member', 0, 0 WHERE NOT EXISTS (SELECT 1 FROM users WHERE username = ?1)",
            (username.clone(), crate::ids::new()),
        )
        .await
        .unwrap();
        conn.execute("UPDATE users SET github_login = ?2, github_id = ?3 WHERE username = ?1", (username, login, id))
            .await
            .unwrap();
    }
    let repository = state.git.path_of(c(1));
    std::fs::remove_dir_all(&repository).unwrap();
    let source = given("POLYBIUS_MIRROR_REPOSITORY");
    run(&std::env::temp_dir(), &["clone", "--quiet", "--bare", &source, &repository.to_string_lossy()]);
    let text = std::fs::read_to_string(given("POLYBIUS_MIRROR_SETTINGS")).unwrap();
    let mut settings: MirrorSettings = serde_json::from_str(&text).unwrap();
    let public = remote(&data);
    settings.remote = public.to_string_lossy().into_owned();
    settings.on = false;
    write(&state, &settings_key(c(1)), &settings).await.unwrap();
    let plan = dry_run(&state, &channel).await.unwrap();
    let said = plan_words(&channel, &plan);
    match std::env::var("POLYBIUS_MIRROR_OUT") {
        Ok(out) => std::fs::write(out, said + "\n").unwrap(),
        Err(_) => println!("{said}"),
    }
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&public);
}

/// What the channel's log says of its publication: who, and what.
async fn publishing_log(state: &AppState, channel: &Channel) -> Vec<(String, String)> {
    let kinds = [crate::logbook::kind::PUBLISHING.to_owned()];
    let span = crate::logbook::Span { from: 0, to: crate::db::now() + 60_000, kinds: &kinds, last: 1000 };
    let entries = crate::logbook::read(state, &crate::logbook::Book::of(channel), &span, |_| true).await;
    entries.into_iter().map(|e| (e.who, e.text)).collect()
}

/// How many times the heads were told of commits Polybius did not push.
async fn told_of_foreign(state: &AppState) -> i64 {
    let conn = state.db.conn().await;
    let mut rows = conn
        .query("SELECT COUNT(*) FROM messages WHERE body LIKE 'site''s repository on its host%did not push there%'", ())
        .await
        .unwrap();
    rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap()
}

#[tokio::test]
async fn nothing_is_published_while_off_and_a_push_polybius_did_not_make_is_found() {
    let (state, data, users, channel, host) = workspace("watched").await;
    let ada = &users[0];
    state.db.conn().await.execute("UPDATE users SET role = 'head' WHERE id = ?1", [crate::ids::u(3)]).await.unwrap();
    let work = clone(&state, &data);
    project(&work, &host);
    push_in(&work, &["dev", "v1", "feature"]);
    let public = remote(&data);
    let public_path = public.to_string_lossy().into_owned();
    aim(&state, ada, &public).await;

    // Off: nothing goes out, whoever asks and however, and each refusal asked for is written in the log.
    for by in [By::Person("Ada"), By::CommandLine, By::Itself] {
        assert!(publish(&state, &channel, by, true, Some(3)).await.unwrap_err().contains("off"));
    }
    assert_eq!(run(&public, &["for-each-ref"]), "", "nothing went out");
    let log = publishing_log(&state, &channel).await;
    assert!(log.iter().any(|(who, text)| who == "Ada" && text.starts_with("Not published (by hand, in the app)")), "{log:?}");
    // (Polybius on its own: once for a reason, not again for the same one.)
    publish(&state, &channel, By::Itself, true, Some(3)).await.unwrap_err();
    let on_its_own = publishing_log(&state, &channel).await.iter().filter(|(who, _)| who == "Polybius").count();
    assert_eq!(on_its_own, 0, "the same reason as the last run's is not written again");

    // An empty repository holds nothing foreign.
    look(&state, &channel).await;
    let watched: MirrorWatch = read(&state, &watched_key(c(1))).await.unwrap();
    assert!(watched.foreign.is_empty() && watched.problem.is_none(), "{watched:?}");
    assert_eq!(watched.remote, public_path);

    // Someone pushes by hand, its publication off: found, the heads told once, the log and the view say so.
    run(&work, &["push", "--quiet", &public_path, "dev"]);
    look(&state, &channel).await;
    look(&state, &channel).await;
    let watched: MirrorWatch = read(&state, &watched_key(c(1))).await.unwrap();
    assert_eq!(watched.foreign.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["refs/heads/dev"]);
    assert_eq!(watched.foreign[0].published, None);
    let heads = crate::access::heads(&state.db).await.unwrap().len() as i64;
    assert!(heads >= 1);
    assert_eq!(told_of_foreign(&state).await, heads, "each head told once, not again at the second look");
    let log = publishing_log(&state, &channel).await;
    assert_eq!(log.iter().filter(|(_, text)| text.contains("holds what Polybius did not push there: branch dev at")).count(), 1, "{log:?}");
    assert!(shown(&state, c(1)).await.unwrap().contains("did not push there: branch dev at"));
    let seen = view_of(&state, &channel, &standing(&state, ada).await).await;
    assert_eq!(seen.watched.map(|w| w.foreign.len()), Some(1));

    // Taken away again: the log says the repository holds only what Polybius published.
    run(&public, &["update-ref", "-d", "refs/heads/dev"]);
    look(&state, &channel).await;
    let watched: MirrorWatch = read(&state, &watched_key(c(1))).await.unwrap();
    assert!(watched.foreign.is_empty());
    assert!(publishing_log(&state, &channel).await.iter().any(|(_, text)| text.contains("holds only what Polybius published there again")));

    // Turned on and published by hand: the log says who and how, and what Polybius pushed is not foreign.
    change(&state, c(1), &standing(&state, ada).await, &EditMirror { on: Some(true), ..EditMirror::default() }).await.unwrap();
    publish(&state, &channel, By::Person("Ada"), true, Some(3)).await.unwrap();
    let log = publishing_log(&state, &channel).await;
    assert!(log.iter().any(|(who, text)| *who == ada.display_name && text == &format!("Turned its publication on, to {public_path}.")), "{log:?}");
    assert!(log.iter().any(|(who, text)| who == "Ada" && text.starts_with("Published by hand, in the app. Published 3 commits")), "{log:?}");
    let watched: MirrorWatch = read(&state, &watched_key(c(1))).await.unwrap();
    assert!(watched.foreign.is_empty(), "{watched:?}");
    assert_eq!(told_of_foreign(&state).await, heads);
    assert!(read::<Published>(&state, &trying_key(c(1))).await.is_none(), "a push that went through is no longer being tried");

    // A push the host took though Polybius could not tell (git failed after, or its record could not be written): the
    // look takes it for Polybius's own, records it, and tells no one.
    let earlier = run(&public, &["rev-parse", "dev~1"]);
    let trying = Published {
        remote: public_path.clone(),
        at: crate::db::now(),
        branches: vec![PublishedBranch { name: "late".into(), commit: earlier.clone() }],
        earlier: Vec::new(),
    };
    write(&state, &trying_key(c(1)), &trying).await.unwrap();
    run(&public, &["update-ref", "refs/heads/late", &earlier]);
    look(&state, &channel).await;
    let watched: MirrorWatch = read(&state, &watched_key(c(1))).await.unwrap();
    assert!(watched.foreign.is_empty(), "{watched:?}");
    let record = published_of(&state, c(1)).await.unwrap();
    assert!(record.branches.iter().any(|b| b.name == "late" && b.commit == earlier), "{record:?}");
    assert!(publishing_log(&state, &channel).await.iter().any(|(_, text)| text.contains("took Polybius's push of late after all")));
    assert_eq!(told_of_foreign(&state).await, heads);

    // A tag pushed by hand, a ref neither a branch nor a tag, and a published branch moved by hand: all found. With no
    // agent to say it, no head can be told: the log says it once, and the heads are told at the next look that can.
    let tip = run(&public, &["rev-parse", "dev"]);
    run(&public, &["tag", "by-hand", "dev"]);
    run(&public, &["update-ref", "refs/hidden/x", "dev"]);
    run(&public, &["update-ref", "refs/heads/dev", "dev~1"]);
    let agents = async |on: i64| {
        let db = state.db.conn().await;
        db.execute("UPDATE users SET is_agent = ?1 WHERE role = 'agent'", [on]).await.unwrap();
    };
    agents(0).await;
    look(&state, &channel).await;
    let watched: MirrorWatch = read(&state, &watched_key(c(1))).await.unwrap();
    let names: Vec<&str> = watched.foreign.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["refs/heads/dev", "refs/hidden/x", "refs/tags/by-hand"]);
    assert_eq!(watched.foreign[0].published.as_deref(), Some(tip.as_str()));
    assert!(watched.untold);
    assert_eq!(told_of_foreign(&state).await, heads);
    agents(1).await;
    look(&state, &channel).await;
    let watched: MirrorWatch = read(&state, &watched_key(c(1))).await.unwrap();
    assert!(!watched.untold);
    assert_eq!(told_of_foreign(&state).await, 2 * heads);
    look(&state, &channel).await;
    assert_eq!(told_of_foreign(&state).await, 2 * heads, "told once");
    let found = publishing_log(&state, &channel).await.iter().filter(|(_, text)| text.contains("tag by-hand")).count();
    assert_eq!(found, 1, "the log says it once");

    // Turned off: the log says so, with who.
    change(&state, c(1), &standing(&state, ada).await, &EditMirror { on: Some(false), ..EditMirror::default() }).await.unwrap();
    assert!(publishing_log(&state, &channel).await.iter().any(|(_, text)| text == "Turned its publication off."));

    // The repository gone (deleted, made private, its key refused): a problem, never taken for "it holds nothing"; what
    // was found before is kept, and shown with it.
    std::fs::remove_dir_all(&public).unwrap();
    look(&state, &channel).await;
    let watched: MirrorWatch = read(&state, &watched_key(c(1))).await.unwrap();
    assert!(watched.problem.as_deref().is_some_and(|p| p.contains("neither its key nor anyone can see it")), "{watched:?}");
    assert_eq!(watched.foreign.len(), 3);
    assert!(shown(&state, c(1)).await.unwrap().contains("when it last could, it holds what Polybius did not push there"));
    assert_eq!(told_of_foreign(&state).await, 2 * heads);
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&public);
}

#[test]
fn what_polybius_did_not_push_is_told_apart_from_what_it_did() {
    let published = Published {
        remote: "r".into(),
        at: 0,
        branches: vec![
            PublishedBranch { name: "dev".into(), commit: "a".into() },
            PublishedBranch { name: "v1".into(), commit: "b".into() },
        ],
        earlier: Vec::new(),
    };
    let refs = vec![("refs/heads/dev".to_owned(), "a".to_owned()), ("refs/heads/main".to_owned(), "c".to_owned())];
    let found = foreign(&refs, Some(&published));
    assert_eq!(
        found,
        [
            ForeignRef { name: "refs/heads/main".into(), commit: "c".into(), published: None },
            ForeignRef { name: "refs/heads/v1".into(), commit: String::new(), published: Some("b".into()) },
        ]
    );
    assert_eq!(foreign_words(&found[1]), "branch v1 is gone (Polybius published b)");
    // Nothing published there: everything it holds is foreign.
    assert_eq!(foreign(&refs, None).len(), 2);
    // A long list names the first ones and counts the rest.
    let many: Vec<ForeignRef> =
        (0..25).map(|i| ForeignRef { name: format!("refs/tags/t{i}"), commit: "c".into(), published: None }).collect();
    let listed = foreign_list(&many);
    assert!(listed.contains("tag t19 at c") && !listed.contains("tag t20") && listed.ends_with("and 5 more"), "{listed}");
}

#[test]
fn what_was_published_to_a_repository_before_another_is_kept() {
    let branch = |commit: &str| vec![PublishedBranch { name: "dev".into(), commit: commit.into() }];
    let first = recorded(None, "one", branch("a"));
    let second = recorded(Some(first), "two", branch("b"));
    assert_eq!(second.remote, "two");
    assert_eq!(published_to(Some(&second), "one").map(|p| p.branches.clone()), Some(branch("a")));
    assert_eq!(published_to(Some(&second), "two").map(|p| p.branches.clone()), Some(branch("b")));
    assert!(published_to(Some(&second), "three").is_none());
    // Back to the first: its record is the one published to now, and the second's is kept in its place.
    let third = recorded(Some(second), "one", branch("c"));
    assert_eq!(third.earlier.iter().map(|p| p.remote.as_str()).collect::<Vec<_>>(), ["two"]);
    assert!(third.earlier.iter().all(|p| p.earlier.is_empty()));
    // Nothing seen there: said as such, not as a repository holding only what Polybius published.
    let watched = MirrorWatch { at: 0, remote: "r".into(), foreign: Vec::new(), problem: None, unseen: true, untold: false };
    assert!(watched_words(&watched).contains("nothing there can be seen"));
}

#[test]
fn a_repository_on_github_is_also_read_as_anyone_reads_it() {
    assert_eq!(github_https("git@github.com:acme/site.git").as_deref(), Some("https://github.com/acme/site.git"));
    assert_eq!(github_https("ssh://git@github.com/acme/site.git").as_deref(), Some("https://github.com/acme/site.git"));
    assert_eq!(github_https("git@example.com:acme/site.git"), None);
    assert_eq!(github_https("/srv/site.git"), None);
}
