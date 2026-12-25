---
name: ash-run
description: Runs a command, or a command line with && and |, in one or several directories with ash run, and prints the exit code and the part of the output that matters. Use it whenever you would write cd DIR && COMMAND, run the same command in several projects, or run something that may print a lot or take long.
---

# ash run

```sh
ash run -C api -- cargo test --lib                       # a program and its arguments
ash run -C api 'cargo build && cargo test'               # a command line
ash run --shell 'for f in *.rs; do wc -l "$f"; done'     # a text for the shell
```

- After `--`, everything is passed on as it is, even `'$HOME'`, `'&&'` or a single argument
  with spaces. Only `KEY=VALUE` before the program sets a variable.
- A single argument without `--` is a command line. `ash` reads it by itself, the same way on
  every system.
- `--shell` runs `sh -c` on Unix and `cmd /C` on Windows.

## Command lines

- `a | b`: The output of `a` goes to `b`. It fails if either of them fails.
- `a && b`, `a || b`: `b` runs if `a` has succeeded, or if it has failed.
- `a; b` or a line break: One after the other. If only `a` fails, a line at the end says so.
- `KEY=VALUE a`: A variable for `a` alone.
- `> f`, `>> f`, `< f`, `2> f`, `&> f`, `2>&1`, `>&2`: As in a shell. What goes to a file is not
  shown.
- `'...'`, `"..."`, `\`: Quotes. Before a letter, `\` stays as it is, as in `.\x.exe`.

Everything else is refused, and nothing runs: `$VAR`, `$(...)`, `*`, `~`, `{a,b}`, `&`, `( )`,
heredocs, `if`, `for`, `cd`, `export` and the like. The message has the command to use
instead. Put a sign in single quotes to pass it as it is.

## Several directories

```sh
ash run -C api -C web -- git status --short
```

Each `-C` is a target. All are checked before anything runs. They run at the same time, 4 at
most, and `-j 1` runs one after the other. The output comes in the order of the command
line, never mixed. One failure does not stop the others, unless you add `--fail-fast`: then those
that run are ended, and the rest is not started. They are listed as `cancelled`, and the exit
code is that of the failure.

If `ash bind` has given directories names, `ash @api -- cargo test` runs in one of them with its
variables, and `ash @all -- git status` in all. Options come before the command, as in `ash @api
--timeout 5m 'npm ci && npm test'`. `-s api` does the same and can be mixed with `-C`.

## Variables

`--env-file .env` reads variables for the command, so that no secret has to stand in it. Only the
path is recorded, and the file is read at each start, also by `ash again`. Of two values, that
of `KEY=VALUE` before the command counts, then that of `--env-file`, then those of `ash use` or
`ash bind`, and then those that `ash` itself has. What a command prints is shown and logged,
secrets too.

The file has lines such as `KEY=value`, `export KEY=value  # comment`, `KEY='as it is, $ and \ too'`
and `KEY="a\tb"`, with `\n`, `\r`, `\t`, `\"`, `\\`, `\$` and `` \` ``. Values in quotes can have
several lines. Programs differ in how they read a `$` or a `\` elsewhere, so that is refused, and
nothing runs. The message has the number of the line, never what it says.

## Output

- Without `-C` or a name, the command runs in the directory that `ash use` has chosen, or
  else in the current one. The first line has the whole path.
- What fits in `--max-chars` is shown whole, without colours and progress bars.
- Of a longer output, a success shows the last 20 lines. A failure shows the beginning, the
  end, and the lines in between that look like errors, with what belongs to them. If no line
  looks like one, `ash` says so. The reason may then be in what is left out.
- `[ash: lines 22-240 left out]` marks what is missing. `ash log 12:22-240` prints it.
- If the same command has failed here before, only what has changed is shown: the failures that
  are new or different, and one line for each of the others. `ash skills again` has an example.
  `--full` shows the output as usual.
- `--raw` prints everything as it came. With one target, there is nothing else on standard
  output, so it can go to a file or to another program.

`exit=N` in the first line becomes `timeout`, `signal=SIGSEGV`, `spawn-error` (not found or
not executable), `interrupted`, `stopped` (by `ash stop` or `ash end`),
`cancelled` (by `--fail-fast`), `output-limit` (more
than 1 GB) or `lost`. With `--json`, it is `status`, and each result has `run`, `dir`,
`exit_code`, `output`, `truncated` and `log`.

## Commands that take long

```text
[api] #12 /repo/api DETACHED -> job: api-build-7f3a (running 15.0s)
   Compiling serde v1.0.215
[ash] Command still running in background.
      Wait: `ash wait api-build-7f3a --timeout 60s`
```

15 seconds after the call, `ash` returns with exit code 75, and what still runs goes on as if
nothing had happened. `ash wait 12` prints the result as `ash run` would have done, and `ash
stop 12` ends it. With several directories, those that have ended are shown as usual, and the
last lines name both the failures and the `ash wait` command. If one has failed, the exit code
is that of the failure and not 75.

- `--detach-after 60s` waits longer, and `--detach-after off` until the end.
- `--timeout` is the limit after which a command is ended, also in the background: 30 minutes,
  or 110 seconds with `--detach-after off`.
- For something that has no end, such as a server, use `ash start`.

## What is left

At the time limit, and if `ash` is interrupted, the command and everything it has started is
ended, and what it has printed so far is shown. When a command has ended by itself, processes
that it leaves behind and that still hold its output are ended after half a second. If their
output goes to a file, they go on: `ash` says so, `ash status` lists them, and `ash stop 12` or
`ash end` ends them. A process that moves to a session of its own, as daemons do, is out of
reach.

## Arguments and options

{{options}}
