Use it to pin, unpin, or list repository files in the person's Files pill, in the sidebar (their pinned files, and the latest 50 they opened, across all channels they can read).

`action` is `"list"` (the default), `"pin"`, or `"unpin"`. For `"pin"` and `"unpin"`, give `channel` (`#name`, a channel with a repository that the person you work for can read) and `path` (the file's path in that repository, such as `.polybius/Base.md` or `src/main.rs`).

Pinned and recent files are personal to each user and sync immediately across all of their devices. Only pin files that exist in the channel's repository and that the person you work for may read.

Example: `files` with `action` `"pin"`, `channel` `"#site"`, and `path` `".polybius/Blueprint.md"` → pins the file to the person's Files, in their sidebar, and returns their pinned and recent files.
