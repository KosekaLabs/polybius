//! Reading, writing and changing files: `Read` (by lines, numbered, or a picture), `Write` (a file whole) and `Edit`
//! (one exact text replaced by another). A file that exists is changed only once it was read in the session, and only
//! if it did not change since: the agent never writes over what it has not seen.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::SystemTime,
};

use serde_json::{Value, json};

use super::{Outcome, text_arg};
use crate::harness::native::conversation::Image;

/// The most lines `Read` gives at once, unless asked for fewer; the most characters of a line it shows.
const LINES: usize = 2000;
const LINE_CHARS: usize = 2000;
/// The largest file `Read` reads in full (more: by lines, with an offset and a limit), and the largest picture.
const MAX_TEXT: u64 = 256 * 1024;
const MAX_IMAGE: u64 = 5 * 1024 * 1024;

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
            None => Err(format!("Read {} first: a file is changed only once you have read it.", path.display())),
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

/// `Read`: a file's lines (`offset`, the first, counted from 1; `limit`, how many), numbered as `cat -n` does; a
/// picture as a picture.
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
        return Outcome::error(format!("{} is a folder: list it with `ls` (Bash) or Glob.", path.display()));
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
    let offset = input["offset"].as_u64().map_or(1, |o| usize::try_from(o).unwrap_or(1)).max(1);
    let limit = input["limit"].as_u64().map_or(LINES, |l| usize::try_from(l).unwrap_or(LINES)).clamp(1, LINES);
    let ranged = input["offset"].is_u64() || input["limit"].is_u64();
    if metadata.len() > MAX_TEXT && !ranged {
        return Outcome::error(format!(
            "{} holds {} bytes, more than is read at once: read it by parts, with `offset` and `limit`, or search it \
             with Grep.",
            path.display(),
            metadata.len()
        ));
    }
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) => return Outcome::error(format!("{} cannot be read: {e}.", path.display())),
    };
    if bytes.iter().take(8000).any(|b| *b == 0) {
        return Outcome::error(format!("{} is not text (a binary file).", path.display()));
    }
    seen.note(&path);
    let text = String::from_utf8_lossy(&bytes);
    if text.is_empty() {
        return Outcome::ok(format!("{} is empty.", path.display()));
    }
    let total = text.lines().count();
    let mut out = String::new();
    for (n, line) in text.lines().enumerate().skip(offset - 1).take(limit) {
        let shown: String = line.chars().take(LINE_CHARS).collect();
        let cut = if shown.len() < line.len() { "… (line cut)" } else { "" };
        out.push_str(&format!("{:>6}\t{shown}{cut}\n", n + 1));
    }
    if out.is_empty() {
        return Outcome::error(format!("{} has {total} lines: none from line {offset}.", path.display()));
    }
    let last = (offset - 1 + limit).min(total);
    if last < total {
        out.push_str(&format!("\n(Lines {offset} to {last} of {total}: read on with `offset` {}.)", last + 1));
    }
    Outcome::ok(out)
}

/// `Write`: a file written whole (its folders made), over one read before if it exists.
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

/// `Edit`: `old_string` replaced by `new_string` in a file read before: where it is found once (or everywhere, with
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
        return Outcome::error(format!("{} does not exist: make it with Write.", path.display()));
    }
    if let Err(e) = seen.unchanged(&path) {
        return Outcome::error(e);
    }
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) => return Outcome::error(format!("{} cannot be read as text: {e}.", path.display())),
    };
    if old.is_empty() {
        return Outcome::error("`old_string` is empty: to write a whole file, use Write.");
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

/// The tools' descriptions and inputs, as the model is offered them.
pub fn specs() -> Vec<(&'static str, &'static str, Value)> {
    vec![
        (
            "Read",
            "Reads a file by its absolute path: its lines, numbered (as `cat -n`), up to 2000 at a time (`offset`: the \
             first line, from 1; `limit`: how many). A picture (PNG, JPEG, GIF, WebP) is shown as a picture. Read a \
             file before you change it with Edit or Write.",
            json!({
                "type": "object",
                "properties": {
                    "file_path": { "type": "string", "description": "The file's absolute path." },
                    "offset": { "type": "integer", "description": "The first line to read, counted from 1." },
                    "limit": { "type": "integer", "description": "How many lines to read." },
                },
                "required": ["file_path"],
            }),
        ),
        (
            "Write",
            "Writes a file whole, by its absolute path (its folders are made). A file that exists must have been read \
             first. Prefer Edit to change part of a file.",
            json!({
                "type": "object",
                "properties": {
                    "file_path": { "type": "string", "description": "The file's absolute path." },
                    "content": { "type": "string", "description": "All it holds." },
                },
                "required": ["file_path", "content"],
            }),
        ),
        (
            "Edit",
            "Replaces an exact text of a file by another: `old_string` must be found once in the file, exactly as it \
             is (its indentation included; never the line numbers Read shows), unless `replace_all` is set. The file \
             must have been read first.",
            json!({
                "type": "object",
                "properties": {
                    "file_path": { "type": "string", "description": "The file's absolute path." },
                    "old_string": { "type": "string", "description": "The text to replace." },
                    "new_string": { "type": "string", "description": "What replaces it." },
                    "replace_all": { "type": "boolean", "description": "Replace it everywhere it is found." },
                },
                "required": ["file_path", "old_string", "new_string"],
            }),
        ),
    ]
}

#[cfg(test)]
mod tests {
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
        // A picture as a picture; a binary file is not text.
        std::fs::write(folder.join("p.png"), [0x89, b'P', b'N', b'G']).unwrap();
        let picture = read(&mut seen, &json!({ "file_path": folder.join("p.png").to_str().unwrap() }));
        assert_eq!(picture.images[0].media_type, "image/png");
        std::fs::write(folder.join("b.bin"), [1, 0, 2]).unwrap();
        assert!(read(&mut seen, &json!({ "file_path": folder.join("b.bin").to_str().unwrap() })).is_error);
        let _ = std::fs::remove_dir_all(&folder);
    }
}
