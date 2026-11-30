Use it to find files by name: every Rust file of a crate, a test's file, where a module lives. The pattern is a glob on paths from where the search starts: `**/` is any folders (none too), `*` and `?` stay within a name, `{rs,toml}` is either, `[ab]` a class. A pattern without `/` matches a name at any depth, so `Cargo.toml` finds every one. The search starts in `path` (absolute), else in the folder your commands run in.

It answers the paths found, the latest changed first, 200 at most (then it says how many matched: narrow the pattern). It never follows links, and leaves out `.git`, `node_modules` and `target`, which are never worth searching, unless the search starts in one of them.

Example: `{"pattern": "**/*.rs", "path": "/workspace/polybius/crates/server/src/harness"}`.
