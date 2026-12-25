---
name: ash-start
description: Starts a command that goes on in the background under a name, such as a development server or a watcher, with ash start, and can wait until a port or a line of output shows that it is ready. Use it instead of COMMAND & or nohup whenever something has to keep running while you do other work.
---

# ash start

```sh
ash start api-srv -C api --wait-port 38471 -- python3 -m http.server 38471 --bind 127.0.0.1
ash start watcher --wait-pattern 'ready|watching' --shell 'echo ready; exec sleep 600'
ash log api-srv --tail 30
ash stop api-srv watcher
```

```text
[api] #13 /repo/api running (1.2s) job: api-srv
[ash] ready after 1.2s (pid 48210)
Serving HTTP on :: port 38471 (http://[::]:38471/) ...
```

The name comes first, and then the command in the same three forms as for `ash run`. The job
has no time limit and no input. It ends with `ash stop`, with `ash end`, or with the session,
which ends by itself after 12 hours without any `ash` command.

## When it is ready

- `--wait-port 3000` waits until something on this machine accepts connections there. If the port
  is in use before, nothing is started: the answer would be that of another program.
- `--wait-pattern REGEX` waits for a line of the output that matches.
- With both, both have to be true. `--wait-timeout` limits the time, 30 seconds by default.
- With none, `ash` only looks for a moment whether the command ends right away.

Exit codes: 0 if it runs, and is ready if you have asked for that; 75 if it runs but was not
ready in time; that of the command if it has ended, or 1 instead of 0 if it has ended before it
was ready; 125 if nothing was started.

## Names

Lowercase letters, digits, `-` and `_`, with at least one letter. `log`, `wait`, `stop` and
`status` take the name or the number of the run. A name whose job still runs is refused with
125. Afterwards it can be used again, and then stands for the new job.

A log of more than 50 MB begins anew, and one older part is kept next to it.

## Arguments and options

{{options}}
