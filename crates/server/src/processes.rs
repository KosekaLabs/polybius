//! What `/proc` says of the server's processes: each one's parent, read the one way every caller shares (the
//! supervisor's `drain`, `running`'s background tasks, `withdraw`'s containers).

use std::{collections::HashMap, path::Path};

/// A process's parent, from its `/proc/<pid>/stat` (`pid (name) state ppid …`): its name, in parentheses, may hold
/// anything, spaces and parentheses too, so what follows its last parenthesis is read.
pub fn parent_in(stat: &str) -> Option<i32> {
    let after = &stat[stat.rfind(')')? + 1..];
    after.split_whitespace().nth(1)?.parse().ok()
}

/// A process's parent, as `/proc` says now.
pub fn parent_of(pid: i32) -> Option<i32> {
    parent_in(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

/// Each process's parent, as `proc` (`/proc`, or a stand-in in the tests) lists them.
pub fn parents_in(proc: &Path) -> HashMap<i32, i32> {
    let Ok(entries) = std::fs::read_dir(proc) else { return HashMap::new() };
    entries
        .flatten()
        .filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse::<i32>().ok()?;
            Some((pid, parent_in(&std::fs::read_to_string(entry.path().join("stat")).ok()?)?))
        })
        .collect()
}

/// Each process's parent, as `/proc` lists them now.
pub fn parents() -> HashMap<i32, i32> {
    parents_in(Path::new("/proc"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_processs_parent_is_read_past_its_name() {
        assert_eq!(parent_in("1234 (polybius) S 77 1234 1234 0 -1"), Some(77));
        assert_eq!(parent_in("9 (a) b (c) S 3 9 9"), Some(3), "a name with parentheses and spaces");
        assert_eq!(parent_in("7 (a) b) c) S 3 7"), Some(3));
        assert_eq!(parent_in("garbled"), None);
        let me = i32::try_from(std::process::id()).unwrap();
        assert_eq!(parent_of(me), i32::try_from(std::os::unix::process::parent_id()).ok());
        assert_eq!(parents().get(&me), parent_of(me).as_ref());
    }
}
