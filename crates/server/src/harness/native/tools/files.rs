//! Reading, writing and changing files: `file_read` (by lines, numbered, or a picture), `file_write` (a file whole) and
//! `file_edit` (one exact text replaced by another). A file that exists is changed only once it was read in the
//! session, and only if it did not change since: the agent never writes over what it has not seen.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::SystemTime,
};

use serde_json::Value;

use super::{Outcome, text_arg};
use crate::harness::native::conversation::Image;

/// The most lines `file_read` gives at once, unless asked for fewer; the most characters of a line it shows.
const LINES: usize = 2000;
const LINE_CHARS: usize = 2000;
/// The most text `file_read` gives at once (about 25 000 tokens): past it, it stops at a line's end, saying where to
/// read on.
pub const MOST_TEXT: usize = 100_000;
/// The largest file `file_read` reads whole when not asked for a part (more: by parts, with an offset and a limit), the
/// most of a file it looks through to count its lines, and the largest picture it reads (made to fit after, see
/// `images`).
const MAX_TEXT: u64 = 256 * 1024;
const MOST_COUNTED: u64 = 64 * 1024 * 1024;
const MAX_IMAGE: u64 = 30 * 1024 * 1024;

/// The files read in the session, with the time each was last changed when it was read.
#[derive(Default)]
pub struct Seen(HashMap<PathBuf, Option<SystemTime>>);

impl Seen {
    fn note(&mut self, path: &Path) {
        self.0.insert(path.to_path_buf(), modified(path));
    }

    /// Why `path` may not be changed now, if it may not: it exists, and was not read, or changed since.
    fn unchanged(&self, path: &Path) -> Result<(), String> {
        if !path.exists() {
            return Ok(());
        }
        match self.0.get(path) {
            None => Err(format!("Read {} first (file_read): a file is changed only once you have read it.", path.display())),
            Some(seen) if *seen != modified(path) => Err(format!(
                "{} changed since you read it (another process, or a command): read it again before you change it.",
                path.display()
            )),
            Some(_) => Ok(()),
        }
    }
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// The absolute path a tool is given (`file_path`), or why not.
fn path_arg(input: &Value) -> Result<PathBuf, String> {
    let path = PathBuf::from(text_arg(input, "file_path")?);
    if !path.is_absolute() {
        return Err(format!("The path must be absolute (it was {}).", path.display()));
    }
    Ok(path)
}

/// The picture types `Read` shows as pictures, by their extension.
fn picture_type(path: &Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// `file_read`: a file's lines (`offset`, the first, counted from 1; `limit`, how many), numbered as `cat -n` does; a
/// picture as a picture. Only a regular file (not a device, a FIFO or a socket, which could give without end), read
/// line by line, each line's bytes bounded as they are read, the whole answer bounded too (`MOST_TEXT`).
pub fn read(seen: &mut Seen, input: &Value) -> Outcome {
    let path = match path_arg(input) {
        Ok(path) => path,
        Err(e) => return Outcome::error(e),
    };
    let metadata = match std::fs::metadata(&path) {
        Ok(m) => m,
        Err(e) => return Outcome::error(format!("{} cannot be read: {e}.", path.display())),
    };
    if metadata.is_dir() {
        return Outcome::error(format!("{} is a folder: list it with `ls` (shell) or file_glob.", path.display()));
    }
    if !metadata.is_file() {
        return Outcome::error(format!(
            "{} is not a regular file (a device, a FIFO or a socket): it is not read, as it may never end.",
            path.display()
        ));
    }
    if let Some(media_type) = picture_type(&path) {
        if metadata.len() > MAX_IMAGE {
            return Outcome::error(format!("{} is too large a picture to show ({} bytes).", path.display(), metadata.len()));
        }
        return match std::fs::read(&path) {
            Ok(bytes) => {
                seen.note(&path);
                use base64::Engine;
                let data = base64::engine::general_purpose::STANDARD.encode(bytes);
                Outcome {
                    text: format!("The picture {}.", path.display()),
                    is_error: false,
                    images: vec![Image { media_type: media_type.into(), data }],
                }
            }
            Err(e) => Outcome::error(format!("{} cannot be read: {e}.", path.display())),
        };
    }
    let offset = input["offset"].as_u64().map_or(1, |o| usize::try_from(o).unwrap_or(usize::MAX)).max(1);
    let limit = input["limit"].as_u64().map_or(LINES, |l| usize::try_from(l).unwrap_or(LINES)).clamp(1, LINES);
    let ranged = input["offset"].is_u64() || input["limit"].is_u64();
    if metadata.len() > MAX_TEXT && !ranged {
        return Outcome::error(format!(
            "{} holds {} bytes, more than is read at once: read it by parts, with `offset` and `limit`, or search it \
             with file_grep.",
            path.display(),
            metadata.len()
        ));
    }
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(e) => return Outcome::error(format!("{} cannot be read: {e}.", path.display())),
    };
    let mut reader = std::io::BufReader::new(file);
    let mut out = String::new();
    let mut number = 0usize;
    let mut scanned = 0u64;
    // Where it stopped: the last line given, and whether the text's bound stopped it.
    let mut last = 0usize;
    let mut bounded = false;
    let mut first = true;
    loop {
        let (line, read, ended) = match bounded_line(&mut reader, LINE_CHARS * 4) {
            Ok(Some(found)) => found,
            Ok(None) => break,
            Err(e) => return Outcome::error(format!("{} cannot be read: {e}.", path.display())),
        };
        if first {
            first = false;
            if line.contains(&0) {
                return Outcome::error(format!("{} is not text (a binary file).", path.display()));
            }
        }
        number += 1;
        scanned += read;
        if number >= offset && number < offset.saturating_add(limit) && !bounded {
            let text = String::from_utf8_lossy(&line);
            let text = text.strip_suffix('\r').unwrap_or(&text);
            let shown: String = text.chars().take(LINE_CHARS).collect();
            let cut = if shown.len() < text.len() || !ended { "… (line cut)" } else { "" };
            let row = format!("{number:>6}\t{shown}{cut}\n");
            if out.len() + row.len() > MOST_TEXT && !out.is_empty() {
                bounded = true;
            } else {
                out.push_str(&row);
                last = number;
            }
        } else if number >= offset.saturating_add(limit) || bounded {
            // (Only counted, so far as is reasonable.)
            if scanned > MOST_COUNTED {
                seen.note(&path);
                return Outcome::ok(format!(
                    "{out}\n(Lines {offset} to {last}; the file goes on: read on with `offset` {}.)",
                    last + 1
                ));
            }
        }
    }
    seen.note(&path);
    let total = number;
    if total == 0 {
        return Outcome::ok(format!("{} is empty.", path.display()));
    }
    if out.is_empty() {
        return Outcome::error(format!("{} has {total} lines: none from line {offset}.", path.display()));
    }
    if bounded {
        out.push_str(&format!(
            "\n(Lines {offset} to {last} of {total}: cut there to stay within about 25 000 tokens; read on with `offset` \
             {}.)",
            last + 1
        ));
    } else if last < total {
        out.push_str(&format!("\n(Lines {offset} to {last} of {total}: read on with `offset` {}.)", last + 1));
    }
    Outcome::ok(out)
}

/// The next line of `reader` (without its end): at most `most` of its bytes kept, the rest read past; with how many
/// bytes it took, and whether it was whole. None at the file's end.
fn bounded_line(reader: &mut impl std::io::BufRead, most: usize) -> std::io::Result<Option<(Vec<u8>, u64, bool)>> {
    let mut line = Vec::new();
    let mut read = 0u64;
    let mut whole = true;
    loop {
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() {
            return Ok((read > 0).then_some((line, read, whole)));
        }
        let (taken, ends) = match buffer.iter().position(|b| *b == b'\n') {
            Some(at) => (at + 1, true),
            None => (buffer.len(), false),
        };
        let content = if ends { &buffer[..taken - 1] } else { &buffer[..taken] };
        let room = most.saturating_sub(line.len());
        if content.len() > room {
            whole = false;
        }
        line.extend_from_slice(&content[..content.len().min(room)]);
        reader.consume(taken);
        read += taken as u64;
        if ends {
            return Ok(Some((line, read, whole)));
        }
    }
}

/// `file_write`: a file written whole (its folders made), over one read before if it exists.
pub fn write(seen: &mut Seen, input: &Value) -> Outcome {
    let path = match path_arg(input) {
        Ok(path) => path,
        Err(e) => return Outcome::error(e),
    };
    let Some(content) = input["content"].as_str() else { return Outcome::error("`content` is missing.") };
    if let Err(e) = seen.unchanged(&path) {
        return Outcome::error(e);
    }
    let existed = path.exists();
    if let Some(parent) = path.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        return Outcome::error(format!("{} cannot be made: {e}.", parent.display()));
    }
    match std::fs::write(&path, content) {
        Ok(()) => {
            seen.note(&path);
            let lines = content.lines().count();
            Outcome::ok(if existed {
                format!("{} written anew ({lines} lines).", path.display())
            } else {
                format!("{} made ({lines} lines).", path.display())
            })
        }
        Err(e) => Outcome::error(format!("{} cannot be written: {e}.", path.display())),
    }
}

/// `file_edit`: `old_string` replaced by `new_string` in a file read before: where it is found once (or everywhere, with
/// `replace_all`).
pub fn edit(seen: &mut Seen, input: &Value) -> Outcome {
    let path = match path_arg(input) {
        Ok(path) => path,
        Err(e) => return Outcome::error(e),
    };
    let (Some(old), Some(new)) = (input["old_string"].as_str(), input["new_string"].as_str()) else {
        return Outcome::error("`old_string` and `new_string` are both needed.");
    };
    if old == new {
        return Outcome::error("`old_string` and `new_string` are the same: there is nothing to change.");
    }
    if !path.exists() {
        return Outcome::error(format!("{} does not exist: make it with file_write.", path.display()));
    }
    if let Err(e) = seen.unchanged(&path) {
        return Outcome::error(e);
    }
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) => return Outcome::error(format!("{} cannot be read as text: {e}.", path.display())),
    };
    if old.is_empty() {
        return Outcome::error("`old_string` is empty: to write a whole file, use file_write.");
    }
    let found = text.matches(old).count();
    let all = input["replace_all"].as_bool() == Some(true);
    let changed = match (found, all) {
        (0, _) => {
            return Outcome::error(format!(
                "`old_string` is not in {}: it must match exactly, its spaces and indentation included (read the \
                 file again).",
                path.display()
            ));
        }
        (1, _) | (_, true) => text.replace(old, new),
        (n, false) => {
            return Outcome::error(format!(
                "`old_string` is in {} {n} times: give more of the text around it so it is found once, or set \
                 `replace_all`.",
                path.display()
            ));
        }
    };
    match std::fs::write(&path, &changed) {
        Ok(()) => {
            seen.note(&path);
            let line = text.find(old).map_or(1, |at| text[..at].matches('\n').count() + 1);
            let what = if found > 1 { format!("{found} places") } else { format!("line {line}") };
            Outcome::ok(format!("{} changed ({what}).", path.display()))
        }
        Err(e) => Outcome::error(format!("{} cannot be written: {e}.", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn files_are_read_by_lines_and_changed_only_once_read() {
        let folder = std::env::temp_dir().join(format!("polybius-native-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("a.rs");
        let path = file.to_str().unwrap();
        let mut seen = Seen::default();
        // Made anew, then read in parts.
        let made = write(&mut seen, &json!({ "file_path": path, "content": "one\ntwo\nthree\nfour\n" }));
        assert!(!made.is_error && made.text.contains("made"), "{}", made.text);
        let part = read(&mut seen, &json!({ "file_path": path, "offset": 2, "limit": 2 }));
        assert_eq!(part.text, "     2\ttwo\n     3\tthree\n\n(Lines 2 to 3 of 4: read on with `offset` 4.)");
        assert!(read(&mut seen, &json!({ "file_path": "a.rs" })).is_error, "a relative path");
        assert!(read(&mut seen, &json!({ "file_path": folder.to_str().unwrap() })).is_error, "a folder");
        // Edited once found once; several: refused unless everywhere.
        let edited = edit(&mut seen, &json!({ "file_path": path, "old_string": "two", "new_string": "2" }));
        assert!(!edited.is_error && edited.text.contains("line 2"), "{}", edited.text);
        std::fs::write(&file, "x x\n").unwrap();
        let unread = edit(&mut seen, &json!({ "file_path": path, "old_string": "x", "new_string": "y" }));
        assert!(unread.is_error && unread.text.contains("changed since"), "{}", unread.text);
        read(&mut seen, &json!({ "file_path": path }));
        let twice = edit(&mut seen, &json!({ "file_path": path, "old_string": "x", "new_string": "y" }));
        assert!(twice.is_error && twice.text.contains("2 times"), "{}", twice.text);
        let all = edit(&mut seen, &json!({ "file_path": path, "old_string": "x", "new_string": "y", "replace_all": true }));
        assert!(!all.is_error, "{}", all.text);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "y y\n");
        let missing = edit(&mut seen, &json!({ "file_path": path, "old_string": "zzz", "new_string": "y" }));
        assert!(missing.is_error && missing.text.contains("not in"));
        // A file never read is not written over.
        let other = folder.join("b.txt");
        std::fs::write(&other, "theirs").unwrap();
        let over = write(&mut Seen::default(), &json!({ "file_path": other.to_str().unwrap(), "content": "mine" }));
        assert!(over.is_error && std::fs::read_to_string(&other).unwrap() == "theirs");
        // Not a regular file: never read.
        assert!(read(&mut seen, &json!({ "file_path": "/dev/zero" })).text.contains("not a regular file"));
        assert!(read(&mut seen, &json!({ "file_path": "/dev/zero", "offset": 1 })).is_error);
        // A long file read by parts: bounded, saying where to read on; a line too long, cut.
        let long = folder.join("long.txt");
        let line = "x".repeat(1500);
        std::fs::write(&long, format!("{line}\n").repeat(500) + &"y".repeat(50_000)).unwrap();
        let part = read(&mut seen, &json!({ "file_path": long.to_str().unwrap(), "offset": 1, "limit": 2000 }));
        assert!(part.text.len() <= MOST_TEXT + 300, "{}", part.text.len());
        assert!(
            part.text.contains("cut there to stay within") && part.text.contains("of 501"),
            "{}",
            &part.text[part.text.len() - 200..]
        );
        let end = read(&mut seen, &json!({ "file_path": long.to_str().unwrap(), "offset": 501 }));
        assert!(end.text.contains("(line cut)") && end.text.len() < 9000, "{}", end.text.len());
        // A picture as a picture; a binary file is not text.
        std::fs::write(folder.join("p.png"), [0x89, b'P', b'N', b'G']).unwrap();
        let picture = read(&mut seen, &json!({ "file_path": folder.join("p.png").to_str().unwrap() }));
        assert_eq!(picture.images[0].media_type, "image/png");
        std::fs::write(folder.join("b.bin"), [1, 0, 2]).unwrap();
        assert!(read(&mut seen, &json!({ "file_path": folder.join("b.bin").to_str().unwrap() })).is_error);
        let _ = std::fs::remove_dir_all(&folder);
    }
}
