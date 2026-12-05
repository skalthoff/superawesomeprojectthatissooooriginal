# Background work: an opportunistic queue

Background jobs (trickplay, audio analysis, intro detection, keyframes,
chapter images, loudness, ListenBrainz, personal mixes, backups, database
upkeep) used to start at fixed clock times. Now they run when the machine
is free, give way the moment playback needs it, and pick up where they left
off.

## What "free" means

`jf_core::background::Monitor` is told every 2 seconds what the server is
doing: videos playing, audio playing, streams being encoded (the
transcoder's jobs). Paused players don't count. A job declares what it
uses (`Needs`):

| Need    | Waits while                     | Used by                                   |
|---------|----------------------------------|-------------------------------------------|
| `gpu`   | any stream is encoded            | audio analysis, trickplay                  |
| `cpu`   | any stream is encoded            | audio analysis, chapter images, loudness, intro detection |
| `disk`  | a video plays                    | trickplay, keyframes, chapter images, loudness, intro detection, backups |
| `quiet` | anything plays                   | optimize database, refresh people, user data cleanup, backups |

What a job needs must have been free for two minutes (`SETTLE`) before it
starts or resumes, so the gap between two episodes doesn't start a big
job. It is taken back at once. Music played as is doesn't stop GPU work.

Heavy jobs (any need) share one lane: one at a time. A paused job keeps
the lane and resumes first.

## When a task runs

Jellyfin's triggers still exist (the dashboard edits them), but they say
when work is *wanted*:

- every N (`IntervalTrigger`): wanted N after the last run;
- daily/weekly at T: wanted *done by T*, any time in the 8 hours before
  (personal mixes are "by 6 AM"); a missed window makes it overdue;
- at startup: once per start.

Then the task's `Class` decides:

- `Timely` (library scan): runs as soon as it's wanted.
- `Light` (lyrics, subtitles, ListenBrainz, mixes, cleanups, recommender
  rebuild): waits for a quiet moment, but only until its deadline (the
  trigger's time, or a quarter of the interval, at most 6 hours).
- `Heavy(needs)`: runs only while its needs are free and the lane is
  open; the nearest deadline goes first.
- `Delegated(needs)` (trickplay, intro detection): started like heavy;
  the worker takes its own turns, including passes after a library scan.

`after` orders related tasks: personal mixes wait for ListenBrainz when
both are wanted (until the mixes' deadline).

## Chunks, pausing and checkpoints

Inside a run, `Ctx::pause_point()` is called between chunks (a track, a
video, a season). It waits while the task's needs are taken (the dashboard
shows "paused") and returns false when the run was stopped.
`Ctx::unless_preempted(work)` drops a long chunk part way (ffmpeg is
killed) when playback needs the machine; the item is done again later.

Tasks that walk the library with a cursor save it with
`Ctx::save_checkpoint` (written at most every 30 s, and at the end). A run
that completes clears it; a stopped or interrupted run resumes from it,
also across restarts. Most jobs also only ever ask for items still needing
work, so they resume naturally.

## Dashboard

Jellyfin Web shows a task's name and only the states `Idle` and `Running`
(anything else reads "Stopping"). So:

- running: `Running`, with progress;
- paused: `Running`, name "… (paused: a stream is transcoding)";
- queued (wanted, waiting): `Idle`, name "… (queued)".

`GET /ScheduledTasks` also returns `QueueState` (`Idle`, `Queued`,
`Running`, `Paused`) and `QueueReason`. "Run" on the dashboard starts a
task at once and it doesn't pause (it's what you asked for).

## Adding a job

1. Add a `TaskDef` in `jf-api/src/tasks.rs` with its triggers, `class`
   and `after`.
2. In its loop, call `if !ctx.pause_point().await { return Ok(()) }`
   before each chunk; wrap chunks longer than a few seconds in
   `ctx.unless_preempted(..)`.
3. If it walks a cursor, `ctx.checkpoint()` at the start and
   `ctx.save_checkpoint(&cursor)` before each page.
