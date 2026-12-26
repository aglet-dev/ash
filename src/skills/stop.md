---
name: ash-stop
description: Stops commands that run in the background, with all processes they have started, with ash stop. Use it to end a server or a build that is no longer needed, to free a port, or before you start a job again under the same name.
---

# ash stop

```sh
ash stop api-srv               # by name
ash stop 12 --grace 20s        # by number, with more time to clean up
ash stop --all                 # everything in the background of this session
```

- Each process is asked to end (SIGTERM), and killed 5 seconds later if it has not. When `ash
  stop` returns, the port is free.
- In a command line, nothing that follows is started any more.
- To stop what has already ended is no error. If a finished command has left processes behind,
  they are ended.
- Without a job, it stops nothing. It fails with 125 and lists those that run.
- To start a job anew, use `ash restart`, which waits until its port is free.
- The logs stay. `ash end` stops everything and forgets the names too.
- It ends nothing that only has the same process number by chance.

A process that has moved to a session of its own, as daemons do, is out of reach.

## Arguments and options

{{options}}
