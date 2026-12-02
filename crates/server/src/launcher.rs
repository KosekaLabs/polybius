//! The command line as root, and for everyone else on the server: `/usr/local/bin/polybius` is a root-owned copy of
//! Polybius's binary that acts as a launcher (it finds `../lib/polybius/launcher.json` beside itself, which
//! `sudo polybius install` writes with it, and only it replaces either). It never runs the installation's commands
//! itself: it hands them to the installed program (`/opt/polybius/bin/polybius`, which updates replace), run as the
//! service's user, never as root.
//!
//! - Run as root (`sudo polybius admin grant ada`): while still root, it connects to the server's command socket (so the
//!   server sees root asking, by the socket's credentials) or, with the server stopped, opens the installation's
//!   root-only proof file (`<settings>/root-proof`); then it drops to the service's user (its groups, then its group,
//!   then its user, for good) and runs the installed program, handing it that open descriptor (`POLYBIUS_ROOT_FD`).
//!   Nothing it writes in the data ever belongs to root.
//! - Run as the service's user: the installed program, as it is.
//! - Run by anyone else: the installed program through `sudo -u <the service's user>`, which the `polybius-admins` group
//!   may do without a password (see `install`).

use std::{
    ffi::OsString,
    os::fd::{AsRawFd, OwnedFd},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

/// The variable that hands the installed program the descriptor proving root asked.
pub const ROOT_FD: &str = "POLYBIUS_ROOT_FD";
/// The file in the settings' folder only root may open: holding it open proves root asked.
pub const PROOF: &str = "root-proof";

/// What the launcher knows of the installation (`launcher.json`, root's).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    /// The program's folder (its `bin/polybius`).
    pub program: PathBuf,
    /// The settings' folder (its root-only proof file).
    pub config: PathBuf,
    /// The sockets' folder (the command socket).
    pub run: PathBuf,
    /// The service's user.
    pub user: String,
}

/// Where a launcher at `exe` finds what it launches: `../lib/polybius/launcher.json` beside it.
pub fn target_file(exe: &Path) -> Option<PathBuf> {
    Some(exe.parent()?.parent()?.join("lib/polybius/launcher.json"))
}

/// What the launcher does.
#[derive(Debug, PartialEq, Eq)]
pub enum Launch {
    /// Runs `program` with `args` as the service's user (dropping to it first: its numbers, if root), handing it the
    /// descriptor proving root asked, if any.
    Run { program: PathBuf, args: Vec<OsString>, drop_to: Option<(u32, u32)>, proof: Option<i32> },
    /// Runs it through `sudo -u <user>`.
    Sudo { user: String, program: PathBuf, args: Vec<OsString> },
    /// Refuses, saying why.
    Refuse(String),
}

/// What the launcher may ask of the system, so the tests can stand in for root.
pub trait System {
    fn euid(&self) -> u32;
    /// The user's numbers (uid, gid), if the system has it.
    fn account(&self, user: &str) -> Option<(u32, u32)>;
    /// The command socket, connected: its descriptor (none if the server is not running).
    fn connect(&self, socket: &Path) -> Option<OwnedFd>;
    /// The proof file, opened to read: its descriptor (none if it cannot be).
    fn open_proof(&self, file: &Path) -> Option<OwnedFd>;
}

/// What to do with `args` (the command line's words), for `target`, on `system`. The descriptor opened as root, if any,
/// is returned with it, to be kept open across the drop and the program's start.
pub fn plan(system: &dyn System, target: &Target, args: Vec<OsString>) -> (Launch, Option<OwnedFd>) {
    let program = target.program.join("bin/polybius");
    let Some((uid, gid)) = system.account(&target.user) else {
        return (Launch::Refuse(format!("The system has no user {}: run sudo polybius install.", target.user)), None);
    };
    if uid == 0 {
        return (Launch::Refuse("Polybius never runs as root: its installation names root as its user.".into()), None);
    }
    let euid = system.euid();
    if euid == 0 {
        let held = system
            .connect(&target.run.join("polybius.sock"))
            .or_else(|| system.open_proof(&target.config.join(PROOF)));
        let proof = held.as_ref().map(AsRawFd::as_raw_fd);
        return (Launch::Run { program, args, drop_to: Some((uid, gid)), proof }, held);
    }
    if euid == uid {
        return (Launch::Run { program, args, drop_to: None, proof: None }, None);
    }
    (Launch::Sudo { user: target.user.clone(), program, args }, None)
}

/// The system itself.
struct Real;

impl System for Real {
    fn euid(&self) -> u32 {
        // SAFETY: geteuid has no preconditions and cannot fail.
        unsafe { libc::geteuid() }
    }

    fn account(&self, user: &str) -> Option<(u32, u32)> {
        let name = std::ffi::CString::new(user).ok()?;
        // SAFETY: getpwnam reads a valid C string and returns a pointer into static storage (or null), read at once.
        let entry = unsafe { libc::getpwnam(name.as_ptr()) };
        // SAFETY: when not null, a valid passwd entry until the next call.
        (!entry.is_null()).then(|| unsafe { ((*entry).pw_uid, (*entry).pw_gid) })
    }

    fn connect(&self, socket: &Path) -> Option<OwnedFd> {
        std::os::unix::net::UnixStream::connect(socket).ok().map(OwnedFd::from)
    }

    fn open_proof(&self, file: &Path) -> Option<OwnedFd> {
        std::fs::File::open(file).ok().map(OwnedFd::from)
    }
}

/// Drops this process to `uid` and `gid` for good: no supplementary group, then the group, then the user (real, effective
/// and saved), and checks it cannot come back.
fn drop_to(uid: u32, gid: u32) -> Result<(), String> {
    // SAFETY: plain calls that change this process's own user and groups, with no pointer but the empty list's.
    let done = unsafe {
        libc::setgroups(0, std::ptr::null()) == 0 && libc::setresgid(gid, gid, gid) == 0 && libc::setresuid(uid, uid, uid) == 0
    };
    if !done {
        return Err(format!("could not become the service's user: {}", std::io::Error::last_os_error()));
    }
    // SAFETY: as above; this one must fail.
    if unsafe { libc::setuid(0) } == 0 || unsafe { libc::geteuid() } != uid {
        return Err("could not drop root for good".into());
    }
    Ok(())
}

/// Runs the launcher when this binary is one (see the module's notes): never returns then. Returns when it is not.
pub fn launch_if_launcher() {
    use std::os::unix::fs::MetadataExt;
    let Ok(exe) = std::env::current_exe() else { return };
    let Some(file) = target_file(&exe) else { return };
    // (Only a launcher root installed is one: its file root's, and no one else's to change; anything else beside a
    // binary is not followed.)
    let Ok(meta) = std::fs::metadata(&file) else { return };
    if meta.uid() != 0 || meta.mode() & 0o022 != 0 {
        return;
    }
    let Ok(bytes) = std::fs::read(&file) else { return };
    let code = match launch(&file, &bytes) {
        Ok(never) => match never {},
        Err(why) => {
            eprintln!("polybius: {why}");
            1
        }
    };
    std::process::exit(code);
}

/// The launcher's work (see `launch_if_launcher`).
fn launch(file: &Path, bytes: &[u8]) -> Result<std::convert::Infallible, String> {
    use std::os::unix::process::CommandExt;
    let target: Target = serde_json::from_slice(bytes).map_err(|e| format!("{} could not be read: {e}", file.display()))?;
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let (launch, held) = plan(&Real, &target, args);
    match launch {
        Launch::Refuse(why) => Err(why),
        Launch::Sudo { user, program, args } => {
            let error = std::process::Command::new("sudo").arg("-u").arg(&user).arg("--").arg(&program).args(&args).exec();
            Err(format!("sudo could not run: {error}"))
        }
        Launch::Run { program, args, drop_to: to, proof } => {
            if let Some(fd) = proof {
                // (Kept open across the program's start: every other descriptor closes there.)
                // SAFETY: fcntl on a descriptor this process holds open (`held`).
                unsafe { libc::fcntl(fd, libc::F_SETFD, 0) };
            }
            if let Some((uid, gid)) = to {
                drop_to(uid, gid)?;
            }
            let mut command = std::process::Command::new(&program);
            command.args(&args);
            if let Some(fd) = proof {
                command.env(ROOT_FD, fd.to_string());
            }
            let error = command.exec();
            drop(held);
            Err(format!("{} could not run: {error}", program.display()))
        }
    }
}

/// What the descriptor handed by the launcher proves, if one was handed (and holds what it should).
#[derive(Debug)]
pub enum Proof {
    /// The command socket, connected by root: the server sees root asking.
    Socket(std::os::unix::net::UnixStream),
    /// The root-only proof file, opened by root: the server is stopped.
    File,
}

/// The proof the launcher handed this process (`POLYBIUS_ROOT_FD`), checked: a socket connected to the command
/// socket at `socket`, or the root-only file at `proof` (root's, readable by root alone). None otherwise.
pub fn handed(socket: &Path, proof: &Path) -> Option<Proof> {
    use std::os::{fd::FromRawFd, unix::fs::MetadataExt};
    let fd: i32 = std::env::var(ROOT_FD).ok()?.parse().ok()?;
    // SAFETY: unset at once, so it is read once; then the descriptor is checked to be open before it is owned.
    unsafe { std::env::remove_var(ROOT_FD) };
    // SAFETY: fcntl only asks about the descriptor.
    if fd < 3 || unsafe { libc::fcntl(fd, libc::F_GETFD) } == -1 {
        return None;
    }
    // SAFETY: an open descriptor handed to this process for it to own, checked open above, owned once.
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    let file = std::fs::File::from(owned);
    let meta = file.metadata().ok()?;
    if std::os::unix::fs::FileTypeExt::is_socket(&meta.file_type()) {
        let stream = std::os::unix::net::UnixStream::from(OwnedFd::from(file));
        let peer = stream.peer_addr().ok()?;
        return (peer.as_pathname() == Some(socket)).then_some(Proof::Socket(stream));
    }
    let named = std::fs::read_link(format!("/proc/self/fd/{fd}")).ok()?;
    let root_only = meta.uid() == 0 && meta.mode() & 0o077 == 0;
    (root_only && named == proof).then_some(Proof::File)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        euid: u32,
        running: bool,
    }

    impl System for Fake {
        fn euid(&self) -> u32 {
            self.euid
        }
        fn account(&self, user: &str) -> Option<(u32, u32)> {
            match user {
                "polybius" => Some((990, 990)),
                "root" => Some((0, 0)),
                _ => None,
            }
        }
        fn connect(&self, _: &Path) -> Option<OwnedFd> {
            self.running.then(|| OwnedFd::from(std::fs::File::open("/dev/null").unwrap()))
        }
        fn open_proof(&self, _: &Path) -> Option<OwnedFd> {
            Some(OwnedFd::from(std::fs::File::open("/dev/null").unwrap()))
        }
    }

    fn target(user: &str) -> Target {
        Target { program: "/opt/polybius".into(), config: "/etc/polybius".into(), run: "/run/polybius".into(), user: user.into() }
    }

    #[test]
    fn root_hands_its_proof_to_the_program_run_as_the_services_user() {
        let args = vec![OsString::from("admin"), "grant".into(), "ada".into()];
        let program = PathBuf::from("/opt/polybius/bin/polybius");
        // Root, the server running: the socket, connected as root; then the drop.
        for running in [true, false] {
            let (launch, held) = plan(&Fake { euid: 0, running }, &target("polybius"), args.clone());
            let fd = held.as_ref().map(AsRawFd::as_raw_fd);
            assert!(fd.is_some(), "root holds its proof (the socket, or the proof file)");
            assert_eq!(launch, Launch::Run { program: program.clone(), args: args.clone(), drop_to: Some((990, 990)), proof: fd });
        }
        // The service's user: the program, as it is.
        let (launch, held) = plan(&Fake { euid: 990, running: true }, &target("polybius"), args.clone());
        assert!(held.is_none());
        assert_eq!(launch, Launch::Run { program: program.clone(), args: args.clone(), drop_to: None, proof: None });
        // Anyone else: through sudo.
        let (launch, _) = plan(&Fake { euid: 1000, running: true }, &target("polybius"), args.clone());
        assert_eq!(launch, Launch::Sudo { user: "polybius".into(), program, args: args.clone() });
        // Never root as the service's user, nor a user the system lacks.
        assert!(matches!(plan(&Fake { euid: 0, running: true }, &target("root"), args.clone()).0, Launch::Refuse(_)));
        assert!(matches!(plan(&Fake { euid: 0, running: true }, &target("cy"), args).0, Launch::Refuse(_)));
        assert_eq!(target_file(Path::new("/usr/local/bin/polybius")), Some(PathBuf::from("/usr/local/lib/polybius/launcher.json")));
    }

    #[test]
    fn a_proof_is_only_what_root_could_have_opened() {
        // (No descriptor handed: no proof; a file anyone may read is none either.)
        // SAFETY: tests that read this variable run in this test alone.
        unsafe { std::env::remove_var(ROOT_FD) };
        assert!(handed(Path::new("/run/polybius/polybius.sock"), Path::new("/etc/polybius/root-proof")).is_none());
        let file = std::fs::File::open("/etc/hostname").or_else(|_| std::fs::File::open("/dev/null")).unwrap();
        let fd = file.as_raw_fd();
        // SAFETY: as above.
        unsafe { std::env::set_var(ROOT_FD, fd.to_string()) };
        let named = std::fs::read_link(format!("/proc/self/fd/{fd}")).unwrap();
        assert!(handed(Path::new("/run/polybius/polybius.sock"), &named).is_none(), "readable by all: no proof");
        assert!(std::env::var(ROOT_FD).is_err(), "read once");
        std::mem::forget(file);
    }
}
