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
line, never mixed. One failure does not stop the others.

## Output

- Without `-C`, the command runs in the current directory.
- What fits in `--max-chars` is shown whole, without colours and progress bars.
- Of a longer output, a success shows the last 20 lines. A failure shows the beginning, the
  end, and the lines in between that look like errors, with what belongs to them. If no line
  looks like one, `ash` says so. The reason may then be in what is left out.
- `[ash: lines 22-240 left out]` marks what is missing. `ash log 12:22-240` prints it.
- `--raw` prints everything as it came. With one target, there is nothing else on standard
  output, so it can go to a file or to another program.

`exit=N` in the first line becomes `timeout`, `signal=SIGSEGV`, `spawn-error` (not found or
not executable), `interrupted`, `output-limit` (more than 1 GB) or `lost`. With `--json`, it is
`status`, and each result has `run`, `dir`, `exit_code`, `output`, `truncated` and `log`.

## Time limit and what is left

After `--timeout`, 110 seconds by default, the command and everything it has started is
ended, and what it has printed so far is shown. The same happens if `ash` is interrupted.
When a command has ended, processes that it leaves behind and that still hold its output are
ended after half a second. To keep a server running, send its output to a file:

```sh
ash run --shell 'sleep 1 > server.log 2>&1 &'
```

`ash` then prints the command that ends it, but does not end it by itself: run that command
when you are done. On
Windows this does not work, and such a process is ended too. A process that moves to a session
of its own, as daemons do, cannot be ended by `ash` either.

## Arguments and options

{{options}}
