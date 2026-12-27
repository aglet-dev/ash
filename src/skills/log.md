---
name: ash-log
description: Prints the output of a command that ash run has executed, as a whole, a range of lines or the last lines, with ash log. Use it whenever ash run has left out lines that you need, instead of running the command again.
---

# ash log

```sh
ash log 12:22-240        # these lines of run 12
ash log 12 --tail 50     # its last 50 lines
ash log 12               # all of it, shown in the same way as by ash run
ash log 12:241-          # what has come after line 240, as of a job that runs
ash log                  # the latest run
```

A job in the background also has a name, which works in the place of the number, as in `ash log
api-srv --tail 30`. Of a command that still runs, the last 20 lines are shown.

The number is that after `#` in the first line of `ash run`. The numbers of lines are those
in `[ash: lines 22-240 left out]`. Every run of the last 7 days has its log, also those that
have succeeded, one that still runs, and those from before `ash end`.

- To follow a job, use the command that `ash start`, `ash wait` and `ash log` print, such as `ash
  log 12:241-`: it has the number of the next line. It shows what is new, and prints the next such
  command. If nothing is new, it says so, with exit code 0.
- A last line without an end, such as a question, is shown apart. It comes again once it is
  complete.
- The numbers count from the start of the job. If its log has become longer than 100 MB, the oldest
  lines are gone, and `ash` says which.
- Lines are shown without colours, and of a progress bar only the last state.
- `ash log 12:22-` goes on to the end. A range prints up to 30000 characters, or `--max-chars`. If there
  is more, the last line has the command that continues, and so on until the end. No line is missing or
  comes twice.
- Lines with `[ash: result file]` are not in the log, so only `ash log 12` shows them, and no range.
- Values from files with variables are shown as `***`.
- `ash log 12 --raw` prints the log as the command has written it, without any limit. To
  search in it, use `ash log 12 --raw | grep PATTERN`.
- The exit code is 0 if there is such a log, whatever the result of the command was, and 125
  otherwise.

Runs are counted for each session. That is `ASH_SESSION` if it is set, and otherwise the
session of Claude Code or the Git repository that you are in. In another repository, the same
number may be another run.

## Arguments and options

{{options}}
