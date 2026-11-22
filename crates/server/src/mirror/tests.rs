use std::path::{Path, PathBuf};

use polybius_protocol::{EditCommits, User, mirror::Replacement};

use super::*;
use crate::signing::tests::git;

/// A workspace (Ada a head and an admin, Bo and Cy members, Claude its agent) with a channel `site` whose repository is
/// hosted, and the server's host.
async fn workspace(name: &str) -> (AppState, PathBuf, Vec<User>, Channel, String) {
    let (state, data, users) = crate::deploy::tests::people(&format!("mirror-{name}")).await;
    state
        .db
        .conn()
        .await
        .execute("INSERT INTO channels (kind, name, created_by, created_at) VALUES ('channel', 'site', 1, 0)", ())
        .await
        .unwrap();
    crate::repos::establish(&state, 1).await.unwrap();
    // (Without the first commit a new repository is given, its default .gitignore: these tests make their own history.)
    let repo = state.git.path_of(1);
    for branch in run(&repo, &["for-each-ref", "--format=%(refname)", "refs/heads"]).lines() {
        run(&repo, &["update-ref", "-d", branch]);
    }
    let channel = crate::chat::channel_by_id(&state.db, 1).await.unwrap().unwrap();
    let host = host_of(&state.public_origin);
    (state, data, users, channel, host)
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
    run(data, &["clone", "--quiet", &state.git.path_of(1).to_string_lossy(), "work"]);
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
    change(state, 1, &standing(state, ada).await, &form).await.unwrap();
}

#[tokio::test]
async fn the_copy_leaves_the_notes_out_and_rewrites_addresses() {
    let (state, data, users, channel, host) = workspace("filter").await;
    let ada = &users[0];
    state.db.conn().await.execute("UPDATE users SET github_login = 'ada-gh', github_id = 7 WHERE id = 1", ()).await.unwrap();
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
    state.db.conn().await.execute("UPDATE users SET role = 'head' WHERE id = 3", ()).await.unwrap();
    let cy = &crate::auth::user_by_id(&state.db, users[2].id).await.unwrap().unwrap();
    let work = clone(&state, &data);
    project(&work, &host);
    push_in(&work, &["dev", "v1", "feature"]);
    let public = remote(&data);
    aim(&state, ada, &public).await;

    assert!(publish(&state, &channel, true, None).await.unwrap_err().contains("off"));
    change(&state, 1, &standing(&state, ada).await, &EditMirror { on: Some(true), ..EditMirror::default() }).await.unwrap();
    // A head who is no admin cannot make the first; an admin confirms it with the number of commits.
    assert!(publish(&state, &channel, false, None).await.unwrap_err().contains("admin"));
    assert!(publish(&state, &channel, true, None).await.unwrap_err().contains("it pushes 3 commits"));
    assert!(publish(&state, &channel, true, Some(9)).await.unwrap_err().contains("look at the dry run again"));
    assert_eq!(run(&public, &["for-each-ref"]), "", "nothing went out yet");
    let said = publish(&state, &channel, true, Some(3)).await.unwrap();
    assert_eq!(said, format!("Published 3 commits to {} (dev, v1).", public.display()));
    let plan_tip = run(&state.layout.mirror_repository(&channel).unwrap(), &["rev-parse", "dev"]);
    assert_eq!(run(&public, &["for-each-ref", "--format=%(refname)"]), "refs/heads/dev\nrefs/heads/v1");
    assert_eq!(run(&public, &["rev-parse", "dev"]), plan_tip);
    let everything = run(&public, &["log", "--all", "--name-only", "--format=%ae %ce"]);
    for never in ["Base.md", "Log.md", "Development", "excalidraw", ".internal", "private/", &format!("@{host}")] {
        assert!(!everything.contains(never), "{never} went out: {everything}");
    }
    let published = published_of(&state, 1).await.unwrap();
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
    by_itself(&state, 1).await;
    let tip = run(&public, &["rev-parse", "dev"]);
    assert_ne!(tip, plan_tip);
    assert_eq!(run(&public, &["rev-parse", "dev~1"]), plan_tip);
    assert_eq!(run(&public, &["log", "-1", "--format=%ae", "dev"]), "cy@users.noreply.invalid");
    assert_eq!(export::remembered(&state.layout.mirror_repository(&channel).unwrap()).len(), twins_before + 1);
    // Notes alone: nothing new goes out.
    commit(&work, &[("Log.md", Some("Even more.\n"))], "docs: log", ("Cy", &format!("cy@{host}")), None);
    push_in(&work, &["dev"]);
    assert!(publish(&state, &channel, false, None).await.unwrap().starts_with("Nothing new to publish"));
    assert_eq!(run(&public, &["rev-parse", "dev"]), tip);
    // Once published there, a head may publish again.
    assert!(publish(&state, &channel, false, None).await.is_ok());

    // Another repository, set by a head: off again, and its first publication is an admin's again.
    let elsewhere = remote(&data.join("elsewhere"));
    let form = EditMirror { remote: Some(elsewhere.to_string_lossy().into_owned()), ..EditMirror::default() };
    change(&state, 1, &standing(&state, cy).await, &form).await.unwrap();
    assert!(!settings_of(&state, 1).await.on);
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&public);
    let _ = std::fs::remove_dir_all(&elsewhere);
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
    change(&state, 1, &admin, &EditMirror { on: Some(true), words: Some(vec!["Garden".into()]), ..EditMirror::default() })
        .await
        .unwrap();
    publish(&state, &channel, true, Some(3)).await.unwrap();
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
    by_itself(&state, 1).await;
    by_itself(&state, 1).await;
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
        1,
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
    state.db.conn().await.execute("UPDATE users SET github_login = 'ada-gh', github_id = 7 WHERE id = 1", ()).await.unwrap();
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
async fn only_heads_set_it_and_only_admins_turn_it_on() {
    let (state, data, users, channel, _) = workspace("rights").await;
    let (ada, bo, cy, claude) = (&users[0], &users[1], &users[2], &users[3]);
    state.db.conn().await.execute("UPDATE users SET role = 'head' WHERE id = 3", ()).await.unwrap();
    let cy = &crate::auth::user_by_id(&state.db, cy.id).await.unwrap().unwrap();
    let github = EditMirror { remote: Some("git@github.com:Org/site.git".into()), ..EditMirror::default() };
    // A member, or the agent, neither sees nor sets it.
    for who in [bo, claude] {
        let as_them = Access { me: who.clone(), standing: standing(&state, who).await };
        assert!(matches!(view(State(state.clone()), as_them, Path(1)).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(change(&state, 1, &standing(&state, who).await, &github).await, Err(ApiError::Forbidden(_))));
    }
    // A head sets where it goes and what is left out, never turns it on nor lets something through the scan.
    let head = standing(&state, cy).await;
    change(&state, 1, &head, &github).await.unwrap();
    let as_cy = Access { me: cy.clone(), standing: head };
    let Json(seen) = view(State(state.clone()), as_cy, Path(1)).await.unwrap();
    assert!(seen.may_set && !seen.may_allow && seen.public_key.is_none() && !seen.settings.on);
    for form in [
        EditMirror { on: Some(true), ..EditMirror::default() },
        EditMirror { allow: Some(vec!["x".into()]), ..EditMirror::default() },
        EditMirror { host_key: Some(String::new()), ..EditMirror::default() },
    ] {
        assert!(matches!(change(&state, 1, &head, &form).await, Err(ApiError::Forbidden(_))));
    }
    // An admin turns it on once the deploy key is made.
    let admin = standing(&state, ada).await;
    let on = EditMirror { on: Some(true), ..EditMirror::default() };
    assert!(matches!(change(&state, 1, &admin, &on).await, Err(ApiError::BadRequest(p)) if p.english().contains("deploy key")));
    let key = make_key(&state, &channel).await.unwrap();
    assert!(key.starts_with("ssh-ed25519 ") && key.ends_with(" polybius publishes site"), "{key}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(deploy_key(&state.layout, 1)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    change(&state, 1, &admin, &on).await.unwrap();
    let Json(seen) = view(State(state.clone()), Access { me: ada.clone(), standing: admin }, Path(1)).await.unwrap();
    assert!(seen.settings.on && seen.may_allow && seen.public_key.as_deref() == Some(key.as_str()));
    // What is refused as set.
    for form in [
        EditMirror { remote: Some("https://github.com/Org/site".into()), ..EditMirror::default() },
        EditMirror { remote: Some(data.join("x.git").to_string_lossy().into_owned()), ..EditMirror::default() },
        EditMirror { branches: Some(Vec::new()), ..EditMirror::default() },
        EditMirror { exclude: Some(vec!["!keep".into()]), ..EditMirror::default() },
        EditMirror { fallback: Some("nobody".into()), ..EditMirror::default() },
        EditMirror { host_key: Some("just words".into()), ..EditMirror::default() },
    ] {
        assert!(matches!(change(&state, 1, &admin, &form).await, Err(ApiError::BadRequest(_))), "{form:?}");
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
    let mut settings = settings_of(&state, 1).await;
    assert!(ssh_command(&state.layout, 1, "github.com", &settings).unwrap_err().contains("deploy key"));
    make_key(&state, &channel).await.unwrap();
    let command = ssh_command(&state.layout, 1, "github.com", &settings).unwrap();
    for part in ["-o IdentitiesOnly=yes", "-o StrictHostKeyChecking=yes", "-o BatchMode=yes", "-F /dev/null"] {
        assert!(command.contains(part), "{command}");
    }
    let hosts = state.layout.mirror_keys().join("1.known_hosts");
    assert_eq!(std::fs::read_to_string(&hosts).unwrap(), format!("{GITHUB_HOST_KEY}\n"));
    // Elsewhere, only the key an admin gave.
    assert!(ssh_command(&state.layout, 1, "host.example", &settings).unwrap_err().contains("no host key"));
    settings.host_key = "host.example ssh-ed25519 AAAAexample".into();
    ssh_command(&state.layout, 1, "host.example", &settings).unwrap();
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
    change(&state, 1, &as_ada, &form).await.unwrap();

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
    assert!(matches!(change(&state, 1, &as_ada, &bad).await, Err(ApiError::BadRequest(_))));
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&public);
}

#[tokio::test]
async fn what_a_branch_lets_through_the_scan_waits_for_an_admin_when_it_changes() {
    let (state, data, users, channel, host) = workspace("exempt").await;
    let ada = &users[0];
    state.db.conn().await.execute("UPDATE users SET role = 'head' WHERE id = 3", ()).await.unwrap();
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
        AddressRewrite { from: format!("*@{host}"), to: GITHUB.into() },
        AddressRewrite { from: "ada@*".into(), to: "github:ada".into() },
    ];
    let form =
        EditMirror { on: Some(true), words: Some(vec!["garden".into()]), rewrites: Some(rewrite), ..EditMirror::default() };
    change(&state, 1, &admin, &form).await.unwrap();

    let plan = dry_run(&state, &channel).await.unwrap();
    assert_eq!(plan.findings_total, 0, "{:?}", plan.findings);
    assert_eq!(plan.exempt, ["src/secrets_test.rs", "garden: NOTICE", "ada@*: NOTICE"]);
    assert!(plan.exempt_new);
    assert_eq!(plan.files, ["NOTICE", "src/main.rs", "src/secrets_test.rs"], "the file itself never goes out");
    publish(&state, &channel, true, Some(1)).await.unwrap();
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
    by_itself(&state, 1).await;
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
    by_itself(&state, 1).await;
    assert_eq!(run(&public, &["rev-parse", "dev"]), published);
    let said = read::<MirrorRun>(&state, &last_key(1)).await.unwrap().said;
    assert!(said.contains(".mirror-exempt") && said.contains("an admin"), "{said}");
    let plan = dry_run(&state, &channel).await.unwrap();
    assert_eq!((plan.exempt.as_slice(), plan.exempt_new), (&["src/".to_owned()][..], true));
    let cy = crate::auth::user_by_id(&state.db, users[2].id).await.unwrap().unwrap();
    assert!(publish(&state, &channel, access::may(&standing(&state, &cy).await, Act::AllowMirror, None), None).await.is_err());
    publish(&state, &channel, true, None).await.unwrap();
    assert_ne!(run(&public, &["rev-parse", "dev"]), published);
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&public);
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
            "INSERT INTO users (username, display_name, password_hash, role, is_agent, created_at)
             SELECT ?1, ?1, '!', 'member', 0, 0 WHERE NOT EXISTS (SELECT 1 FROM users WHERE username = ?1)",
            [username.clone()],
        )
        .await
        .unwrap();
        conn.execute("UPDATE users SET github_login = ?2, github_id = ?3 WHERE username = ?1", (username, login, id))
            .await
            .unwrap();
    }
    let repository = state.git.path_of(1);
    std::fs::remove_dir_all(&repository).unwrap();
    let source = given("POLYBIUS_MIRROR_REPOSITORY");
    run(&std::env::temp_dir(), &["clone", "--quiet", "--bare", &source, &repository.to_string_lossy()]);
    let text = std::fs::read_to_string(given("POLYBIUS_MIRROR_SETTINGS")).unwrap();
    let mut settings: MirrorSettings = serde_json::from_str(&text).unwrap();
    let public = remote(&data);
    settings.remote = public.to_string_lossy().into_owned();
    settings.on = false;
    write(&state, &settings_key(1), &settings).await.unwrap();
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
