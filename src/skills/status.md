---
name: ash-status
description: Shows the directory of the session, the names of directories, the jobs in the background and the last runs with ash status, or how a single job stands. Use it when you are not sure where ash run executes commands or what is still running, above all after your context was shortened.
---

# ash status

```sh
ash status
ash status 12        # one run or job, with its process number and its command
```

```text
[ash] session=task-42 cwd=/repo/api (env: RUST_LOG)
slots: api /repo/api | web /repo/web (env: PORT)
jobs:  api-srv #13 running 4m02s (no output for 3m10s) | web-build-91c0 #15 exit=0
left:  #12 api 1 process (java, pgid 48210)
runs:  #16 api exit=101 cargo test | #14 web exit=0 git status --short
older: 3 runs from before the last end, as in: ash log 3
```

- `cwd` is where `ash run` executes a command that names no directory. If `ash use` was never called in this
  worktree, that is the directory in which you call `ash`.
- `slots` are the names from `ash bind`, as in `ash @api`.
- `jobs` are commands in the background, from `ash start` or because they took long: all that
  run, and the last 5 that have ended. After 30 seconds without output, it says for how long: a
  server may be idle, but a build may hang.
- `left` are processes that a finished command has left running, such as the daemon of Gradle. `ash stop
  12` ends them, and so does `ash end`.
- `runs` are the last 5 others, the latest first. `ash log 16` prints the output of one.
- `older` counts those from before `ash end`. Their logs are still there.
- Of variables, only the names are shown, and of files with variables the path. The values may be secrets.
- A line without content is left out. It changes nothing, and the exit code is 0.

## Arguments and options

{{options}}
