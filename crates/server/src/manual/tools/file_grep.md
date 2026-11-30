Use it to search files for what they hold: where a function is called, every TODO, a word in the notes. `pattern` is a regular expression in Rust's syntax (`fn \w+\(`, `TODO|FIXME`), case aside with `-i`; `path` is a folder or a file (absolute; your commands' folder by default), and `glob` keeps only files whose names match (`*.rs`, `**/*.md`).

`output_mode` says what it answers: `files_with_matches` (the default), the paths of the files that hold it; `content`, the lines that hold it, each as `path:line:text`, with `-A`, `-B` or `-C` lines after, before or around each (as `path-line-text`, `--` between groups); `count`, how many lines in each file. `head_limit` caps what it gives (250 lines or files unless set), and it says when it cut. Files that are not text, or over 10 MB, are left out, as are `.git`, `node_modules` and `target`.

Example: `{"pattern": "fn decide", "path": "/workspace/polybius/crates", "output_mode": "content", "-C": 2}`.
