---
name: ash-restart
description: Stops a server or another job of ash start and starts it anew with the same command, directory, variables and condition for when it is ready, with ash restart. Use it after you have changed the code or the configuration of a server that does not reload by itself.
---

# ash restart

```sh
ash restart api-srv
ash restart 13             # the same by the number of its run
```

```text
[api] #14 /repo/api running (1.4s) job: api-srv
[ash] stopped api-srv #13, which ran for 12m07s
[ash] ready after 1.4s (pid 51877)
```

- The old one is only stopped if its directory and its files with variables are still there and
  can be read. Its processes are gone and its port is free before the new one starts.
- If the new one does not start, the old one is gone all the same, and the message says so. Correct
  the reason, and call `ash restart` again.
- If the job has ended already, it only starts.
- The variables are those that the job was started with, whatever `ash use` or `ash bind` say now.
  Only files with variables are read anew.
- Variables of your shell, as in `PORT=3000 ash start web ...`, are not kept, since they may be
  secret. If one is missing now, a line at the end names it: `PORT=3000 ash restart web` gives it again.
- The job has a new number and a new log. `ash log 13` still has the old one.
- A command of `ash run` that went to the background can be started anew as well. It then is a job
  without a time limit, as if `ash start` had started it. For one that has printed its result,
  use `ash again 12`.

Exit codes are those of `ash start`: 0 if it runs, and is ready; 75 if it runs but was not ready
in time; that of the command if it has ended; 125 if nothing was started.

## Arguments and options

{{options}}
