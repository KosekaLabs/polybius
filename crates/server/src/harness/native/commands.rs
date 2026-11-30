//! What a shell command line does, as the permission modes judge it (see `permissions`): whether it only reads
//! (`read_only`), which plan and accept edits let through on their own, and whether it does one of the things always
//! asked about outside bypass (`always_asked`), which auto asks about. Both are security boundaries, so both read the
//! line as bash would, and both lean the same way when in doubt: a command is read only only when every part of it is
//! proven to be, and a command is let through by auto only when nothing in it can hide what runs.
//!
//! - **Reading the line** (`parse`): its words with their quotes taken off, split into simple commands at `|`, `||`,
//!   `&&`, `;`, `&` and new lines; its redirections; its heredocs (a body with an unquoted delimiter is expanded by
//!   bash, so one holding `$` or a backquote is noted); and everything bash would expand or substitute (`$NAME`,
//!   `${…}`, `$(…)`, backquotes, `<(…)`, `$'…'`, an unquoted glob or brace), noted on the word it is in, with the
//!   bodies of the substitutions kept to be read in turn.
//! - **Read only** (`read_only`): no substitution or expansion anywhere (what it gives is not known before it runs: a
//!   glob may name a file called `-o x`), no variable set (`A=b cmd`, `export`, `env`), no redirection but into
//!   `/dev/null` or the other stream, no heredoc that expands, no subshell, group or background, and each simple command
//!   one of a set of programs that only read, with only the options each is known to read with (`SPECS`, getopt's
//!   way: a short option, its value, a long one). Some programs are read more closely: `sed` (its script parsed: no
//!   `w`, `W`, `e`, no `s///w` or `s///e`, no `-i` or script file), `awk` (no `|`, `>`, `system(`, `@`, no program
//!   file), `find` (its predicates allowlisted: none of `-exec`, `-execdir`, `-ok`, `-okdir`, `-delete`, `-fprint*`,
//!   `-fls`), `git` (only its global options that change nothing, `-C dir`, `--no-pager`, `-P`; only subcommands that
//!   read, each with the options it reads with: never `-c`, `--output`, `--ext-diff`, `--textconv`, `-O`), `xargs`
//!   (only to run a program that is safe whatever options it is given, since its input becomes them).
//! - **Always asked** (`always_asked`): `approvals::ASK`'s rules (Claude Code's `Bash(prefix:*)`), matched by their
//!   meaning, not their letters: past the wrappers that run another command (`sudo`, `env`, `nice`, `timeout`, `nohup`,
//!   `command`, `exec`, `time`, `stdbuf`, `ionice`, `xargs`, `find -exec`), into what `bash -c`, `sh -c` and `eval`
//!   run and what a substitution runs, past `git`'s global options (`git -C dir push`, `git -c x=y push`), with an
//!   option found wherever it stands and in any cluster (`rm -fR`, `git reset x --hard`). A line whose program is not
//!   known before it runs (`$CMD push`, `eval "$x"`, `bash -c "$script"`) is asked too.

use std::collections::HashSet;

/// One word of a line: its text with its quotes taken off, and what bash would do to it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Word {
    text: String,
    /// It holds a part bash expands (`$NAME`, `${…}`, `$'…'`, `$((…))`) or substitutes (`$(…)`, a backquote, `<(…)`).
    expands: bool,
    /// It holds an unquoted glob (`*`, `?`, `[`) or brace (`{a,b}`, `{1..3}`): bash may turn it into other words.
    globs: bool,
}

/// A redirection of a simple command: its operator (`>`, `>>`, `<`, `<<`, `>&`, `&>`…) and its target.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Redirect {
    op: String,
    target: Word,
}

/// One simple command: its words, its redirections.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Simple {
    words: Vec<Word>,
    redirects: Vec<Redirect>,
}

/// A line as `parse` reads it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Line {
    commands: Vec<Simple>,
    /// The bodies of its substitutions (`$(…)`, backquotes, `<(…)`, `>(…)`), each a line of its own.
    substituted: Vec<String>,
    /// It holds what bash runs apart (a command in the background, a subshell or a group).
    apart: bool,
    /// One of its heredocs expands (an unquoted delimiter, a body with `$` or a backquote).
    expanding_heredoc: bool,
    /// Something in it could not be read (a quote or a substitution left open).
    unreadable: bool,
}

/// The line without its heredocs' bodies, and whether a body with an unquoted delimiter holds what bash expands.
fn heredocs(command: &str) -> (String, bool) {
    static OPENS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"<<-?[ \t]*(['"]?)([A-Za-z_][A-Za-z0-9_]*)['"]?"#).expect("a valid pattern")
    });
    let mut line = String::new();
    let mut expanding = false;
    let mut until: Vec<(String, bool)> = Vec::new();
    for row in command.lines() {
        if let Some((end, quoted)) = until.first().cloned() {
            if row.trim() == end {
                until.remove(0);
            } else if !quoted && (row.contains('$') || row.contains('`')) {
                expanding = true;
            }
            continue;
        }
        // (`<<<` is a string given as input, not a heredoc.)
        let row_without_strings = row.replace("<<<", "   ");
        until.extend(OPENS.captures_iter(&row_without_strings).map(|c| (c[2].to_owned(), !c[1].is_empty())));
        line.push_str(row);
        line.push('\n');
    }
    (line, expanding)
}

/// What is between a `$(` (or `<(`, `>(`) already read and its `)`, read from `chars`, and whether it closed.
fn until_close(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> (String, bool) {
    let mut body = String::new();
    let mut depth = 1;
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                body.push(c);
                for c in chars.by_ref() {
                    body.push(c);
                    if c == '\'' {
                        break;
                    }
                }
            }
            '\\' => {
                body.push(c);
                body.extend(chars.next());
            }
            '(' => {
                depth += 1;
                body.push(c);
            }
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return (body, true);
                }
                body.push(c);
            }
            c => body.push(c),
        }
    }
    (body, false)
}

/// What is between a backquote already read and the next, and whether it closed.
fn until_backquote(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> (String, bool) {
    let mut body = String::new();
    while let Some(c) = chars.next() {
        match c {
            '`' => return (body, true),
            '\\' => body.extend(chars.next()),
            c => body.push(c),
        }
    }
    (body, false)
}

/// Reads a line as bash would, for what the permission modes need to know of it (see the module).
fn parse(command: &str) -> Line {
    let (text, expanding_heredoc) = heredocs(command);
    let mut line = Line { expanding_heredoc, ..Line::default() };
    let mut simple = Simple::default();
    let mut word = Word::default();
    // Whether `word` has begun (an empty `''` is a word), and the redirection waiting for its target.
    let mut begun = false;
    let mut pending: Option<String> = None;
    let mut chars = text.chars().peekable();
    // (Ends the word under way: a redirection's target, or one of the command's words.)
    fn end_word(word: &mut Word, begun: &mut bool, pending: &mut Option<String>, simple: &mut Simple) {
        if !*begun {
            return;
        }
        let done = std::mem::take(word);
        *begun = false;
        match pending.take() {
            Some(op) => simple.redirects.push(Redirect { op, target: done }),
            None => simple.words.push(done),
        }
    }
    fn end_command(simple: &mut Simple, line: &mut Line) {
        let done = std::mem::take(simple);
        if !done.words.is_empty() || !done.redirects.is_empty() {
            line.commands.push(done);
        }
    }
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' => end_word(&mut word, &mut begun, &mut pending, &mut simple),
            '#' if !begun => {
                // A comment, to the line's end.
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
                end_word(&mut word, &mut begun, &mut pending, &mut simple);
                end_command(&mut simple, &mut line);
            }
            '\'' => {
                begun = true;
                let mut closed = false;
                for c in chars.by_ref() {
                    if c == '\'' {
                        closed = true;
                        break;
                    }
                    word.text.push(c);
                }
                line.unreadable |= !closed;
            }
            '"' => {
                begun = true;
                let mut closed = false;
                while let Some(c) = chars.next() {
                    match c {
                        '"' => {
                            closed = true;
                            break;
                        }
                        '\\' => match chars.next() {
                            Some(next @ ('$' | '`' | '"' | '\\')) => word.text.push(next),
                            Some('\n') => {}
                            Some(next) => {
                                word.text.push('\\');
                                word.text.push(next);
                            }
                            None => {}
                        },
                        '$' if chars.peek() == Some(&'(') => {
                            chars.next();
                            let (body, closed) = until_close(&mut chars);
                            line.unreadable |= !closed;
                            line.substituted.push(body);
                            word.expands = true;
                        }
                        '$' if chars.peek().is_some_and(|n| n.is_ascii_alphanumeric() || "_{@*#?$!-".contains(*n)) => {
                            word.expands = true;
                            word.text.push('$');
                        }
                        '`' => {
                            let (body, closed) = until_backquote(&mut chars);
                            line.unreadable |= !closed;
                            line.substituted.push(body);
                            word.expands = true;
                        }
                        c => word.text.push(c),
                    }
                }
                line.unreadable |= !closed;
            }
            '\\' => {
                begun = true;
                match chars.next() {
                    Some('\n') | None => {}
                    Some(next) => word.text.push(next),
                }
            }
            '$' => {
                begun = true;
                match chars.peek() {
                    Some('(') => {
                        chars.next();
                        let (body, closed) = until_close(&mut chars);
                        line.unreadable |= !closed;
                        line.substituted.push(body);
                        word.expands = true;
                    }
                    Some('\'') => {
                        // ANSI-C quoting: its escapes turn into anything.
                        chars.next();
                        word.expands = true;
                        for c in chars.by_ref() {
                            if c == '\'' {
                                break;
                            }
                            word.text.push(c);
                        }
                    }
                    Some(n) if n.is_ascii_alphanumeric() || "_{@*#?$!-".contains(*n) => {
                        word.expands = true;
                        word.text.push('$');
                    }
                    _ => word.text.push('$'),
                }
            }
            '`' => {
                begun = true;
                let (body, closed) = until_backquote(&mut chars);
                line.unreadable |= !closed;
                line.substituted.push(body);
                word.expands = true;
            }
            '<' | '>' if chars.peek() == Some(&'(') => {
                // A process substitution.
                chars.next();
                begun = true;
                let (body, closed) = until_close(&mut chars);
                line.unreadable |= !closed;
                line.substituted.push(body);
                word.expands = true;
            }
            '<' | '>' => {
                // A redirection, with the stream it names if the word so far is one (`2>`).
                let stream = begun && !word.text.is_empty() && word.text.chars().all(|c| c.is_ascii_digit());
                if stream {
                    word = Word::default();
                    begun = false;
                } else {
                    end_word(&mut word, &mut begun, &mut pending, &mut simple);
                }
                let mut op = c.to_string();
                while let Some(&next) = chars.peek() {
                    let longer = format!("{op}{next}");
                    if ["<<", "<<<", "<<-", "<>", "<&", ">>", ">|", ">&"].contains(&longer.as_str()) {
                        op = longer;
                        chars.next();
                    } else {
                        break;
                    }
                }
                pending = Some(op);
            }
            '&' if chars.peek() == Some(&'>') => {
                // `&>` and `&>>`: both streams into a file.
                end_word(&mut word, &mut begun, &mut pending, &mut simple);
                chars.next();
                let op = if chars.peek() == Some(&'>') {
                    chars.next();
                    "&>>"
                } else {
                    "&>"
                };
                pending = Some(op.to_owned());
            }
            '|' | '&' | ';' | '\n' | '(' | ')' => {
                end_word(&mut word, &mut begun, &mut pending, &mut simple);
                let doubled = chars.peek() == Some(&c) && matches!(c, '|' | '&' | ';');
                // (`||`, `&&`, `;;`, and `|&`, a pipe of both streams.)
                if doubled || (c == '|' && chars.peek() == Some(&'&')) {
                    chars.next();
                }
                if (c == '&' && !doubled) || c == '(' || c == ')' {
                    line.apart = true;
                }
                end_command(&mut simple, &mut line);
            }
            c => {
                begun = true;
                if matches!(c, '*' | '?') || (c == '[' && chars.clone().take_while(|c| !c.is_whitespace()).any(|c| c == ']')) {
                    word.globs = true;
                }
                if c == '{' && word_has_brace(&mut chars) {
                    word.globs = true;
                }
                word.text.push(c);
            }
        }
    }
    end_word(&mut word, &mut begun, &mut pending, &mut simple);
    // (A redirection with no target is a line bash would refuse.)
    line.unreadable |= pending.is_some();
    end_command(&mut simple, &mut line);
    line
}

/// Whether an unquoted `{` just read opens a brace expansion (`{a,b}`, `{1..3}`): a `,` or `..` before its `}`.
fn word_has_brace(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> bool {
    let ahead: String = chars.clone().take_while(|c| !c.is_whitespace() && *c != '}').collect();
    let closes = chars.clone().take_while(|c| !c.is_whitespace()).any(|c| c == '}');
    closes && (ahead.contains(',') || ahead.contains(".."))
}

// Read only.

/// Whether a command line only reads (see the module): what plan and accept edits let through without asking.
pub fn read_only(command: &str) -> bool {
    let line = parse(command);
    if line.unreadable || line.apart || line.expanding_heredoc || !line.substituted.is_empty() || line.commands.is_empty() {
        return false;
    }
    line.commands.iter().all(simple_read_only)
}

/// Whether one simple command only reads.
fn simple_read_only(simple: &Simple) -> bool {
    if !simple.redirects.iter().all(redirect_reads) {
        return false;
    }
    let words: Vec<&str> = simple.words.iter().map(|w| w.text.as_str()).collect();
    // Nothing bash would turn into other words, nor a glob that could name a file taken for an option (`-o x`): one
    // whose first letter is a glob's (a glob after a folder's name, `src/*.rs`, names only what is in it).
    for word in &simple.words {
        if word.expands || (word.globs && word.text.starts_with(['*', '?', '[', '{'])) {
            return false;
        }
        if word.globs && word.text.contains('{') {
            return false;
        }
    }
    let Some((&program, args)) = words.split_first() else {
        // Only redirections (`< file`): reads.
        return true;
    };
    // No variable set for it, whatever it is (`GIT_EXTERNAL_DIFF=sh git diff`, `LESSOPEN=… less`).
    if is_assignment(program) {
        return false;
    }
    program_reads(program, args)
}

/// Whether a word sets a variable (`NAME=value`).
fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && name.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '[' || c == ']' || c == '+')
    })
}

/// Whether a redirection only reads, or writes only where nothing is kept (`/dev/null`, the other stream).
fn redirect_reads(redirect: &Redirect) -> bool {
    if redirect.target.expands || redirect.target.globs {
        return false;
    }
    let target = redirect.target.text.as_str();
    match redirect.op.as_str() {
        "<" | "<<" | "<<-" | "<<<" => true,
        "<&" | ">&" => target.chars().all(|c| c.is_ascii_digit()) && !target.is_empty() || target == "-",
        ">" | ">>" | ">|" | "&>" | "&>>" => matches!(target, "/dev/null" | "/dev/stdout" | "/dev/stderr"),
        // (`<>` opens a file to write, making it.)
        _ => false,
    }
}

/// How a program's options are read, getopt's way: its short options (a letter, `:` after one that takes a value, `?`
/// after one whose value is only joined to it), its long ones (`=` after one that takes a value, `=?` after one whose
/// value is only joined), whether a number alone is an option (`head -20`), and how many other arguments it takes at
/// most.
struct Spec<'a> {
    short: &'a str,
    long: &'a [&'a str],
    numeric: bool,
    most: Option<usize>,
}

impl<'a> Spec<'a> {
    const fn new(short: &'a str, long: &'a [&'a str]) -> Spec<'a> {
        Spec { short, long, numeric: false, most: None }
    }

    const fn numeric(mut self) -> Spec<'a> {
        self.numeric = true;
        self
    }

    const fn most(mut self, most: usize) -> Spec<'a> {
        self.most = Some(most);
        self
    }

    /// How a short option is taken: none if it is not one; `Some(0)` without a value, `Some(1)` with one, `Some(2)` with
    /// one only if joined.
    fn short_option(&self, letter: char) -> Option<u8> {
        let mut chars = self.short.chars().peekable();
        while let Some(c) = chars.next() {
            let takes = match chars.peek() {
                Some(':') => {
                    chars.next();
                    1
                }
                Some('?') => {
                    chars.next();
                    2
                }
                _ => 0,
            };
            if c == letter {
                return Some(takes);
            }
        }
        None
    }

    /// How a long option is taken (see `short_option`).
    fn long_option(&self, name: &str) -> Option<u8> {
        self.long.iter().find_map(|spec| match spec.strip_suffix("=?") {
            Some(n) if n == name => Some(2),
            _ => match spec.strip_suffix('=') {
                Some(n) if n == name => Some(1),
                _ => (*spec == name).then_some(0),
            },
        })
    }

    /// Whether `args` are all options it knows (with their values) and as many others as it takes; what it was given
    /// besides its options.
    fn reads<'w>(&self, args: &[&'w str]) -> Option<Vec<&'w str>> {
        let mut others = Vec::new();
        let mut i = 0;
        let mut only_others = false;
        while let Some(&arg) = args.get(i) {
            i += 1;
            if only_others || arg == "-" || !arg.starts_with('-') {
                others.push(arg);
                continue;
            }
            if arg == "--" {
                only_others = true;
                continue;
            }
            if let Some(long) = arg.strip_prefix("--") {
                let (name, joined) = match long.split_once('=') {
                    Some((name, _)) => (name, true),
                    None => (long, false),
                };
                match self.long_option(name)? {
                    0 if joined => return None,
                    1 if !joined => {
                        args.get(i)?;
                        i += 1;
                    }
                    _ => {}
                }
                continue;
            }
            let letters = &arg[1..];
            if self.numeric && letters.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            for (at, letter) in letters.char_indices() {
                match self.short_option(letter)? {
                    0 => {}
                    takes => {
                        let rest = &letters[at + letter.len_utf8()..];
                        if rest.is_empty() && takes == 1 {
                            args.get(i)?;
                            i += 1;
                        }
                        break;
                    }
                }
            }
        }
        match self.most {
            Some(most) if others.len() > most => None,
            _ => Some(others),
        }
    }
}

/// The programs that only read, with the options each reads with (see `Spec`). Not `less` or `more` (a pager may run a
/// command: `LESSOPEN`, its key file), not `file` (`-C` writes), not `tee`.
fn spec(program: &str) -> Option<Spec<'static>> {
    const NO_LONG: &[&str] = &[];
    Some(match program {
        "cat" => Spec::new(
            "AbeEnstTuv",
            &["show-all", "number-nonblank", "show-ends", "number", "squeeze-blank", "show-tabs", "show-nonprinting"],
        ),
        "head" => Spec::new("c:n:qvz", &["bytes=", "lines=", "quiet", "silent", "verbose", "zero-terminated"]).numeric(),
        "tail" => Spec::new(
            "c:n:qvzfFs:",
            &["bytes=", "lines=", "quiet", "silent", "verbose", "zero-terminated", "follow=?", "retry", "sleep-interval="],
        )
        .numeric(),
        "wc" => Spec::new("cmlLw", &["bytes", "chars", "lines", "max-line-length", "words", "files0-from=", "total="]),
        "nl" => Spec::new(
            "b:d:f:h:i:l:n:ps:v:w:",
            &[
                "body-numbering=",
                "section-delimiter=",
                "footer-numbering=",
                "header-numbering=",
                "line-increment=",
                "join-blank-lines=",
                "number-format=",
                "no-renumber",
                "number-separator=",
                "starting-line-number=",
                "number-width=",
            ],
        ),
        // Not `-o`/`--output` (a file it writes), `--compress-program` (a program it runs), `-T` (its own files).
        "sort" => Spec::new(
            "bdfgiMhnRrVcCmsuzk:t:S:",
            &[
                "ignore-leading-blanks",
                "dictionary-order",
                "ignore-case",
                "general-numeric-sort",
                "ignore-nonprinting",
                "month-sort",
                "human-numeric-sort",
                "numeric-sort",
                "random-sort",
                "reverse",
                "version-sort",
                "check=?",
                "merge",
                "stable",
                "unique",
                "zero-terminated",
                "key=",
                "field-separator=",
                "buffer-size=",
                "parallel=",
                "sort=",
            ],
        ),
        // Its second other argument is a file it writes.
        "uniq" => Spec::new(
            "cdDf:is:uw:z",
            &[
                "count",
                "repeated",
                "all-repeated=?",
                "skip-fields=",
                "ignore-case",
                "skip-chars=",
                "unique",
                "check-chars=",
                "zero-terminated",
                "group=?",
            ],
        )
        .most(1),
        "cut" => Spec::new(
            "b:c:d:f:snz",
            &["bytes=", "characters=", "delimiter=", "fields=", "only-delimited", "complement", "zero-terminated"],
        ),
        "tr" => Spec::new("cCdst", &["complement", "delete", "squeeze-repeats", "truncate-set1"]),
        "column" => Spec::new("ts:c:xnNR:", &["table", "separator=", "columns=", "fillrows", "table-columns=", "table-right="]),
        "jq" => Spec::new(
            "rjcnseSCMa",
            &[
                "raw-output",
                "join-output",
                "compact-output",
                "null-input",
                "slurp",
                "exit-status",
                "sort-keys",
                "color-output",
                "monochrome-output",
                "ascii-output",
                "tab",
                "indent=",
                "raw-input",
                "arg=",
                "argjson=",
                "seq",
            ],
        ),
        "stat" => Spec::new("c:Lft", &["format=", "printf=", "dereference", "file-system", "terse"]),
        "du" => Spec::new(
            "abchkmsxLHPd:",
            &[
                "all",
                "apparent-size",
                "bytes",
                "total",
                "human-readable",
                "si",
                "summarize",
                "one-file-system",
                "dereference",
                "max-depth=",
                "exclude=",
                "threshold=",
                "inodes",
                "count-links",
                "block-size=",
            ],
        ),
        "df" => Spec::new("hHTialPkm", &["human-readable", "si", "print-type", "inodes", "all", "local", "portability"]),
        "diff" => Spec::new(
            "uU:cC:qrNwbBiyW:aEtTp",
            &[
                "unified=?",
                "context=?",
                "brief",
                "recursive",
                "new-file",
                "ignore-all-space",
                "ignore-space-change",
                "ignore-blank-lines",
                "ignore-case",
                "side-by-side",
                "width=",
                "text",
                "color=?",
                "report-identical-files",
                "show-c-function",
                "suppress-common-lines",
                "exclude=",
                "minimal",
                "strip-trailing-cr",
                "label=",
            ],
        ),
        "cmp" => Spec::new("lsbn:i:", &["verbose", "silent", "quiet", "print-bytes", "bytes=", "ignore-initial="]),
        "md5sum" | "sha1sum" | "sha224sum" | "sha256sum" | "sha384sum" | "sha512sum" | "b2sum" | "cksum" => Spec::new(
            "btcwz",
            &["binary", "text", "check", "quiet", "status", "strict", "warn", "tag", "zero", "ignore-missing"],
        ),
        "realpath" => Spec::new(
            "emsLPqz",
            &[
                "canonicalize-existing",
                "canonicalize-missing",
                "strip",
                "no-symlinks",
                "logical",
                "physical",
                "quiet",
                "zero",
                "relative-to=",
                "relative-base=",
            ],
        ),
        "dirname" => Spec::new("z", &["zero"]),
        "basename" => Spec::new("as:z", &["multiple", "suffix=", "zero"]),
        "readlink" => Spec::new(
            "femnqsvz",
            &[
                "canonicalize",
                "canonicalize-existing",
                "canonicalize-missing",
                "no-newline",
                "quiet",
                "silent",
                "verbose",
                "zero",
            ],
        ),
        "which" => Spec::new("a", &["all"]),
        "type" => Spec::new("aftpP", NO_LONG),
        // Its second other argument is a file it writes; not `-r` (which writes what it reads back).
        "xxd" => Spec::new("c:g:l:s:pubie", &["cols=", "groupsize=", "len=", "seek=", "ps", "plain", "bits"]).most(1),
        "od" => Spec::new(
            "A:t:N:j:vw?xcbdos",
            &["address-radix=", "format=", "read-bytes=", "skip-bytes=", "output-duplicates", "width=?", "endian="],
        ),
        "strings" => {
            Spec::new("an:t:e:fw", &["all", "bytes=", "radix=", "encoding=", "print-file-name", "include-all-whitespace"])
        }
        "ls" => Spec::new(
            "aAbBcCdfFgGhHiklLmnNopqQrRsStuUvxXZ1w:I:T:",
            &[
                "all",
                "almost-all",
                "escape",
                "ignore-backups",
                "directory",
                "classify=?",
                "file-type",
                "human-readable",
                "si",
                "inode",
                "dereference",
                "dereference-command-line",
                "numeric-uid-gid",
                "literal",
                "hide-control-chars",
                "quote-name",
                "reverse",
                "recursive",
                "size",
                "context",
                "color=?",
                "group-directories-first",
                "sort=",
                "time=",
                "time-style=",
                "full-time",
                "format=",
                "indicator-style=",
                "quoting-style=",
                "ignore=",
                "hide=",
                "width=",
                "tabsize=",
                "block-size=",
                "author",
            ],
        ),
        // Not `-o` (a file it writes).
        "tree" => Spec::new(
            "adfilxL:P:I:shDFCnJXpugQ",
            &["noreport", "dirsfirst", "filelimit=", "charset=", "gitignore", "prune", "matchdirs", "ignore-case", "du", "si"],
        ),
        "grep" | "egrep" | "fgrep" => Spec::new(
            "EFGPivwxclLnhHoqsrRaIzZbTUe:f:m:A:B:C:",
            &[
                "extended-regexp",
                "fixed-strings",
                "basic-regexp",
                "perl-regexp",
                "ignore-case",
                "no-ignore-case",
                "invert-match",
                "word-regexp",
                "line-regexp",
                "count",
                "files-with-matches",
                "files-without-match",
                "line-number",
                "no-filename",
                "with-filename",
                "only-matching",
                "quiet",
                "silent",
                "no-messages",
                "recursive",
                "dereference-recursive",
                "text",
                "null-data",
                "null",
                "byte-offset",
                "initial-tab",
                "binary",
                "regexp=",
                "file=",
                "max-count=",
                "after-context=",
                "before-context=",
                "context=",
                "include=",
                "exclude=",
                "exclude-dir=",
                "exclude-from=",
                "binary-files=",
                "color=?",
                "colour=?",
                "label=",
                "line-buffered",
            ],
        )
        .numeric(),
        // Not `--pre`/`--pre-glob` (a program it runs on each file), `-z` (decompressors it runs), `--hostname-bin`.
        "rg" => Spec::new(
            "iswxvclnNHIoqLuUFPaS0e:f:g:t:T:A:B:C:m:j:M:E:d:",
            &[
                "ignore-case",
                "smart-case",
                "case-sensitive",
                "word-regexp",
                "line-regexp",
                "invert-match",
                "count",
                "count-matches",
                "files-with-matches",
                "files-without-match",
                "line-number",
                "no-line-number",
                "with-filename",
                "no-filename",
                "only-matching",
                "quiet",
                "follow",
                "unrestricted",
                "multiline",
                "multiline-dotall",
                "fixed-strings",
                "pcre2",
                "text",
                "null",
                "hidden",
                "no-ignore",
                "no-ignore-vcs",
                "no-heading",
                "heading",
                "files",
                "json",
                "stats",
                "vimgrep",
                "type-list",
                "column",
                "trim",
                "regexp=",
                "file=",
                "glob=",
                "iglob=",
                "type=",
                "type-not=",
                "after-context=",
                "before-context=",
                "context=",
                "max-count=",
                "threads=",
                "max-columns=",
                "max-depth=",
                "max-filesize=",
                "encoding=",
                "sort=",
                "sortr=",
                "color=",
                "colors=",
                "replace=",
                "context-separator=",
                "field-match-separator=",
            ],
        ),
        // Not `-x`/`-X` (a command it runs), `-l` (which runs `ls`).
        "fd" | "fdfind" => Spec::new(
            "HIusigFapL0t:e:d:E:S:c:j:",
            &[
                "hidden",
                "no-ignore",
                "no-ignore-vcs",
                "unrestricted",
                "case-sensitive",
                "ignore-case",
                "glob",
                "regex",
                "fixed-strings",
                "absolute-path",
                "full-path",
                "follow",
                "print0",
                "type=",
                "extension=",
                "max-depth=",
                "min-depth=",
                "exact-depth=",
                "exclude=",
                "size=",
                "changed-within=",
                "changed-before=",
                "color=",
                "threads=",
                "max-results=",
                "prune",
            ],
        ),
        "cd" => Spec::new("LP", NO_LONG).most(1),
        "pwd" => Spec::new("LP", NO_LONG).most(0),
        "echo" => Spec::new("neE", NO_LONG),
        "true" | "false" | ":" | "whoami" | "id" | "nproc" | "tty" | "groups" => Spec::new("", NO_LONG),
        "uname" => Spec::new("asnrvmpio", &["all"]).most(0),
        // Not a name, which would set it.
        "hostname" => Spec::new("fsiIdA", &["fqdn", "short", "ip-address", "all-ip-addresses", "domain"]).most(0),
        "test" | "[" => Spec::new("", NO_LONG),
        _ => return None,
    })
}

/// Whether a program with these arguments only reads (see `spec`, and the programs read more closely).
fn program_reads(program: &str, args: &[&str]) -> bool {
    // (A path to it reads as it does: `/usr/bin/grep`.)
    let name = program.rsplit('/').next().unwrap_or(program);
    match name {
        "test" | "[" | "echo" => true,
        "printf" => args.first().is_none_or(|first| !first.starts_with("-v")),
        "date" => date_reads(args),
        "nice" => match args {
            ["-n", _, rest @ ..] => rest.split_first().is_some_and(|(p, a)| program_reads(p, a)),
            rest => rest.split_first().is_some_and(|(p, a)| !p.starts_with('-') && program_reads(p, a)),
        },
        "timeout" => args.split_first().is_some_and(|(duration, rest)| {
            duration.chars().next().is_some_and(|c| c.is_ascii_digit())
                && rest.split_first().is_some_and(|(p, a)| program_reads(p, a))
        }),
        "sed" => sed_reads(args),
        "awk" | "gawk" | "mawk" | "nawk" => awk_reads(args),
        "find" => find_reads(args),
        "git" => git_reads(args),
        "xargs" => xargs_reads(args),
        _ => spec(name).is_some_and(|spec| spec.reads(args).is_some()),
    }
}

/// `date`: only showing a time (`+FORMAT`, `-u`, `-d`…), never setting it (`-s`).
fn date_reads(args: &[&str]) -> bool {
    let spec = Spec::new("uRd:r:I?", &["utc", "universal", "rfc-email", "date=", "reference=", "iso-8601=?", "rfc-3339="]);
    spec.reads(args).is_some_and(|others| others.iter().all(|o| o.starts_with('+')) && others.len() <= 1)
}

/// `sed`: with only the options that read, and a script that writes nothing and runs nothing.
fn sed_reads(args: &[&str]) -> bool {
    let spec = Spec::new(
        "nErsuzl:e:",
        &[
            "quiet",
            "silent",
            "regexp-extended",
            "separate",
            "unbuffered",
            "null-data",
            "posix",
            "debug",
            "sandbox",
            "line-length=",
            "expression=",
        ],
    );
    let Some(others) = spec.reads(args) else { return false };
    // Its scripts: each `-e`'s, else its first other argument.
    let mut scripts: Vec<&str> = Vec::new();
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        if *arg == "--" {
            break;
        }
        if let Some(script) = arg.strip_prefix("--expression=") {
            scripts.push(script);
        } else if *arg == "-e" || *arg == "--expression" {
            scripts.extend(args.get(i + 1));
            i += 1;
        } else if arg.starts_with('-') && !arg.starts_with("--") && arg.contains('e') {
            // (`-ne SCRIPT`, `-escript`.)
            let after = &arg[arg.find('e').unwrap_or(0) + 1..];
            if after.is_empty() {
                scripts.extend(args.get(i + 1));
                i += 1;
            } else {
                scripts.push(after);
            }
        }
        i += 1;
    }
    if scripts.is_empty() {
        let Some(first) = others.first() else { return false };
        scripts.push(first);
    }
    scripts.iter().all(|script| sed_script_reads(script))
}

/// Whether a `sed` script writes nothing and runs nothing: each of its commands one that only reads, prints or changes
/// what is printed (`p`, `d`, `s///` without `w` or `e`, `y`, `a`, `i`, `c`, `r`…), with its addresses.
fn sed_script_reads(script: &str) -> bool {
    let chars: Vec<char> = script.chars().collect();
    let mut i = 0;
    // Skips a regular expression delimited by `delimiter`, from just after its opening one; where it ends.
    let regex_end = |mut i: usize, delimiter: char| -> Option<usize> {
        while let Some(&c) = chars.get(i) {
            if c == '\\' {
                i += 2;
                continue;
            }
            if c == delimiter {
                return Some(i + 1);
            }
            if c == '\n' {
                return None;
            }
            i += 1;
        }
        None
    };
    loop {
        // Spaces, separators and the group's braces between commands.
        while chars.get(i).is_some_and(|c| c.is_whitespace() || matches!(c, ';' | '{' | '}')) {
            i += 1;
        }
        let Some(_) = chars.get(i) else { return true };
        // Its addresses: a number, `$`, a regular expression; a range; `~`; `!`.
        for _ in 0..2 {
            match chars.get(i) {
                Some(c) if c.is_ascii_digit() => {
                    while chars.get(i).is_some_and(|c| c.is_ascii_digit() || *c == '~') {
                        i += 1;
                    }
                }
                Some('$') => i += 1,
                Some('/') => match regex_end(i + 1, '/') {
                    Some(end) => {
                        i = end;
                        while chars.get(i).is_some_and(|c| matches!(c, 'I' | 'M')) {
                            i += 1;
                        }
                    }
                    None => return false,
                },
                Some('\\') => match chars.get(i + 1) {
                    Some(&delimiter) => match regex_end(i + 2, delimiter) {
                        Some(end) => i = end,
                        None => return false,
                    },
                    None => return false,
                },
                _ => {}
            }
            if chars.get(i) == Some(&',') {
                i += 1;
                if chars.get(i).is_some_and(|c| *c == '+' || *c == '~') {
                    i += 1;
                }
                continue;
            }
            break;
        }
        while chars.get(i).is_some_and(|c| c.is_whitespace() || *c == '!') {
            i += 1;
        }
        let Some(&command) = chars.get(i) else { return true };
        i += 1;
        let rest_of_line = |i: usize| chars[i..].iter().position(|c| *c == '\n').map_or(chars.len(), |p| i + p);
        match command {
            '{' | '}' | ';' => {}
            'p' | 'P' | 'd' | 'D' | 'n' | 'N' | 'g' | 'G' | 'h' | 'H' | 'x' | 'z' | '=' | 'F' => {}
            'q' | 'Q' | 'l' | 'L' => {
                while chars.get(i).is_some_and(|c| c.is_ascii_digit() || *c == ' ') {
                    i += 1;
                }
            }
            // Text to print, a file to read, a label, a comment: to the line's end (or the next `;` for a label).
            'a' | 'i' | 'c' | 'r' | 'R' | '#' => i = rest_of_line(i),
            ':' | 'b' | 't' | 'T' => {
                let end = rest_of_line(i);
                i = chars[i..end].iter().position(|c| *c == ';').map_or(end, |p| i + p);
            }
            's' | 'y' => {
                let Some(&delimiter) = chars.get(i) else { return false };
                if delimiter == '\n' || delimiter == '\\' {
                    return false;
                }
                let Some(end) = regex_end(i + 1, delimiter) else { return false };
                let Some(end) = regex_end(end, delimiter) else { return false };
                i = end;
                if command == 's' {
                    // Its flags: none that writes (`w`) or runs (`e`).
                    while let Some(&flag) = chars.get(i) {
                        match flag {
                            'g' | 'p' | 'i' | 'I' | 'm' | 'M' => i += 1,
                            c if c.is_ascii_digit() => i += 1,
                            ';' | '}' | '\n' | ' ' | '\t' => break,
                            _ => return false,
                        }
                    }
                }
            }
            // `w`, `W` (a file it writes), `e` (a command it runs), `v` and anything else not known.
            _ => return false,
        }
    }
}

/// `awk`: its program given on the line, writing nothing and running nothing (no `|`, `>`, `system(`, no `@` of
/// gawk's), with only its options that read.
fn awk_reads(args: &[&str]) -> bool {
    let spec = Spec::new("F:v:", &["field-separator=", "assign="]);
    let Some(others) = spec.reads(args) else { return false };
    let Some(program) = others.first() else { return false };
    !(program.contains('|') || program.contains('>') || program.contains("system") || program.contains('@'))
}

/// `find`: its paths, then only predicates and actions that read (see the module).
fn find_reads(args: &[&str]) -> bool {
    const ALONE: &[&str] = &[
        "-print",
        "-print0",
        "-ls",
        "-prune",
        "-quit",
        "-depth",
        "-follow",
        "-xdev",
        "-mount",
        "-o",
        "-or",
        "-a",
        "-and",
        "-not",
        "!",
        "(",
        ")",
        "-true",
        "-false",
        "-nouser",
        "-nogroup",
        "-empty",
        "-readable",
        "-writable",
        "-executable",
        "-noleaf",
        "-daystart",
        "-L",
        "-H",
        "-P",
    ];
    const VALUED: &[&str] = &[
        "-name",
        "-iname",
        "-path",
        "-ipath",
        "-wholename",
        "-iwholename",
        "-regex",
        "-iregex",
        "-type",
        "-xtype",
        "-mtime",
        "-mmin",
        "-atime",
        "-amin",
        "-ctime",
        "-cmin",
        "-newer",
        "-anewer",
        "-cnewer",
        "-size",
        "-maxdepth",
        "-mindepth",
        "-perm",
        "-user",
        "-group",
        "-uid",
        "-gid",
        "-links",
        "-inum",
        "-samefile",
        "-lname",
        "-ilname",
        "-regextype",
        "-printf",
        "-used",
        "-fstype",
        "-newermt",
        "-newerct",
        "-newerat",
    ];
    let mut i = 0;
    while let Some(&arg) = args.get(i) {
        i += 1;
        let is_expression = arg.starts_with('-') || matches!(arg, "!" | "(" | ")");
        if !is_expression {
            // A path (before its expression) or a value nothing took: neither runs anything.
            continue;
        }
        if ALONE.contains(&arg) {
            continue;
        }
        if VALUED.contains(&arg) {
            if args.get(i).is_none() {
                return false;
            }
            i += 1;
            continue;
        }
        return false;
    }
    true
}

/// `xargs`: running a program safe whatever options its input gives it, with only its own options that change
/// nothing.
fn xargs_reads(args: &[&str]) -> bool {
    const SAFE_WITH_ANY: &[&str] = &[
        "cat",
        "head",
        "tail",
        "wc",
        "grep",
        "egrep",
        "fgrep",
        "ls",
        "stat",
        "nl",
        "basename",
        "dirname",
        "realpath",
        "readlink",
        "md5sum",
        "sha1sum",
        "sha256sum",
        "sha512sum",
        "echo",
    ];
    let spec = Spec::new(
        "0rtn:L:I:d:P:s:E:",
        &["null", "no-run-if-empty", "verbose", "max-args=", "max-lines=", "delimiter=", "max-procs="],
    );
    // Its own options come first; the rest is what it runs.
    let mut i = 0;
    while let Some(arg) = args.get(i).filter(|a| a.starts_with('-')) {
        let takes = arg.len() == 2 && arg.chars().nth(1).and_then(|l| spec.short_option(l)) == Some(1)
            || arg.strip_prefix("--").is_some_and(|l| !l.contains('=') && spec.long_option(l) == Some(1));
        i += if takes { 2 } else { 1 };
    }
    let (own, run) = args.split_at(i.min(args.len()));
    if spec.reads(own).is_none_or(|others| !others.is_empty()) {
        return false;
    }
    match run.split_first() {
        // (`xargs` alone echoes.)
        None => true,
        Some((program, rest)) => {
            let name = program.rsplit('/').next().unwrap_or(program);
            SAFE_WITH_ANY.contains(&name) && program_reads(program, rest)
        }
    }
}

/// `git`: past its global options that change nothing (`-C dir`, `--no-pager`, `-P`, `--no-optional-locks`), one of the
/// subcommands that read, with the options it reads with (never `-c`, `--git-dir`, `--work-tree`, `--exec-path`,
/// `--output`, `--ext-diff`, `--textconv`, `-O`).
fn git_reads(args: &[&str]) -> bool {
    let mut i = 0;
    loop {
        match args.get(i).copied() {
            Some("-C") => i += 2,
            Some("--no-pager" | "-P" | "--no-optional-locks" | "--literal-pathspecs" | "--no-replace-objects") => i += 1,
            _ => break,
        }
    }
    let Some((&subcommand, rest)) = args.get(i..).and_then(<[&str]>::split_first) else { return false };
    // The options every subcommand that reads takes alike (what to show, and how).
    const SHOWING: &[&str] = &[
        "oneline",
        "stat=?",
        "shortstat",
        "numstat",
        "name-only",
        "name-status",
        "graph",
        "decorate=?",
        "no-decorate",
        "all",
        "format=",
        "pretty=?",
        "patch",
        "no-patch",
        "unified=",
        "max-count=",
        "since=",
        "until=",
        "after=",
        "before=",
        "author=",
        "committer=",
        "grep=",
        "reverse",
        "follow",
        "no-merges",
        "merges",
        "first-parent",
        "abbrev-commit",
        "abbrev=?",
        "date=",
        "color=?",
        "no-color",
        "word-diff=?",
        "diff-filter=",
        "summary",
        "left-right",
        "cherry-pick",
        "cherry",
        "topo-order",
        "date-order",
        "source",
        "raw",
        "exit-code",
        "quiet",
        "check",
        "minimal",
        "patience",
        "histogram",
        "relative=?",
        "no-renames",
        "find-renames=?",
        "find-copies=?",
        "full-history",
        "boundary",
        "ancestry-path",
        "no-ext-diff",
        "no-textconv",
        "ignore-all-space",
        "ignore-space-change",
        "ignore-blank-lines",
        "cached",
        "staged",
        "merge-base",
        "dirstat=?",
        "compact-summary",
        "full-index",
        "binary",
        "skip=",
        "branches=?",
        "tags=?",
        "remotes=?",
        "glob=",
        "exclude=",
        "regexp-ignore-case",
        "basic-regexp",
        "extended-regexp",
        "fixed-strings",
        "perl-regexp",
        "all-match",
        "invert-grep",
        "log-size",
        "parents",
        "children",
        "full-diff",
        "show-linear-break",
        "no-walk=?",
        "do-walk",
        "simplify-by-decoration",
        "dense",
        "sparse",
        "notes=?",
        "no-notes",
        "encoding=",
        "expand-tabs=?",
        "no-expand-tabs",
        "pickaxe-all",
        "pickaxe-regex",
        "ignore-submodules=?",
        "submodule=?",
        "src-prefix=",
        "dst-prefix=",
        "no-prefix",
        "inter-hunk-context=",
        "function-context",
        "text",
        "indent-heuristic",
        "no-indent-heuristic",
        "anchored=",
        "diff-algorithm=",
        "color-moved=?",
        "color-words=?",
        "ws-error-highlight=",
        "line-prefix=",
        "ita-invisible-in-index",
        "irreversible-delete",
        "break-rewrites=?",
        "count",
        "z",
    ];
    // (`-c` is a short option here only for `git log -c`, the combined diff; `-O` never.)
    let showing_short = "pusSGLMCBDnizwbtW";
    let (short, long): (&str, Vec<&str>) = match subcommand {
        "log" | "show" | "diff" | "whatchanged" | "shortlog" => (showing_short, SHOWING.to_vec()),
        "status" => (
            "sbuzv",
            vec![
                "short",
                "branch",
                "porcelain=?",
                "long",
                "verbose",
                "untracked-files=?",
                "ignored=?",
                "ignore-submodules=?",
                "show-stash",
                "ahead-behind",
                "no-ahead-behind",
                "column=?",
                "no-column",
                "renames",
                "no-renames",
                "find-renames=?",
                "null",
            ],
        ),
        "blame" => (
            "wMCelsntfpbcL",
            vec![
                "porcelain",
                "line-porcelain",
                "incremental",
                "root",
                "show-stats",
                "date=",
                "show-name",
                "show-number",
                "show-email",
                "abbrev=?",
                "ignore-rev=",
                "contents=",
                "reverse=",
                "first-parent",
                "color-lines",
                "color-by-age",
            ],
        ),
        "rev-parse" => (
            "q",
            vec![
                "short=?",
                "abbrev-ref=?",
                "verify",
                "quiet",
                "symbolic",
                "symbolic-full-name",
                "show-toplevel",
                "show-prefix",
                "show-cdup",
                "git-dir",
                "git-common-dir",
                "absolute-git-dir",
                "is-inside-work-tree",
                "is-inside-git-dir",
                "is-bare-repository",
                "is-shallow-repository",
                "show-superproject-working-tree",
                "all",
                "branches=?",
                "tags=?",
                "remotes=?",
                "default=",
                "since=",
                "until=",
                "path-format=",
                "git-path=",
                "show-object-format=?",
                "local-env-vars",
            ],
        ),
        "describe" => (
            "",
            vec![
                "tags",
                "all",
                "always",
                "long",
                "dirty=?",
                "broken=?",
                "abbrev=?",
                "contains",
                "exact-match",
                "first-parent",
                "match=",
                "exclude=",
                "candidates=",
            ],
        ),
        // Not `--filters`, `--textconv` (which run what the repository's settings name).
        "cat-file" => (
            "tspe",
            vec![
                "batch=?",
                "batch-check=?",
                "batch-all-objects",
                "follow-symlinks",
                "unordered",
                "buffer",
                "allow-unknown-type",
                "use-mailmap",
            ],
        ),
        "ls-files" => (
            "cdmokisuvtfzx:X:",
            vec![
                "cached",
                "deleted",
                "modified",
                "others",
                "ignored",
                "stage",
                "unmerged",
                "killed",
                "directory",
                "no-empty-directory",
                "exclude-standard",
                "exclude=",
                "exclude-from=",
                "error-unmatch",
                "full-name",
                "abbrev=?",
                "debug",
                "eol",
                "recurse-submodules",
                "sparse",
                "format=",
                "deduplicate",
            ],
        ),
        "ls-tree" => {
            ("rdtlz", vec!["name-only", "name-status", "object-only", "full-name", "full-tree", "long", "abbrev=?", "format="])
        }
        // Not `-O`/`--open-files-in-pager` (a program it runs), `--ext-grep`.
        "grep" => (
            "EFGPivwxclLnhHozqsIaWA:B:C:e:f:m:",
            vec![
                "extended-regexp",
                "fixed-strings",
                "basic-regexp",
                "perl-regexp",
                "ignore-case",
                "invert-match",
                "word-regexp",
                "line-regexp",
                "count",
                "files-with-matches",
                "files-without-match",
                "line-number",
                "column",
                "no-index",
                "untracked",
                "cached",
                "recurse-submodules",
                "only-matching",
                "null",
                "quiet",
                "heading",
                "break",
                "show-function",
                "function-context",
                "text",
                "all-match",
                "max-depth=",
                "max-count=",
                "threads=",
                "and",
                "or",
                "not",
                "after-context=",
                "before-context=",
                "context=",
                "exclude-standard",
                "no-exclude-standard",
                "color=?",
                "full-name",
            ],
        ),
        "reflog" => ("n", SHOWING.to_vec()),
        "branch" | "tag" | "remote" | "stash" => return listing_reads(subcommand, rest),
        _ => return false,
    };
    // (`git reflog` only shows: never its `expire`, `delete`, `drop` or `exists`.)
    if subcommand == "reflog" && rest.first().is_some_and(|r| matches!(*r, "expire" | "delete" | "drop" | "write")) {
        return false;
    }
    // (A number alone is a count, for those that show a history: `git log -5`.)
    let spec = Spec { short, long: &long, numeric: true, most: None };
    spec.reads(rest).is_some()
}

/// `git branch`, `tag`, `remote` and `stash` only when they list.
fn listing_reads(subcommand: &str, rest: &[&str]) -> bool {
    match subcommand {
        "branch" => {
            rest.iter().all(|a| {
                matches!(
                    *a,
                    "-a" | "-r"
                        | "-v"
                        | "-vv"
                        | "-l"
                        | "--list"
                        | "--show-current"
                        | "--all"
                        | "--remotes"
                        | "--merged"
                        | "--no-merged"
                        | "--contains"
                        | "--no-color"
                ) || a.starts_with("--sort=")
                    || a.starts_with("--format=")
                    || a.starts_with("--points-at=")
                    || a.starts_with("--color=")
            }) && !rest.iter().any(|a| !a.starts_with('-'))
        }
        "tag" => {
            // (Names given only to `-l`, as patterns: a name alone makes a tag.)
            let listing = rest.iter().any(|a| matches!(*a, "-l" | "--list"));
            rest.iter().all(|a| {
                matches!(*a, "-l" | "--list" | "-n")
                    || ["--sort=", "--contains", "--no-contains", "--merged", "--no-merged", "--points-at", "--format="]
                        .iter()
                        .any(|o| a.starts_with(o))
                    || (listing && !a.starts_with('-'))
            })
        }
        // (Not `git remote show`, which reaches the remote.)
        "remote" => rest.iter().all(|a| matches!(*a, "-v" | "--verbose")),
        "stash" => {
            rest.first() == Some(&"list")
                && rest[1..]
                    .iter()
                    .all(|a| ["--oneline", "--stat", "--format=", "--date=", "--name-only"].iter().any(|o| a.starts_with(o)))
        }
        _ => false,
    }
}

// Always asked.

/// Whether a command line does one of the things always asked about outside bypass (see the module).
pub fn always_asked(command: &str) -> bool {
    asked_within(command, 0)
}

/// `always_asked`, `depth` lines deep (a `bash -c` in a substitution in an `eval`…): too deep is asked.
fn asked_within(command: &str, depth: usize) -> bool {
    if depth > 8 {
        return true;
    }
    let line = parse(command);
    if line.unreadable {
        return true;
    }
    if line.substituted.iter().any(|body| asked_within(body, depth + 1)) {
        return true;
    }
    line.commands.iter().any(|simple| {
        let words: Vec<&Word> = simple.words.iter().collect();
        command_asked(&words, depth)
    })
}

/// Whether one simple command (its words) is asked about: past its wrappers, into what it runs.
fn command_asked(words: &[&Word], depth: usize) -> bool {
    let mut at = 0;
    // Variables set for it.
    while words.get(at).is_some_and(|w| is_assignment(&w.text)) {
        at += 1;
    }
    let Some(program) = words.get(at) else { return false };
    // What runs is not known before it does.
    if program.expands {
        return true;
    }
    let name = program.text.rsplit('/').next().unwrap_or(&program.text);
    let rest = &words[at + 1..];
    let texts: Vec<&str> = rest.iter().map(|w| w.text.as_str()).collect();
    // The rest, from the word `skip` on, as a command of its own.
    let then = |skip: usize| rest.get(skip..).is_some_and(|run| command_asked(run, depth));
    match name {
        "sudo" | "doas" => then(texts.iter().take_while(|t| t.starts_with('-')).count()),
        "env" => then(texts.iter().take_while(|t| t.starts_with('-') || is_assignment(t)).count()),
        "command" | "exec" | "time" | "nohup" | "builtin" => then(texts.iter().take_while(|t| t.starts_with('-')).count()),
        "nice" | "ionice" | "stdbuf" | "timeout" | "chrt" | "taskset" | "setsid" | "unbuffer" | "flock" => {
            // Its options (with their values, for those that take one), then (for some) one more word, then what it runs.
            let mut i = 0;
            while let Some(t) = texts.get(i) {
                if matches!(*t, "-n" | "-c" | "-k" | "-s" | "-p" | "-i" | "-o" | "-e" | "-w") {
                    i += 2;
                } else if t.starts_with('-') {
                    i += 1;
                } else {
                    break;
                }
            }
            if matches!(name, "timeout" | "chrt" | "taskset" | "flock") {
                i += 1;
            }
            then(i)
        }
        "xargs" => {
            let mut i = 0;
            while let Some(t) = texts.get(i).filter(|t| t.starts_with('-')) {
                i += if matches!(*t, "-n" | "-P" | "-I" | "-L" | "-d" | "-s" | "-E" | "-a") { 2 } else { 1 };
            }
            then(i)
        }
        "bash" | "sh" | "zsh" | "dash" | "ksh" | "fish" => {
            // The script `-c` gives (or what its input would run: not known).
            match texts.iter().position(|t| t.starts_with('-') && !t.starts_with("--") && t.contains('c')) {
                Some(c) => match rest.get(c + 1) {
                    Some(script) if script.expands => true,
                    Some(script) => asked_within(&script.text, depth + 1),
                    None => true,
                },
                None => false,
            }
        }
        "eval" => {
            if rest.iter().any(|w| w.expands) {
                return true;
            }
            asked_within(&texts.join(" "), depth + 1)
        }
        "find" | "fd" | "fdfind" => {
            // What `-exec`, `-execdir`, `-ok`, `-okdir`, `-x`, `-X` run.
            let mut asked = false;
            for (i, t) in texts.iter().enumerate() {
                if matches!(*t, "-exec" | "-execdir" | "-ok" | "-okdir" | "-x" | "-X" | "--exec" | "--exec-batch") {
                    let end = texts[i + 1..].iter().position(|t| *t == ";" || *t == "+").map_or(texts.len(), |p| i + 1 + p);
                    asked |= rest.get(i + 1..end).is_some_and(|run| command_asked(run, depth));
                }
            }
            asked
        }
        _ => rule_matches(name, &texts),
    }
}

/// Whether a command (its program's name and its arguments, past every wrapper) is one `approvals::ASK` names: its
/// program the rule's, for `git` its subcommand past its global options, and each option of the rule found among its
/// own, wherever it stands and in any cluster of short ones.
fn rule_matches(program: &str, args: &[&str]) -> bool {
    let (args, subcommand) = if program == "git" {
        let rest = past_git_options(args);
        match rest.split_first() {
            Some((sub, rest)) => (rest.to_vec(), Some(*sub)),
            None => return false,
        }
    } else {
        (args.to_vec(), None)
    };
    let given = options(&args);
    rules().iter().any(|rule| {
        let Some((first, rest)) = rule.split_first() else { return false };
        if *first != program {
            return false;
        }
        let (wanted, rule_sub) = if program == "git" {
            match rest.split_first() {
                Some((sub, wanted)) => (wanted.to_vec(), Some(*sub)),
                None => return false,
            }
        } else {
            (rest.to_vec(), None)
        };
        if rule_sub != subcommand {
            return false;
        }
        options(&wanted).iter().all(|option| given.contains(option) || alias(program, subcommand, option, &given))
    })
}

/// A rule's option also given another way: `rm --recursive` for `-r` (and `-R`), `git branch --delete --force` (or `-d
/// -f`) for `-D`.
fn alias(program: &str, subcommand: Option<&str>, option: &str, given: &HashSet<String>) -> bool {
    match (program, subcommand, option) {
        ("rm", _, "-r" | "-R") => given.contains("-r") || given.contains("-R") || given.contains("--recursive"),
        ("rm", _, "-f") => given.contains("--force"),
        ("git", Some("branch"), "-D") => {
            (given.contains("-d") || given.contains("--delete")) && (given.contains("-f") || given.contains("--force"))
        }
        _ => false,
    }
}

/// The options among `args`, each short one of a cluster apart (`-rf`: `-r`, `-f`), a long one without its value.
fn options(args: &[&str]) -> HashSet<String> {
    let mut found = HashSet::new();
    for arg in args {
        if *arg == "--" {
            break;
        }
        if let Some(long) = arg.strip_prefix("--") {
            found.insert(format!("--{}", long.split('=').next().unwrap_or(long)));
        } else if let Some(letters) = arg.strip_prefix('-') {
            found.extend(letters.chars().filter(char::is_ascii_alphabetic).map(|l| format!("-{l}")));
        }
    }
    found
}

/// `git`'s arguments past its global options (`-C dir`, `-c key=value`, `--git-dir=…`, `--no-pager`…).
fn past_git_options<'a>(args: &'a [&'a str]) -> &'a [&'a str] {
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        if matches!(
            *arg,
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--exec-path" | "--config-env" | "--super-prefix"
        ) {
            i += 2;
        } else if arg.starts_with('-') {
            i += 1;
        } else {
            break;
        }
    }
    &args[i.min(args.len())..]
}

/// `approvals::ASK`'s rules, each as its words (`Bash(git reset --hard:*)`: `git`, `reset`, `--hard`).
fn rules() -> Vec<Vec<&'static str>> {
    crate::approvals::ASK
        .iter()
        .filter_map(|rule| rule.strip_prefix("Bash(")?.strip_suffix(')'))
        .map(|rule| rule.strip_suffix(":*").unwrap_or(rule).split_whitespace().collect())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_read_as_bash_reads_it() {
        let line = parse("a 'b c' \"d|e\" | f && g; h 2>&1 >/dev/null");
        let words: Vec<Vec<&str>> = line.commands.iter().map(|c| c.words.iter().map(|w| w.text.as_str()).collect()).collect();
        assert_eq!(words, [vec!["a", "b c", "d|e"], vec!["f"], vec!["g"], vec!["h"]]);
        assert_eq!(line.commands[3].redirects.iter().map(|r| r.op.as_str()).collect::<Vec<_>>(), [">&", ">"]);
        let line = parse("echo $(git push) `rm -rf x` \"$(whoami)\" <(ls)");
        assert_eq!(line.substituted, ["git push", "rm -rf x", "whoami", "ls"]);
        assert!(parse("echo 'open").unreadable && parse("echo $(open").unreadable);
        assert!(parse("sleep 1 &").apart && parse("(cd x && ls)").apart && !parse("a && b").apart);
        assert!(parse("cat <<EOF\n$(rm x)\nEOF").expanding_heredoc);
        assert!(!parse("cat <<'EOF'\n$(rm x)\nEOF").expanding_heredoc);
        let globbed = parse("ls *.rs src/*.rs a{b,c}");
        assert!(globbed.commands[0].words.iter().skip(1).all(|w| w.globs));
    }

    #[test]
    fn reading_commands_are_read_only() {
        for command in [
            "cat Base.md",
            "ls -la /workspace && grep -rn fn src | head -20",
            "rg 'fn main' --type rust -n",
            "sed -n 240,330p crates/server/src/harness/mod.rs",
            "sed -n '/start/,/end/p' a.txt",
            "sed 's/a/b/g; s|x|y|2' f",
            "git log --oneline -8",
            "git -C /workspace/app status --short",
            "git diff --stat HEAD~1",
            "git show HEAD:src/main.rs",
            "git branch -a",
            "git stash list",
            "find . -name '*.rs' -type f -print",
            "fd -e rs src",
            "awk '{ print $1 }' file",
            "sort -u names.txt | uniq -c",
            "uniq names.txt",
            "wc -l src/*.rs",
            "head -40 a.md && tail -n 5 b.md",
            "jq -r .name package.json",
            "fd -e rs | xargs grep -l ToolUse",
            "cd /workspace/app && git log --oneline -5 2>/dev/null",
            "cat < Cargo.toml",
            "grep x <<< 'some text'",
            "cat <<'EOF'\n$(not run)\nEOF",
            "date -u +%Y-%m-%d",
            "nice -n 19 rg todo",
            "echo done",
        ] {
            assert!(read_only(command), "{command:?}");
        }
    }

    #[test]
    fn no_bypass_reads_as_read_only() {
        for command in [
            // The reviewer's cases.
            "git -c core.fsmonitor='touch x' status",
            "GIT_EXTERNAL_DIFF=sh git diff",
            "export X=1; git diff",
            "LESSOPEN='|cmd %s' less f",
            "fd . -x rm {}",
            "rg --pre 'sh -c x' y",
            "sort -o f",
            "sort --compress-program=cmd",
            "uniq in out",
            "sed 'e cmd' f",
            "sed -n 'w f' f",
            "awk 'BEGIN{print \"x\" | \"sh\"}'",
            "find . -fprint f",
            "git diff --output=f",
            "git log --output=f",
            // And their kin.
            "less f",
            "env git status",
            "eval ls",
            "git --git-dir=/tmp/x status",
            "git diff --ext-diff",
            "git grep -O vim x",
            "git cat-file --textconv HEAD:a",
            "git reflog expire --all",
            "git remote show origin",
            "git branch -D x",
            "git tag v1",
            "find . -exec rm {} \\;",
            "find . -execdir sh -c x \\;",
            "find . -ok rm {} \\;",
            "find . -delete",
            "find . -fls f",
            "fd . -X rm",
            "fd -l",
            "rg -z x",
            "sort -ofile x",
            "sort --output=f x",
            "sed -i s/a/b/ f",
            "sed --in-place s/a/b/ f",
            "sed -f script f",
            "sed 's/a/b/w out' f",
            "sed 's/a/b/e' f",
            "sed 'W out' f",
            "awk -f prog f",
            "awk '{ system(\"rm x\") }'",
            "awk '{ print > \"out\" }'",
            "awk '@load \"x\"'",
            "cat a > b",
            "cat a >> b",
            "grep x a &> out",
            "cat a | tee b",
            "cat a | sh",
            "ls | xargs rm",
            "ls | xargs file -C",
            "echo $(rm -rf x)",
            "echo `rm -rf x`",
            "cat <(rm x)",
            "cat \"$HOME/x\"",
            "sort *",
            "cat {a,b}",
            "ls &",
            "(ls)",
            "cat <<EOF\n$(rm x)\nEOF",
            "printf -v x y",
            "date -s 2020-01-01",
            "hostname evil",
            "xxd -r a b",
            "xxd a b",
            "tree -o out",
            "cargo build",
            "python3 -c 'print(1)'",
            "head -c 5 a <> b",
            "",
        ] {
            assert!(!read_only(command), "{command:?}");
        }
    }

    #[test]
    fn what_is_always_asked_is_found_past_wrappers_and_options() {
        for command in [
            "git push",
            "cargo test && git push origin dev",
            "git -C /workspace/app push",
            "git -c user.name=x push --force",
            "git --git-dir=x push",
            "cd x; rm -rf target",
            "rm -fR target",
            "rm --recursive x",
            "rm -r -f x",
            "nice -n 19 git reset --hard HEAD~1",
            "git reset HEAD~1 --hard",
            "git branch -d -f old",
            "git branch --delete --force old",
            "sudo git clean -fdx",
            "env A=1 git rebase main",
            "timeout 60 git push",
            "bash -c 'git push'",
            "sh -c \"cd x && git push\"",
            "eval git push",
            "echo x | xargs git push",
            "find . -name x -exec rm -rf {} \\;",
            "echo $(git push)",
            "$CMD push",
            "eval \"$x\"",
            "bash -c \"$script\"",
            "A=1 B=2 git push",
            "/usr/bin/git push",
        ] {
            assert!(always_asked(command), "{command:?}");
        }
        for command in [
            "cargo test",
            "git pushx",
            "git status",
            "git -C x log",
            "rm -f a.txt",
            "rm file",
            "git reset --soft HEAD~1",
            "git branch -d merged",
            "bash -c 'ls'",
            "echo 'git push'",
            "grep -r 'rm -rf' .",
            "sh build.sh",
        ] {
            assert!(!always_asked(command), "{command:?}");
        }
        // Every rule of the list is found.
        for rule in rules() {
            assert!(always_asked(&rule.join(" ")), "{rule:?}");
        }
    }
}
