Use it for a command that outlasts a turn: a training chain, a long build or test run, a large download, an import. It runs apart from your session, so it lives on when the session ends, rolls over or is cut, and through Polybius's restarts; and you need not keep a background command alive or poll it.

`command` is run by bash, in your container as this session runs (the same folders and rights), at the lowest priority. `for` says what it is for, in a few words: it is said back when it ends, and in `jobs`. `folder` is where it runs (as your container shows it: `/workspace` if not given). `hours` is how long it may run before it is stopped: 24 by default, 168 (7 days) at most.

Its output, both streams, goes to a log in your home, `~/tmp/jobs/<number>.log`: read it whenever you like. When it ends, Polybius tells the session in this place its exit code and the log's last lines, waking it if it is idle, or starting one here.

It answers `job` (its number), `log`, `stops_at` (UTC) and a note. `jobs` lists yours and stops one.

The server is shared: follow the project's rules for the graphics card and its lock, keep builds gentle, and stop a job you no longer need.

Example: `job` with `command` "nice -n 19 cargo test --release -j 2", `for` "the full test suite", `folder` "/workspace/site", then say it runs and end your turn: you are told when it ends.
