//! `unpack`: an archive's files, taken out into the agent's own home, for it to work with: a ZIP, or a TAR (`.tar`,
//! `.tar.gz`, `.tgz`), a message's file or one of its own folders. They go into a new folder of its home,
//! `~/tmp/unpacked/<the archive's name>` (`-2`, `-3`… when that is taken), made here, every part of it made anew and
//! opened without following a link, so nothing lands outside it. Names that would climb out (`..`, an absolute path)
//! and links are left out; so is what passes the limits (`MOST_FILES` files, `MOST_BYTES` in all).

use std::{
    ffi::CString,
    io::{Read, Write},
    os::fd::{AsRawFd, FromRawFd},
    path::{Component, Path},
};

use serde_json::{Value, json};

use super::{Caller, id_in, lookups};
use crate::AppState;

/// The largest archive taken out.
const LARGEST: usize = 2 * 1024 * 1024 * 1024;
/// The most files taken out of one archive.
const MOST_FILES: usize = 20_000;
/// The most bytes taken out of one archive, in all.
const MOST_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// How many of the files taken out the answer names.
const LISTED: usize = 200;

/// `unpack`: a message's archive (`message`, `file`) or one of the agent's own folders (`path`), taken out into its home.
pub(super) async fn unpack(state: &AppState, caller: &Caller, arguments: &Value) -> Result<Value, String> {
    let path = arguments["path"].as_str().map(str::trim).filter(|p| !p.is_empty());
    let file = arguments["file"].as_str().map(str::trim).filter(|f| !f.is_empty());
    let id = id_in(arguments, "message")?;
    let (source, name) = match (id, path) {
        (Some(_), Some(_)) => return Err("Give either a message (`message`, and `file`) or a file of yours (`path`), not both.".into()),
        (None, None) => return Err("Give the message's id, as `message` (and `file`), or a file of yours, as `path`.".into()),
        (Some(id), None) => {
            let (message, _, _) = lookups::message_for(state, caller, id).await?;
            let found = match file {
                Some(name) => message.attachments.iter().find(|a| a.name == name),
                None if message.attachments.len() == 1 => message.attachments.first(),
                None => None,
            };
            let Some(attachment) = found else {
                let names: Vec<&str> = message.attachments.iter().map(|a| a.name.as_str()).collect();
                return Err(if names.is_empty() {
                    format!("Message {id} holds no file.")
                } else {
                    format!("Name the archive as `file`: message {id} holds {}.", names.join(", "))
                });
            };
            let opened = std::fs::File::open(crate::files::file_path(&state.layout.files(), attachment.id))
                .map_err(|e| format!("The file could not be read ({e})."))?;
            (opened, attachment.name.clone())
        }
        (None, Some(given)) => caller.folders.open(given, LARGEST)?,
    };
    let home = caller.folders.home_on_server()?;
    tokio::task::spawn_blocking(move || unpack_into(source, &name, &home))
        .await
        .map_err(|e| format!("The archive could not be read ({e})."))?
}

/// What an archive is, from its first bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Zip,
    Tar,
    TarGz,
}

fn kind_of(head: &[u8]) -> Option<Kind> {
    if head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06") {
        Some(Kind::Zip)
    } else if head.starts_with(&[0x1F, 0x8B]) {
        Some(Kind::TarGz)
    } else if head.get(257..262) == Some(b"ustar") {
        Some(Kind::Tar)
    } else {
        None
    }
}

fn unpack_into(mut source: std::fs::File, name: &str, home: &Path) -> Result<Value, String> {
    use std::io::Seek;
    let mut head = [0u8; 512];
    let read = source.read(&mut head).map_err(|e| format!("The archive could not be read ({e})."))?;
    source.rewind().map_err(|e| format!("The archive could not be read ({e})."))?;
    let kind = kind_of(&head[..read]).ok_or_else(|| {
        format!("{name} is not an archive Polybius opens: a ZIP, or a TAR (.tar, .tar.gz, .tgz). 7z and RAR are not opened.")
    })?;
    let stem = stem_of(name);
    let (mut out, shown) = Out::make(home, &stem)?;
    match kind {
        Kind::Zip => unzip(source, &mut out)?,
        Kind::Tar => untar(std::io::BufReader::new(source), &mut out)?,
        Kind::TarGz => untar(flate2::read::MultiGzDecoder::new(std::io::BufReader::new(source)), &mut out)?,
    }
    Ok(json!({
        "into": shown,
        "files": out.files,
        "bytes": out.bytes,
        "listed": out.listed,
        "left_out": out.left_out,
        "note": if out.files > out.listed.len() {
            format!("The first {LISTED} files are listed: the folder holds them all.")
        } else {
            String::new()
        },
    }))
}

/// An archive's name without its ending (`site.tar.gz` is `site`), safe as a folder's name.
fn stem_of(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    let cut = [".tar.gz", ".tgz", ".tar", ".zip"].iter().find(|e| lower.ends_with(*e)).map_or(name.len(), |e| name.len() - e.len());
    let stem: String =
        name[..cut].chars().map(|c| if c == '/' || c == '\\' || c.is_control() { '_' } else { c }).collect::<String>();
    let stem = stem.trim().trim_start_matches('.').to_owned();
    if stem.is_empty() { "archive".to_owned() } else { stem.chars().take(80).collect() }
}

/// Where the files go: a folder made here, each part of it made anew and opened without following a link.
struct Out {
    root: std::fs::File,
    files: usize,
    bytes: u64,
    listed: Vec<String>,
    left_out: Vec<String>,
}

fn c_name(part: &std::ffi::OsStr) -> Result<CString, String> {
    use std::os::unix::ffi::OsStrExt;
    CString::new(part.as_bytes()).map_err(|_| "A name holds a zero byte.".to_owned())
}

/// Opens the folder `name` in `at`, making it if it is not there, never through a link.
fn folder_in(at: &std::fs::File, name: &std::ffi::OsStr) -> std::io::Result<std::fs::File> {
    let name = c_name(name).map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))?;
    // SAFETY: `at` is an open folder and `name` a string ended by a zero byte, both alive for the calls.
    unsafe {
        if libc::mkdirat(at.as_raw_fd(), name.as_ptr(), 0o755) != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EEXIST) {
                return Err(error);
            }
        }
        let fd = libc::openat(at.as_raw_fd(), name.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(std::fs::File::from_raw_fd(fd))
    }
}

impl Out {
    /// Makes `~/tmp/unpacked/<stem>` (or `<stem>-2`…), and says it as the agent sees it.
    fn make(home: &Path, stem: &str) -> Result<(Out, String), String> {
        let problem = |e: std::io::Error| format!("The folder for the files could not be made ({e}).");
        let home = std::fs::File::open(home).map_err(problem)?;
        let tmp = folder_in(&home, "tmp".as_ref()).map_err(problem)?;
        let unpacked = folder_in(&tmp, "unpacked".as_ref()).map_err(problem)?;
        for n in 1..1000 {
            let name = if n == 1 { stem.to_owned() } else { format!("{stem}-{n}") };
            let c = c_name(name.as_ref())?;
            // SAFETY: `unpacked` is an open folder and `c` a string ended by a zero byte.
            if unsafe { libc::mkdirat(unpacked.as_raw_fd(), c.as_ptr(), 0o755) } == 0 {
                let root = folder_in(&unpacked, name.as_ref()).map_err(problem)?;
                let out = Out { root, files: 0, bytes: 0, listed: Vec::new(), left_out: Vec::new() };
                return Ok((out, format!("~/tmp/unpacked/{name}")));
            }
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EEXIST) {
                return Err(problem(error));
            }
        }
        Err("~/tmp/unpacked holds too many folders of that name: clear some.".into())
    }

    /// The parts of a name in an archive, if it stays inside (no `..`, not absolute).
    fn parts(name: &str) -> Option<Vec<std::ffi::OsString>> {
        let mut parts = Vec::new();
        for part in Path::new(name).components() {
            match part {
                Component::Normal(part) => parts.push(part.to_owned()),
                Component::CurDir => {}
                _ => return None,
            }
        }
        (!parts.is_empty()).then_some(parts)
    }

    fn folder(&self, parts: &[std::ffi::OsString]) -> std::io::Result<std::fs::File> {
        let mut at = self.root.try_clone()?;
        for part in parts {
            at = folder_in(&at, part)?;
        }
        Ok(at)
    }

    fn leave_out(&mut self, name: &str, why: &str) {
        if self.left_out.len() < LISTED {
            self.left_out.push(format!("{name}: {why}"));
        }
    }

    fn add_folder(&mut self, name: &str) {
        match Self::parts(name) {
            Some(parts) => {
                if let Err(e) = self.folder(&parts) {
                    self.leave_out(name, &e.to_string());
                }
            }
            None => self.leave_out(name, "its name leads outside"),
        }
    }

    /// Writes a file of the archive. False once the limits are passed (what follows is left out).
    fn add_file(&mut self, name: &str, size: u64, content: &mut impl Read) -> Result<bool, String> {
        if self.files >= MOST_FILES || self.bytes + size > MOST_BYTES {
            self.leave_out(name, "past the limits of one archive");
            return Ok(false);
        }
        let Some(parts) = Self::parts(name) else {
            self.leave_out(name, "its name leads outside");
            return Ok(true);
        };
        let (last, folders) = parts.split_last().unwrap_or_else(|| unreachable!("parts are never empty"));
        let written = (|| -> std::io::Result<u64> {
            let at = self.folder(folders)?;
            let c = c_name(last).map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))?;
            let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
            // SAFETY: `at` is an open folder and `c` a string ended by a zero byte.
            let fd = unsafe { libc::openat(at.as_raw_fd(), c.as_ptr(), flags, 0o644) };
            if fd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            // SAFETY: `fd` was just opened, and nothing else owns it.
            let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
            let copied = std::io::copy(&mut content.take(size.min(MOST_BYTES - self.bytes)), &mut file)?;
            file.flush()?;
            Ok(copied)
        })();
        match written {
            Ok(bytes) => {
                self.files += 1;
                self.bytes += bytes;
                if self.listed.len() < LISTED {
                    self.listed.push(name.to_owned());
                }
            }
            Err(e) => self.leave_out(name, &e.to_string()),
        }
        Ok(true)
    }
}

fn unzip(source: std::fs::File, out: &mut Out) -> Result<(), String> {
    let mut archive = zip::ZipArchive::new(source).map_err(|e| format!("The ZIP could not be read ({e})."))?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| format!("The ZIP could not be read ({e})."))?;
        let Ok(name) = entry.name().map(|name| name.into_owned()) else {
            out.leave_out(&format!("entry {i}"), "its name could not be read");
            continue;
        };
        if entry.is_symlink() {
            out.leave_out(&name, "a link");
            continue;
        }
        if entry.is_dir() {
            out.add_folder(&name);
            continue;
        }
        if entry.enclosed_name().is_none() {
            out.leave_out(&name, "its name leads outside");
            continue;
        }
        let size = entry.size();
        if !out.add_file(&name, size, &mut entry)? {
            break;
        }
    }
    Ok(())
}

/// Reads a TAR (its POSIX and GNU forms): files and folders; links and the rest left out.
fn untar(mut source: impl Read, out: &mut Out) -> Result<(), String> {
    let bad = |e: std::io::Error| format!("The TAR could not be read ({e}).");
    let mut long_name: Option<String> = None;
    loop {
        let mut header = [0u8; 512];
        if !read_full(&mut source, &mut header).map_err(bad)? || header.iter().all(|b| *b == 0) {
            return Ok(());
        }
        let field = |range: std::ops::Range<usize>| {
            let bytes = &header[range];
            let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
            String::from_utf8_lossy(&bytes[..end]).into_owned()
        };
        let size = u64::from_str_radix(field(124..136).trim(), 8).unwrap_or(0);
        let kind = header[156];
        let prefix = if &header[257..262] == b"ustar" { field(345..500) } else { String::new() };
        let name = long_name.take().unwrap_or_else(|| {
            let name = field(0..100);
            if prefix.is_empty() { name } else { format!("{prefix}/{name}") }
        });
        let padded = size.div_ceil(512) * 512;
        let mut content = (&mut source).take(size);
        match kind {
            b'0' | 0 | b'7' => {
                if !out.add_file(&name, size, &mut content)? {
                    return Ok(());
                }
            }
            b'5' => out.add_folder(&name),
            // A GNU long name: the next entry's.
            b'L' => {
                let mut bytes = Vec::new();
                content.read_to_end(&mut bytes).map_err(bad)?;
                let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
                long_name = Some(String::from_utf8_lossy(&bytes[..end]).into_owned());
            }
            // A POSIX header of the next entry: its `path`, if it gives one.
            b'x' => {
                let mut bytes = Vec::new();
                content.read_to_end(&mut bytes).map_err(bad)?;
                long_name = String::from_utf8_lossy(&bytes)
                    .lines()
                    .find_map(|line| line.split_once(" path=").map(|(_, path)| path.to_owned()));
            }
            b'g' => {}
            b'1' | b'2' => out.leave_out(&name, "a link"),
            _ => out.leave_out(&name, "not a file nor a folder"),
        }
        // What is left of the entry, and its padding.
        std::io::copy(&mut content, &mut std::io::sink()).map_err(bad)?;
        std::io::copy(&mut (&mut source).take(padded - size), &mut std::io::sink()).map_err(bad)?;
    }
}

/// Fills `buffer`, or says the archive ended before anything of it.
fn read_full(source: &mut impl Read, buffer: &mut [u8]) -> std::io::Result<bool> {
    let mut filled = 0;
    while filled < buffer.len() {
        match source.read(&mut buffer[filled..])? {
            0 if filled == 0 => return Ok(false),
            0 => return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof)),
            n => filled += n,
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of its own for a test, emptied first.
    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("polybius-unpack-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut bytes = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut bytes);
            for (name, content) in files {
                zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
                zip.write_all(content).unwrap();
            }
            zip.finish().unwrap();
        }
        bytes.into_inner()
    }

    fn tar_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for (name, content) in files {
            let mut header = [0u8; 512];
            header[..name.len()].copy_from_slice(name.as_bytes());
            header[124..135].copy_from_slice(format!("{:011o}", content.len()).as_bytes());
            header[156] = b'0';
            header[257..263].copy_from_slice(b"ustar\0");
            bytes.extend_from_slice(&header);
            bytes.extend_from_slice(content);
            bytes.resize(bytes.len().div_ceil(512) * 512, 0);
        }
        bytes.extend_from_slice(&[0u8; 1024]);
        bytes
    }

    fn unpacked(home: &Path, archive: &[u8], name: &str) -> Value {
        let path = home.join(format!("source-{name}"));
        std::fs::write(&path, archive).unwrap();
        unpack_into(std::fs::File::open(&path).unwrap(), name, home).unwrap()
    }

    #[test]
    fn a_zip_and_a_tar_come_out_into_a_new_folder_of_the_home_and_nothing_climbs_out() {
        let home = scratch("home");
        let home = home.as_path();
        let zip = zip_of(&[("site/index.html", b"<p>hi</p>"), ("../escape.txt", b"no"), ("notes.md", b"# Notes")]);
        let answer = unpacked(home, &zip, "Site.zip");
        assert_eq!(answer["into"], "~/tmp/unpacked/Site");
        assert_eq!(answer["files"], 2, "{answer}");
        let into = home.join("tmp/unpacked/Site");
        assert_eq!(std::fs::read_to_string(into.join("site/index.html")).unwrap(), "<p>hi</p>");
        assert!(!home.join("tmp/unpacked/escape.txt").exists() && !home.join("tmp/escape.txt").exists());
        assert!(answer["left_out"][0].as_str().unwrap().starts_with("../escape.txt"), "{answer}");
        // Again: a folder of its own beside it.
        assert_eq!(unpacked(home, &zip, "Site.zip")["into"], "~/tmp/unpacked/Site-2");
        // A TAR, and the same gzipped.
        let tar = tar_of(&[("a/b.txt", b"bee"), ("/etc/passwd", b"no")]);
        let answer = unpacked(home, &tar, "data.tar");
        assert_eq!((answer["into"].as_str().unwrap(), answer["files"].as_u64().unwrap()), ("~/tmp/unpacked/data", 1));
        assert_eq!(std::fs::read_to_string(home.join("tmp/unpacked/data/a/b.txt")).unwrap(), "bee");
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(&tar).unwrap();
        let answer = unpacked(home, &gz.finish().unwrap(), "data.tgz");
        assert_eq!(answer["into"], "~/tmp/unpacked/data-2");
        // Anything else is refused.
        let path = home.join("x.7z");
        std::fs::write(&path, b"7z\xBC\xAF\x27\x1C").unwrap();
        assert!(unpack_into(std::fs::File::open(&path).unwrap(), "x.7z", home).unwrap_err().contains("7z and RAR"));
    }

    #[test]
    fn a_link_planted_where_the_files_go_is_not_followed() {
        let home = scratch("planted");
        let elsewhere = scratch("elsewhere");
        std::fs::create_dir_all(home.join("tmp")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, home.join("tmp/unpacked")).unwrap();
        let path = home.join("a.zip");
        std::fs::write(&path, zip_of(&[("x.txt", b"x")])).unwrap();
        assert!(unpack_into(std::fs::File::open(&path).unwrap(), "a.zip", &home).is_err());
        assert!(std::fs::read_dir(&elsewhere).unwrap().next().is_none());
    }
}
