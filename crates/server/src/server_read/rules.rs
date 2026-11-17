//! Which programs `server_run` runs, and with what: a fixed list of programs that only read, each with rules on its
//! arguments that refuse whatever would write, change, follow forever, run another program or read a file of secrets.
//! A command is checked whole before anything runs, and run directly: no shell, so no globbing, no redirection, no
//! pipes, no variables.
//!
//! - Inherently read-only programs take their usual options, but those that read a list from a file (which would show
//!   it) or loop: `ls`, `stat`, `file`, `wc`, `du`, `df`, `find` (no `-exec`, `-execdir`, `-ok`, `-okdir`, `-delete`,
//!   `-fprint…`, `-fls`, `-files0-from`), `ps` (never `e`, which shows processes' environments), `free` (no `-s`, `-c`),
//!   `uptime`, `uname`, `id`, `whoami`, `lsblk`, `findmnt` (no `--poll`, `--tab-file`), `ss` (no `-K`, `-D`, `-F`, `-N`).
//! - Programs that read files' contents, whose files are checked as `server_read` checks them: `head`, `tail` (no
//!   `-f`, `-F`, `--follow`, `--pid`, `-s`), `grep` (`-r` but not `-R`, no `-f`; told to leave out the files and
//!   folders of secrets, and the workspace's own).
//! - Programs that could change things, held to what only reads: `journalctl` (its reading options only, `--user` and
//!   the system's), `systemctl` (`status`, `show`, `cat`, `list-units`, `list-unit-files`, `list-timers`,
//!   `list-sockets`, `list-dependencies`, `list-jobs`, `is-active`, `is-enabled`, `is-failed`, `is-system-running`,
//!   `get-default`), `nvidia-smi` (its queries), `ip` (`addr`, `link`, `route`, `neigh`, `rule`, `maddr`, `netns`,
//!   shown only), `docker` (`ps`, `images`, `inspect`, `logs`, `version`, `info`), `tailscale` (`status`,
//!   `serve status`, `funnel status`, `ip`, `version`), `git` (`log`, `show`, `status`, `diff`, `branch` (listing),
//!   `ls-files`, `rev-parse`, `cat-file`, `for-each-ref`, with `-C <path>`, in a repository no agent can write).
//! - `env`, with no arguments: the server's own environment, its secrets hidden.
//!
//! Each program's options are read as it reads them (short options grouped, values attached or apart, `--` ending
//! them); a long option given shorter than its name is refused when it could be one of those refused or one taking a
//! value, so nothing slips through as an abbreviation. No argument may hold `..` as a part of a path.

use std::path::PathBuf;

/// What a checked command runs: the program (by name, found in the system's folders), its arguments as they will be
/// given (with what Polybius adds), the files whose contents it reads (to check as `server_read` does), the git
/// repository it reads (to check no agent can write it), and how.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub program: &'static str,
    pub args: Vec<String>,
    /// Files and folders whose contents it reads, as given (absolute).
    pub reads: Vec<PathBuf>,
    /// The repository folder `git -C` names.
    pub repository: Option<PathBuf>,
    /// Whether it is `env`, answered by Polybius itself.
    pub builtin_env: bool,
    /// Whether grep is to be told what to leave out (the caller adds the workspace's folders).
    pub grep: bool,
}

impl Plan {
    fn new(program: &'static str, args: Vec<String>) -> Self {
        Plan { program, args, ..Plan::default() }
    }
}

/// The programs `server_run` runs.
pub const PROGRAMS: [&str; 26] = [
    "ls",
    "stat",
    "file",
    "wc",
    "du",
    "df",
    "find",
    "ps",
    "free",
    "uptime",
    "uname",
    "id",
    "whoami",
    "lsblk",
    "findmnt",
    "ss",
    "head",
    "tail",
    "grep",
    "journalctl",
    "systemctl",
    "nvidia-smi",
    "ip",
    "docker",
    "tailscale",
    "git",
];

/// A command, checked: what to run, or why it may not.
pub fn check(program: &str, args: &[String]) -> Result<Plan, String> {
    let program = program.trim();
    if let Some(bad) = args.iter().find(|a| has_parent(a)) {
        return Err(format!("`{bad}` goes up a folder (`..`): give paths whole, from the root."));
    }
    if let Some(bad) = args.iter().find(|a| a.contains('\0')) {
        return Err(format!("`{}` holds a NUL character.", bad.replace('\0', "\\0")));
    }
    match program {
        "env" if args.is_empty() => Ok(Plan { program: "env", builtin_env: true, ..Plan::default() }),
        "env" => Err("`env` takes no arguments: it only shows the server's environment (to run a program, name it).".into()),
        "ls" | "stat" | "df" | "uptime" | "uname" | "id" | "whoami" | "lsblk" => Ok(Plan::new(named(program), args.to_vec())),
        "file" => plain(
            program,
            args,
            "efFmP",
            &["exclude", "exclude-quiet", "files-from", "magic-file", "separator", "parameter"],
            "fmC",
            &["files-from", "magic-file", "compile"],
        ),
        "wc" => plain(program, args, "", &["files0-from", "total"], "", &["files0-from"]),
        "du" => plain(
            program,
            args,
            "BdtX",
            &["block-size", "max-depth", "threshold", "time-style", "exclude", "exclude-from", "files0-from"],
            "X",
            &["exclude-from", "files0-from"],
        ),
        "free" => plain(program, args, "sc", &["seconds", "count"], "sc", &["seconds", "count"]),
        "findmnt" => plain(
            program,
            args,
            "FNoOSTtwd",
            &["tab-file", "task", "output", "options", "source", "target", "timeout", "direction", "types", "id", "uniq-id"],
            "Fp",
            &["tab-file", "poll", "first-only-poll"],
        ),
        "ss" => plain(
            program,
            args,
            "fADFN",
            &["family", "query", "socket", "diag", "filter", "net"],
            "KDFN",
            &["kill", "diag", "filter", "net"],
        ),
        "find" => find(args),
        "ps" => ps(args),
        "head" | "tail" => head_tail(program, args),
        "grep" => grep(args),
        "journalctl" => journalctl(args),
        "systemctl" => systemctl(args),
        "nvidia-smi" => nvidia_smi(args),
        "ip" => ip(args),
        "docker" => docker(args),
        "tailscale" => tailscale(args),
        "git" => git(args),
        "" => Err("Name a program to run.".into()),
        other => Err(format!(
            "`{other}` is not among the programs that only read ({}, env). Run one of them, without a shell: no pipes, \
             no redirection, no globbing.",
            PROGRAMS.join(", ")
        )),
    }
}

/// The program's name, as the list holds it.
fn named(program: &str) -> &'static str {
    PROGRAMS.iter().find(|p| **p == program).copied().unwrap_or("")
}

/// Whether an argument holds `..` as a part of a path.
fn has_parent(arg: &str) -> bool {
    arg.split(['/', '=']).any(|part| part == "..")
}

// ---------------------------------------------------------------------------------------------------------------------
// Reading options as a program does.

/// One argument, as a program that reads options the usual way (getopt) reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Arg {
    /// A short option (`-x`), with its value if it takes one (`-n 5`, `-n5`).
    Short(char, Option<String>),
    /// A long option (`--name`), with its value if it was given one (`--name=v`) or takes one (`--name v`).
    Long(String, Option<String>),
    /// Anything else, and everything after `--`.
    Plain(String),
}

/// How a program reads its options: the short ones that take a value, and the long ones.
struct Syntax<'a> {
    short_valued: &'a str,
    long_valued: &'a [&'a str],
    /// Long options that take no value, known so they are not taken for a shorter form of another.
    long_flags: &'a [&'a str],
    /// Long options refused, which a shorter form must not reach either.
    long_refused: &'a [&'a str],
}

/// The arguments `args`, read as `syntax` says (see `Arg`). A long option shortened so it could be one taking a value
/// or one refused is refused, so a value is never read differently from how the program reads it.
fn scan(args: &[String], syntax: &Syntax) -> Result<Vec<Arg>, String> {
    let mut read = Vec::new();
    let mut at = 0;
    let mut options = true;
    while at < args.len() {
        let arg = &args[at];
        at += 1;
        if !options || arg == "-" || !arg.starts_with('-') {
            read.push(Arg::Plain(arg.clone()));
            continue;
        }
        if arg == "--" {
            options = false;
            continue;
        }
        if let Some(long) = arg.strip_prefix("--") {
            let (name, value) = match long.split_once('=') {
                Some((name, value)) => (name, Some(value.to_owned())),
                None => (long, None),
            };
            let known =
                syntax.long_valued.contains(&name) || syntax.long_refused.contains(&name) || syntax.long_flags.contains(&name);
            let shortened = syntax.long_valued.iter().chain(syntax.long_refused).any(|full| full.starts_with(name));
            if !known && shortened {
                return Err(format!("Write `--{name}` whole: shortened, it could be another option."));
            }
            let value = match value {
                None if syntax.long_valued.contains(&name) => {
                    let next = args.get(at).cloned().ok_or_else(|| format!("`--{name}` needs a value."))?;
                    at += 1;
                    Some(next)
                }
                value => value,
            };
            read.push(Arg::Long(name.to_owned(), value));
            continue;
        }
        let cluster: Vec<char> = arg[1..].chars().collect();
        let mut i = 0;
        while i < cluster.len() {
            let c = cluster[i];
            i += 1;
            if syntax.short_valued.contains(c) {
                let rest: String = cluster[i..].iter().collect();
                let value = if rest.is_empty() {
                    let next = args.get(at).cloned().ok_or_else(|| format!("`-{c}` needs a value."))?;
                    at += 1;
                    next
                } else {
                    rest
                };
                read.push(Arg::Short(c, Some(value)));
                break;
            }
            read.push(Arg::Short(c, None));
        }
    }
    Ok(read)
}

/// A long option's name as it is shown.
fn shown_long(name: &str) -> String {
    format!("--{name}")
}

/// A refusal of an option of `program`, with why.
fn refuse(program: &str, option: &str, why: &str) -> String {
    format!("`{program}` runs here without `{option}`: {why}.")
}

/// A read-only program, with the short and long options it refuses (`short_refused`, `long_refused`).
fn plain(
    program: &str,
    args: &[String],
    short_valued: &str,
    long_valued: &[&str],
    short_refused: &str,
    long_refused: &[&str],
) -> Result<Plan, String> {
    let read = scan(args, &Syntax { short_valued, long_valued, long_flags: &[], long_refused })?;
    for arg in &read {
        match arg {
            Arg::Short(c, _) if short_refused.contains(*c) => {
                return Err(refuse(program, &format!("-{c}"), "it would write, loop, act or read a list from a file"));
            }
            Arg::Long(name, _) if long_refused.contains(&name.as_str()) => {
                return Err(refuse(program, &shown_long(name), "it would write, loop, act or read a list from a file"));
            }
            _ => {}
        }
    }
    Ok(Plan::new(named(program), args.to_vec()))
}

// ---------------------------------------------------------------------------------------------------------------------
// The programs with rules of their own.

/// `find`: its tests and printing, never an action that runs, deletes or writes, nor starting points from a file.
fn find(args: &[String]) -> Result<Plan, String> {
    const REFUSED: [&str; 7] = ["-exec", "-execdir", "-ok", "-okdir", "-delete", "-fls", "-files0-from"];
    for arg in args {
        if REFUSED.contains(&arg.as_str()) || arg.starts_with("-fprint") {
            return Err(refuse("find", arg, "it runs a program, deletes or writes a file, or reads a list from a file"));
        }
    }
    Ok(Plan::new("find", args.to_vec()))
}

/// The BSD-style words `ps` takes (no dash), none showing processes' environments (`e`).
const PS_WORDS: [&str; 17] =
    ["a", "u", "x", "f", "w", "ww", "ax", "aux", "auxf", "auxw", "auxww", "auxwwf", "axf", "axu", "axjf", "axl", "ajx"];

/// `ps`: any of its UNIX and GNU options, and the BSD-style words of `PS_WORDS` only.
fn ps(args: &[String]) -> Result<Plan, String> {
    let syntax = Syntax {
        short_valued: "oOpqstuUgGCk",
        long_valued: &[
            "format",
            "pid",
            "ppid",
            "sort",
            "user",
            "User",
            "group",
            "Group",
            "sid",
            "tty",
            "cols",
            "columns",
            "width",
            "rows",
            "lines",
            "quick-pid",
        ],
        long_flags: &[],
        long_refused: &[],
    };
    for arg in scan(args, &syntax)? {
        if let Arg::Plain(word) = arg
            && !PS_WORDS.contains(&word.as_str())
        {
            return Err(format!(
                "`ps` takes its options with a dash here (`-ef`, `-o pid,args`), or one of the words {} (never `e`, \
                 which shows processes' environments).",
                PS_WORDS.join(", ")
            ));
        }
    }
    Ok(Plan::new("ps", args.to_vec()))
}

/// Whether `value` is a count for head and tail (`20`, `-5`, `+3`, `2K`, `1MiB`).
fn count(value: &str) -> bool {
    let digits = value.trim_start_matches(['+', '-']);
    let number = digits.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    !number.is_empty() && number.chars().all(|c| c.is_ascii_digit()) && digits.len() - number.len() <= 3
}

/// `head` and `tail`: how many lines or bytes, from files checked as `server_read` checks them; `tail` never follows.
fn head_tail(program: &str, args: &[String]) -> Result<Plan, String> {
    let program = named(program);
    let mut plan = Plan::new(program, args.to_vec());
    // (`-20`, the old way to say 20 lines.)
    let given: Vec<String> = args
        .iter()
        .map(|a| if a.len() > 1 && a.starts_with('-') && count(&a[1..]) { format!("-n{}", &a[1..]) } else { a.clone() })
        .collect();
    let syntax = Syntax {
        short_valued: "nc",
        long_valued: &["lines", "bytes"],
        long_flags: &["quiet", "silent", "verbose", "zero-terminated"],
        long_refused: &["follow", "pid", "sleep-interval", "retry", "max-unchanged-stats"],
    };
    for arg in scan(&given, &syntax)? {
        match arg {
            Arg::Short('n' | 'c', Some(value)) | Arg::Long(_, Some(value)) if !count(&value) => {
                return Err(format!("`{value}` is not a number of lines or bytes for `{program}`."));
            }
            Arg::Short('n' | 'c', _) | Arg::Short('q' | 'v' | 'z', None) => {}
            Arg::Long(name, _)
                if matches!(name.as_str(), "lines" | "bytes" | "quiet" | "silent" | "verbose" | "zero-terminated") => {}
            Arg::Short(c, _) => {
                return Err(refuse(
                    program,
                    &format!("-{c}"),
                    "only -n, -c, -q, -v and -z are taken (it never follows a file)",
                ));
            }
            Arg::Long(name, _) => {
                return Err(refuse(
                    program,
                    &shown_long(&name),
                    "only --lines, --bytes, --quiet, --verbose and --zero-terminated are taken (it never follows a file)",
                ));
            }
            Arg::Plain(path) => plan.reads.push(PathBuf::from(path)),
        }
    }
    if plan.reads.is_empty() {
        return Err(format!("Name the files `{program}` reads, as full paths."));
    }
    Ok(plan)
}

/// `grep`: searching files and folders (`-r`), never following links into others (`-R`) nor reading patterns from a
/// file; told what to leave out (see `secrets::grep_exclusions`).
fn grep(args: &[String]) -> Result<Plan, String> {
    let syntax = Syntax {
        short_valued: "efmABCdD",
        long_valued: &[
            "regexp",
            "file",
            "max-count",
            "after-context",
            "before-context",
            "context",
            "directories",
            "devices",
            "exclude",
            "exclude-dir",
            "exclude-from",
            "include",
            "label",
            "group-separator",
            "binary-files",
        ],
        long_flags: &[],
        // (`include`, which would take back the files every search leaves out, as grep heeds the last of them; the
        // pieces and colours that would cut a secret where hiding it cannot see it.)
        long_refused: &["file", "exclude-from", "dereference-recursive", "include", "only-matching", "color", "colour"],
    };
    let mut plan = Plan::new("grep", args.to_vec());
    plan.grep = true;
    // (How it reads folders and devices: never anything but these.)
    let way = |value: &str| match value {
        "skip" | "read" | "recurse" => Ok(()),
        _ => Err(format!("`{value}` is not a way grep reads folders or devices here (skip, read, recurse).")),
    };
    let mut pattern_given = false;
    let mut plain = Vec::new();
    for arg in scan(args, &syntax)? {
        match &arg {
            Arg::Short('f', _) => return Err(refuse("grep", "-f", "it would read patterns from a file")),
            Arg::Short('R', _) => return Err(refuse("grep", "-R", "it follows links into other folders: use -r")),
            Arg::Long(name, _) if name == "include" => {
                return Err(refuse(
                    "grep",
                    "--include",
                    "it would search again the files every search leaves out (keys, passwords, sign-ins)",
                ));
            }
            Arg::Short('o', _) => return Err(refuse("grep", "-o", PIECES)),
            Arg::Long(name, _) if matches!(name.as_str(), "only-matching" | "color" | "colour") => {
                return Err(refuse("grep", &shown_long(name), PIECES));
            }
            Arg::Long(name, _) if syntax.long_refused.contains(&name.as_str()) => {
                return Err(refuse(
                    "grep",
                    &shown_long(name),
                    "it would read patterns from a file, or follow links into other folders",
                ));
            }
            Arg::Short('e', _) => pattern_given = true,
            Arg::Long(name, _) if name == "regexp" => pattern_given = true,
            Arg::Short('d' | 'D', Some(value)) => way(value)?,
            Arg::Long(name, Some(value)) if name == "directories" || name == "devices" => way(value)?,
            Arg::Plain(word) => plain.push(word.clone()),
            _ => {}
        }
    }
    let files = if pattern_given { &plain[..] } else { plain.get(1..).unwrap_or_default() };
    if !pattern_given && plain.is_empty() {
        return Err("Give grep a pattern.".into());
    }
    for file in files {
        plan.reads.push(PathBuf::from(file));
    }
    if plan.reads.is_empty() {
        return Err("Name the files or folders grep searches, as full paths.".into());
    }
    Ok(plan)
}

/// Why grep and git show nothing in pieces or colours here.
const PIECES: &str = "it would cut what it shows into pieces where a secret could no longer be told, and hidden";

/// The options of `git log`, `show` and `diff` that cut lines into words (pieces, where a secret is no longer told).
const WORD_SPLITTING: [&str; 3] = ["word-diff", "word-diff-regex", "color-words"];

/// Whether `value` is one of `words`.
fn one_of(value: &str, words: &[&str]) -> bool {
    words.contains(&value)
}

/// `journalctl`: its reading options only (which unit, user or system, how many, since when, how shown), never
/// following, vacuuming, rotating, flushing or writing; no pager.
fn journalctl(args: &[String]) -> Result<Plan, String> {
    const FLAGS: [&str; 20] = [
        "user",
        "system",
        "reverse",
        "catalog",
        "quiet",
        "all",
        "dmesg",
        "merge",
        "utc",
        "no-hostname",
        "no-full",
        "full",
        "disk-usage",
        "list-boots",
        "header",
        "no-tail",
        "fields",
        "case-sensitive",
        "show-cursor",
        "no-pager",
    ];
    const VALUED: [&str; 16] = [
        "unit",
        "user-unit",
        "priority",
        "since",
        "until",
        "identifier",
        "exclude-identifier",
        "output",
        "output-fields",
        "grep",
        "facility",
        "cursor",
        "after-cursor",
        "field",
        "namespace",
        "case-sensitive",
    ];
    const OUTPUTS: [&str; 16] = [
        "short",
        "short-full",
        "short-iso",
        "short-iso-precise",
        "short-precise",
        "short-monotonic",
        "short-delta",
        "short-unix",
        "verbose",
        "export",
        "json",
        "json-pretty",
        "json-sse",
        "json-seq",
        "cat",
        "with-unit",
    ];
    let lines = |v: &str| v == "all" || count(v);
    let boot = |v: &str| v == "all" || count(v) || (v.len() == 32 && v.chars().all(|c| c.is_ascii_hexdigit()));
    // `-n` and `-b` take the next argument only when it is theirs (a number, a boot's id), as journalctl reads them:
    // written here as `--lines`/`--boot`, with their value attached if they have one.
    let mut given: Vec<String> = Vec::new();
    let mut at = 0;
    while at < args.len() {
        let arg = &args[at];
        at += 1;
        let (long, theirs): (&str, &dyn Fn(&str) -> bool) = match arg.as_str() {
            "-n" | "--lines" => ("lines", &lines),
            "-b" | "--boot" => ("boot", &boot),
            _ => {
                given.push(arg.clone());
                continue;
            }
        };
        match args.get(at) {
            Some(next) if theirs(next) => {
                given.push(format!("--{long}={next}"));
                at += 1;
            }
            _ => given.push(format!("--{long}")),
        }
    }
    let syntax = Syntax {
        short_valued: "uptoSUgcFMDnb",
        long_valued: &VALUED[..VALUED.len() - 1],
        long_flags: &FLAGS,
        long_refused: &[
            "follow",
            "vacuum-size",
            "vacuum-files",
            "vacuum-time",
            "rotate",
            "flush",
            "sync",
            "relinquish-var",
            "smart-relinquish-var",
            "setup-keys",
            "verify",
            "update-catalog",
            "cursor-file",
            "file",
            "directory",
            "root",
            "image",
            "machine",
            "new-id128",
            "pager-end",
        ],
    };
    let refused = |option: &str| {
        refuse(
            "journalctl",
            option,
            "only its reading options are taken (never -f or --follow, --vacuum…, --rotate, --flush, --cursor-file, another machine's or folder's journal)",
        )
    };
    for arg in scan(&given, &syntax)? {
        match &arg {
            Arg::Short('o', Some(v)) => {
                if !one_of(v, &OUTPUTS) {
                    return Err(format!("`{v}` is not one of journalctl's ways to show entries ({}).", OUTPUTS.join(", ")));
                }
            }
            Arg::Short('n', Some(v)) if !lines(v) => return Err("`-n` is a number of entries.".into()),
            Arg::Short('b', Some(v)) if !boot(v) => return Err("`-b` is a boot: its offset (0, -1) or its id.".into()),
            Arg::Short(c, None) if "rxqakmlN".contains(*c) => {}
            Arg::Short(c, Some(_)) if "uptSUgcFnb".contains(*c) => {}
            Arg::Short(c, _) => return Err(refused(&format!("-{c}"))),
            Arg::Long(name, value) => {
                let name = name.as_str();
                match (name, value.as_deref()) {
                    ("lines", None) | ("boot", None) => {}
                    ("lines", Some(v)) if lines(v) => {}
                    ("boot", Some(v)) if boot(v) => {}
                    ("output", Some(v)) if !one_of(v, &OUTPUTS) => {
                        return Err(format!("`{v}` is not one of journalctl's ways to show entries ({}).", OUTPUTS.join(", ")));
                    }
                    ("case-sensitive", Some(v)) if !one_of(v, &["yes", "no", "true", "false", "1", "0"]) => {
                        return Err("`--case-sensitive` is yes or no.".into());
                    }
                    (name, None) if FLAGS.contains(&name) => {}
                    (name, Some(_)) if VALUED.contains(&name) => {}
                    _ => return Err(refused(&shown_long(name))),
                }
            }
            // Matches (`_SYSTEMD_UNIT=x.service`, `+`) and programs' paths.
            Arg::Plain(word) => {
                if !(word.contains('=') || word == "+" || word.starts_with('/')) {
                    return Err(format!("`{word}` is not a match for journalctl (FIELD=VALUE, `+`, or a program's path)."));
                }
            }
        }
    }
    let mut args = vec!["--no-pager".to_owned()];
    args.extend(given);
    Ok(Plan::new("journalctl", args))
}

/// `systemctl`: what shows units and their state, `--user` and the system's, never what starts, stops, enables, edits
/// or reloads; no pager, never asking for a password.
fn systemctl(args: &[String]) -> Result<Plan, String> {
    const VERBS: [&str; 15] = [
        "status",
        "show",
        "cat",
        "list-units",
        "list-unit-files",
        "list-timers",
        "list-sockets",
        "list-dependencies",
        "list-jobs",
        "list-automounts",
        "is-active",
        "is-enabled",
        "is-failed",
        "is-system-running",
        "get-default",
    ];
    const FLAGS: [&str; 17] = [
        "user",
        "system",
        "all",
        "full",
        "no-legend",
        "plain",
        "failed",
        "recursive",
        "reverse",
        "after",
        "before",
        "value",
        "quiet",
        "no-ask-password",
        "show-types",
        "with-dependencies",
        "no-pager",
    ];
    const VALUED: [&str; 7] = ["type", "state", "property", "lines", "output", "legend", "timestamp"];
    let syntax = Syntax {
        short_valued: "tpPno",
        long_valued: &VALUED[..5],
        long_flags: &FLAGS,
        long_refused: &["host", "machine", "root", "image", "force", "now", "kill-whom", "signal", "runtime", "global"],
    };
    let mut verb: Option<String> = None;
    for arg in scan(args, &syntax)? {
        match arg {
            Arg::Short(c, _) if "alrq".contains(c) || "tpPno".contains(c) => {}
            Arg::Short(c, _) => {
                return Err(refuse("systemctl", &format!("-{c}"), "only its options that show units are taken"));
            }
            Arg::Long(name, value) => {
                let ok =
                    FLAGS.contains(&name.as_str()) && value.is_none() || VALUED.contains(&name.as_str()) && value.is_some();
                if !ok {
                    return Err(refuse("systemctl", &shown_long(&name), "only its options that show units are taken"));
                }
            }
            Arg::Plain(word) if verb.is_none() => {
                if !VERBS.contains(&word.as_str()) {
                    return Err(format!(
                        "`systemctl {word}` would change something or is not among what shows units here ({}).",
                        VERBS.join(", ")
                    ));
                }
                verb = Some(word);
            }
            Arg::Plain(_) => {}
        }
    }
    let mut args = args.to_vec();
    args.splice(0..0, ["--no-pager".to_owned(), "--no-ask-password".to_owned()]);
    Ok(Plan::new("systemctl", args))
}

/// `nvidia-smi`: its listing and queries (`-L`, `-q`, `--query-gpu=…`, `topo -m`), never what resets, sets limits or
/// modes, loops, or writes a file.
fn nvidia_smi(args: &[String]) -> Result<Plan, String> {
    const FLAGS: [&str; 10] = ["-L", "--list-gpus", "-q", "--query", "-x", "--xml-format", "-u", "--unit", "-h", "--help"];
    const VALUED: [&str; 4] = ["-i", "--id", "-d", "--display"];
    const QUERIES: [&str; 6] = [
        "--query-gpu",
        "--query-compute-apps",
        "--query-accounted-apps",
        "--query-supported-clocks",
        "--query-retired-pages",
        "--query-remapped-rows",
    ];
    if args.first().is_some_and(|a| a == "topo") {
        return match &args[1..] {
            [m] if m == "-m" || m == "--matrix" => Ok(Plan::new("nvidia-smi", args.to_vec())),
            _ => Err("`nvidia-smi topo` runs here with `-m` only.".into()),
        };
    }
    let mut at = 0;
    while at < args.len() {
        let arg = args[at].as_str();
        at += 1;
        let (name, attached) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg, None),
        };
        if FLAGS.contains(&arg) {
            continue;
        }
        if VALUED.contains(&name) || QUERIES.contains(&name) || name == "--format" {
            if attached.is_none() {
                if args.get(at).is_none_or(|v| v.starts_with('-')) {
                    return Err(format!("`{name}` needs a value."));
                }
                at += 1;
            }
            continue;
        }
        return Err(format!(
            "`nvidia-smi {arg}` is not one of its queries here ({}, {}, {}, --format, topo -m): nothing that resets, sets, \
             loops or writes a file.",
            FLAGS.join(", "),
            VALUED.join(", "),
            QUERIES.join(", ")
        ));
    }
    Ok(Plan::new("nvidia-smi", args.to_vec()))
}

/// `ip`: shows addresses, links, routes, neighbours, rules, multicast addresses and network namespaces, never changes
/// them, nor reads commands from a file or enters a namespace.
fn ip(args: &[String]) -> Result<Plan, String> {
    const FLAGS: [&str; 22] = [
        "4",
        "6",
        "br",
        "brief",
        "c",
        "color",
        "s",
        "stats",
        "statistics",
        "d",
        "details",
        "j",
        "json",
        "p",
        "pretty",
        "o",
        "oneline",
        "h",
        "human",
        "r",
        "resolve",
        "N",
    ];
    const OBJECTS: [&str; 18] = [
        "address",
        "addr",
        "a",
        "link",
        "l",
        "route",
        "r",
        "ro",
        "neighbour",
        "neighbor",
        "neigh",
        "n",
        "rule",
        "ru",
        "maddress",
        "maddr",
        "m",
        "netns",
    ];
    const SHOWING: [&str; 5] = ["show", "list", "ls", "lst", "get"];
    let mut words = args.iter();
    let mut object = None;
    for arg in words.by_ref() {
        if let Some(flag) = arg.strip_prefix("--").or_else(|| arg.strip_prefix('-')) {
            let name = flag.split_once('=').map_or(flag, |(n, _)| n);
            if !FLAGS.contains(&name) {
                return Err(refuse("ip", arg, "only its options that change how things are shown are taken"));
            }
            continue;
        }
        object = Some(arg.as_str());
        break;
    }
    let Some(object) = object else {
        return Err("Name what `ip` shows: addr, link, route, neigh, rule, maddr or netns.".into());
    };
    if !OBJECTS.contains(&object) {
        return Err(format!("`ip {object}` is not among what it shows here (addr, link, route, neigh, rule, maddr, netns)."));
    }
    if let Some(action) = words.next()
        && !SHOWING.contains(&action.as_str())
    {
        return Err(format!("`ip {object} {action}` would change something: only show (or list, get) is taken."));
    }
    if matches!(object, "netns") && args.iter().any(|a| a == "get") {
        return Err("`ip netns` only lists here.".into());
    }
    Ok(Plan::new("ip", args.to_vec()))
}

/// `docker`: lists containers and images, inspects them and shows a container's logs (never following), and its
/// version and state; no other host, context or configuration.
fn docker(args: &[String]) -> Result<Plan, String> {
    let Some(command) = args.first() else {
        return Err("Give `docker` what to show: ps, images, inspect, logs, version or info.".into());
    };
    let rest = &args[1..];
    let (short_ok, long_ok, short_valued, long_valued): (&str, &[&str], &str, &[&str]) = match command.as_str() {
        "ps" => (
            "aqslnf",
            &["all", "quiet", "size", "no-trunc", "latest", "last", "format", "filter"],
            "nf",
            &["last", "format", "filter"],
        ),
        "images" => ("aqf", &["all", "quiet", "no-trunc", "digests", "format", "filter", "tree"], "f", &["format", "filter"]),
        // (No template: one could print what is hidden, a container's environment, in another form.)
        "inspect" => ("s", &["type", "size"], "", &["type"]),
        "logs" => ("tn", &["tail", "since", "until", "timestamps", "details"], "n", &["tail", "since", "until"]),
        "version" | "info" => ("f", &["format"], "f", &["format"]),
        other => {
            return Err(format!(
                "`docker {other}` is not among what it shows here (ps, images, inspect, logs, version, info)."
            ));
        }
    };
    let syntax =
        Syntax { short_valued, long_valued, long_flags: long_ok, long_refused: &["follow", "host", "context", "config"] };
    let mut names = 0;
    for arg in scan(rest, &syntax)? {
        match arg {
            Arg::Short(c, _) if short_ok.contains(c) => {}
            Arg::Long(name, _) if long_ok.contains(&name.as_str()) => {}
            Arg::Short(c, _) => {
                return Err(refuse(
                    &format!("docker {command}"),
                    &format!("-{c}"),
                    "only its showing options are taken (never -f, which follows a log)",
                ));
            }
            Arg::Long(name, _) => {
                return Err(refuse(&format!("docker {command}"), &shown_long(&name), "only its showing options are taken"));
            }
            Arg::Plain(_) => names += 1,
        }
    }
    if command == "logs" && names != 1 {
        return Err("`docker logs` shows one container's logs: name it.".into());
    }
    Ok(Plan::new("docker", args.to_vec()))
}

/// `tailscale`: its state, what it serves and its addresses, never what changes them.
fn tailscale(args: &[String]) -> Result<Plan, String> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let flag = |f: &str, allowed: &[&str]| {
        let bare = f.trim_start_matches('-');
        let name = bare.split_once('=').map_or(bare, |(n, _)| n);
        f.starts_with('-') && allowed.contains(&name)
    };
    let ok = match words.as_slice() {
        ["status", rest @ ..] => rest.iter().all(|f| flag(f, &["json", "peers", "active", "self"])),
        ["serve" | "funnel", "status", rest @ ..] => rest.iter().all(|f| flag(f, &["json"])),
        ["ip", rest @ ..] => rest.iter().all(|f| matches!(*f, "-4" | "-6" | "-1")),
        ["version", rest @ ..] => rest.iter().all(|f| flag(f, &["json", "daemon"])),
        _ => false,
    };
    if !ok {
        return Err("`tailscale` runs here as `status` (with --json, --peers, --active, --self), `serve status`, \
                    `funnel status`, `ip` or `version`: nothing that changes it."
            .into());
    }
    Ok(Plan::new("tailscale", args.to_vec()))
}

/// The long options of `git branch` that list branches (its others make, move, copy or delete them).
const BRANCH_LISTING: [&str; 20] = [
    "all",
    "remotes",
    "verbose",
    "list",
    "contains",
    "no-contains",
    "merged",
    "no-merged",
    "points-at",
    "sort",
    "format",
    "show-current",
    "column",
    "no-column",
    "color",
    "no-color",
    "ignore-case",
    "abbrev",
    "no-abbrev",
    "omit-empty",
];

/// The empty tree's id: git reads attributes from it, so no `.gitattributes` asks it to run a filter.
pub const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// `git -C <path> <command>`: reading a repository's history, state and objects, never writing it, fetching, or
/// reading a file outside it (`diff --no-index`, a path given whole), and never running an external diff, a text
/// conversion, a pager or a hook.
fn git(args: &[String]) -> Result<Plan, String> {
    let mut at = 0;
    let mut repository: Option<PathBuf> = None;
    while let Some(arg) = args.get(at) {
        match arg.as_str() {
            "-C" => {
                let path = args.get(at + 1).ok_or("`-C` needs the repository's folder.")?;
                if repository.is_some() {
                    return Err("Give `git` one `-C`.".into());
                }
                if !path.starts_with('/') {
                    return Err("Give `git -C` the repository's folder as a full path.".into());
                }
                repository = Some(PathBuf::from(path));
                at += 2;
            }
            "--no-pager" | "-P" => at += 1,
            other if other.starts_with('-') => {
                return Err(refuse(
                    "git",
                    other,
                    "only `-C <folder>` comes before its command (no -c, --git-dir, --work-tree, --exec-path)",
                ));
            }
            _ => break,
        }
    }
    let Some(repository) = repository else {
        return Err("Give `git` the repository's folder: `git -C /full/path log`.".into());
    };
    let Some(command) = args.get(at) else {
        return Err(
            "Give `git` a command: log, show, status, diff, branch, ls-files, rev-parse, cat-file or for-each-ref.".into()
        );
    };
    let rest = &args[at + 1..];
    // (Long options refused in every command, and short ones; added: what keeps it from running anything.)
    let (long_refused, short_refused, added): (&[&str], &str, &[&str]) = match command.as_str() {
        "log" | "show" => (
            &["output", "ext-diff", "textconv", "open-files-in-pager", "word-diff", "word-diff-regex", "color-words"],
            "O",
            &["--no-ext-diff", "--no-textconv", "--ignore-submodules=all"],
        ),
        "diff" => (
            &["output", "ext-diff", "textconv", "no-index", "word-diff", "word-diff-regex", "color-words"],
            "O",
            &["--no-ext-diff", "--no-textconv", "--ignore-submodules=all"],
        ),
        "status" => (&[], "", &["--ignore-submodules=all"]),
        "branch" => (&[], "", &[]),
        "ls-files" => (&["exclude-from", "exclude-per-directory"], "X", &[]),
        "rev-parse" | "for-each-ref" => (&[], "", &[]),
        "cat-file" => (&["textconv", "filters"], "", &[]),
        other => {
            return Err(format!(
                "`git {other}` is not among what reads a repository here (log, show, status, diff, branch, ls-files, \
                 rev-parse, cat-file, for-each-ref)."
            ));
        }
    };
    let short_valued = match command.as_str() {
        "log" | "show" | "diff" => "nSGLOI",
        "ls-files" => "Xx",
        _ => "",
    };
    let long_valued: &[&str] = match command.as_str() {
        "branch" => &["contains", "no-contains", "merged", "no-merged", "points-at", "sort", "format"],
        _ => &[],
    };
    let long_flags: &[&str] = if command == "branch" { &BRANCH_LISTING } else { &[] };
    let read = scan(rest, &Syntax { short_valued, long_valued, long_flags, long_refused })?;
    let mut listing = false;
    let mut plain = 0;
    for arg in &read {
        match arg {
            Arg::Long(name, _) if WORD_SPLITTING.contains(&name.as_str()) => {
                return Err(refuse(&format!("git {command}"), &shown_long(name), PIECES));
            }
            Arg::Long(name, _) if long_refused.contains(&name.as_str()) => {
                return Err(refuse(
                    &format!("git {command}"),
                    &shown_long(name),
                    "it would write a file, run another program or read outside the repository",
                ));
            }
            Arg::Short(c, _) if short_refused.contains(*c) => {
                return Err(refuse(&format!("git {command}"), &format!("-{c}"), "it reads a list from a file"));
            }
            // `git branch` lists, with these options only (its others make, move, copy or delete branches).
            Arg::Long(name, _) if command == "branch" => {
                listing |= name == "list";
                if !BRANCH_LISTING.contains(&name.as_str()) {
                    return Err(refuse("git branch", &shown_long(name), "it changes branches: only listing is taken"));
                }
            }
            Arg::Short(c, _) if command == "branch" => {
                listing |= *c == 'l';
                if !"avrli".contains(*c) {
                    return Err(refuse("git branch", &format!("-{c}"), "it changes branches: only listing is taken"));
                }
            }
            Arg::Plain(word) => {
                plain += 1;
                if command == "diff" && (word.starts_with('/') || word.starts_with('~')) {
                    return Err(
                        "`git diff` takes paths inside the repository, as it names them (relative): a path given whole \
                                would compare files outside it."
                            .into(),
                    );
                }
            }
            _ => {}
        }
    }
    if command == "branch" && plain > 0 && !listing {
        return Err("`git branch NAME` makes a branch: to list those matching a pattern, add `--list`.".into());
    }
    let mut given = vec!["--no-pager".to_owned(), "-C".to_owned(), repository.display().to_string(), command.clone()];
    given.extend(added.iter().map(|a| (*a).to_owned()));
    given.extend(rest.iter().cloned());
    Ok(Plan { program: "git", args: given, repository: Some(repository), ..Plan::default() })
}

/// What git is set to for each command, above any repository's own settings: no file system monitor, hook, pager,
/// external diff, signature program, remote helper or submodule, so a repository's settings run nothing.
pub const GIT_SETTINGS: [(&str, &str); 14] = [
    ("core.fsmonitor", "false"),
    ("core.hooksPath", "/dev/null"),
    ("core.pager", "cat"),
    ("core.attributesFile", "/dev/null"),
    ("core.sshCommand", "false"),
    ("core.untrackedCache", "false"),
    ("diff.external", ""),
    ("gpg.program", "false"),
    ("gpg.ssh.program", "false"),
    ("gpg.x509.program", "false"),
    ("protocol.allow", "never"),
    ("submodule.recurse", "false"),
    ("status.submoduleSummary", "false"),
    ("log.showSignature", "false"),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn run(command: &str) -> Result<Plan, String> {
        let mut words = command.split_whitespace().map(str::to_owned);
        let program = words.next().unwrap_or_default();
        check(&program, &words.collect::<Vec<_>>())
    }

    fn allowed(commands: &[&str]) {
        for command in commands {
            assert!(run(command).is_ok(), "{command}: {:?}", run(command));
        }
    }

    fn refused(commands: &[&str]) {
        for command in commands {
            assert!(run(command).is_err(), "{command} is refused");
        }
    }

    #[test]
    fn only_listed_programs_run() {
        refused(&[
            "rm -rf /tmp/x",
            "bash -c ls",
            "sh",
            "cat /etc/hostname",
            "sudo ls",
            "kill 1",
            "python3 -c 1",
            "",
            "/usr/bin/ls /",
            "curl x",
        ]);
        allowed(&["ls -la /srv", "stat /etc/hostname", "df -h", "uptime", "uname -a", "id", "whoami", "lsblk -f", "env"]);
        // `env` shows the environment and runs nothing.
        refused(&["env rm -rf /", "env -i ls", "env FOO=1 ls"]);
        assert!(run("env").unwrap().builtin_env);
    }

    #[test]
    fn a_path_never_goes_up() {
        refused(&[
            "ls /srv/../etc",
            "ls ..",
            "head -n 5 /srv/a/../../etc/shadow",
            "git -C /srv/repo/.. log",
            "find /srv -newer=../x",
        ]);
        // (Two dots inside a word are not a folder: a range of commits.)
        allowed(&["git -C /srv/repo log main..dev", "git -C /srv/repo diff HEAD~1..HEAD"]);
    }

    #[test]
    fn find_never_acts() {
        allowed(&[
            "find /srv -name *.log -mtime -2",
            "find / -maxdepth 2 -type d -printf %p\\n",
            "find /var/log -size +10M -ls",
        ]);
        refused(&[
            "find /srv -exec rm {} ;",
            "find /srv -execdir ls ;",
            "find /srv -ok rm {} ;",
            "find /srv -okdir rm {} ;",
            "find /srv -delete",
            "find /srv -fprint /tmp/out",
            "find /srv -fprintf /tmp/out %p",
            "find /srv -fls /tmp/out",
            "find -files0-from /etc/hostname",
        ]);
    }

    #[test]
    fn head_and_tail_never_follow() {
        allowed(&[
            "tail -n 50 /var/log/syslog",
            "tail -50 /var/log/syslog",
            "head -c 1K /etc/hostname",
            "tail --lines=20 /var/log/a",
            "tail -qn5 /a /b",
            "head --lines 5 /a",
        ]);
        refused(&[
            "tail -f /var/log/syslog",
            "tail -F /var/log/syslog",
            "tail -fn 20 /var/log/syslog",
            "tail -nf /var/log/syslog",
            "tail --follow=name /var/log/syslog",
            "tail --fol /var/log/syslog",
            "tail --pid=1 /a",
            "tail -s 1 /a",
            "tail -n 5",
            "tail --lin 5 /a",
        ]);
        let plan = run("tail -n 5 /var/log/a /var/log/b").unwrap();
        assert_eq!(plan.reads, [PathBuf::from("/var/log/a"), PathBuf::from("/var/log/b")]);
    }

    #[test]
    fn grep_reads_only_what_it_is_given() {
        allowed(&[
            "grep -rn error /var/log",
            "grep -i -e warn -e error /var/log/syslog",
            "grep -C2 timeout /srv/app.log",
            "grep --exclude=*.log -r port /etc",
        ]);
        refused(&[
            "grep -f /home/sam/.ssh/id_rsa /etc/passwd",
            "grep --file=/x /etc/passwd",
            "grep -rf /x /etc",
            "grep -R error /srv",
            "grep --dereference-recursive error /srv",
            "grep --exclude-from=/x error /srv",
            // (What would take back the files every search leaves out, or cut lines where secrets are not seen.)
            "grep --include=*.toml -r port /etc",
            "grep -r --include=* -o .\\{1,8\\} /home/sam/.config",
            "grep --incl=* -r x /etc",
            "grep -ro x /srv",
            "grep --only-matching x /srv/a",
            "grep --only x /srv/a",
            "grep --color=always x /srv/a",
            "grep --colour=always x /srv/a",
            "grep --col=always x /srv/a",
            "grep error",
            "grep",
        ]);
        let plan = run("grep -rn error /var/log /srv/app").unwrap();
        assert!(plan.grep);
        assert_eq!(plan.reads, [PathBuf::from("/var/log"), PathBuf::from("/srv/app")]);
        assert_eq!(run("grep -e x /a").unwrap().reads, [PathBuf::from("/a")]);
    }

    #[test]
    fn the_others_read_only_too() {
        allowed(&[
            "ps aux",
            "ps -ef",
            "ps -eo pid,user,args --sort=-%mem",
            "ps -p 1 -o comm=",
            "free -h",
            "findmnt -o TARGET,SOURCE",
            "ss -tulpn",
            "du -sh /srv",
            "wc -l /etc/passwd",
            "file /bin/ls",
        ]);
        refused(&[
            "ps auxe",
            "ps e",
            "ps -ef e",
            "free -s 1",
            "free -c 3",
            "findmnt --poll",
            "findmnt -p",
            "findmnt --tab-file /etc/shadow",
            "findmnt -F /x",
            "ss -K dst 1.2.3.4",
            "ss -tK",
            "ss --kill",
            "ss -D /tmp/out",
            "ss --diag=/tmp/out",
            "ss -N other",
            "du --files0-from=/x",
            "du -X /x /srv",
            "wc --files0-from=/x",
            "file -f /x",
            "file -C",
            "file -m /x /bin/ls",
        ]);
    }

    #[test]
    fn journalctl_only_reads() {
        allowed(&[
            "journalctl -u polybius.service -n 100",
            "journalctl --user -u polybius -n 50 --no-hostname",
            "journalctl --user-unit=polybius --since=-1h",
            "journalctl -b -1 -p err",
            "journalctl -k -b",
            "journalctl -o json -n 5",
            "journalctl --disk-usage",
            "journalctl _SYSTEMD_UNIT=ssh.service -n 20",
            "journalctl -n -r",
            "journalctl --list-boots",
        ]);
        refused(&[
            "journalctl -f",
            "journalctl -u x -f",
            "journalctl --follow",
            "journalctl -n 10 -f",
            "journalctl --vacuum-size=1G",
            "journalctl --vacuum-s=1G",
            "journalctl --vacuum-time=1d",
            "journalctl --rotate",
            "journalctl --flush",
            "journalctl --sync",
            "journalctl --cursor-file=/tmp/c",
            "journalctl --file=/var/log/journal/x.journal",
            "journalctl -D /var/log/journal",
            "journalctl -M other",
            "journalctl --setup-keys",
            "journalctl -o weird",
            "journalctl hello",
        ]);
        assert_eq!(run("journalctl -n 5").unwrap().args, ["--no-pager", "--lines=5"]);
        assert_eq!(run("journalctl -b -1 -n").unwrap().args, ["--no-pager", "--boot=-1", "--lines"]);
    }

    #[test]
    fn systemctl_only_shows() {
        allowed(&[
            "systemctl status polybius",
            "systemctl --user status polybius.service",
            "systemctl --user show polybius -p Environment",
            "systemctl cat nginx",
            "systemctl list-units --failed",
            "systemctl --user list-timers --all",
            "systemctl list-unit-files --state=enabled",
            "systemctl is-active docker",
            "systemctl is-enabled --user polybius",
            "systemctl",
            "systemctl status -n 50 polybius",
        ]);
        refused(&[
            "systemctl restart polybius",
            "systemctl --user stop polybius",
            "systemctl start x",
            "systemctl enable x",
            "systemctl disable --now x",
            "systemctl daemon-reload",
            "systemctl kill x",
            "systemctl edit x",
            "systemctl mask x",
            "systemctl set-property x CPUQuota=1%",
            "systemctl reset-failed",
            "systemctl poweroff",
            "systemctl -H other status x",
            "systemctl --host=other status",
            "systemctl --machine=x status",
            "systemctl -f status",
        ]);
        let plan = run("systemctl status x").unwrap();
        assert_eq!(plan.args[..2], ["--no-pager", "--no-ask-password"]);
    }

    #[test]
    fn nvidia_smi_only_queries() {
        allowed(&[
            "nvidia-smi",
            "nvidia-smi -L",
            "nvidia-smi -q -d MEMORY",
            "nvidia-smi -i 0 -q",
            "nvidia-smi --query-gpu=name,memory.used --format=csv,noheader",
            "nvidia-smi --query-compute-apps=pid,used_memory --format=csv",
            "nvidia-smi topo -m",
        ]);
        refused(&[
            "nvidia-smi -r",
            "nvidia-smi -pm 1",
            "nvidia-smi -c 3",
            "nvidia-smi -pl 100",
            "nvidia-smi -e 0",
            "nvidia-smi -lgc 300",
            "nvidia-smi -l 1",
            "nvidia-smi --loop=1",
            "nvidia-smi -f /tmp/out",
            "nvidia-smi --filename=/tmp/out",
            "nvidia-smi topo -p2p r",
            "nvidia-smi -i",
            "nvidia-smi mig -cgi 1",
        ]);
    }

    #[test]
    fn ip_only_shows() {
        allowed(&[
            "ip addr",
            "ip -br addr show",
            "ip -j route",
            "ip route get 1.1.1.1",
            "ip link show dev eth0",
            "ip -4 a",
            "ip neigh",
            "ip rule list",
            "ip netns list",
        ]);
        refused(&[
            "ip addr add 10.0.0.1/24 dev eth0",
            "ip link set eth0 down",
            "ip route del default",
            "ip route flush table main",
            "ip -batch /tmp/x",
            "ip -b /tmp/x",
            "ip -force addr",
            "ip -n other addr",
            "ip netns exec x ls",
            "ip netns add x",
            "ip monitor",
            "ip tunnel add x",
            "ip",
        ]);
    }

    #[test]
    fn docker_only_shows() {
        allowed(&[
            "docker ps -a",
            "docker ps --format {{.Names}}",
            "docker images",
            "docker inspect web",
            "docker inspect --type container web",
            "docker logs --tail 100 web",
            "docker logs -n 50 -t web",
            "docker version",
        ]);
        refused(&[
            "docker logs -f web",
            "docker logs --follow web",
            "docker logs --tail 10",
            "docker run alpine",
            "docker exec web ls",
            "docker rm web",
            "docker stop web",
            "docker system prune",
            "docker -H tcp://x ps",
            "docker ps --host=x",
            "docker compose down",
            // (A template could print a container's environment in another form, where it is not hidden.)
            "docker inspect -f {{.State.Status}} web",
            "docker inspect --format={{printf \"%x\" .Config.Env}} web",
            "docker",
        ]);
    }

    #[test]
    fn tailscale_only_shows() {
        allowed(&[
            "tailscale status",
            "tailscale status --json",
            "tailscale status --peers=false",
            "tailscale serve status",
            "tailscale funnel status --json",
            "tailscale ip -4",
            "tailscale version",
        ]);
        refused(&[
            "tailscale up",
            "tailscale down",
            "tailscale serve 443",
            "tailscale serve --bg 8080",
            "tailscale serve reset",
            "tailscale funnel 443 on",
            "tailscale status --web",
            "tailscale logout",
            "tailscale set --ssh",
            "tailscale",
        ]);
    }

    #[test]
    fn git_only_reads_a_repository() {
        allowed(&[
            "git -C /srv/repo log --oneline -n 20",
            "git -C /srv/repo log -p -S needle",
            "git -C /srv/repo show HEAD:README.md",
            "git -C /srv/repo status --short",
            "git -C /srv/repo diff --stat HEAD~3",
            "git -C /srv/repo diff -- src/main.rs",
            "git -C /srv/repo branch -a -v",
            "git -C /srv/repo branch --list feat*",
            "git -C /srv/repo branch --contains HEAD",
            "git -C /srv/repo ls-files",
            "git -C /srv/repo rev-parse --show-toplevel",
            "git -C /srv/repo cat-file -p HEAD",
            "git -C /srv/repo for-each-ref --format=%(refname)",
            "git --no-pager -C /srv/repo log",
        ]);
        refused(&[
            "git log",
            "git -C srv/repo log",
            "git -C /srv/repo",
            "git -C /srv/repo config --global user.name x",
            "git -C /srv/repo config user.name",
            "git -c core.pager=sh -C /srv/repo log",
            "git -C /srv/repo -c x=y log",
            "git --git-dir=/x log",
            "git --work-tree=/x -C /srv/repo status",
            "git --exec-path=/x -C /srv/repo log",
            "git -C /srv/repo fetch",
            "git -C /srv/repo pull",
            "git -C /srv/repo push",
            "git -C /srv/repo checkout main",
            "git -C /srv/repo reset --hard",
            "git -C /srv/repo gc",
            "git -C /srv/repo commit -m x",
            "git -C /srv/repo log --output=/tmp/x",
            "git -C /srv/repo log --out=/tmp/x",
            "git -C /srv/repo diff --ext-diff",
            "git -C /srv/repo diff --textconv",
            "git -C /srv/repo diff --no-index /dev/null /home/sam/.ssh/id_rsa",
            "git -C /srv/repo diff /dev/null /etc/shadow",
            "git -C /srv/repo log -O /tmp/order",
            "git -C /srv/repo log -p --word-diff=porcelain --word-diff-regex=.{1,8}",
            "git -C /srv/repo show --color-words HEAD",
            "git -C /srv/repo diff --word-diff HEAD~1",
            "git -C /srv/repo log -p --word HEAD",
            "git -C /srv/repo branch new-branch",
            "git -C /srv/repo branch -d old",
            "git -C /srv/repo branch -D old",
            "git -C /srv/repo branch -m a b",
            "git -C /srv/repo branch --delete old",
            "git -C /srv/repo branch -u origin/main",
            "git -C /srv/repo cat-file --textconv HEAD:a",
            "git -C /srv/repo cat-file --filters HEAD:a",
            "git -C /srv/repo ls-files -X /x",
            "git -C /a -C /b log",
        ]);
        let plan = run("git -C /srv/repo diff --stat").unwrap();
        assert_eq!(plan.repository, Some(PathBuf::from("/srv/repo")));
        assert_eq!(
            plan.args,
            ["--no-pager", "-C", "/srv/repo", "diff", "--no-ext-diff", "--no-textconv", "--ignore-submodules=all", "--stat"]
        );
    }
}
