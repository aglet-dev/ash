---
name: ash
description: Runs commands with the ash command, in one or several directories at once, with a time limit and with output that is cut around the errors. Use it instead of cd DIR && COMMAND whenever you build, test, lint or run anything in a project, and above all when the output may be long or several directories are involved.
---

# ash

```sh
ash run -C api -- cargo test                    # in ./api, without cd
ash run -C api -C web -- git status --short     # in both at once
ash run 'cargo build 2>&1 && cargo test'        # a command line, as one argument
```

```text
[api] #12 /repo/api exit=101 (3.2s)
...
[ash: lines 22-240 left out, 3 error lines]
...
[ash] 5 error lines recognised, 2 shown. Full log: ash log 12:22-240
```

The first line has the number of the run, the whole path and the result. The exit code of
`ash` is that of the command, so there is no need for `echo $?`.

## Commands

```sh
ash run -C api -- cargo test       # run a command
ash log 12:22-240                  # lines 22 to 240 of what run 12 has printed
ash log 12 --tail 50               # its last 50 lines
```

`ash skills COMMAND` prints everything about one of them.

## How to work with it

- Name the directory with `-C`. A `cd` never lasts longer than its command.
- After `--`, every argument reaches the program as it is.
- Put quotes around a whole command line with `&&`, `|` or `>`. Otherwise your own shell
  takes these signs first.
- Do not add `| tail`, `| head` or `2>&1`. Both streams are kept in order, and a long output
  is cut for you, around the lines that look like errors.
- Do not run a command again to see more of its output. The whole output is in the log: use
  the `ash log` command that is printed.
- For anything only a shell can do, such as `$VAR`, `*.rs` or `for`, use `--shell '...'`.
- A command ends after 110 seconds. For a long build, give `--timeout 10m`, and give your own
  tool as much time.
- Commands have no input, so one that asks a question does not hang.

Exit codes: that of the command; with several directories, the first that is not 0, in the
order of the command line; 124 the time limit; 125 `ash` itself, and then nothing was run, or
the log was too long; 126 not executable; 127 not found; 128 + N ended by signal N.

The only supported platform is macOS on Apple silicon.

## Options of every command

{{options}}
