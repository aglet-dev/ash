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
heredocs, `if`, `for`, `cd` and the like. The message has the command to use instead. Single quotes
pass a sign as it is.

## Several directories

```sh
ash run -C api -C web -- git status --short
```

Each `-C` is a target. All are checked before anything runs. They run at the same time, 4 at
most, and `-j 1` runs one after the other. The output comes in the order of the command
line, never mixed. One failure does not stop the others, unless you add `--fail-fast`: then the
others are ended or not started, and listed as `cancelled`.

If `ash bind` has given directories names, `ash @api -- cargo test` runs in one of them with its
variables, and `ash @all -- git status` in all. Options come before the command. `-s api` does
the same, also next to `-C`.

## Variables

`--env-file .env` reads variables for the command, so that no secret has to stand in it. Only the
path is recorded, and the file is read at each start. Of two values, that
of `KEY=VALUE` before the command counts, then that of `--env-file`, then those of `ash use` or
`ash bind`, and then those that `ash` itself has.

If the command prints a value from the file, `ash` shows `***`, also with `--raw`. It does not hide
values of less than 8 characters, encoded ones, common words, existing paths or what you type. The log on
this machine has the output as it was, also after `ash end`: `ash end --delete-logs` deletes it.

The file has lines such as `KEY=value`, `export KEY=value  # comment`, `KEY='as it is, $ and \ too'`
and `KEY="a\tb"`, with `\n`, `\r`, `\t`, `\"`, `\\`, `\$` and `` \` ``. Values in quotes can have
several lines. A `$` or a `\` elsewhere is refused, and nothing runs. The message has the number of the
line, never what it says.

## Output

- Without `-C` or a name, the command runs in the directory of `ash use`, or else in the current one.
  The first line has the whole path.
- Up to 2000 characters are shown whole, without colours and progress bars.
- Of a longer failure, you see the lines that look like errors with what belongs to them, and the
  end. If no line looks like one, `ash` says so. The reason may then be in what is left out.
- Every failed test that the log names is shown, or listed with its line. If there is no room
  for that, the last line says how many are missing.
- `[ash: result file]` below a failed test of Gradle or Maven, and the lines with `|` that follow, have the
  reason from the XML file of this run. They are not in the log. There is no need to open these files, unless a
  line at the end says that they do not help.
- A longer success is shown up to `--max-chars`, or else its last 20 lines.
- `[ash: lines 22-240 left out]` marks what is missing. `ash log 12:22-240` prints it. Tests that
  have passed are only counted. `[ash: 24 more like this: src/a.rs:2:15, 3:15]` has the places of
  the same warning.
- If the same command has failed here before, only the failures that are new or different are shown,
  and one line for each of the others. `--full` shows the output as usual.
- `--raw` prints everything as it came. With one target, nothing else is on standard output.

`exit=N` in the first line becomes `timeout`, `signal=SIGSEGV`, `spawn-error` (not found or
not executable), `interrupted`, `stopped` (by `ash stop` or `ash end`),
`cancelled` (by `--fail-fast`), `output-limit` (more
than 1 GB) or `lost`. With `--json`, it is `status`.

## Commands that take long

```text
[api] #12 /repo/api DETACHED -> job: api-build-7f3a (running 15.0s)
   Compiling serde v1.0.215
[ash] Command still running in background.
      Wait: `ash wait api-build-7f3a --timeout 60s`
```

15 seconds after the call, `ash` returns with exit code 75, and what still runs goes on as if
nothing had happened. `ash wait 12` prints the result as `ash run` would have done, and `ash
stop 12` ends it. With several directories, the last lines name both the failures and the `ash wait`
command. If one has failed, the exit code is that of the failure and not 75.

- `--detach-after 60s` waits longer, and `--detach-after off` until the end.
- `--timeout` is the limit after which a command is ended, also in the background: 30 minutes,
  or 110 seconds with `--detach-after off`.
- For something that has no end, such as a server, use `ash start`.

## What is left

At the time limit, and if `ash` is interrupted, the command and everything it has started is
ended, and what it has printed so far is shown. When a command has ended by itself, processes
that it leaves behind and that still hold its output are ended after half a second. If their
output goes to a file, they go on, and so does a daemon such as that of Gradle: `ash` says so,
`ash status` lists them, and `ash stop 12` or `ash end` ends them. A daemon that ran before is left
alone. `env -u ASH_RUN tmux` starts one that has to outlive the session.

## Arguments and options

{{options}}
