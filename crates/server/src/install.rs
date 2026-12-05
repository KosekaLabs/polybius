//! `polybius install`: the only way Polybius is installed on a server, and how an installation is repaired or
//! upgraded (run again, it does what is missing and leaves what is right). As root, it makes the system's part: the
//! service's user (`polybius`, a system user whose password is locked, in the groups that open the graphics cards and
//! read the journal, never an administrator's), the installation's six roots with their owners and modes, the mark that
//! names them (see `layout::program`), the settings' file (root's, readable by the service's user), the systemd unit,
//! the system's packages the agents and the tools need, the sudoers rule that lets the `polybius-admins` group run the
//! command line as the service's user, and lingering (the agents' keepers run in that user's own scopes). Then, as the
//! service's user, never as root, it installs the tools and the program; then it starts the service and checks it.
//!
//! Root never runs a file the service's user can write: each of that user's steps runs in a child whose privileges are
//! dropped first, and the packages Playwright's browsers need are read from it as words, checked, and installed by root
//! with the system's own `apt-get`.
//!
//! `--prefix DIR` installs under a root of its own (a rehearsal, a test), `--no-system` leaves the system alone (no
//! user, no packages, no service, no owners changed: everything as the user running it), `--dry-run` only says each
//! step, and `--check` says whether the installation is as it should be.

use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use crate::layout::program::{self, Install};

/// The service's user, unless `--user` says otherwise.
const USER: &str = "polybius";
/// The group whose members may run the command line as the service's user.
const ADMINS: &str = "polybius-admins";
/// The groups the service's user is in, where the system has them: the graphics cards, and the journal.
const GROUPS: [&str; 3] = ["video", "render", "systemd-journal"];
/// The system's packages the agents and the tools need.
const PACKAGES: [&str; 5] = ["bubblewrap", "git", "ffmpeg", "gnupg", "ca-certificates"];

/// What `polybius install` is told.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub prefix: PathBuf,
    pub system: bool,
    pub dry_run: bool,
    pub check: bool,
    pub user: String,
    /// Where the program comes from: a git source to build (`--source`), else a binary and a web client as given
    /// (`--binary`, `--web`), else this very binary (and its web client, if it has one).
    pub source: Option<String>,
    pub binary: Option<PathBuf>,
    pub web: Option<PathBuf>,
    /// Only the tools' system part (Playwright's libraries): what an update of them asks for.
    pub tools_only: bool,
}

/// Reads `polybius install`'s words.
pub fn parse(words: &[String]) -> Result<Options, String> {
    let mut options = Options { prefix: PathBuf::from("/"), system: true, user: USER.to_owned(), ..Options::default() };
    let mut words = words.iter();
    while let Some(word) = words.next() {
        let (name, inline) = match word.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (word.as_str(), None),
        };
        let mut value = || inline.clone().or_else(|| words.next().cloned()).ok_or_else(|| format!("{name} takes a value."));
        match name {
            "--prefix" => options.prefix = PathBuf::from(value()?),
            "--no-system" => options.system = false,
            "--dry-run" => options.dry_run = true,
            "--check" => options.check = true,
            "--tools" => options.tools_only = true,
            "--user" => options.user = value()?,
            "--source" => options.source = Some(value()?),
            "--binary" => options.binary = Some(PathBuf::from(value()?)),
            "--web" => options.web = Some(PathBuf::from(value()?)),
            other => return Err(format!("`polybius install` does not take {other}.")),
        }
    }
    if !options.prefix.is_absolute() {
        return Err("--prefix takes a full path.".into());
    }
    let valid = |name: &str| {
        (1..=32).contains(&name.len())
            && name.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
            && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "_-".contains(c))
    };
    if !valid(&options.user) {
        return Err(format!("{} cannot name a user.", options.user));
    }
    if options.source.is_some() && (options.binary.is_some() || options.web.is_some()) {
        return Err("Give a source to build, or a binary and its web client, not both.".into());
    }
    Ok(options)
}

/// The installation's six roots under `prefix` (`/` for the real one).
pub fn roots(prefix: &Path, user: &str) -> Install {
    let at = |path: &str| prefix.join(path);
    Install {
        program: at("opt/polybius"),
        config: at("etc/polybius"),
        data: at("var/lib/polybius"),
        cache: at("var/cache/polybius"),
        logs: at("var/log/polybius"),
        run: at("run/polybius"),
        user: Some(user.to_owned()),
    }
}

/// Who owns a file or folder of the installation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    /// Root, the service's user's group may read (the settings).
    RootGroup,
    /// Root alone (the unit, sudoers).
    Root,
    /// The service's user.
    User,
}

/// One step of an install.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// A system command, as root (left out with `--no-system`), unless `unless` (run first) succeeds.
    System { why: String, command: Vec<String>, unless: Option<Vec<String>> },
    /// A folder made (if missing) with its mode and owner.
    Folder { path: PathBuf, mode: u32, owner: Owner },
    /// A file written with its mode and owner: always (`keep` false), or only when it is not there (settings people
    /// change); checked by `check` (`visudo -cf`, say) before it takes its place.
    File { path: PathBuf, mode: u32, owner: Owner, text: String, keep: bool, check: Option<Vec<String>> },
    /// A file copied (the program) with its mode, the service's user's.
    Copy { from: PathBuf, to: PathBuf, mode: u32 },
    /// A file copied as root's (the launcher), never the service's user's to change; it takes the place of a link
    /// made before (`polybius link`).
    RootCopy { from: PathBuf, to: PathBuf },
    /// The installed program run as the service's user (its privileges dropped), with these words.
    AsUser { why: String, args: Vec<String> },
    /// The system's packages Playwright's browsers need, read from it as the service's user, installed by root.
    BrowserLibraries,
    /// The service's systemd unit, written at `path` (root's) once the service's user is there (it names its number).
    Unit { path: PathBuf },
}

impl Step {
    /// The step in words, for `--dry-run` and as it runs.
    pub fn said(&self) -> String {
        let mode = |m: &u32| format!("{m:04o}");
        let owner = |o: &Owner| match o {
            Owner::Root => "root",
            Owner::RootGroup => "root and the service's group",
            Owner::User => "the service's user",
        };
        match self {
            Step::System { why, command, .. } => format!("{why}: {}", command.join(" ")),
            Step::Folder { path, mode: m, owner: o } => format!("folder {} ({}, {})", path.display(), mode(m), owner(o)),
            Step::File { path, mode: m, owner: o, keep, .. } => {
                let kept = if *keep { ", kept if there" } else { "" };
                format!("file {} ({}, {}{kept})", path.display(), mode(m), owner(o))
            }
            Step::Copy { from, to, .. } => format!("copy {} to {}", from.display(), to.display()),
            Step::RootCopy { from, to } => format!("copy {} to {} (root's)", from.display(), to.display()),
            Step::AsUser { why, args } => format!("{why}, as the service's user: polybius {}", args.join(" ")),
            Step::BrowserLibraries => "the system's packages Playwright's browsers need".into(),
            Step::Unit { path } => format!("the service's unit {}", path.display()),
        }
    }
}

/// The systemd unit of the service, for the installation `install` (its user's number `uid`, which systemd's `%U`
/// does not follow `User=` for). At the processor's normal priority, never lowered (`Nice=`): its transcription worker
/// inherits it, so voice messages come first, ahead of the agents' sessions it runs lower (`nice -n 10`) and the
/// builds, tests and jobs it runs at the lowest. Its processes may lock a little memory, as a system's defaults let them
/// (`LimitMEMLOCK`'s first figure, 8 MiB), and raise that up to its second (512 MiB): the transcription worker does,
/// alone, to hold the model's weights in RAM (`transcribe::worker::lock_in_ram`); what Polybius starts for others is
/// held to the little (`transcribe::lock_little`). An update leaves the installed unit as
/// it is: `polybius install` writes it again, and systemd starts the service anew with it.
pub fn unit(install: &Install, uid: u32) -> String {
    let user = install.user.as_deref().unwrap_or(USER);
    let program = install.program.join("bin/polybius");
    let groups = GROUPS.join(" ");
    format!(
        "[Unit]\n\
         Description=Polybius\n\
         After=network-online.target tailscaled.service user@{uid}.service\n\
         Wants=network-online.target user@{uid}.service\n\
         \n\
         [Service]\n\
         User={user}\n\
         SupplementaryGroups={groups}\n\
         EnvironmentFile=-{env}\n\
         Environment=XDG_RUNTIME_DIR=/run/user/{uid}\n\
         ExecStart={program} serve\n\
         Restart=on-failure\n\
         RuntimeDirectory=polybius\n\
         RuntimeDirectoryPreserve=yes\n\
         LogsDirectory=polybius\n\
         CacheDirectory=polybius\n\
         StateDirectory=polybius\n\
         LimitMEMLOCK=8M:512M\n\
         NoNewPrivileges=yes\n\
         ProtectSystem=full\n\
         \n\
         [Install]\n\
         WantedBy=multi-user.target\n",
        env = install.config.join(program::ENV).display(),
        program = program.display(),
    )
}

/// The sudoers rule: the admins' group runs the installed command line as the service's user, without a password.
pub fn sudoers(install: &Install) -> String {
    let user = install.user.as_deref().unwrap_or(USER);
    format!(
        "# Polybius: its admins run its command line as its user (written by `polybius install`).\n\
         %{ADMINS} ALL=({user}) NOPASSWD: {}\n",
        install.program.join("bin/polybius").display()
    )
}

/// The settings' file as first written: the variables a fresh installation needs, each explained in the README.
fn first_env(install: &Install) -> String {
    format!(
        "# Polybius's settings: one NAME=value a line (see its README for each). Root's, readable by its user.\n\
         POLYBIUS_DATA={}\n\
         # POLYBIUS_ADDR=127.0.0.1:3500\n\
         # POLYBIUS_URL=https://polybius.example.com\n\
         # POLYBIUS_FRONT=tailscale\n",
        install.data.display()
    )
}

/// Whether the system's settings ask Tailscale to serve Polybius (`POLYBIUS_FRONT=tailscale` in the settings' file).
fn served_by_tailscale(install: &Install) -> bool {
    program::read_env(&install.config.join(program::ENV))
        .iter()
        .any(|(name, value)| name == "POLYBIUS_FRONT" && value.trim().eq_ignore_ascii_case("tailscale"))
}

/// Every step of an install, in order.
pub fn plan(options: &Options, install: &Install) -> Vec<Step> {
    let user = options.user.as_str();
    let mut steps = Vec::new();
    let system = |why: &str, command: &[&str], unless: Option<&[&str]>| Step::System {
        why: why.to_owned(),
        command: command.iter().map(|w| (*w).to_owned()).collect(),
        unless: unless.map(|u| u.iter().map(|w| (*w).to_owned()).collect()),
    };
    let home = install.data.join("home");
    let shown = |p: &Path| p.to_string_lossy().into_owned();
    if !options.tools_only {
        steps.push(system("the system's packages", &[&["apt-get", "install", "-y", "--no-install-recommends"][..], &PACKAGES].concat(), None));
        steps.push(system(
            "the service's user",
            &["useradd", "--system", "--user-group", "--shell", "/bin/bash", "--home-dir", &shown(&home), user],
            Some(&["getent", "passwd", user]),
        ));
        steps.push(system("its password locked", &["passwd", "--lock", user], None));
        steps.push(system("the admins' group", &["groupadd", "--system", ADMINS], Some(&["getent", "group", ADMINS])));
        for group in GROUPS {
            steps.push(system(
                &format!("the service's user in {group}"),
                &["usermod", "--append", "--groups", group, user],
                Some(&["sh", "-c", &format!("! getent group {group} >/dev/null")]),
            ));
        }
        for (path, mode, owner) in [
            (&install.program, 0o755, Owner::User),
            (&install.program.join("bin"), 0o755, Owner::User),
            (&install.program.join(crate::tools::FOLDER), 0o755, Owner::User),
            (&install.config, 0o750, Owner::RootGroup),
            (&install.data, 0o700, Owner::User),
            (&home, 0o700, Owner::User),
            (&install.cache, 0o750, Owner::User),
            (&install.logs, 0o750, Owner::User),
            (&install.run, 0o700, Owner::User),
        ] {
            steps.push(Step::Folder { path: path.clone(), mode, owner });
        }
        let mark = serde_json::to_string_pretty(install).unwrap_or_default() + "\n";
        steps.push(Step::File {
            path: install.program.join(program::MARK),
            mode: 0o644,
            owner: Owner::User,
            text: mark,
            keep: false,
            check: None,
        });
        steps.push(Step::File {
            path: install.config.join(program::ENV),
            mode: 0o640,
            owner: Owner::RootGroup,
            text: first_env(install),
            keep: true,
            check: None,
        });
        let sudoers_file = options.prefix.join("etc/sudoers.d/polybius");
        steps.push(Step::File {
            path: sudoers_file,
            mode: 0o440,
            owner: Owner::Root,
            text: sudoers(install),
            keep: false,
            check: Some(vec!["visudo".into(), "-cf".into()]),
        });
        steps.push(Step::File {
            path: options.prefix.join("etc/apt/apt.conf.d/52polybius-tailscale"),
            mode: 0o644,
            owner: Owner::Root,
            text: "// Polybius: Tailscale's packages are kept current with the system's.\n\
                   Unattended-Upgrade::Origins-Pattern { \"origin=Tailscale\"; };\n"
                .into(),
            keep: false,
            check: None,
        });
        steps.push(Step::Unit { path: options.prefix.join("etc/systemd/system/polybius.service") });
        steps.push(system("lingering, for the agents' keepers", &["loginctl", "enable-linger", user], None));
        // The command line for everyone: root's copy of the program (this binary, or the one given) as the launcher, the file that says what it
        // launches, and the proof only root can open (see `launcher`).
        let launcher = options.binary.clone().or_else(|| std::env::current_exe().ok());
        if let Some(from) = launcher {
            steps.push(Step::RootCopy { from, to: options.prefix.join("usr/local/bin/polybius") });
        }
        let target = crate::launcher::Target {
            program: install.program.clone(),
            config: install.config.clone(),
            run: install.run.clone(),
            user: user.to_owned(),
        };
        steps.push(Step::File {
            path: options.prefix.join("usr/local/lib/polybius/launcher.json"),
            mode: 0o644,
            owner: Owner::Root,
            text: serde_json::to_string_pretty(&target).unwrap_or_default() + "\n",
            keep: false,
            check: None,
        });
        steps.push(Step::File {
            path: install.config.join(crate::launcher::PROOF),
            mode: 0o400,
            owner: Owner::Root,
            text: "This file proves root asked: only root may open it (see `polybius install`).\n".into(),
            keep: false,
            check: None,
        });
        // The program: this binary (and its web client), unless one is given or built.
        let bin = install.program.join("bin/polybius");
        match (&options.source, &options.binary) {
            (Some(_), _) => {}
            (None, Some(binary)) => steps.push(Step::Copy { from: binary.clone(), to: bin.clone(), mode: 0o755 }),
            (None, None) => {
                if let Ok(exe) = std::env::current_exe() {
                    steps.push(Step::Copy { from: exe, to: bin.clone(), mode: 0o755 });
                }
            }
        }
        if let Some(web) = &options.web {
            steps.push(Step::Copy { from: web.clone(), to: install.program.join("web"), mode: 0o755 });
        }
    }
    steps.push(Step::AsUser { why: "the tools".into(), args: vec!["tools".into(), "install".into(), "--all".into()] });
    steps.push(Step::BrowserLibraries);
    if options.tools_only {
        return steps;
    }
    if let Some(source) = &options.source {
        steps.push(Step::AsUser { why: "the first build".into(), args: vec!["install-build".into(), source.clone()] });
    }
    if served_by_tailscale(install) {
        steps.push(system("Tailscale's operator", &["tailscale", "set", &format!("--operator={user}")], None));
    }
    steps.push(system("the service", &["systemctl", "daemon-reload"], None));
    steps.push(system("the service, started at boot and now", &["systemctl", "enable", "--now", "polybius"], None));
    steps
}

/// The service's user's numbers and home, if the system has that user.
fn account(user: &str) -> Option<(u32, u32)> {
    let name = std::ffi::CString::new(user).ok()?;
    // SAFETY: getpwnam reads a valid C string and returns a pointer into static storage (or null), read at once.
    let entry = unsafe { libc::getpwnam(name.as_ptr()) };
    if entry.is_null() {
        return None;
    }
    // SAFETY: not null, as checked: a valid passwd entry until the next call.
    let entry = unsafe { &*entry };
    Some((entry.pw_uid, entry.pw_gid))
}

/// What runs an install's steps: the system's part as root (or not at all), the rest as the service's user.
struct Runner<'a> {
    options: &'a Options,
    install: &'a Install,
    /// The service's user and its group, once the system has it (none with `--no-system`: the current user).
    account: Option<(u32, u32)>,
}

impl Runner<'_> {
    fn run(&mut self, step: &Step) -> Result<(), String> {
        let system = self.options.system;
        match step {
            Step::System { command, unless, .. } => {
                if !system {
                    return Ok(());
                }
                if let Some(unless) = unless
                    && quiet(unless)
                {
                    return Ok(());
                }
                loud(command)?;
                if command.first().is_some_and(|c| c == "useradd") {
                    self.account = account(&self.options.user);
                }
                Ok(())
            }
            Step::Folder { path, mode, owner } => {
                std::fs::create_dir_all(path).map_err(|e| format!("{}: {e}", path.display()))?;
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(*mode)).map_err(|e| format!("{}: {e}", path.display()))?;
                self.own(path, *owner)
            }
            Step::File { path, mode, owner, text, keep, check } => {
                if *keep && path.exists() {
                    return Ok(());
                }
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
                }
                let part = path.with_extension("polybius-part");
                std::fs::write(&part, text).map_err(|e| format!("{}: {e}", part.display()))?;
                std::fs::set_permissions(&part, std::fs::Permissions::from_mode(*mode)).map_err(|e| e.to_string())?;
                if let Some(check) = check {
                    let mut command = check.clone();
                    command.push(part.to_string_lossy().into_owned());
                    // (Checked wherever the checker is there: a system without it has no use for the file either.)
                    if crate::work::which(&command[0]).is_some()
                        && let Err(e) = loud(&command)
                    {
                        let _ = std::fs::remove_file(&part);
                        return Err(e);
                    }
                }
                self.own(&part, *owner)?;
                std::fs::rename(&part, path).map_err(|e| format!("{}: {e}", path.display()))
            }
            Step::Copy { from, to, mode } => {
                if from == to {
                    return Ok(());
                }
                copy_into(from, to, *mode)?;
                self.own_tree(to)
            }
            Step::RootCopy { from, to } => {
                if let Some(parent) = to.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
                }
                // (A link there, made by `polybius link`, is replaced, never followed.)
                if std::fs::symlink_metadata(to).is_ok_and(|m| m.file_type().is_symlink()) {
                    std::fs::remove_file(to).map_err(|e| format!("{}: {e}", to.display()))?;
                }
                copy_into(from, to, 0o755)?;
                self.own(to, Owner::Root)
            }
            Step::AsUser { args, .. } => {
                let mut command = self.as_user(args);
                let status = command.status().map_err(|e| format!("polybius {} could not run: {e}", args.join(" ")))?;
                if !status.success() {
                    return Err(format!("polybius {} failed", args.join(" ")));
                }
                Ok(())
            }
            Step::Unit { path } => {
                if !system {
                    return Ok(());
                }
                let (uid, _) = self.account.ok_or_else(|| format!("the system has no user {}", self.options.user))?;
                let file = Step::File {
                    path: path.clone(),
                    mode: 0o644,
                    owner: Owner::Root,
                    text: unit(self.install, uid),
                    keep: false,
                    check: None,
                };
                self.run(&file)
            }
            Step::BrowserLibraries => {
                let packages = self.browser_libraries()?;
                if packages.is_empty() || !system {
                    if !packages.is_empty() {
                        println!(
                            "  Playwright's browsers need these packages, which only root installs: {}",
                            packages.join(" ")
                        );
                    }
                    return Ok(());
                }
                let mut command: Vec<String> =
                    ["apt-get", "install", "-y", "--no-install-recommends"].map(str::to_owned).to_vec();
                command.extend(packages);
                loud(&command)
            }
        }
    }

    /// Gives `path` to its owner (nothing with `--no-system`).
    fn own(&self, path: &Path, owner: Owner) -> Result<(), String> {
        if !self.options.system {
            return Ok(());
        }
        let (uid, gid) = self.account.ok_or_else(|| format!("the system has no user {}", self.options.user))?;
        let (to_uid, to_gid) = match owner {
            Owner::Root => (0, 0),
            Owner::RootGroup => (0, gid),
            Owner::User => (uid, gid),
        };
        std::os::unix::fs::lchown(path, Some(to_uid), Some(to_gid)).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Gives a tree copied in to the service's user.
    fn own_tree(&self, path: &Path) -> Result<(), String> {
        self.own(path, Owner::User)?;
        if path.is_dir() {
            for entry in std::fs::read_dir(path).map_err(|e| e.to_string())?.flatten() {
                self.own_tree(&entry.path())?;
            }
        }
        Ok(())
    }

    /// The installed program, as the service's user: as root, in a child whose privileges are dropped before it runs
    /// anything; otherwise as the user running this.
    fn as_user(&self, args: &[String]) -> std::process::Command {
        let program = self.install.program.join("bin/polybius");
        let mut command = std::process::Command::new(&program);
        command.args(args).env_clear();
        command.env("PATH", "/usr/local/bin:/usr/bin:/bin").env("LANG", "C.UTF-8");
        command.env("POLYBIUS_HOME", &self.install.program);
        command.env("HOME", if self.options.system { self.install.data.join("home") } else { home_or_tmp() });
        command.current_dir(&self.install.data);
        if self.options.system
            && let Some((uid, gid)) = self.account
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: setgroups is async-signal-safe and touches no memory of the parent's; it runs in the child
            // before it execs, and the uid and gid are set after it by the standard library.
            unsafe {
                command.pre_exec(|| {
                    if libc::setgroups(0, std::ptr::null()) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            command.gid(gid).uid(uid);
        }
        command
    }

    /// The packages Playwright's browsers need that the system lacks, as the service's user reads them (each name
    /// checked: letters, digits and `+-.:` only).
    fn browser_libraries(&self) -> Result<Vec<String>, String> {
        let output = self.as_user(&["tools".into(), "libraries".into()]).output().map_err(|e| e.to_string())?;
        if !output.status.success() {
            return Ok(Vec::new());
        }
        let said = String::from_utf8_lossy(&output.stdout);
        Ok(said
            .split_whitespace()
            .filter(|name| name.chars().all(|c| c.is_ascii_alphanumeric() || "+-.:".contains(c)))
            .map(str::to_owned)
            .collect())
    }
}

/// The current user's home, else `/tmp`.
fn home_or_tmp() -> PathBuf {
    std::env::var_os("HOME").filter(|h| !h.is_empty()).map_or_else(|| PathBuf::from("/tmp"), PathBuf::from)
}

/// Copies a file or a folder (whole) to `to`, beside it first, then in its place.
fn copy_into(from: &Path, to: &Path, mode: u32) -> Result<(), String> {
    let part = to.with_extension("polybius-part");
    let _ = std::fs::remove_dir_all(&part);
    let _ = std::fs::remove_file(&part);
    if from.is_dir() {
        crate::backups::copy_plain(from, &part).map_err(|e| format!("{}: {e}", from.display()))?;
        if to.is_dir() {
            std::fs::remove_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
        }
    } else {
        std::fs::copy(from, &part).map_err(|e| format!("{}: {e}", from.display()))?;
        std::fs::set_permissions(&part, std::fs::Permissions::from_mode(mode)).map_err(|e| e.to_string())?;
    }
    std::fs::rename(&part, to).map_err(|e| format!("{}: {e}", to.display()))
}

/// Runs a command, quietly: whether it succeeded.
fn quiet(command: &[String]) -> bool {
    std::process::Command::new(&command[0])
        .args(&command[1..])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Runs a command, its output shown: why it failed, if it did.
fn loud(command: &[String]) -> Result<(), String> {
    let status = std::process::Command::new(&command[0])
        .args(&command[1..])
        .status()
        .map_err(|e| format!("{} could not run: {e}", command[0]))?;
    if status.success() { Ok(()) } else { Err(format!("{} failed ({status})", command.join(" "))) }
}

/// The first build of the program, as the service's user (`polybius install --source`): the source cloned into the
/// caches' `build/`, built with the tools (Rust, trunk, Node) as an update builds, then the binary and the web client
/// put in the program's folder.
pub async fn build_first(source: &str) -> Result<(), String> {
    let roots = program::roots_given().ok_or("This is no installed Polybius (POLYBIUS_HOME names none)")?;
    let layout = crate::layout::Layout::with_roots(roots.clone(), program::default_data(), "first-build", "claude");
    let build = layout.build().ok_or("There is no folder to build in")?;
    let _ = std::fs::remove_dir_all(&build);
    let run = |command: &mut std::process::Command, what: &str| -> Result<(), String> {
        let status = command.status().map_err(|e| format!("{what} could not run: {e}"))?;
        if status.success() { Ok(()) } else { Err(format!("{what} failed ({status})")) }
    };
    run(std::process::Command::new("git").args(["clone", "--depth", "1", source]).arg(&build), "git clone")?;
    let mut path: Vec<PathBuf> = Vec::new();
    let mut env: Vec<(String, String)> = Vec::new();
    for name in ["trunk", "rust", "node"] {
        let (Some(tool), Some((version, at))) = (crate::tools::tool(name), crate::tools::current(&layout, name)) else {
            return Err(format!("{name} is not installed with the tools: polybius tools install {name}"));
        };
        let (more, vars) = crate::tools::on_server(tool, &version, &at);
        path.extend(more);
        env.extend(vars);
    }
    path.extend(["/usr/local/bin", "/usr/bin", "/bin"].map(PathBuf::from));
    let joined = std::env::join_paths(path).map_err(|e| e.to_string())?;
    let build_in = |dir: &Path, args: &[&str]| {
        let mut command = std::process::Command::new("nice");
        command.arg("-n").arg("19").args(args).current_dir(dir).env("PATH", &joined).env("CARGO_BUILD_JOBS", "2");
        command.envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        command
    };
    run(&mut build_in(&build, &["cargo", "build", "--release", "-p", "polybius-server"]), "cargo build")?;
    run(&mut build_in(&build.join("crates/web"), &["trunk", "build", "--release"]), "trunk build")?;
    copy_into(&build.join("target/release/polybius"), &roots.program.join("bin/polybius"), 0o755)?;
    copy_into(&build.join("crates/web/dist"), &roots.program.join("web"), 0o755)?;
    println!("Built from {source}, and put in {}.", roots.program.display());
    Ok(())
}

/// What is not as it should be in an installation (`--check`): its roots, their modes, its mark, its unit.
pub fn problems(options: &Options, install: &Install) -> Vec<String> {
    let mut found = Vec::new();
    for step in plan(options, install) {
        match step {
            Step::Folder { path, mode, .. } => match std::fs::metadata(&path) {
                Ok(meta) if meta.is_dir() && meta.permissions().mode() & 0o7777 == mode => {}
                Ok(meta) if meta.is_dir() => {
                    found.push(format!("{} has mode {:04o}, not {mode:04o}", path.display(), meta.permissions().mode() & 0o7777))
                }
                _ => found.push(format!("{} is not there", path.display())),
            },
            Step::File { path, keep, text, .. } => match std::fs::read_to_string(&path) {
                Ok(_) if keep => {}
                Ok(there) if there == text => {}
                Ok(_) => found.push(format!("{} is not as Polybius writes it", path.display())),
                Err(_) => found.push(format!("{} is not there", path.display())),
            },
            _ => {}
        }
    }
    if program::read_mark(&install.program).as_ref() != Some(install) {
        found.push(format!("{} does not name these roots", install.program.join(program::MARK).display()));
    }
    if !install.program.join("bin/polybius").is_file() {
        found.push(format!("{} is not there", install.program.join("bin/polybius").display()));
    }
    let unit = options.prefix.join("etc/systemd/system/polybius.service");
    if options.system && !unit.is_file() {
        found.push(format!("{} is not there", unit.display()));
    }
    found
}

/// `polybius install …`.
pub fn run(words: &[String]) -> Result<(), String> {
    let options = parse(words)?;
    let install = roots(&options.prefix, &options.user);
    if options.check {
        let found = problems(&options, &install);
        if found.is_empty() {
            println!("The installation under {} is as it should be.", options.prefix.display());
            return Ok(());
        }
        return Err(format!("The installation is not as it should be:\n  {}", found.join("\n  ")));
    }
    let steps = plan(&options, &install);
    if options.dry_run {
        for step in &steps {
            println!("{}", step.said());
        }
        return Ok(());
    }
    // SAFETY: geteuid has no preconditions and cannot fail.
    let root = unsafe { libc::geteuid() } == 0;
    if options.system && !root {
        return Err("Installing Polybius on the system takes root: sudo polybius install (or --no-system with --prefix, to \
                    try it as yourself)."
            .into());
    }
    if !options.system && root {
        return Err("--no-system installs as the user running it: not as root.".into());
    }
    let mut runner = Runner { options: &options, install: &install, account: account(&options.user) };
    for step in &steps {
        println!("{}", step.said());
        runner.run(step)?;
    }
    if options.system {
        println!("Polybius is installed and started: polybius install --check says whether all is as it should be.");
    } else {
        println!("Polybius is installed under {}, its system left alone.", options.prefix.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(said: &[&str]) -> Vec<String> {
        said.iter().map(|w| (*w).to_owned()).collect()
    }

    #[test]
    fn the_words_say_where_and_how() {
        let options = parse(&words(&["--prefix", "/tmp/pfx", "--no-system", "--dry-run"])).unwrap();
        assert_eq!((options.prefix.as_path(), options.system, options.dry_run), (Path::new("/tmp/pfx"), false, true));
        assert_eq!(options.user, "polybius");
        assert_eq!(parse(&words(&["--user=bo"])).unwrap().user, "bo");
        assert!(parse(&words(&["--prefix", "relative"])).is_err());
        assert!(parse(&words(&["--user", "Root!"])).is_err());
        assert!(parse(&words(&["--source", "/src", "--binary", "/b"])).is_err());
        assert!(parse(&words(&["--frobnicate"])).is_err());
    }

    #[test]
    fn the_unit_and_the_sudoers_rule_name_the_installation() {
        let install = roots(Path::new("/"), "polybius");
        let unit = unit(&install, 990);
        for line in [
            "User=polybius",
            "SupplementaryGroups=video render systemd-journal",
            "EnvironmentFile=-/etc/polybius/env",
            "Environment=XDG_RUNTIME_DIR=/run/user/990",
            "After=network-online.target tailscaled.service user@990.service",
            "ExecStart=/opt/polybius/bin/polybius serve",
            "RuntimeDirectory=polybius",
            "RuntimeDirectoryPreserve=yes",
            "LimitMEMLOCK=8M:512M",
            "NoNewPrivileges=yes",
            "ProtectSystem=full",
        ] {
            assert!(unit.lines().any(|l| l == line), "{line} not in:\n{unit}");
        }
        assert!(!unit.contains("ProtectHome") && !unit.contains("PrivateTmp"));
        // Voice messages come first (2026-12-04): the service, and its transcription worker with it, keeps the
        // processor's normal priority.
        assert!(!unit.contains("Nice="), "{unit}");
        assert!(sudoers(&install).contains("%polybius-admins ALL=(polybius) NOPASSWD: /opt/polybius/bin/polybius"));
    }

    #[test]
    fn an_install_under_a_prefix_writes_the_whole_tree_as_an_ordinary_user() {
        // SAFETY: geteuid has no preconditions and cannot fail.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let prefix = std::env::temp_dir().join(format!("polybius-install-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&prefix);
        let binary = prefix.join("given/polybius");
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::write(&binary, b"#!/bin/sh\nexit 0\n").unwrap();
        let options = parse(&words(&["--prefix", &prefix.to_string_lossy(), "--no-system", "--binary", &binary.to_string_lossy()]))
            .unwrap();
        let install = roots(&prefix, "polybius");
        let mut runner = Runner { options: &options, install: &install, account: None };
        for step in plan(&options, &install) {
            if matches!(step, Step::AsUser { .. } | Step::BrowserLibraries) {
                continue;
            }
            runner.run(&step).unwrap_or_else(|e| panic!("{}: {e}", step.said()));
        }
        assert_eq!(program::read_mark(&install.program), Some(install.clone()));
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode(&install.config), 0o750);
        assert_eq!(mode(&install.config.join("env")), 0o640);
        assert_eq!(mode(&install.data), 0o700);
        assert_eq!(mode(&prefix.join("etc/sudoers.d/polybius")), 0o440);
        assert!(install.program.join("bin/polybius").is_file());
        assert!(prefix.join("usr/local/bin/polybius").is_file(), "the launcher");
        let target: crate::launcher::Target =
            serde_json::from_slice(&std::fs::read(prefix.join("usr/local/lib/polybius/launcher.json")).unwrap()).unwrap();
        assert_eq!((target.program, target.user.as_str()), (install.program.clone(), "polybius"));
        assert_eq!(mode(&install.config.join("root-proof")), 0o400);
        assert_eq!(
            crate::launcher::target_file(&prefix.join("usr/local/bin/polybius")),
            Some(prefix.join("usr/local/lib/polybius/launcher.json"))
        );
        // Its settings, once there, are never written over.
        std::fs::write(install.config.join("env"), b"POLYBIUS_URL=https://polybius.example.com\n").unwrap();
        for step in plan(&options, &install) {
            if let Step::File { keep: true, .. } = step {
                runner.run(&step).unwrap();
            }
        }
        assert_eq!(std::fs::read(install.config.join("env")).unwrap(), b"POLYBIUS_URL=https://polybius.example.com\n");
        // Checked: as it should be (the system's own part left out); a mode changed is said.
        assert_eq!(problems(&options, &install), Vec::<String>::new());
        std::fs::set_permissions(&install.data, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(problems(&options, &install).iter().any(|p| p.contains("mode 0755")));
        // The layout found from the installed data folder is the installation's.
        let layout = crate::layout::Layout::found_with(install.data.clone(), Some(crate::layout::Roots::of(&install)));
        assert_eq!(layout.environment(), install.config.join("env"));
        std::fs::remove_dir_all(&prefix).unwrap();
    }

    #[test]
    fn the_unit_passes_systemds_own_check() {
        if crate::work::which("systemd-analyze").is_none() {
            return;
        }
        let prefix = std::env::temp_dir().join(format!("polybius-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&prefix);
        let install = roots(&prefix, "polybius");
        std::fs::create_dir_all(install.program.join("bin")).unwrap();
        let program = install.program.join("bin/polybius");
        std::fs::write(&program, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let unit_file = prefix.join("polybius.service");
        std::fs::write(&unit_file, unit(&install, 990)).unwrap();
        let out = std::process::Command::new("systemd-analyze").arg("verify").arg(&unit_file).output().unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        // (A system without that user, or without systemd running, says so: only the unit's own faults count.)
        let faults: Vec<&str> = said
            .lines()
            .filter(|l| !l.contains("user") && !l.contains("User") && !l.contains("System has not been booted") && !l.contains("Failed to"))
            .filter(|l| l.contains("polybius.service"))
            .collect();
        assert!(faults.is_empty(), "{said}");
        std::fs::remove_dir_all(&prefix).unwrap();
    }
}
