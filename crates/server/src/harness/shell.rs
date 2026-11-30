//! What kind of use a shell command is, by the programs it runs: agents search and read through the shell as much as
//! through their harness's own tools, and a command that only looks something up should read as such beside their
//! name (`Searching…`, not `Executing…`). A command only searching files and folders (`grep`, `rg`, `find`, `ls`…,
//! piped through filters) is searching; one fetching a page off the web (`curl`, `wget` to a host that is not this
//! machine) is browsing; one only reading (`cat`, `head`, `sed -n`, `git log`…) is reading; one writing files (its
//! output into a file, `tee`, `sed -i`, `cp`, `mv`, `mkdir`, a heredoc into a file, a script given to Python, Node, Perl
//! or Ruby that writes files and runs nothing) is editing, as the harness's own tools that write a file are; anything
//! else (a build, a test, a loop) is executing. A guess from the words alone, never run: when in doubt, executing.

use polybius_protocol::ToolUse;

/// What one command of a line does, as far as its kind goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    /// Changes nothing and looks nothing up (`cd`, `echo`, `date`).
    Neutral,
    /// Reads or filters what it is given (`cat`, `head`, `sort`).
    Reading,
    /// Searches files and folders.
    Searching,
    /// Fetches from the web.
    Browsing,
    /// Writes files (and does nothing else).
    Writing,
    /// Anything else.
    Other,
}

/// The kind of use a shell command is (see the module).
pub fn used(command: &str) -> ToolUse {
    // A heredoc's body is no commands: what it says counts only as a script given to an interpreter.
    let (line, script) = heredocs(command);
    let parts: Vec<Part> = commands(&line).iter().map(|words| part(words, &script)).collect();
    match parts.iter().max() {
        Some(Part::Writing) => ToolUse::Editing,
        Some(Part::Browsing) => ToolUse::Browsing,
        Some(Part::Searching) => ToolUse::Searching,
        Some(Part::Reading) => ToolUse::Reading,
        _ => ToolUse::Executing,
    }
}

/// Whether a command only reads and searches (each of its commands changes nothing, reads, filters or searches), as a
/// permission mode that lets reading through takes it (see `harness::native::permissions`).
pub fn read_only(command: &str) -> bool {
    let (line, script) = heredocs(command);
    let parts: Vec<Part> = commands(&line).iter().map(|words| part(words, &script)).collect();
    !parts.is_empty() && parts.iter().all(|p| *p <= Part::Searching)
}

/// The command without its heredocs' bodies, and those bodies (one after the other).
fn heredocs(command: &str) -> (String, String) {
    static OPENS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"<<-?[ \t]*['"]?([A-Za-z_][A-Za-z0-9_]*)['"]?"#).expect("a valid pattern")
    });
    let (mut line, mut bodies) = (String::new(), String::new());
    let mut until: Vec<String> = vec![];
    for row in command.lines() {
        if let Some(end) = until.first() {
            if row.trim() == end {
                until.remove(0);
            } else {
                bodies.push_str(row);
                bodies.push('\n');
            }
            continue;
        }
        // (`<<<` is a string given as input, not a heredoc.)
        let row_without_strings = row.replace("<<<", "   ");
        until.extend(OPENS.captures_iter(&row_without_strings).map(|c| c[1].to_owned()));
        line.push_str(row);
        line.push('\n');
    }
    (line, bodies)
}

/// What a script given to an interpreter does: writes files and runs nothing (writing), or anything else.
fn script_part(script: &str) -> Part {
    const RUNS: [&str; 8] = ["subprocess", "os.system", "os.popen", "child_process", "system(", "exec(", "spawn(", "Popen"];
    const WRITES: [&str; 8] =
        [".write(", "write_text(", "write_bytes(", "writeFileSync", "writeFile(", "File.write", "open(F, '>", "print {"];
    if RUNS.iter().any(|r| script.contains(r)) {
        return Part::Other;
    }
    if WRITES.iter().any(|w| script.contains(w)) { Part::Writing } else { Part::Other }
}

/// The line's commands, each as its words: split at `|`, `||`, `&&`, `;`, `&` and new lines outside quotes, quotes
/// taken off, parentheses and backquotes dropped (a subshell's commands count as the line's).
fn commands(line: &str) -> Vec<Vec<String>> {
    let mut commands = vec![];
    let mut words: Vec<String> = vec![];
    let mut word = String::new();
    let mut quoted = false; // whether `word` holds a quoted part, so an empty `''` still counts
    let mut chars = line.chars().peekable();
    let end_word = |word: &mut String, words: &mut Vec<String>, quoted: &mut bool| {
        if !word.is_empty() || *quoted {
            words.push(std::mem::take(word));
        }
        *quoted = false;
    };
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                quoted = true;
                for c in chars.by_ref() {
                    if c == '\'' {
                        break;
                    }
                    word.push(c);
                }
            }
            '"' => {
                quoted = true;
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => word.extend(chars.next()),
                        c => word.push(c),
                    }
                }
            }
            '\\' => word.extend(chars.next().filter(|&c| c != '\n')),
            '|' | '&' | ';' | '\n' | '(' | ')' | '`' => {
                // `2>&1` and `&>` are redirections, not separators.
                if c == '&' && (word.ends_with('>') || chars.peek() == Some(&'>')) {
                    word.push(c);
                    continue;
                }
                end_word(&mut word, &mut words, &mut quoted);
                if !words.is_empty() {
                    commands.push(std::mem::take(&mut words));
                }
            }
            c if c.is_whitespace() => end_word(&mut word, &mut words, &mut quoted),
            c => word.push(c),
        }
    }
    end_word(&mut word, &mut words, &mut quoted);
    if !words.is_empty() {
        commands.push(words);
    }
    commands
}

/// What one command does (see `Part`), by its program and, for a few, its arguments.
fn part(words: &[String], script: &str) -> Part {
    // Its output written to a file (not thrown away, nor sent to the other stream) writes that file.
    let mut writes = false;
    let mut rest = vec![];
    let mut iter = words.iter();
    while let Some(word) = iter.next() {
        let redirect = word.trim_start_matches(|c: char| c.is_ascii_digit() || c == '&');
        if let Some(target) = redirect.strip_prefix(">>").or_else(|| redirect.strip_prefix('>')) {
            let target = if target.is_empty() { iter.next().map(String::as_str).unwrap_or_default() } else { target };
            if !(target == "/dev/null" || target.starts_with('&')) {
                writes = true;
            }
        } else if let Some(source) = redirect.strip_prefix('<') {
            // (Input from a file only reads.)
            if source.is_empty() {
                iter.next();
            }
        } else {
            rest.push(word.as_str());
        }
    }
    let found = program_part(unwrapped(&rest), script);
    match found {
        Part::Neutral | Part::Reading | Part::Searching | Part::Writing if writes => Part::Writing,
        _ if writes => Part::Other,
        found => found,
    }
}

/// What a command's program does (see `Part`), by its name and, for a few, its arguments (`script`: the line's
/// heredocs, which an interpreter may be given).
fn program_part(words: &[&str], script: &str) -> Part {
    let Some((&program, args)) = words.split_first() else {
        return Part::Neutral;
    };
    let program = program.rsplit('/').next().unwrap_or(program);
    match program {
        "cd" | "pushd" | "popd" | "echo" | "printf" | "true" | "date" | "pwd" | "sleep" | "whoami" | "hostname" | "uname"
        | "export" => Part::Neutral,
        "grep" | "egrep" | "fgrep" | "rg" | "ag" | "ack" | "find" | "fd" | "fdfind" | "locate" | "ls" | "tree" => {
            // (`find -delete` or `-exec` something else is no search.)
            if program == "find" && args.iter().any(|a| matches!(*a, "-delete" | "-exec" | "-execdir" | "-ok")) {
                let execs = args.iter().position(|a| a.starts_with("-exec") || *a == "-ok");
                return match execs.and_then(|i| args.get(i + 1)) {
                    Some(command) if !args.contains(&"-delete") => match part(&[command.to_string()], "") {
                        Part::Searching | Part::Reading | Part::Neutral => Part::Searching,
                        _ => Part::Other,
                    },
                    _ => Part::Other,
                };
            }
            Part::Searching
        }
        "cat" | "head" | "tail" | "less" | "more" | "wc" | "nl" | "sort" | "uniq" | "cut" | "tr" | "column" | "jq" | "file"
        | "stat" | "du" | "df" | "diff" | "cmp" | "md5sum" | "sha256sum" | "realpath" | "dirname" | "basename" | "readlink"
        | "which" | "type" | "xxd" | "od" | "strings" => Part::Reading,
        // (Not `sed -i`, which edits in place, nor `awk` writing with `>` inside its program: a guess.)
        "sed" => match args.iter().any(|a| a.starts_with("-i") || *a == "--in-place") {
            true => Part::Writing,
            false => Part::Reading,
        },
        "tee" => match args.iter().any(|a| !a.starts_with('-') && *a != "/dev/null") {
            true => Part::Writing,
            false => Part::Reading,
        },
        "cp" | "mv" | "touch" | "mkdir" | "ln" => Part::Writing,
        "python" | "python3" | "node" | "perl" | "ruby" => {
            // Its script: given inline (`-c`, `-e`), else read from its input (a heredoc, `-`); a file it runs is
            // anything.
            let inline = args.iter().position(|a| matches!(*a, "-c" | "-e")).and_then(|i| args.get(i + 1));
            match inline {
                Some(code) => script_part(code),
                None if args.iter().all(|a| a.starts_with('-')) && !script.is_empty() => script_part(script),
                None => Part::Other,
            }
        }
        "awk" | "gawk" | "mawk" => match args.iter().any(|a| a.contains('>') || a.contains("system(")) {
            true => Part::Other,
            false => Part::Reading,
        },
        "git" => git(args),
        "xargs" => {
            // What it runs, after its options (and their values, for the few that take one).
            let mut i = 0;
            while let Some(arg) = args.get(i).filter(|a| a.starts_with('-')) {
                i += if matches!(*arg, "-n" | "-P" | "-I" | "-L" | "-d" | "-s" | "-E") { 2 } else { 1 };
            }
            match args.get(i..).filter(|run| !run.is_empty()) {
                Some(run) => part(&run.iter().map(|a| a.to_string()).collect::<Vec<_>>(), script),
                // (`xargs` alone echoes.)
                None => Part::Neutral,
            }
        }
        "curl" | "wget" | "lynx" | "w3m" | "links" | "http" | "https" | "xh" => match args.iter().any(|a| on_the_web(a)) {
            true => Part::Browsing,
            false => Part::Other,
        },
        _ => Part::Other,
    }
}

/// The command without what only wraps it (`nice -n 19`, `timeout 60`, `env A=b`, `A=b`, `time`), whose program
/// is then the one that matters.
fn unwrapped<'a>(mut words: &'a [&'a str]) -> &'a [&'a str] {
    loop {
        let Some((&first, rest)) = words.split_first() else {
            return words;
        };
        let assignment = |word: &str| {
            word.split_once('=')
                .is_some_and(|(name, _)| !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        };
        words = match first {
            word if assignment(word) => rest,
            "time" | "nohup" | "command" | "builtin" | "exec" => rest,
            "env" => {
                let skip = rest.iter().take_while(|w| w.starts_with('-') || assignment(w)).count();
                &rest[skip..]
            }
            "nice" | "ionice" | "timeout" | "stdbuf" => {
                // Its options, then (for `timeout`) its duration.
                let mut i = 0;
                while let Some(arg) = rest.get(i) {
                    if matches!(*arg, "-n" | "-c" | "-k" | "-s") {
                        i += 2;
                    } else if arg.starts_with('-') {
                        i += 1;
                    } else {
                        break;
                    }
                }
                if first == "timeout" && i < rest.len() {
                    i += 1;
                }
                &rest[i.min(rest.len())..]
            }
            _ => return words,
        };
    }
}

/// What a `git` command does: searching (`git grep`, `git ls-files`), reading (`git log`, `git show`…), or
/// anything else.
fn git(args: &[&str]) -> Part {
    // Past its options (`-C dir`, `--no-pager`, `-c key=value`).
    let mut i = 0;
    while let Some(arg) = args.get(i).filter(|a| a.starts_with('-')) {
        i += if matches!(*arg, "-C" | "-c") { 2 } else { 1 };
    }
    let rest = args.get(i + 1..).unwrap_or_default();
    match args.get(i).copied() {
        Some("grep" | "ls-files" | "ls-tree") => Part::Searching,
        Some(
            "log" | "show" | "diff" | "blame" | "status" | "shortlog" | "rev-parse" | "describe" | "cat-file" | "reflog"
            | "whatchanged",
        ) => Part::Reading,
        // `git branch`, `git tag` and `git remote` read when they only list, `git stash` with `list`.
        Some("branch" | "tag" | "remote")
            if rest.iter().all(|a| matches!(*a, "-a" | "-r" | "-v" | "-vv" | "-l" | "--list" | "--show-current")) =>
        {
            Part::Reading
        }
        Some("stash") if rest == ["list"] => Part::Reading,
        _ => Part::Other,
    }
}

/// Whether an argument names a page on the web: an `http(s)` address whose host is not this machine.
fn on_the_web(arg: &str) -> bool {
    let Some(rest) = arg.strip_prefix("https://").or_else(|| arg.strip_prefix("http://")) else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
    let host = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => host.split(':').next().unwrap_or_default(),
    };
    !(host.is_empty()
        || host == "localhost"
        || host.ends_with(".localhost")
        || host.starts_with("127.")
        || host == "0.0.0.0"
        || host == "::1")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn searches_read_as_searching() {
        for command in [
            "grep -rn TURN crates/server/src",
            "rg 'fn main' --type rust",
            "find . -name '*.rs' | head -20",
            "ls -la /workspace",
            "cd /workspace/app && grep -rn \"Reading…\" crates | grep -v target | head -40",
            "nice -n 19 rg todo 2>/dev/null | sort | uniq -c",
            "git grep -n used -- crates",
            "git -C /workspace/app ls-files | wc -l",
            "find . -name '*.md' -exec grep -l Base {} \\;",
            "fd -e rs | xargs grep -l ToolUse",
            "cd app && git log --oneline -8 && git status --short | head && grep -rn x src",
            "tree -L 2",
        ] {
            assert_eq!(used(command), ToolUse::Searching, "{command}");
        }
    }

    #[test]
    fn fetches_from_the_web_read_as_browsing() {
        for command in [
            "curl -s https://example.com/page",
            "curl -sL 'https://example.com/a?b=c' | head -50",
            "wget -qO- http://example.org",
            "timeout 30 curl https://user@example.com:8443/x",
        ] {
            assert_eq!(used(command), ToolUse::Browsing, "{command}");
        }
    }

    #[test]
    fn reads_read_as_reading() {
        for command in [
            "cat Base.md",
            "sed -n 240,330p crates/server/src/harness/mod.rs",
            "head -80 AGENTS.md && tail -5 Log.md",
            "git log --oneline -5",
            "git show HEAD --stat",
            "jq .name package.json < package.json",
            "wc -l src/*.rs",
            "git branch -a",
        ] {
            assert_eq!(used(command), ToolUse::Reading, "{command}");
        }
    }

    #[test]
    fn anything_else_executes() {
        for command in [
            "",
            "date -u",
            "nice -n 19 cargo test -p server",
            "cargo build && grep -rn warning target/log",
            "find . -name '*.tmp' -delete",
            "find . -name '*.o' -exec rm {} \\;",
            "curl -s http://localhost:3500/api/health",
            "curl http://127.0.0.1:8080/",
            "curl -X POST https://example.com/api && cargo run",
            "cargo build > build.log 2>&1",
            "python3 - <<'EOF'\nimport subprocess\nsubprocess.run(['ls'])\nopen('a','w').write('x')\nEOF",
            "python3 build.py",
            "python3 - <<'EOF'\nprint(sum(range(10)))\nEOF",
            "for f in *.rs; do grep -l x $f; done",
            "git commit -m 'grep'",
            "git branch -D old",
            "awk '{ print > \"out\" }' file",
        ] {
            assert_eq!(used(command), ToolUse::Executing, "{command:?}");
        }
    }

    #[test]
    fn writing_files_reads_as_editing() {
        for command in [
            "grep -rn x src > found.txt",
            "echo done >> Log.md",
            "sed -i 's/a/b/' file.rs",
            "cat > notes.md <<'EOF'\ngrep x\nrm -rf /\nEOF",
            "cat <<EOF > notes.md\nhello\nEOF",
            "mkdir -p out && cp a.txt out/ && mv b c",
            "printf 'x' | tee out.txt",
            "cd app && python3 - <<'EOF'\np = 'a.rs'\ns = open(p).read()\nopen(p, 'w').write(s.replace('a', 'b'))\nEOF",
            "python3 -c \"open('a','w').write('x')\"",
            "node -e \"require('fs').writeFileSync('a', 'x')\"",
        ] {
            assert_eq!(used(command), ToolUse::Editing, "{command:?}");
        }
        // A heredoc's lines are no commands, and a string given as input opens none.
        assert_eq!(heredocs("cat > a <<'EOF'\nls\nEOF\nls"), ("cat > a <<'EOF'\nls\n".to_owned(), "ls\n".to_owned()));
        assert_eq!(used("grep x <<< \"$text\""), ToolUse::Searching);
    }

    #[test]
    fn commands_split_as_a_shell_would() {
        let split = |line: &str| commands(line);
        assert_eq!(split("a 'b c' \"d|e\" | f && g; h"), vec![vec!["a", "b c", "d|e"], vec!["f"], vec!["g"], vec!["h"]]);
        assert_eq!(split("a 2>&1 | b"), vec![vec!["a", "2>&1"], vec!["b"]]);
        assert_eq!(split("(cd x && ls) &"), vec![vec!["cd", "x"], vec!["ls"]]);
        assert_eq!(split("echo ''"), vec![vec!["echo", ""]]);
    }
}
