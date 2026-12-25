---
name: ash-wait
description: Waits for commands that run in the background and prints their output and exit code as ash run would have done, with ash wait. Use it after ash run has ended with exit code 75, or when you need the result of a job from ash start.
---

# ash wait

```sh
ash wait 12                              # the run with this number
ash wait api-build-7f3a --timeout 60s    # a job by its name, for a minute at most
ash wait 11 12                           # until both have ended
```

- The output and the exit code are the same as if `ash run` had waited itself. With several, the
  exit code is the first that is not 0, in the order given.
- After `--timeout`, 110 seconds by default, it returns with 75 and shows the last lines. The
  command goes on, so you can call `ash wait` again. Exit code 124 is something else: the command
  itself has reached its own time limit and was ended.
- `no output for 3m10s` says that a command has printed nothing for that long. It may still work, or
  hang: look at the last lines before you end it.
- It works again and again, also long after the command has ended.
- Without a job, it waits for nothing. It fails with 125 and lists those that run.

You do not have to wait. Do something else first, and look with `ash status`, or with
`ash log 12:241-` for what is new.

## Arguments and options

{{options}}
