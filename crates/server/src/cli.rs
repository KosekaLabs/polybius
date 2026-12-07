//! The command line. `polybius` runs the server; its commands work on the workspace: through the running server (a
//! socket in the program folder's `run/` that only the server's own user can open), or on the workspace directly when
//! the server is stopped, holding the workspace's lock so the two never meet.

use std::path::{Path, PathBuf};

use mabe::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

use polybius_protocol::{Id, Kind, Named, User};

use crate::{AppState, backups, db::RowIds, error::ApiError, layout::Layout};

pub(crate) const HELP: &str = "\
Polybius: a team's conversations, notes and files, on one server.

Usage: polybius [--data DIR] [COMMAND]

Commands:
  serve                        Runs the server (what `polybius` alone does).
  serve --inert [PORT]         Runs it for a rehearsal on a copy of the data: on the loopback's PORT (3600) alone,
                               answering and nothing else (no agent, backup, update, notification, publication...).
  link                         Puts the command line where every PATH finds it, sudo's too: /usr/local/bin/polybius,
                               a link to the installed binary that follows its updates (as root, once:
                               `sudo ~/.polybius/bin/polybius link`).
  tools                        Lists the tools that come with Polybius (Node, Wrangler, uv and Python, Rust and trunk,
                               Playwright, Claude Code, Codex and Antigravity once an agent works through one; ffmpeg
                               and Tailscale from the system), with the versions installed and the one in use.
  tools install NAME...|--all  Installs a tool's latest version (or NAME@VERSION) from its official source, checked
                               before anything of it is used, as Polybius's own user (never root), and makes it the
                               one in use.
  tools update [NAME...]       Installs the latest version of each tool installed (or those named) beside the one in
                               use, and makes it the one in use.
  tools check                  Runs each tool in use for its version, and says which fail.
  tools libraries              Lists the system's packages Playwright's browsers need that the system lacks (which
                               `sudo polybius install --tools` installs).
  install [--prefix DIR] [--no-system] [--dry-run] [--check] [--user NAME] [--tools]
          [--source URL|DIR | --binary FILE [--web DIR]]
                               Installs Polybius on the server, as root (`sudo polybius install`): its user, its six
                               folders (/opt/polybius, /etc/polybius, /var/lib/polybius, /var/cache/polybius,
                               /var/log/polybius, /run/polybius), its service, the system's packages, the tools and
                               the program (built from a source, given, or this binary). Run again, it repairs or
                               upgrades the system's part. --prefix: under a root of its own; --no-system: no user,
                               packages or service, as yourself; --dry-run: says each step; --check: says whether
                               all is as it should be; --tools: only the tools' system part.
  invite                       Prints a link that makes one account (valid a week), or brings someone who has one
                               into the workspace.
  admin                        Lists the admins: those with access to the server from the web app (its terminal,
                               updates, backups, address). There is always one at least.
  admin grant USERNAME         Makes a person an admin: as root only (`sudo polybius admin grant USERNAME`), never
                               from the web app.
  admin revoke USERNAME        Takes that back (never from the last admin), as root too.
  workspaces                   Lists the server's workspaces: each one's short name, name, heads and people.
  workspace create NAME        Makes a workspace called NAME; its short name in addresses follows its name (and
                               follows it as it is renamed). The first person invited into it
                               (`polybius invite --workspace SLUG`, its short name as it says) is its head.
  workspace                    Lists the workspace's heads, who run it. There is always one at least.
  workspace head USERNAME      Makes a person a head of the workspace (someone with an account in another
                               workspace joins it so).
  workspace unhead USERNAME    Takes that back (never from the last head).
  channels                     Lists the channels, with their identifiers.
  channel archive CHANNEL      Archives a channel (by identifier or name): it keeps everything, but everyone is taken
                               out of it and no one sees it listed. Who was in it is kept.
  channel unarchive CHANNEL    Brings an archived channel back, with only the first head in it, as its lead: the
                               others are invited back from its settings.
  channel delete CHANNEL [--yes]
                               Deletes a channel for good: its messages, files and repository (asked first, unless
                               --yes). The backups made before still hold it.
  import CHANNEL PATH          Brings a project into a channel (by identifier or name; a name no channel has makes the
                               channel): a git repository's folder or a bundle file (`git bundle create x.bundle
                               --all`), with its history and branches, or a plain folder's files. Imported again,
                               the channel's branches follow the project.
  backup                       Backs up the whole workspace now.
  backups                      Lists the backups, and where they go.
  backups folder DIR|none      Sets where backups go (none: no backups).
  backups keep N               Sets how many backups are kept.
  archive                      Says where the archive is: the folder files and folders taken out of the channels'
                               repositories are kept in.
  archive folder DIR|none      Sets where the archive is, a folder of Polybius's own (none: no archive).
  restore NAME|PATH            Puts a backup back in place of the workspace (the server stopped). What was there is
                               set aside in the workspace's folder first. A backup of the records alone (an update's
                               where backups go nowhere, or what a rollback set aside) puts back only those.
  recover [--as-is]            Finishes or undoes a rollback stopped in the middle, as the server's start would (the
                               server stopped); --as-is leaves one no start can end as it stands, its journal
                               removed and what it set aside put back where nothing stands, or drops the journal of
                               one taken to its end that a version from before journals ran on.
  transcription                Says whether voice messages are transcribed (Parakeet Redux, on the processor), and
                               where that stands.
  transcription on|off         Turns transcription on (the model downloaded if need be, and loaded) or off (it is let
                               go of).
  builds                       Lists the build folders Polybius cleans (the agent's and the updates'), what they
                               hold, and the last clean.
  builds clean [--dry-run]     Cleans them now: what was not used for a while, and what is over each folder's
                               limit, goes in whole pieces (--dry-run: only says what would go).
  port [N]                     Shows the address and its port, or moves Polybius to port N.
  export CHANNEL FILE          Writes a channel's repository, its branches and tags, to a git bundle.
  mirror                       Lists the channels whose code is published (to a public repository, without the
                               team's notes), and where each stands. Each is set in its channel's settings.
  mirror show CHANNEL          Says how a channel's code is published, and prints its deploy key's public half (to
                               add to the repository, with write access), made first if it has none; the workspace's
                               key's, for a channel that pushes with it.
  mirror dry-run CHANNEL       Says exactly what publishing now would push (the commits, the files at the tip) and
                               what the scan before any push finds. Nothing leaves the server.
  mirror publish CHANNEL [--confirm N]
                               Publishes it now (refused while it is off, or if the scan finds anything). The first
                               publication to a repository needs --confirm with the number of commits it pushes, as
                               the dry run says.
  mirror base [ADDRESS|none]   Says the workspace's base, or sets it: where its channels' repositories are on a git
                               host (git@example.com:acme/). Every channel is then published to the base followed by
                               its repository's name and .git (none: each has its whole address again). A channel
                               turned on whose repository changes with it is turned off, until it is turned on again
                               and its first publication there confirmed.
  mirror repository CHANNEL NAME
                               Names the channel's repository under the workspace's base (turned off if it changes).
  mirror host-key [LINE|none]  Says the host key the channels under the base trust, or sets it (a line of
                               known_hosts, for a host other than GitHub).
  mirror key [new]             Prints the workspace's key's public half, made first if it has none (new: made anew),
                               for an account on the host that may write to the workspace's repositories. The
                               channels under the base push with it.
  commits                      Lists the name and address each person's commits carry.
  commits USERNAME NAME ADDRESS
                               Sets them for a person (the name may be several words; the address comes last), as
                               root only (`sudo polybius commits ...`): what they would set in their own settings.
  keys                         Lists everyone's public signing keys: Polybius signs the commits it brings in from
                               an agent's work, each person's with their own key, the agent's own with its key.
  keys show USERNAME           Prints one person's or agent's public signing key (to add to GitHub as a signing
                               key), made first if they sign and have none yet.
  memory                       Says where each agent's memory comes from (Polybius's, or its own file), and how
                               much it keeps.
  memory import --agent USERNAME [--file PATH] [--dry-run]
                               Imports an agent's old memory file (its own, or the one set aside when it moved to
                               Polybius's memory; or PATH): one job of the agent, the file read only, sorting it
                               into proposals for the heads to accept in the settings (--dry-run: only says what it
                               would do).
  agent                        Says how the agent is set up, and whether it can work in repositories. Every agent
                               command is for the workspace's first agent (the configured one), or the agent
                               --agent HANDLE names.
  agent list                   Lists the workspace's agents.
  agent create HANDLE NAME [--harness ID]
                               Makes another agent in the workspace, with its own folders, memory, sessions and
                               rights (harnesses: claude-code, codex, antigravity, polybius).
  agent remove HANDLE --yes [--erase-memory]
                               Removes an agent made so (its messages stay; its memory is kept unless erased).
  agent model ID|default       Sets the agent's model: on Claude Code, one its account is offered (`agent` lists them).
  agent effort LEVEL|default   Sets how hard it thinks: low, medium, high, xhigh (extra) or max (Codex takes up to xhigh).
  agent sign-in                Signs an agent on Claude Code in to its own Claude account (once, in a terminal), so
                               it can work in the workspace's repositories, contained on the server (--agent HANDLE:
                               that agent; the settings do it too, Agents; an agent on Codex or Antigravity signs in
                               only there).
  update                       Checks Polybius's source for an update, and says what runs, what is out, and how the
                               last update went.
  update apply                 Gets the update (a signed release, or in developer mode a build on the server), then
                               installs it and restarts into it (the server running). Polybius never installs an
                               update by itself: it only says what is new.
  update source releases [--follow NAME] [--repository URL|default]
                               Polybius updates from its releases (the default): the newest release of the version
                               followed (v1; or one tag, v1-alameda.0, held), signed, downloaded for this machine,
                               nothing built. URL: another repository's releases on GitHub (default: the project's
                               own).
  update source local PATH|URL [BRANCH]
                               Developer mode: Polybius builds BRANCH (or a tag; else the version it runs) of a git
                               repository, a folder on the server or an address (https, ssh), on the server: each
                               new commit of it is an update.
  update follow NAME|default   Sets what is followed: a version (v1) or a tag (v1-alameda.0), and in developer mode
                               dev or another branch.
  update allow USERNAME        Lets a member, or an agent, update Polybius and roll it back (an admin always may;
                               the agent updates only for someone who may too).
  update deny USERNAME         Takes that back.
  rollback                     Puts the version before back, with the data as the last update's backup holds it,
                               and restarts into it. What was written since is set aside first, in a backup of its
                               own, and the rollback says what goes (from when, how many messages, tickets...).
  layout                       Says where the workspace's data and the program are kept.
  self-test                    Runs the agents' self-test: an agent's life through the code that runs it, with a
                               stand-in for its harness (no model). Every update runs it on the new version first.
  rehearse-migration           Starts this version on a copy of the installation's databases, never on the data
                               itself: it migrates and reads each through, then the copies go. Every update runs
                               it on the new version first.
  help                         Shows this.

The workspace is DIR, else POLYBIUS_DATA, else ~/polybius once installed (./data otherwise). With the server running,
the commands go through it. A server with several workspaces is told which one a workspace's command is for with
--workspace SLUG (invite, workspace, channels, channel, import, export, memory, agent, mirror); with one, it
is that one.
";

/// What a command answers: whether it worked, and what to say.
#[derive(Serialize, Deserialize)]
struct Answer {
    ok: bool,
    text: String,
}

/// The workspace's folder given (`--data DIR` or `--data=DIR`), and the words of the command.
fn parse(args: &[String]) -> Result<(Option<PathBuf>, Vec<String>)> {
    let mut data = None;
    let mut words = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--data" {
            let Some(dir) = args.next() else { bail!("--data needs a folder.") };
            data = Some(PathBuf::from(dir));
        } else if let Some(dir) = arg.strip_prefix("--data=") {
            data = Some(PathBuf::from(dir));
        } else {
            words.push(arg.clone());
        }
    }
    Ok((data, words))
}

/// Whether these arguments run the server.
pub fn serves(args: &[String]) -> bool {
    parse(args).is_ok_and(|(_, words)| words.first().is_none_or(|w| w == "serve"))
}

/// Runs what the arguments say.
pub async fn run(args: Vec<String>) -> Result<()> {
    let (data, words) = parse(&args)?;
    // (These three read no data folder: they answer whatever it holds.)
    match words.first().map(String::as_str) {
        Some("help" | "--help" | "-h") => {
            print!("{HELP}");
            return Ok(());
        }
        Some("version" | "--version" | "-V") => {
            println!("{}", crate::deploy::version());
            return Ok(());
        }
        Some("install") => {
            if let Err(e) = crate::install::run(&words[1..]) {
                bail!("{e}");
            }
            return Ok(());
        }
        Some("install-build") => {
            let [source] = &words[1..] else { bail!("`polybius install-build` takes the source.") };
            if let Err(e) = crate::install::build_first(source).await {
                bail!("{e}");
            }
            return Ok(());
        }
        Some("self-test") => {
            return match crate::selftest::run(|line| println!("{line}")).await {
                Ok(()) => {
                    println!("The agents' self-test passed.");
                    Ok(())
                }
                Err(problem) => bail!("The agents' self-test failed: {problem}"),
            };
        }
        _ => {}
    }
    let layout = Layout::from_folder(data);
    match words.first().map(String::as_str) {
        None | Some("serve") => {
            let inert = match &words[words.len().min(1)..] {
                [] => None,
                [flag] if flag == "--inert" => Some(3600),
                [flag, port] if flag == "--inert" => {
                    Some(port.parse::<u16>().ok().filter(|p| *p > 0).context("--inert takes a port on the loopback.")?)
                }
                _ => bail!("`polybius serve` takes --inert [PORT] at most."),
            };
            crate::serve(layout, inert).await
        }
        Some("restore") => restore(&layout, &words[1..]).await,
        Some("recover") => recover(&layout, &words[1..]),
        Some("rehearse-migration") => {
            // (A copy of data a rollback left half put back says nothing of the data: the next start makes it whole.
            // An update's own copies are its to judge: the version in place made them, and one from before journals,
            // brought back by a rollback, leaves its journal there for good, which the next version's start drops.)
            if words.get(1).is_none_or(|w| w != "--copies") && crate::rollback::journaled(layout.data()) {
                bail!(
                    "A rollback stopped in the middle is in {}: the next start finishes or undoes it (or `polybius \
                     recover`, the server stopped). Rehearse the migration once it has.",
                    layout.data().display()
                );
            }
            crate::migration_rehearsal::run(layout.data(), &layout.signing_keys(), &words[1..]).await
        }
        Some("link") => link(&words[1..]),
        Some("tools") => tools(&layout, &words[1..]).await,
        Some("agent") if words.get(1).is_some_and(|w| w == "sign-in") => agent_sign_in(&layout, &words[2..]).await,
        Some(_) => {
            // (Which workspace, said apart from the command's own words while they are read here, then passed on.)
            let mut named = None;
            let mut words: Vec<String> = {
                let mut kept = Vec::new();
                let mut all = words.into_iter();
                while let Some(word) = all.next() {
                    match word.strip_prefix("--workspace") {
                        Some("") => named = Some(all.next().unwrap_or_default()),
                        Some(rest) if rest.starts_with('=') => named = Some(rest[1..].to_owned()),
                        _ => kept.push(word),
                    }
                }
                kept
            };
            // A path is the command line's, not the server's (which runs elsewhere, in another folder).
            // Deleting a channel is for good: it is asked here first, unless `--yes` says so.
            if let [command, verb, named] = words.as_slice()
                && command == "channel"
                && verb == "delete"
                && named != "--yes"
            {
                if !confirmed_delete(named)? {
                    bail!("Nothing was deleted.");
                }
                words.push("--yes".to_owned());
            }
            // (A memory file to import, likewise.)
            if words.first().is_some_and(|w| w == "memory")
                && let Some(at) = words.iter().position(|w| w == "--file")
                && let Some(path) = words.get_mut(at + 1)
            {
                *path = std::path::absolute(&*path).context(format!("Could not find {path}."))?.to_string_lossy().into_owned();
            }
            let takes_path = matches!(words.first().map(String::as_str), Some("import" | "export"));
            if takes_path && let Some(path) = words.get_mut(2) {
                *path = std::path::absolute(&*path).context(format!("Could not find {path}."))?.to_string_lossy().into_owned();
            }
            // A source given as a folder here (not an address) is the command line's too.
            if let [command, verb, kind, source, ..] = words.as_mut_slice()
                && command == "update"
                && verb == "source"
                && kind == "local"
                && !source.contains(':')
                && !source.starts_with('/')
            {
                *source =
                    std::path::absolute(&*source).context(format!("Could not find {source}."))?.to_string_lossy().into_owned();
            }
            if let Some(slug) = named {
                words.push(format!("--workspace={slug}"));
            }
            // Making an admin, or unmaking one, takes root on the server (`sudo`): the server is asked as root, then
            // the command line goes on as the data folder's owner, so nothing it writes belongs to root. Through the
            // launcher (see `launcher`), root asked and handed its proof: the socket it connected as root, or the
            // root-only proof file it opened, the server being stopped.
            // SAFETY: geteuid has no preconditions and cannot fail.
            let euid_root = unsafe { libc::geteuid() } == 0;
            let proof = crate::launcher::handed(&layout.command_socket(), &layout.config().join(crate::launcher::PROOF));
            let root = euid_root || proof.is_some();
            if !root
                && words.first().is_some_and(|w| w == "admin")
                && let Some(verb) = words.get(1).filter(|v| *v == "grant" || *v == "revoke")
            {
                bail!("Making an admin, or unmaking one, takes root on the server: sudo polybius admin {verb} USERNAME");
            }
            if !root && words.first().is_some_and(|w| w == "commits") && words.len() > 1 {
                bail!(
                    "Setting the name and address on someone's commits takes root on the server: sudo polybius commits \
                       USERNAME NAME ADDRESS"
                );
            }
            let asked = if root {
                let stream = match proof {
                    Some(crate::launcher::Proof::Socket(stream)) => {
                        stream.set_nonblocking(true).context("Could not use the server's socket.")?;
                        tokio::net::UnixStream::from_std(stream).ok()
                    }
                    Some(crate::launcher::Proof::File) => None,
                    None => crate::sockets::connect(&layout.command_socket()).await.ok(),
                };
                if euid_root {
                    become_owner(&layout)?;
                }
                match stream {
                    Some(stream) => Some(ask_on(stream, &words).await?),
                    None => None,
                }
            } else {
                ask_server(&layout, &words).await?
            };
            let answer = match asked {
                Some(answer) => answer,
                None => run_directly(&layout, &words, root).await?,
            };
            if answer.ok {
                println!("{}", answer.text.trim_end());
                Ok(())
            } else {
                bail!("{}", answer.text.trim_end())
            }
        }
    }
}

/// Asks in the terminal whether to delete the channel `named` for good: its name typed again says yes.
fn confirmed_delete(named: &str) -> Result<bool> {
    use std::io::Write;
    print!(
        "This deletes {named} for good: its messages, files and repository (the backups made before still hold it). \
         Type its name again to go on: "
    );
    std::io::stdout().flush().context("Could not ask in the terminal.")?;
    let mut typed = String::new();
    std::io::stdin().read_line(&mut typed).context("Could not read the answer.")?;
    Ok(typed.trim() == named)
}

/// Asks the running server to do the command; none if no server is running on the workspace.
async fn ask_server(layout: &Layout, words: &[String]) -> Result<Option<Answer>> {
    let Ok(stream) = crate::sockets::connect(&layout.command_socket()).await else { return Ok(None) };
    ask_on(stream, words).await.map(Some)
}

/// Asks the server, through `stream` (its socket), to do the command.
async fn ask_on(mut stream: tokio::net::UnixStream, words: &[String]) -> Result<Answer> {
    let mut request = serde_json::to_vec(words).context("Could not write the command.")?;
    request.push(b'\n');
    stream.write_all(&request).await.context("Could not reach the server.")?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).await.context("The server did not answer.")?;
    serde_json::from_str(&line).context("The server's answer could not be read.")
}

/// Run as root: goes on as the owner of the data folder (its user and group, and none other), as the server runs.
fn become_owner(layout: &Layout) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let root = layout.root();
    let owner = std::fs::metadata(root).context(format!("Could not find {}.", root.display()))?;
    let (uid, gid) = (owner.uid(), owner.gid());
    if uid == 0 {
        bail!("{} belongs to root: Polybius runs as another user, who should own it.", root.display());
    }
    // SAFETY: plain calls that change this process's own user and groups, with no pointer but the empty list's.
    let done = unsafe { libc::setgroups(0, std::ptr::null()) == 0 && libc::setgid(gid) == 0 && libc::setuid(uid) == 0 };
    // SAFETY: as above.
    if !done || unsafe { libc::geteuid() } != uid {
        bail!("Could not become the owner of {}: {}", root.display(), std::io::Error::last_os_error());
    }
    Ok(())
}

/// Does the command on the workspace itself (no server running), holding its lock; `root`: the command line was run
/// as root (and now runs as the data folder's owner).
async fn run_directly(layout: &Layout, words: &[String], root: bool) -> Result<Answer> {
    if !layout.database().is_file() {
        bail!("There is no workspace in {} (start the server once to make it, or give --data).", layout.root().display());
    }
    let _lock = crate::lock_workspace(layout)?;
    // (As the server does as it starts: a rollback stopped in the middle is finished or undone first, or nothing opens.)
    match crate::deploy::recover_data(layout, crate::rollback::By::Command) {
        Ok(Some(said)) => eprintln!("{said}"),
        Ok(None) => {}
        Err(problem) => bail!("{problem} {WAY_OUT}"),
    }
    let state = crate::open_workspace(layout.clone()).await?;
    // (Every workspace of the installation, so `--workspace` finds its own.)
    crate::workspaces::open_others(&state.install(), &state.layout).await;
    // (As the server does as it starts: each workspace's instructions that follow Polybius's default rules get this
    // version's, see `conduct`.)
    crate::conduct::settle(&state.install()).await;
    Ok(match execute_as(&state, words, false, root).await {
        Ok(text) => Answer { ok: true, text },
        Err(text) => Answer { ok: false, text },
    })
}

/// Opens the control socket, for the commands run while the server is: only the server's user can open it.
pub fn listen(state: AppState) {
    use std::os::unix::fs::PermissionsExt;
    let path = state.layout.command_socket();
    let _ = std::fs::remove_file(&path);
    let listener = match crate::sockets::bind(&path) {
        Ok(listener) => listener,
        Err(e) => {
            tracing::error!("The command line cannot reach the server (no socket at {}): {e}", path.display());
            return;
        }
    };
    if let Err(e) = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)) {
        tracing::error!("The command line's socket could not be made private: {e}");
        let _ = std::fs::remove_file(&path);
        return;
    }
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else { continue };
            // SAFETY: geteuid has no preconditions and cannot fail.
            let me = unsafe { libc::geteuid() };
            // (The server's own user, or root: `sudo polybius admin grant`.)
            let Some(uid) = stream.peer_cred().map(|c| c.uid()).ok().filter(|uid| *uid == me || *uid == 0) else {
                continue;
            };
            let state = state.clone();
            tokio::spawn(async move {
                if let Err(e) = answer(state, stream, uid == 0).await {
                    tracing::warn!("A command from the command line failed: {e}");
                }
            });
        }
    });
}

/// Reads one command from the socket, does it (to its end, even if the command line goes) and answers; `root`: it
/// came from root.
async fn answer(state: AppState, stream: tokio::net::UnixStream, root: bool) -> std::io::Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut line = String::new();
    BufReader::new(reader.take(64 * 1024)).read_line(&mut line).await?;
    let answer = match serde_json::from_str::<Vec<String>>(&line) {
        Ok(words) => {
            let done = tokio::spawn(async move { execute_as(&state, &words, true, root).await }).await;
            match done {
                Ok(Ok(text)) => Answer { ok: true, text },
                Ok(Err(text)) => Answer { ok: false, text },
                Err(_) => Answer { ok: false, text: ApiError::Internal.to_string() },
            }
        }
        Err(_) => Answer { ok: false, text: "That command could not be read.".into() },
    };
    let mut out = serde_json::to_vec(&answer).unwrap_or_default();
    out.push(b'\n');
    writer.write_all(&out).await
}

/// Removes the control socket when the server stops.
pub fn forget_socket(state: &AppState) {
    let _ = std::fs::remove_file(state.layout.command_socket());
}

/// The workspace's first head, as whom the command line acts in the workspace (the server's holder stands for its
/// heads).
async fn first_head(state: &AppState) -> std::result::Result<User, String> {
    crate::access::first_head(&state.db)
        .await
        .map_err(said)?
        .ok_or_else(|| "The workspace has no head yet: make the first account with `polybius invite`.".into())
}

/// The server's first admin, as whom the command line acts on the server (the server's holder stands for its admins).
async fn first_admin(state: &AppState) -> std::result::Result<User, String> {
    crate::access::admins(&state.db)
        .await
        .map_err(said)?
        .into_iter()
        .next()
        .ok_or_else(|| "The server has no admin yet: make the first account with `polybius invite`.".into())
}

/// People, as the command line lists them: `Ada (@ada), Bo (@bo)`.
fn listed(people: &[User]) -> String {
    people.iter().map(|u| format!("{} (@{})", u.display_name, u.username)).collect::<Vec<_>>().join(", ")
}

/// An error, as the command line says it.
fn said(error: ApiError) -> String {
    error.to_string()
}

/// A size in bytes, in words (as the app writes them).
pub(crate) fn size(bytes: i64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let b = bytes as f64;
    match b {
        _ if b < 1024.0 => format!("{bytes} B"),
        _ if b < 1024.0 * 1024.0 => format!("{:.0} KB", b / 1024.0),
        _ if b < 1024.0 * 1024.0 * 1024.0 => format!("{:.1} MB", b / 1024.0 / 1024.0),
        _ => format!("{:.1} GB", b / 1024.0 / 1024.0 / 1024.0),
    }
}

/// `polybius memory`: where each agent's memory comes from, and how much it keeps.
async fn memory_summary(state: &AppState) -> std::result::Result<String, String> {
    let agents: Vec<User> = crate::auth::all_users(&state.db).await.map_err(said)?.into_iter().filter(|u| u.is_agent).collect();
    if agents.is_empty() {
        return Ok("No agent yet.".into());
    }
    let mut lines = Vec::new();
    for agent in agents {
        let memories = crate::memory::of_agent(&state.db, agent.id).await.map_err(said)?;
        let count = |status: polybius_protocol::memory::MemoryStatus| memories.iter().filter(|m| m.status == status).count();
        let from = if crate::memory::session::polybius(state, agent.id).await { "Polybius's memory" } else { "its own file" };
        lines.push(format!(
            "{} (@{}): {from}; {} memories kept, {} proposed.",
            agent.display_name,
            agent.username,
            count(polybius_protocol::memory::MemoryStatus::Active),
            count(polybius_protocol::memory::MemoryStatus::Proposed)
        ));
    }
    Ok(lines.join("\n"))
}

/// `polybius memory import --agent USERNAME [--file PATH] [--dry-run]`: imports an agent's old memory file, as the first
/// head (see `memory::import`). It runs in the server, which must be running (`serving`), unless it is only a dry run.
async fn memory_import(state: &AppState, rest: &[&str], serving: bool) -> std::result::Result<String, String> {
    let usage = || "Usage: polybius memory import --agent USERNAME [--file PATH] [--dry-run]".to_owned();
    let (mut agent, mut file, mut dry_run) = (None, None, false);
    let mut words = rest.iter();
    while let Some(word) = words.next() {
        match *word {
            "--agent" => agent = Some(words.next().ok_or_else(usage)?.trim_start_matches('@')),
            "--file" => file = Some(PathBuf::from(words.next().ok_or_else(usage)?)),
            "--dry-run" => dry_run = true,
            _ => return Err(usage()),
        }
    }
    let username = agent.ok_or_else(usage)?;
    let users = crate::auth::all_users(&state.db).await.map_err(said)?;
    let agent = users
        .into_iter()
        .find(|u| u.is_agent && u.username.eq_ignore_ascii_case(username))
        .ok_or_else(|| format!("No agent here is called @{username}."))?;
    let by = first_head(state).await?;
    if !serving && !dry_run {
        return Err("The import runs in the server: start it first.".into());
    }
    crate::memory::import::start(state, &agent, &by, file, dry_run).await
}

/// The commands that act in one workspace (the others are the server's): told which with `--workspace` when the server
/// has several.
const IN_A_WORKSPACE: &[&str] =
    &["invite", "workspace", "channels", "channel", "import", "export", "memory", "agent", "mirror"];

/// The workspace a command is for, and its words without `--workspace SLUG`: the one named, else the only one (a
/// command of the server's acts as the installation's first workspace's).
fn workspace_for(state: &AppState, words: &[String]) -> std::result::Result<(AppState, Vec<String>), String> {
    let mut named = None;
    let mut kept = Vec::new();
    let mut words = words.iter();
    while let Some(word) = words.next() {
        if word == "--workspace" {
            named =
                Some(words.next().ok_or("--workspace needs a workspace's short name (see `polybius workspaces`).")?.clone());
        } else if let Some(slug) = word.strip_prefix("--workspace=") {
            named = Some(slug.to_owned());
        } else {
            kept.push(word.clone());
        }
    }
    let creates = matches!(kept.as_slice(), [command, verb, ..] if command == "workspace" && verb == "create");
    match named {
        Some(slug) => {
            let slug = slug.trim().trim_start_matches('@').to_lowercase();
            let found = state
                .install()
                .by_slug(&slug)
                .ok_or_else(|| format!("No workspace here is called {slug} (see `polybius workspaces`)."))?;
            Ok((found, kept))
        }
        None if !creates
            && state.install().all().len() > 1
            && kept.first().is_some_and(|command| IN_A_WORKSPACE.contains(&command.as_str())) =>
        {
            Err("This server has several workspaces: say which with --workspace SLUG (see `polybius workspaces`).".into())
        }
        None => Ok((state.install().first().unwrap_or_else(|| state.clone()), kept)),
    }
}

/// How `polybius update source` is said.
const SOURCE_USAGE: &str = "polybius update source releases [--follow NAME] [--repository URL|default], or polybius \
                            update source local PATH|URL [BRANCH]";

/// Does a command (not `serve`, `help` or `restore`), through the server (`serving`) or on the workspace directly, in
/// the workspace it is for (see `workspace_for`).
async fn execute(state: &AppState, words: &[String], serving: bool) -> std::result::Result<String, String> {
    execute_as(state, words, serving, false).await
}

/// `execute`, `root` if the command line was run as root (which making an admin takes).
async fn execute_as(state: &AppState, words: &[String], serving: bool, root: bool) -> std::result::Result<String, String> {
    let (state, words) = workspace_for(state, words)?;
    execute_in(&state, &words, serving, root).await
}

/// `execute_as`, in the workspace `state`.
async fn execute_in(state: &AppState, words: &[String], serving: bool, root: bool) -> std::result::Result<String, String> {
    if words.first().is_some_and(|w| w == "agent") {
        return agent_command(state, &words[1..]).await;
    }
    let rest: Vec<&str> = words.iter().skip(1).map(String::as_str).collect();
    match (words.first().map(String::as_str).unwrap_or_default(), rest.as_slice()) {
        ("invite", []) => {
            let url = crate::address::url_in(&state.accounts).await.map_err(said)?;
            let first = crate::auth::is_empty(&state.accounts).await.map_err(said)?;
            let heads = crate::access::heads(&state.db).await.map_err(said)?;
            let invite = crate::auth::create_invite(state, heads.first().map(|h| h.id)).await.map_err(said)?;
            let link = format!("{url}/?invite={}", invite.token);
            Ok(if first {
                format!("{link}\nIt makes the first account: the workspace's head, and an admin.")
            } else if heads.is_empty() {
                format!("{link}\nIt makes the workspace's first person its head (someone with an account joins with it).")
            } else {
                link
            })
        }
        ("workspaces", []) => {
            let mut lines = Vec::new();
            for row in crate::accounts::workspaces(&state.accounts).await.map_err(said)? {
                let Some(workspace) = state.install().by_id(row.id) else {
                    lines.push(format!("{}  {}  (not served)", row.slug, row.name));
                    continue;
                };
                let name = crate::space::space(&workspace.db).await.map_err(said)?.name;
                let heads = crate::access::heads(&workspace.db).await.map_err(said)?;
                let people = crate::auth::all_users(&workspace.db).await.map_err(said)?.iter().filter(|u| !u.is_agent).count();
                let heads = if heads.is_empty() { "no head yet".to_owned() } else { format!("heads: {}", listed(&heads)) };
                let people = if people == 1 { "1 person".to_owned() } else { format!("{people} people") };
                lines.push(format!("{}  {name}  ({heads}; {people})", row.slug));
            }
            Ok(lines.join("\n"))
        }
        ("workspace", ["create", name @ ..]) if !name.is_empty() => {
            let name = name.join(" ");
            let made = crate::workspaces::create(&state.install(), None, &name).await.map_err(said)?;
            Ok(format!(
                "Made the workspace {} ({name}). Invite its first person, its head, with `polybius invite --workspace {}`.",
                made.workspace.slug(),
                made.workspace.slug()
            ))
        }
        ("admin", []) => {
            let admins = crate::access::admins(&state.db).await.map_err(said)?;
            Ok(if admins.is_empty() {
                "No one is an admin yet: the first account made with `polybius invite` is one.".into()
            } else {
                format!("Admins: {}.", listed(&admins))
            })
        }
        ("admin", [verb @ ("grant" | "revoke"), username]) => {
            if !root {
                return Err(format!(
                    "Making an admin, or unmaking one, takes root on the server: sudo polybius admin {verb} {username}"
                ));
            }
            let person = crate::access::person_named(state, username).await.map_err(said)?;
            let on = *verb == "grant";
            crate::access::set_admin(state, &person, on, None).await.map_err(said)?;
            let now = if on { "is an admin now" } else { "is no longer an admin" };
            Ok(format!("{} (@{}) {now}.", person.display_name, person.username))
        }
        ("admin", ["transfer", _]) => Err("There may be several admins now: make the new one with `sudo polybius admin \
                                           grant USERNAME`, then `sudo polybius admin revoke USERNAME` for the one \
                                           before, if you want."
            .into()),
        ("workspace", []) => {
            let heads = crate::access::heads(&state.db).await.map_err(said)?;
            Ok(if heads.is_empty() {
                "The workspace has no head yet: the first account made with `polybius invite` is one.".into()
            } else {
                format!("Heads: {}.", listed(&heads))
            })
        }
        ("workspace", [verb @ ("head" | "unhead"), username]) => {
            let person = crate::access::person_named(state, username).await.map_err(said)?;
            let on = *verb == "head";
            // (Someone with an account, not in this workspace: they join it as a head.)
            let member = crate::auth::user_by_id(&state.db, person.id).await.map_err(said)?.is_some();
            if on && !member {
                crate::workspaces::join(state, person.id, polybius_protocol::Role::Head).await.map_err(said)?;
                return Ok(format!("{} (@{}) joined the workspace, as a head.", person.display_name, person.username));
            }
            crate::access::set_head(state, &person, on).await.map_err(said)?;
            let now = if on { "is a head of the workspace now" } else { "is no longer a head of the workspace" };
            Ok(format!("{} (@{}) {now}.", person.display_name, person.username))
        }
        ("memory", []) => memory_summary(state).await,
        ("memory", ["import", rest @ ..]) => memory_import(state, rest, serving).await,
        ("mirror", [] | ["list"]) => crate::mirror::listing(state).await,
        ("mirror", ["show", channel]) => {
            let (id, _) = channel_for(state, None, channel).await?;
            crate::mirror::shown(state, id).await
        }
        ("mirror", ["dry-run", channel]) => {
            let (id, _) = channel_for(state, None, channel).await?;
            crate::mirror::dry_run_words(state, id).await
        }
        ("mirror", ["publish", channel]) => {
            let (id, _) = channel_for(state, None, channel).await?;
            crate::mirror::publish_words(state, id, None).await
        }
        ("mirror", ["publish", channel, "--confirm", count] | ["publish", "--confirm", count, channel]) => {
            let count = count.parse::<u64>().map_err(|_| format!("{count} is not a number of commits."))?;
            let (id, _) = channel_for(state, None, channel).await?;
            crate::mirror::publish_words(state, id, Some(count)).await
        }
        ("mirror", ["repository", channel, name]) => {
            let (id, _) = channel_for(state, None, channel).await?;
            crate::mirror::repository_words(state, id, name).await
        }
        ("mirror", ["base"]) => crate::mirror::base_words(state, None).await,
        ("mirror", ["base", address]) => crate::mirror::base_words(state, Some(address)).await,
        ("mirror", ["host-key"]) => crate::mirror::base_host_key_words(state, None).await,
        ("mirror", ["host-key", line @ ..]) => crate::mirror::base_host_key_words(state, Some(&line.join(" "))).await,
        ("mirror", ["key"]) => crate::mirror::key_words(state, false).await,
        ("mirror", ["key", "new"]) => crate::mirror::key_words(state, true).await,
        ("commits", []) => crate::signing::identities(state).await,
        ("commits", [username, rest @ ..]) => {
            if !root {
                return Err("Setting the name and address on someone's commits takes root on the server: sudo polybius \
                            commits USERNAME NAME ADDRESS"
                    .into());
            }
            match rest {
                [name @ .., address] if !name.is_empty() => {
                    crate::signing::set_identity(state, username, &name.join(" "), address).await
                }
                _ => Err("Give the name, then the address: polybius commits USERNAME NAME ADDRESS".into()),
            }
        }
        ("keys", []) => crate::signing::listing(state).await,
        ("keys", ["show", username]) => crate::signing::shown(state, username).await,
        ("channels", []) => {
            let conn = state.db.conn().await;
            let mut rows = conn
                .query(
                    "SELECT c.id, c.name, (SELECT COUNT(*) FROM members m WHERE m.channel_id = c.id), c.archived_at
                     FROM channels c WHERE c.kind = 'channel' ORDER BY c.created_at, c.id",
                    (),
                )
                .await
                .map_err(|e| e.to_string())?;
            let mut lines = Vec::new();
            while let Some(row) = rows.next().await.map_err(|e| e.to_string())? {
                let (id, name, members, archived): (String, String, i64, Option<i64>) = (
                    row.get(0).map_err(|e| e.to_string())?,
                    row.get(1).map_err(|e| e.to_string())?,
                    row.get(2).map_err(|e| e.to_string())?,
                    row.get(3).map_err(|e| e.to_string())?,
                );
                let people = match (archived, members) {
                    (Some(_), _) => "archived".to_owned(),
                    (None, 1) => "1 member".to_owned(),
                    (None, n) => format!("{n} members"),
                };
                lines.push(format!("{id}  {name}  ({people})"));
            }
            Ok(if lines.is_empty() { "No channel yet.".into() } else { lines.join("\n") })
        }
        ("channel", ["archive", channel]) => {
            let who = first_head(state).await?;
            let (id, _) = channel_for(state, None, channel).await?;
            let archived = crate::archive::archive(state, &who, id).await.map_err(said)?;
            Ok(format!(
                "Archived {}: everyone is out of it, and it keeps everything. `polybius channel unarchive {}` brings it back.",
                archived.name, archived.name
            ))
        }
        ("channel", ["unarchive", channel]) => {
            let who = first_head(state).await?;
            let (id, _) = channel_for(state, None, channel).await?;
            let former = crate::chat::channel_by_id(&state.db, id).await.map_err(said)?.and_then(|c| c.archived_at);
            let back = crate::archive::unarchive(state, &who, id, &[]).await.map_err(said)?;
            let users = crate::auth::all_users(&state.db).await.map_err(said)?;
            let named = |ids: Vec<Id>| -> Vec<String> {
                users.iter().filter(|u| ids.contains(&u.id) && u.id != who.id).map(|u| format!("@{}", u.username)).collect()
            };
            let former = crate::archive::former_members(&state.db, id, former.unwrap_or_default()).await.map_err(said)?;
            let others = named(former.iter().map(|f| f.user_id).collect());
            let invite = if others.is_empty() {
                String::new()
            } else {
                format!(" Invite back from its settings whom you want of those who were in it: {}.", others.join(", "))
            };
            Ok(format!("Brought back {}, with only {} in it.{invite}", back.name, who.display_name))
        }
        ("channel", ["delete", channel, "--yes"] | ["delete", "--yes", channel]) => {
            let who = first_head(state).await?;
            let (id, _) = channel_for(state, None, channel).await?;
            let deleted = crate::archive::delete(state, &who, id).await.map_err(said)?;
            Ok(format!(
                "Deleted {}: its messages, files and repository are gone. The backups made before still hold it.",
                deleted.name
            ))
        }
        ("channel", ["delete", _]) => Err("Deleting a channel is for good: add --yes to do it without being asked.".into()),
        ("export", [channel, path]) => {
            let (id, _) = channel_for(state, None, channel).await?;
            let repo = state.git.path_of(id);
            let written = state.git.run(&repo, &["bundle", "create", path, "--all"], None, 4096).await.map_err(said)?;
            if !written.ok {
                return Err(format!("The bundle could not be written: {}", written.stderr.trim()));
            }
            Ok(format!("Wrote {path}: the repository of {channel}, its branches and tags."))
        }
        ("import", [channel, path]) => {
            // (Checked before a channel is made for it.)
            if !Path::new(path).exists() {
                return Err(format!("There is nothing at {path}."));
            }
            let who = first_head(state).await?;
            let (id, made) = channel_for(state, Some(&who), channel).await?;
            let said_back = crate::repos::import_local(state, id, Path::new(path), &who).await.map_err(said)?;
            Ok(if made { format!("Made the channel {channel} ({id}).\n{said_back}") } else { said_back })
        }
        ("backup", []) => {
            let folder = backups::folder(state)
                .await
                .map_err(said)?
                .ok_or("Backups go nowhere yet: choose a folder with `polybius backups folder DIR`.")?;
            let backup = backups::make(state, &folder).await.map_err(said)?;
            Ok(format!("Backed up the workspace into {} ({}).", folder.join(&backup.name).display(), size(backup.size)))
        }
        ("backups", []) => {
            let Some(folder) = backups::folder(state).await.map_err(said)? else {
                return Ok("Backups go nowhere yet: choose a folder with `polybius backups folder DIR`.".into());
            };
            let (keep, list) = backups::kept(state).await.map_err(said)?;
            let mut lines = vec![format!("Backups go to {}, once a day; the last {keep} are kept.", folder.display())];
            if list.is_empty() {
                lines.push("None yet.".into());
            }
            for backup in list {
                lines.push(format!("  {}  {:>9}  {}", backup.name, size(backup.size), backups::age(backup.made_at)));
            }
            Ok(lines.join("\n"))
        }
        ("backups", ["folder", dir]) => {
            let dir = if dir.eq_ignore_ascii_case("none") { "" } else { dir };
            match backups::set(state, Some(dir), None).await.map_err(said)? {
                Some(folder) => Ok(format!("Backups go to {} from now on.", folder.display())),
                None => Ok("No more backups.".into()),
            }
        }
        ("archive", []) => match crate::archiving::folder(state).await.map_err(said)? {
            Some(folder) => Ok(format!("The archive is in {}.", folder.display())),
            None => Ok("There is no archive yet: choose its folder with `polybius archive folder DIR`.".into()),
        },
        ("archive", ["folder", dir]) => {
            let dir = if dir.eq_ignore_ascii_case("none") { "" } else { dir };
            let now = crate::archiving::set(state, dir).await.map_err(said)?;
            crate::space::updated(state).await.map_err(said)?;
            match now {
                Some(folder) => Ok(format!("The archive is in {} from now on.", folder.display())),
                None => Ok("No more archive: nothing can be archived until a folder is chosen.".into()),
            }
        }
        ("backups", ["keep", count]) => {
            let count: i64 = count.parse().map_err(|_| "Keep a number of backups (1 to 365).")?;
            backups::set(state, None, Some(count)).await.map_err(said)?;
            Ok(format!("The last {count} backups are kept."))
        }
        ("layout", []) => Ok(crate::layout::described(&state.layout)),
        ("transcription", rest) => crate::transcribe::command(state, rest).await,
        ("builds", []) => crate::builds::described(state).await.map_err(said),
        ("builds", ["clean"]) => {
            crate::builds::clean(state, true, false).await.map(|r| crate::builds::report_in_words(&r)).map_err(|r| r.said())
        }
        ("builds", ["clean", "--dry-run"] | ["--dry-run", "clean"]) => {
            crate::builds::clean(state, true, true).await.map(|r| crate::builds::report_in_words(&r)).map_err(|r| r.said())
        }
        ("port", []) => {
            let url = crate::address::url_in(&state.accounts).await.map_err(said)?;
            let port = crate::address::port_in(&state.accounts).await.map_err(said)?;
            let how = if crate::address::through_tailscale() { "served by Tailscale" } else { "Polybius listens on it" };
            Ok(format!("{url}\nPort {port} ({how})."))
        }
        ("port", [port]) => {
            let port: u16 = port.parse().map_err(|_| "A port is a number from 1 to 65535.")?;
            let url = crate::address::change(state, port).await.map_err(said)?;
            let later = !serving && !crate::address::through_tailscale();
            Ok(if later {
                format!("Polybius will be at {url} when the server starts.")
            } else {
                format!("Polybius is at {url}.")
            })
        }
        ("update", []) => {
            crate::updates::check(state).await;
            crate::updates::described(state).await.map_err(said)
        }
        ("update", ["apply"]) => {
            if !serving {
                return Err("The server is not running: an update installs into it and restarts it, so start it first.".into());
            }
            let who = first_admin(state).await?;
            let commit = crate::updates::apply(state, &who, None, None).await.map_err(said)?;
            let place = crate::updates::place(state).await.map_err(said)?;
            let version = crate::deploy::named(Some(&place.follow.name()), &commit);
            Ok(match place.mode {
                polybius_protocol::UpdateMode::Releases => format!(
                    "Updating to {version}: it downloads the release and checks its signature, then Polybius restarts \
                     into it. `polybius update` follows it."
                ),
                polybius_protocol::UpdateMode::Developer => format!(
                    "Updating to {version}: it builds on the server, then Polybius restarts into it. `polybius update` \
                     follows it."
                ),
            })
        }
        ("update", ["source", "releases", options @ ..]) => {
            let mut form = polybius_protocol::EditUpdates {
                mode: Some(polybius_protocol::UpdateMode::Releases),
                follows: Some(String::new()),
                ..Default::default()
            };
            let mut given = options.iter();
            while let Some(option) = given.next() {
                let value = given.next().filter(|v| !v.starts_with("--"));
                match (*option, value) {
                    ("--follow", Some(name)) => form.follows = Some(if *name == "default" { "" } else { name }.to_owned()),
                    ("--repository", Some(url)) => form.releases = Some(if *url == "default" { "" } else { url }.to_owned()),
                    _ => return Err(SOURCE_USAGE.into()),
                }
            }
            crate::updates::choose(state, None, &form).await.map_err(said)?;
            let place = crate::updates::place(state).await.map_err(said)?;
            Ok(format!("Polybius installs the releases of {}, following {}.", place.source, place.follow.name()))
        }
        ("update", ["source", "local", source, branch @ ..]) if branch.len() <= 1 => {
            let form = polybius_protocol::EditUpdates {
                mode: Some(polybius_protocol::UpdateMode::Developer),
                source: Some((*source).to_owned()),
                follows: Some(branch.first().map(|b| (*b).to_owned()).unwrap_or_default()),
                ..Default::default()
            };
            crate::updates::choose(state, None, &form).await.map_err(said)?;
            let place = crate::updates::place(state).await.map_err(said)?;
            Ok(format!("Polybius is in developer mode: it builds {} of {}.", place.follow.name(), place.source))
        }
        ("update", ["source", ..]) => Err(SOURCE_USAGE.into()),
        ("update", ["follow", name]) => {
            let name = if *name == "default" { "" } else { name };
            let form = polybius_protocol::EditUpdates { follows: Some(name.to_owned()), ..Default::default() };
            crate::updates::choose(state, None, &form).await.map_err(said)?;
            let follows = crate::updates::follows(state).await.map_err(said)?.name();
            Ok(format!("Polybius follows {follows}{}.", if name.is_empty() { ", the default" } else { "" }))
        }
        // (Commands of before, when updates could be installed by themselves: said so.)
        ("update", ["auto" | "every", ..]) => Err("Polybius no longer installs updates by itself, and checks as often as \
                                                  where it comes from calls for: there is nothing to turn on or set. \
                                                  An update is applied with polybius update apply."
            .into()),
        ("update", [verb @ ("allow" | "deny"), username]) => {
            let name = username.trim_start_matches('@').to_lowercase();
            let party = crate::auth::user_where(&state.db, "username = ?1", name.as_str())
                .await
                .map_err(said)?
                .ok_or_else(|| format!("No one in the workspace is called @{name}."))?;
            let on = *verb == "allow";
            let party = crate::updates::grant(state, party.id, on, None).await.map_err(said)?;
            Ok(if on {
                format!("{} (@{}) may update Polybius now.", party.display_name, party.username)
            } else {
                format!("{} (@{}) may no longer update Polybius.", party.display_name, party.username)
            })
        }
        ("rollback", []) => {
            if !serving {
                return Err("The server is not running: start it, then roll back.".into());
            }
            let who = first_admin(state).await?;
            crate::updates::roll_back(state, &who).await.map_err(said)
        }
        // `deploy` was the name of `update` before: kept for a while, saying so.
        ("deploy", rest) => {
            let now: Vec<String> = match rest {
                [] => vec!["update".into(), "apply".into()],
                ["status"] => vec!["update".into()],
                ["rollback"] => vec!["rollback".into()],
                [verb @ ("allow" | "deny"), username] => vec!["update".into(), (*verb).into(), (*username).into()],
                ["channel" | "branch", ..] => {
                    return Err("Polybius no longer deploys from a channel: it installs its releases, or in developer \
                                mode builds a git repository. Set it with `polybius update source local PATH|URL \
                                [BRANCH]`, and what it follows there with `polybius update follow NAME`."
                        .into());
                }
                _ => return Err("`polybius deploy` is now `polybius update`: see `polybius help`.".into()),
            };
            let said_now = format!("(`polybius deploy` is now `polybius {}`.)", now.join(" "));
            let answer = Box::pin(execute(state, &now, serving)).await;
            match answer {
                Ok(text) => Ok(format!("{said_now}\n{text}")),
                Err(text) => Err(format!("{said_now}\n{text}")),
            }
        }
        ("restore", _) => Err(format!("{STOP_FIRST}, then restore.")),
        (command, _) => Err(format!(
            "`{}` is not a command of Polybius: see `polybius help`.",
            if command.is_empty() { "?" } else { command }
        )),
    }
}

/// The channel a command names, by its identifier, the number it had, or its name; a name no channel has makes one, by
/// `who` (if given). Answers whether it was made.
async fn channel_for(state: &AppState, who: Option<&User>, named: &str) -> std::result::Result<(Id, bool), String> {
    if let Some(given) = Named::parse(named) {
        let id = given.id(Kind::Channel);
        let channel = crate::chat::channel_by_id(&state.db, id).await.map_err(said)?;
        match channel {
            Some(channel) if channel.kind == polybius_protocol::ChannelKind::Channel => return Ok((id, false)),
            // (A name may look like an identifier: it is looked for as a name then.)
            _ if matches!(given, Named::Id(_)) => {}
            _ => return Err(format!("There is no channel {named}: see `polybius channels`.")),
        }
    }
    let found: Vec<Id> = {
        let conn = state.db.conn().await;
        let mut rows = conn
            .query("SELECT id FROM channels WHERE kind = 'channel' AND name = ?1 COLLATE NOCASE ORDER BY created_at, id", [named])
            .await
            .map_err(|e| e.to_string())?;
        let mut found = Vec::new();
        while let Some(row) = rows.next().await.map_err(|e| e.to_string())? {
            found.push(row.id(0).map_err(|e| e.to_string())?);
        }
        found
    };
    match found.as_slice() {
        [id] => Ok((*id, false)),
        [] => {
            let Some(who) = who else { return Err(format!("There is no channel {named}: see `polybius channels`.")) };
            let channel = crate::chat::make_channel(state, who, named, "", None, Vec::new()).await.map_err(said)?;
            Ok((channel.id, true))
        }
        _ => Err(format!("Several channels are called {named}: give its ID (see `polybius channels`).")),
    }
}

/// The `agent` commands, in the workspace `state`: for the agent `--agent HANDLE` names, else the workspace's first;
/// `agent list`, `agent create HANDLE NAME…` and `agent remove HANDLE [--erase-memory] --yes` (see `agents::create`
/// and `agents::remove`).
async fn agent_command(state: &AppState, words: &[String]) -> std::result::Result<String, String> {
    let mut named = None;
    let mut kept: Vec<&str> = Vec::new();
    let mut given = words.iter();
    while let Some(word) = given.next() {
        if word == "--agent" {
            named = Some(given.next().ok_or("--agent needs an agent's handle (see `polybius agent list`).")?.clone());
        } else if let Some(handle) = word.strip_prefix("--agent=") {
            named = Some(handle.to_owned());
        } else {
            kept.push(word.as_str());
        }
    }
    let head = || async { first_head(state).await };
    match kept.as_slice() {
        ["list"] => {
            let agents = crate::agents::all(state).await;
            if agents.is_empty() {
                return Ok("No agent is in the workspace.".into());
            }
            let mut lines = Vec::new();
            for agent in agents {
                let first = if crate::agents::is_first(&state.db, agent.id).await { "  (the configured one)" } else { "" };
                lines.push(format!("@{}  {}{first}", agent.username, agent.display_name));
            }
            Ok(lines.join("\n"))
        }
        // (For `agent sign-in [--agent HANDLE]`, run in a terminal: the agent's handle, its own folder's name (none for
        // the first agent's) and its name, apart by tabs; refused for an agent on another harness than Claude Code,
        // which signs in from the settings.)
        ["folder"] => {
            let agent = match &named {
                Some(handle) => agent_named(state, handle).await?,
                None => crate::agents::first(state).await.ok_or("No agent: POLYBIUS_AGENT is not set (see the README).")?,
            };
            let kind = crate::harness::setting::of(&state.db, Some(agent.id)).await.kind();
            if kind != crate::harness::Kind::ClaudeCode {
                return Err(format!(
                    "@{} works through {}: it signs in from the settings (Agents), not here.",
                    agent.username,
                    kind.name()
                ));
            }
            let folder = crate::agents::folder_of(&state.db, agent.id).await.unwrap_or_default();
            Ok(format!("{}\t{folder}\t{}", agent.username, agent.display_name))
        }
        ["create", rest @ ..] => {
            let mut harness: Option<String> = None;
            let mut positional: Vec<&str> = Vec::new();
            let mut i = 0;
            while i < rest.len() {
                if rest[i] == "--harness" {
                    let Some(val) = rest.get(i + 1) else {
                        return Err("Name a harness after --harness (claude-code, codex, antigravity, polybius).".into());
                    };
                    harness = Some((*val).to_owned());
                    i += 2;
                } else if let Some(val) = rest[i].strip_prefix("--harness=") {
                    harness = Some(val.to_owned());
                    i += 1;
                } else {
                    positional.push(rest[i]);
                    i += 1;
                }
            }
            if positional.len() < 2 {
                return Err("Say its handle and its name: `polybius agent create HANDLE NAME [--harness ID]`.".into());
            }
            let handle = positional[0];
            let name = positional[1..].join(" ");
            let who = head().await?;
            let form = polybius_protocol::NewAgent { name, username: handle.to_owned(), harness: harness.clone() };
            let agent = crate::agents::create(state, &who, &form).await.map_err(said)?;
            let kind = harness.as_deref().and_then(crate::harness::Kind::of).unwrap_or(crate::harness::Kind::ClaudeCode);
            let next = match kind.account() {
                Some(account) => format!("sign it in to its own {account} account in the settings (Agents)"),
                None => "set up its provider and model in the settings (Agents)".to_owned(),
            };
            Ok(format!(
                "Made {} (@{}): {next}, and it answers when mentioned and in its direct conversations.",
                agent.display_name, agent.username
            ))
        }
        ["remove", handle, flags @ ..] => {
            if !flags.contains(&"--yes") {
                return Err("Removing an agent is for good: add --yes (and --erase-memory to erase its memory too).".into());
            }
            let who = head().await?;
            let agent = agent_named(state, handle).await?;
            let erase = flags.contains(&"--erase-memory");
            crate::agents::remove(state, &who, &agent, erase).await.map_err(said)?;
            let memory = if erase { "its memory erased" } else { "its memory kept" };
            Ok(format!("Removed {} (@{}), {memory}.", agent.display_name, agent.username))
        }
        rest => {
            let agent = match &named {
                Some(handle) => agent_named(state, handle).await?,
                None => crate::agents::first(state).await.ok_or("No agent: POLYBIUS_AGENT is not set (see the README).")?,
            };
            match rest {
                [] => {
                    let Some(setup) = crate::agents::setup(state, &agent).await.map_err(said)? else {
                        return Ok("No agent: POLYBIUS_AGENT is not set (see the README).".into());
                    };
                    let folder = crate::agents::state_for(state, agent.id).await.layout.agent();
                    let label = |id: &Option<String>, list: &[polybius_protocol::Choice]| match id {
                        Some(id) => list.iter().find(|c| c.id == *id).map_or_else(|| id.clone(), |c| c.label.clone()),
                        None => "the default".to_owned(),
                    };
                    let can = match &setup.problem {
                        None => "It works in the workspace when asked, contained on the server, unrestricted there.".to_owned(),
                        Some(reason) => format!("It only talks: {reason}."),
                    };
                    // (Through Claude Code, the models its account is offered, and what of the choice it no longer is.)
                    let offered = if setup.models.is_empty() {
                        String::new()
                    } else {
                        let ids: Vec<&str> = setup.models.iter().map(|m| m.id.as_str()).collect();
                        format!("\nIts account is offered: {}.", ids.join(", "))
                    };
                    let outdated = setup.outdated.as_ref().map_or_else(String::new, |w| format!("\n{}", w.english()));
                    Ok(format!(
                        "{} (@{}), through {}: {}, effort {}. Its folder: {}\n{can}{offered}{outdated}",
                        setup.name,
                        setup.username,
                        setup.backend,
                        label(&setup.model, &setup.models),
                        label(&setup.effort, &setup.efforts).to_lowercase(),
                        folder.display()
                    ))
                }
                ["model", model] => {
                    let model = if *model == "default" { "" } else { model };
                    crate::agents::choose(state, &agent, Some(model), None).await.map_err(said)?;
                    Ok(if model.is_empty() {
                        format!("{} uses its default model.", agent.display_name)
                    } else {
                        format!("{} uses {model}.", agent.display_name)
                    })
                }
                ["effort", effort] => {
                    let effort = if *effort == "default" { "" } else { effort };
                    crate::agents::choose(state, &agent, None, Some(effort)).await.map_err(said)?;
                    Ok(if effort.is_empty() {
                        "The agent thinks as hard as its model does by default.".into()
                    } else {
                        format!("The agent's effort is {effort}.")
                    })
                }
                _ => Err(format!("Unknown command: agent {}. See `polybius help`.", rest.join(" "))),
            }
        }
    }
}

/// The agent of the workspace with the handle `handle` (`@` before it or not).
async fn agent_named(state: &AppState, handle: &str) -> std::result::Result<User, String> {
    let handle = handle.trim().trim_start_matches('@').to_lowercase();
    crate::agents::all(state)
        .await
        .into_iter()
        .find(|a| a.username == handle)
        .ok_or_else(|| format!("No agent here is called @{handle} (see `polybius agent list`)."))
}

/// Signs an agent on Claude Code in to its own Claude account (`polybius agent sign-in [--agent HANDLE]`; an agent on
/// Codex or Antigravity signs in from the settings): Claude Code's own sign-in, in this terminal, kept in that agent's
/// folder (the workspace's first agent's, unless `--agent` names another). The server (or the workspace, the server
/// stopped) says where the agent's folders are. Polybius never sees what is typed or kept.
async fn agent_sign_in(layout: &Layout, words: &[String]) -> Result<()> {
    let Some(config) = crate::agents::configured() else { bail!("No agent: POLYBIUS_AGENT is not set (see the README).") };
    let crate::agents::Backend::ClaudeCode { bin, .. } = &config.backend else {
        bail!("The agent answers through an API, not Claude Code: it has nothing to sign in to.")
    };
    let named = match words {
        [] => None,
        [flag, handle] if flag == "--agent" => Some(handle.clone()),
        [flag] if flag.starts_with("--agent=") => Some(flag["--agent=".len()..].to_owned()),
        _ => bail!("Say which agent with --agent HANDLE (see `polybius agent list`), or nothing for the first."),
    };
    let data = layout.root();
    std::fs::create_dir_all(data).context(format!("Could not make {}.", data.display()))?;
    let layout = layout.resolved().context(format!("Could not find {}.", data.display()))?;
    // Which agent, and where its own folders are (none for the first agent's, where they always were); refused for
    // an agent on another harness than Claude Code.
    let mut asked = vec!["agent".to_owned(), "folder".to_owned()];
    asked.extend(named.map(|handle| ["--agent".to_owned(), handle]).into_iter().flatten());
    let answer = match ask_server(&layout, &asked).await? {
        Some(answer) => answer,
        None => run_directly(&layout, &asked, false).await?,
    };
    if !answer.ok {
        bail!("{}", answer.text.trim_end());
    }
    let mut parts = answer.text.trim_end().splitn(3, '\t');
    let (Some(username), Some(folder), Some(name)) = (parts.next(), parts.next(), parts.next()) else {
        bail!("The server's answer about that agent was not understood.")
    };
    let (username, name) = (username.to_owned(), name.to_owned());
    let layout = layout.for_agent(Some(folder).filter(|f| !f.is_empty()));
    // (Its folders are made by the container's setup, which never follows a link the agent left there.)
    let claude = layout.claude_config();
    println!("Signing {name} (@{username}) in to its own Claude account (kept in {}).", claude.display());
    // (Contained, like everything that reads the agent's folder: its settings are the agent's to change.)
    let mut command = match crate::work::claude_with_folder(bin, &layout, &username, &["auth", "login"]) {
        Ok(command) => command,
        Err(e) => bail!("{e}"),
    };
    let status = command
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .status()
        .await
        .context(format!("Could not start Claude Code ({bin})."))?;
    if !status.success() || !crate::work::signed_in(bin, &layout, &username).await {
        bail!("{name} is not signed in.");
    }
    println!("{name} is signed in: asked in a channel or a direct conversation, it now works in the workspace.");
    Ok(())
}

/// Where the command line is linked for everyone, sudo included (its `secure_path` holds `/usr/local/bin`).
const LINKED: &str = "/usr/local/bin/polybius";

/// `polybius link`, as root: makes `LINKED` a link to the installed binary (`~/.polybius/bin/polybius`), which every
/// update replaces in place, so `polybius` and `sudo polybius` both run the binary installed now. A link there already
/// is replaced; anything else there is someone else's, and left.
fn link(rest: &[String]) -> Result<()> {
    if !rest.is_empty() {
        bail!("`polybius link` takes nothing more.");
    }
    // SAFETY: geteuid has no preconditions and cannot fail.
    if unsafe { libc::geteuid() } != 0 {
        bail!("Linking the command line takes root on the server: sudo ~/.polybius/bin/polybius link");
    }
    let Some(home) = crate::layout::program::home_given() else {
        bail!("This binary is not an installed Polybius's (in ~/.polybius/bin): there is nothing to link.");
    };
    let binary = home.join("bin").join("polybius");
    linked_at(&binary, Path::new(LINKED))?;
    println!("{LINKED} runs {} now, for everyone and with sudo.", binary.display());
    Ok(())
}

/// `polybius tools …`: the tools that come with Polybius (see `tools`), on the server's disk, by its user.
async fn tools(layout: &Layout, words: &[String]) -> Result<()> {
    use crate::tools::{Outcome, TOOLS};
    let sources = crate::tools::Sources::default();
    let named = |names: &[String]| -> Result<Vec<(&'static crate::tools::Tool, Option<String>)>> {
        names
            .iter()
            .map(|name| {
                let (name, version) = match name.split_once('@') {
                    Some((name, version)) => (name, Some(version.to_owned())),
                    None => (name.as_str(), None),
                };
                let tool = crate::tools::tool(name).context(format!("Polybius has no tool named {name}."))?;
                Ok((tool, version))
            })
            .collect()
    };
    let installable = |tool: &crate::tools::Tool| !matches!(tool.how, crate::tools::How::System(_));
    match words.first().map(String::as_str) {
        None | Some("list") => {
            for tool in &TOOLS {
                println!("{}", crate::tools::listed(layout, tool));
            }
            Ok(())
        }
        Some(verb @ ("install" | "update")) => {
            let chosen = match &words[1..] {
                [] if verb == "install" => bail!("Say which tools: polybius tools install NAME... (or --all)."),
                [all] if all == "--all" => TOOLS.iter().filter(|t| installable(t)).map(|t| (t, None)).collect(),
                [] => TOOLS
                    .iter()
                    .filter(|t| installable(t) && crate::tools::current(layout, t.name).is_some())
                    .map(|t| (t, None))
                    .collect(),
                names => named(names)?,
            };
            let mut failed = 0;
            for (tool, version) in chosen {
                match crate::tools::install(layout, &sources, tool, version.as_deref()).await {
                    Ok(Outcome::Installed(v)) => println!("{} {v} is installed, and in use.", tool.title),
                    Ok(Outcome::Already(v)) => println!("{} {v} was installed already, and is in use.", tool.title),
                    Err(e) => {
                        failed += 1;
                        eprintln!("{e}");
                    }
                }
            }
            if failed > 0 {
                bail!("{failed} tools could not be installed.");
            }
            Ok(())
        }
        Some("libraries") => {
            match crate::tools::libraries_missing(layout).await {
                Ok(missing) => {
                    println!("{}", missing.join(" "));
                    Ok(())
                }
                Err(e) => bail!("{e}"),
            }
        }
        Some("check") => {
            let mut failed = 0;
            for tool in &TOOLS {
                let current = crate::tools::current(layout, tool.name);
                let system = !installable(tool);
                if current.is_none() && !system {
                    continue;
                }
                let (version, at) = current.map_or((String::new(), None), |(v, at)| (v, Some(at)));
                match crate::tools::smoke(tool, &version, at.as_deref()).await {
                    Ok(said) => println!("{}: {said}", tool.title),
                    Err(e) if system => println!("{}: not on the system ({e})", tool.title),
                    Err(e) => {
                        failed += 1;
                        println!("{}: FAILED: {e}", tool.title);
                    }
                }
            }
            if failed > 0 {
                bail!("{failed} tools failed their check.");
            }
            Ok(())
        }
        Some(other) => bail!("`polybius tools {other}` is not a command: list, install, update or check."),
    }
}

/// Makes `at` a link to `binary` (replacing a link, never anything else), in one step.
fn linked_at(binary: &Path, at: &Path) -> Result<()> {
    if let Ok(found) = std::fs::symlink_metadata(at)
        && !found.file_type().is_symlink()
    {
        bail!("{} is there already and is not a link: it is someone else's, so it is left.", at.display());
    }
    let folder = at.parent().context("The link has no folder.")?;
    std::fs::create_dir_all(folder).context(format!("Could not make {}.", folder.display()))?;
    let part = folder.join(".polybius.link");
    let _ = std::fs::remove_file(&part);
    std::os::unix::fs::symlink(binary, &part).context(format!("Could not link {}.", at.display()))?;
    std::fs::rename(&part, at).context(format!("Could not link {}.", at.display()))?;
    Ok(())
}

/// What to do when a rollback stopped in the middle cannot be finished nor undone by a command (see `recover`).
const WAY_OUT: &str = "To end it: start the server, which finishes or undoes it as the version in place needs; or, if \
                       neither version it names can, put back by hand what its journal says, or keep the data as it \
                       stands with `polybius recover --as-is`.";

/// What a command that needs the server stopped says first, for either way it runs.
const STOP_FIRST: &str =
    "Stop the server first (`sudo systemctl stop polybius`, or `systemctl --user stop polybius` where it runs as a user service)";

/// Finishes or undoes a rollback stopped in the middle (`polybius recover`), as the server's start would, the server
/// stopped; or, `--as-is`, leaves one neither program it names can end as it stands (see `rollback::keep_as_is`). With
/// none, removes the copies of a backup a rollback stopped as it copied left beside the data.
fn recover(layout: &Layout, words: &[String]) -> Result<()> {
    let as_is = match words {
        [] => false,
        [flag] if flag == "--as-is" => true,
        _ => bail!("`polybius recover`, or `polybius recover --as-is`."),
    };
    let journaled = crate::rollback::journaled(layout.data());
    let Ok(_lock) = crate::lock_workspace(layout) else {
        if !journaled {
            println!("No rollback stopped in the middle is in {}: nothing to do.", layout.data().display());
            return Ok(());
        }
        bail!("{STOP_FIRST}: its start finishes or undoes it too.")
    };
    if as_is && journaled {
        match crate::deploy::keep_as_is(layout) {
            Ok(said) => println!("{said}"),
            Err(problem) => bail!("{problem}"),
        }
        return Ok(());
    }
    match crate::deploy::recover_data(layout, crate::rollback::By::Command) {
        Ok(Some(said)) => println!("{said}"),
        Ok(None) => println!("No rollback stopped in the middle is in {}: nothing to do.", layout.data().display()),
        Err(problem) => bail!("{problem} {WAY_OUT}"),
    }
    Ok(())
}

/// Puts a backup back (`polybius restore NAME|PATH`): by its name in the backups' folder, or its path. The server must
/// be stopped: the workspace's lock says so.
async fn restore(layout: &Layout, words: &[String]) -> Result<()> {
    let [given] = words else { bail!("Say which backup: `polybius restore NAME` (see `polybius backups`) or its path.") };
    // (Into a workspace that is not there yet, too: a server rebuilt from its backups.)
    let data = layout.root();
    std::fs::create_dir_all(data).context(format!("Could not make {}.", data.display()))?;
    let Ok(_lock) = crate::lock_workspace(layout) else {
        bail!("{STOP_FIRST}, then restore.")
    };
    // (A rollback stopped in the middle is finished or undone first, as the next start would: else that start would
    // take what is restored for what the rollback put in place. The backup it set aside stays: it may be the one
    // restored.)
    match crate::deploy::recover_data(layout, crate::rollback::By::Restore) {
        Ok(Some(said)) => println!("{said}"),
        Ok(None) => {}
        Err(problem) => bail!("{problem} Nothing was restored. {WAY_OUT}"),
    }
    let backup = if given.contains('/') {
        PathBuf::from(given)
    } else {
        // The backups' folder is the installation's setting (in its accounts: read, then the database closed before it
        // is replaced), else POLYBIUS_BACKUPS: a database too broken to open is often why one restores.
        let mut chosen = None;
        if layout.accounts().is_file()
            && let Ok(accounts) =
                crate::db::Db::open_with(&layout.accounts().to_string_lossy(), crate::accounts::ACCOUNT_MIGRATIONS).await
        {
            chosen = backups::folder_in(&accounts).await.ok().flatten();
        }
        let folder = chosen.or_else(|| {
            let given = std::env::var("POLYBIUS_BACKUPS").ok().filter(|f| !f.trim().is_empty())?;
            Some(PathBuf::from(given.trim()))
        });
        let Some(folder) = folder else { bail!("Where the backups are is not known: give the backup's path.") };
        folder.join(given)
    };
    let aside = backups::restore(layout, &backup).await.context(format!("Could not restore {}", backup.display()))?;
    println!("Restored {}. What was there is in {}.", backup.display(), aside.display());
    let env = backups::restored_env(layout);
    if env.is_file() {
        let user = crate::layout::program::installation().and_then(|i| i.user).unwrap_or_else(|| "polybius".into());
        println!(
            "The backup's settings could not be put in place: they are in {}. Put them in place as root, then remove it:\n  \
             sudo install -m 0640 -o root -g {user} {} {}",
            env.display(),
            env.display(),
            layout.environment().display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments() {
        let words = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert!(serves(&words(&[])));
        assert!(serves(&words(&["--data", "/srv/polybius"])));
        assert!(serves(&words(&["serve", "--data=/srv/polybius"])));
        assert!(!serves(&words(&["backup"])));
        let (data, rest) = parse(&words(&["import", "--data", "/w", "Polybius", "/tmp/p.bundle"])).unwrap();
        assert_eq!(data, Some(PathBuf::from("/w")));
        assert_eq!(rest, words(&["import", "Polybius", "/tmp/p.bundle"]));
        assert!(parse(&words(&["--data"])).is_err());
        assert_eq!(size(512), "512 B");
        assert_eq!(size(1_572_864), "1.5 MB");
    }

    #[tokio::test]
    async fn updates_from_the_command_line() {
        let _one = crate::deploy::tests::one_update_at_a_time().await;
        let (state, data, users) = crate::deploy::tests::people("cli").await;
        let run = |said: &[&str]| {
            let (state, words) = (state.clone(), said.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
            async move { execute(&state, &words, false).await }
        };
        let missing = data.join("nowhere.git");
        let missing = missing.to_string_lossy();
        // Its releases (the default), and developer mode, back and forth.
        assert_eq!(
            run(&["update", "source", "releases"]).await.unwrap(),
            "Polybius installs the releases of https://github.com/KosekaLabs/polybius, following v1."
        );
        assert_eq!(
            run(&["update", "source", "releases", "--follow", "v2", "--repository", "https://github.com/ada/polybius"])
                .await
                .unwrap(),
            "Polybius installs the releases of https://github.com/ada/polybius, following v2."
        );
        assert!(run(&["update", "source", "releases", "--follow", "dev"]).await.unwrap_err().starts_with("Polybius installs releases"));
        assert!(run(&["update", "source", "releases", "--follow"]).await.unwrap_err().starts_with("polybius update source"));
        assert!(run(&["update", "source", "elsewhere"]).await.unwrap_err().starts_with("polybius update source"));
        assert_eq!(
            run(&["update", "source", "local", &missing, "dev"]).await.unwrap(),
            format!("Polybius is in developer mode: it builds dev of {missing}.")
        );
        assert!(run(&["update"]).await.unwrap().starts_with(&format!("Polybius is in developer mode: it builds dev of {missing}.")));
        assert_eq!(
            run(&["update", "source", "local", &missing]).await.unwrap(),
            format!("Polybius is in developer mode: it builds v1 of {missing}.")
        );
        assert_eq!(run(&["update", "follow", "dev"]).await.unwrap(), "Polybius follows dev.");
        assert!(run(&["update", "follow", "../x"]).await.unwrap_err().starts_with("../x is neither"));
        // A folder on the server is checked every minute, and what is new only shown: nothing to turn on, nor to set.
        let status = run(&["update"]).await.unwrap();
        assert!(status.contains("It checks its source every minute and shows what is new: an update starts only when asked"), "{status}");
        assert!(run(&["update", "auto", "on"]).await.unwrap_err().starts_with("Polybius no longer installs updates by itself"));
        assert!(run(&["update", "every", "15"]).await.is_err());
        assert_eq!(run(&["update", "follow", "default"]).await.unwrap(), "Polybius follows v1, the default.");
        // Who may update.
        assert_eq!(run(&["update", "allow", "bo"]).await.unwrap(), "Bo (@bo) may update Polybius now.");
        assert!(crate::auth::user_by_id(&state.db, users[1].id).await.unwrap().unwrap().may_update);
        assert_eq!(run(&["update", "allow", "@Claude"]).await.unwrap(), "Claude (@claude) may update Polybius now.");
        let status = run(&["update"]).await.unwrap();
        assert!(status.contains("The admins update, and so may @bo, @claude."), "{status}");
        assert!(status.contains("The check failed: The source could not be reached:"), "{status}");
        assert!(!status.contains("announced"), "{status}");
        assert_eq!(run(&["update", "deny", "bo"]).await.unwrap(), "Bo (@bo) may no longer update Polybius.");
        assert!(!crate::auth::user_by_id(&state.db, users[1].id).await.unwrap().unwrap().may_update);
        assert_eq!(run(&["update", "allow", "ada"]).await.unwrap_err(), "An admin always may update.");
        assert_eq!(run(&["update", "allow", "nobody"]).await.unwrap_err(), "No one in the workspace is called @nobody.");
        assert!(run(&["update", "allow"]).await.is_err());
        // Installing and rolling back go through the server.
        assert!(run(&["update", "apply"]).await.unwrap_err().starts_with("The server is not running"));
        assert!(run(&["rollback"]).await.unwrap_err().starts_with("The server is not running"));
        // Updates are announced in no conversation: there is no such command any more.
        assert!(run(&["update", "announce", "#news"]).await.is_err());
        // `deploy`, its name before, still works for a while, and says what it is now.
        assert_eq!(
            run(&["deploy", "allow", "bo"]).await.unwrap(),
            "(`polybius deploy` is now `polybius update allow bo`.)\nBo (@bo) may update Polybius now."
        );
        assert!(run(&["deploy", "status"]).await.unwrap().starts_with("(`polybius deploy` is now `polybius update`.)\n"));
        assert!(run(&["deploy"]).await.unwrap_err().contains("The server is not running"));
        assert!(run(&["deploy", "channel", "polybius"]).await.unwrap_err().contains("polybius update source local"));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn no_one_is_let_watch_the_server_from_the_command_line() {
        let (state, data, users) = crate::deploy::tests::people("cli-monitor").await;
        let run = |said: &[&str]| {
            let (state, words) = (state.clone(), said.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
            async move { execute(&state, &words, false).await }
        };
        // Watching the server is an admin's alone: no one is let watch it any more.
        assert!(run(&["monitor", "allow", "bo"]).await.is_err());
        assert!(!crate::monitor::may_monitor(&state.db, &users[1]).await);
        assert!(run(&["monitor"]).await.is_err());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn channels_are_archived_brought_back_and_deleted_from_the_command_line() {
        let (state, data, users) = crate::deploy::tests::people("cli-channels").await;
        let (ada, bo) = (&users[0], &users[1]);
        let channel = crate::chat::make_channel(&state, ada, "Design", "", None, vec![bo.id]).await.unwrap();
        let run = |said: &[&str]| {
            let (state, words) = (state.clone(), said.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
            async move { execute(&state, &words, false).await }
        };
        assert!(run(&["channel", "archive", "design"]).await.unwrap().starts_with("Archived design: everyone is out of it"));
        assert!(run(&["channels"]).await.unwrap().contains("design  (archived)"));
        assert_eq!(
            run(&["channel", "unarchive", "design"]).await.unwrap(),
            "Brought back design, with only Ada in it. Invite back from its settings whom you want of those who were in \
             it: @bo."
        );
        assert!(run(&["channels"]).await.unwrap().contains("design  (1 member)"));
        assert_eq!(
            run(&["channel", "delete", "design"]).await.unwrap_err(),
            "Deleting a channel is for good: add --yes to do it without being asked."
        );
        assert!(crate::chat::channel_by_id(&state.db, channel.id).await.unwrap().is_some());
        assert!(run(&["channel", "delete", "--yes", "design"]).await.unwrap().starts_with("Deleted design:"));
        assert!(crate::chat::channel_by_id(&state.db, channel.id).await.unwrap().is_none());
        assert!(run(&["channel", "archive", "design"]).await.is_err());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn the_command_line_is_linked_and_never_over_someone_else_s_file() {
        let folder = std::env::temp_dir().join(format!("polybius-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let (one, two) = (folder.join("one"), folder.join("two"));
        let at = folder.join("bin/polybius");
        linked_at(&one, &at).unwrap();
        assert_eq!(std::fs::read_link(&at).unwrap(), one);
        // (A link of before is replaced.)
        linked_at(&two, &at).unwrap();
        assert_eq!(std::fs::read_link(&at).unwrap(), two);
        std::fs::remove_file(&at).unwrap();
        std::fs::write(&at, "someone's").unwrap();
        assert!(linked_at(&one, &at).is_err());
        assert_eq!(std::fs::read_to_string(&at).unwrap(), "someone's");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[tokio::test]
    async fn a_workspace_command_says_which_workspace_on_a_server_with_several() {
        let two = crate::workspaces::tests::two("cli").await;
        let run = |words: &[&str]| {
            let state = two.first.clone();
            let words: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
            async move { execute(&state, &words, true).await }
        };
        // Which one, when there are several.
        assert!(run(&["channels"]).await.unwrap_err().contains("--workspace"));
        assert!(run(&["channels", "--workspace", "nowhere"]).await.unwrap_err().contains("nowhere"));
        let listed = run(&["channels", "--workspace=second"]).await.unwrap();
        assert!(listed.contains("lab"), "{listed}");
        assert!(!run(&["channels", "--workspace", "first"]).await.unwrap().contains("lab"));
        // A workspace's publishing base is its own: never the first workspace's by default.
        assert!(run(&["mirror", "base", "git@example.com:acme/"]).await.unwrap_err().contains("--workspace"));
        let based = run(&["mirror", "base", "git@example.com:acme", "--workspace", "second"]).await.unwrap();
        assert_eq!(based, "The workspace's base is git@example.com:acme/ now.");
        assert!(run(&["mirror", "base", "--workspace", "first"]).await.unwrap().starts_with("The workspace has no base"));
        assert!(run(&["mirror", "base", "--workspace", "second"]).await.unwrap().contains("git@example.com:acme/"));
        let host_key = ["mirror", "host-key", "example.com", "ssh-ed25519", "AAAAbase", "--workspace=second"];
        assert_eq!(run(&host_key).await.unwrap(), "Kept: example.com ssh-ed25519 AAAAbase");
        // The server's own commands need none; the workspaces are listed, and one made.
        let all = run(&["workspaces"]).await.unwrap();
        assert!(all.contains("first") && all.contains("second  Second  (heads: Ada (@ada); 2 people)"), "{all}");
        let made = run(&["workspace", "create", "Ops", "team"]).await.unwrap();
        assert!(made.contains("--workspace ops-team"), "{made}");
        assert_eq!(crate::space::space(&two.install.by_slug("ops-team").unwrap().db).await.unwrap().name, "Ops team");
        // An invite to it makes its first person its head; Bo, who has an account, is made one there.
        assert!(run(&["invite", "--workspace", "ops-team"]).await.unwrap().contains("its head"));
        assert!(run(&["workspace", "head", "bo", "--workspace", "ops-team"]).await.unwrap().contains("joined the workspace"));
        let ops = two.install.by_slug("ops-team").unwrap();
        assert_eq!(crate::access::heads(&ops.db).await.unwrap().iter().map(|u| u.id).collect::<Vec<_>>(), [two.bo.id]);
    }

    /// Waits for the workspace's lock to be free, as a server that stops lets it go: a program another test starts
    /// holds a copy of the lock's file, taken a moment before, until it runs. 10 s at most, then the call after says it.
    fn free(layout: &Layout) {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while crate::lock_workspace(layout).is_err() && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    #[tokio::test]
    async fn a_command_never_opens_data_a_rollback_left_half_put_back_and_says_the_way_out() {
        let folder = std::env::temp_dir().join(format!("polybius-cli-recover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let layout = Layout::within(&folder);
        std::fs::create_dir_all(layout.root()).unwrap();
        std::fs::write(layout.database(), "").unwrap();
        // A rollback stopped in the middle, begun from another program than this one, bringing back yet another, its
        // accounts neither in place, nor aside, nor in its copies: one neither program could end.
        let identity = |ino: u64| format!(r#"{{"ino": {ino}, "len": 1, "modified": 1, "modified_ns": 0}}"#);
        let journal = format!(
            r#"{{"staging": ".rolling-back-1", "aside": ".rolled-back-1", "steps": [{{"rel": "accounts.db", "aside": true, "put": true}}], "made": [], "before": {}, "after": {}, "set_aside": null, "made_since": []}}"#,
            identity(1),
            identity(2)
        );
        std::fs::write(folder.join(".rollback-journal.json"), journal).unwrap();
        let words = |said: &[&str]| said.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        // A command on the workspace, a restore, a rehearsal: each refuses, saying how to end it; nothing is opened.
        let refused = run_directly(&layout, &words(&["channels"]), false).await.err().unwrap().to_string();
        assert!(refused.contains("neither the version it began from") && refused.ends_with(WAY_OUT), "{refused}");
        free(&layout);
        let refused = restore(&layout, &words(&["/nowhere/backup"])).await.err().unwrap().to_string();
        assert!(refused.contains("Nothing was restored.") && refused.ends_with(WAY_OUT), "{refused}");
        let data = folder.to_string_lossy();
        free(&layout);
        let refused = super::run(words(&["--data", &data, "rehearse-migration"])).await.err().unwrap().to_string();
        assert!(refused.contains("A rollback stopped in the middle") && refused.contains("polybius recover"), "{refused}");
        // (An update's rehearsal, on the copies it made, is not refused for it.)
        let copies = folder.join("copies").to_string_lossy().into_owned();
        let failed = super::run(words(&["--data", &data, "rehearse-migration", "--copies", &copies])).await.err().unwrap().to_string();
        assert!(!failed.contains("A rollback stopped in the middle"), "{failed}");
        assert_eq!(std::fs::read(layout.database()).unwrap(), b"");
        // `polybius recover` acts only as one of the two programs, as the others do.
        assert!(recover(&layout, &words(&["--now"])).is_err());
        free(&layout);
        let refused = recover(&layout, &[]).err().unwrap().to_string();
        assert!(refused.contains("neither the version it began from") && refused.ends_with(WAY_OUT), "{refused}");
        // With `--as-is`, the data is kept as it stands, the server stopped only.
        free(&layout);
        let lock = crate::lock_workspace(&layout).unwrap();
        assert!(recover(&layout, &words(&["--as-is"])).err().unwrap().to_string().starts_with("Stop the server first"));
        assert!(crate::rollback::journaled(&folder));
        drop(lock);
        free(&layout);
        recover(&layout, &words(&["--as-is"])).unwrap();
        assert!(!crate::rollback::journaled(&folder));
        // Nothing left to do: said, and the copies a rollback stopped as it copied left removed.
        std::fs::create_dir_all(folder.join(".rolling-back-2")).unwrap();
        free(&layout);
        recover(&layout, &[]).unwrap();
        assert!(!folder.join(".rolling-back-2").exists());
        let _ = std::fs::remove_dir_all(&folder);
    }
}
