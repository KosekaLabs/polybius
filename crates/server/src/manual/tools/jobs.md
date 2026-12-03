Use it to see your jobs (started with `job`) and how they went, or to stop one: after a compaction, when someone asks how a long run is doing, or when a job is no longer needed.

Without arguments it answers `jobs`: those running and those ended in the last day, each with `job` (its id), `purpose`, `command` (its first 300 characters), `folder`, `log` (its path in your home), `started`, and `state`: `running` with `stops_at` (when it is stopped at the latest), or how it ended (its exit code, stopped, or cut at its time limit) with `ended`. Read a job's log for its output: it stays after the job ends.

`stop` with a job's id stops it: it answers `stopping`, and its end is told in the place where it was started, quietly (starting no turn), with its log's last lines.

All your jobs are listed, wherever they were started; each tells its own place when it ends.

Example: `jobs` → job `k2v9x7m3qa1z`, "the nightly import", running since 02:00 UTC, stops at 02:00 UTC tomorrow; job `p8d4w0n6rt2c`, "the full test suite", ended with exit code 0 at 18:40 UTC.
