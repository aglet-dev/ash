---
name: ash
description: Runs commands with the ash command, in one or several directories at once, with output that is cut around the errors, and moves long ones to the background. Use it instead of cd DIR && COMMAND whenever you build, test, lint or run anything in a project, and above all when the output may be long, the command may take long, a server has to run, or several directories are involved.
---

# ash

```sh
ash use ./api                                   # from now on, in ./api
ash run -- cargo test
ash run 'cargo build && cargo test'             # a command line, as one argument
ash run -C api -C web -- git status --short     # in both at once
```

```text
[api] #12 /repo/api exit=101 (3.2s)
...
[ash: lines 22-240 left out]
...
[ash] 2 error lines recognised, all shown. Full log: ash log 12:22-240
```

The first line has the number of the run, the whole path and the result. The exit code is that
of the command, so there is no need for `echo $?`.

## Commands

```sh
ash run -C api -- cargo test       # here or in other directories
ash again                          # the last build or test once more
ash eval 'return ash.slots()'      # a script that runs commands and returns what matters
ash log 12:22-240                  # lines 22 to 240 of what run 12 has printed
ash log 12 --tail 50               # its last 50 lines
ash log 12:241-                    # what has come after line 240
ash wait 12                        # the result of a command that went to the background
ash start srv -- sleep 600         # a server, in the background from the start
ash restart srv                    # stop it and start it anew, as after a change
ash stop srv                       # end it
ash use ./api                      # choose the directory for what follows
ash bind web ./web                 # give a directory a name
ash @web -- git status --short     # run there; `ash @all` for all names
ash unbind web                     # take the name away
ash status                         # where am I, what runs, what ran last
ash end                            # the task is done: end everything, keep the logs
ash stats                          # how much of all output was shown
```

`ash skills COMMAND` prints everything about one of them.

## With the other two, if they are installed

- Read code and history with `ard`, change files with `aed`, build and test with `ash run`.
- Call `ard` and `aed` directly, not through `ash run`, and do not pipe a build or test into `ard`: `ash` keeps the exit code and the whole log.
- After a change, test in the same call: `aed apply FILE <<'AED' && ash again`.

## How to work with it

- Name the directory with `ash use` or `-C`. A `cd` never lasts longer than its command.
- If you send calls at the same time, give each its `-C` or `@NAME`.
- With names, say what to test again: `ash @web again`.
- After `--`, every argument reaches the program as it is.
- Put quotes around a whole command line with `&&`, `|` or `>`, or your own shell takes these.
- Do not add `| tail`, `| head` or `2>&1`. A long output is cut for you, around the lines that
  look like errors.
- Do not run a command again to see more of its output: use the `ash log` command that is printed.
- A command that fails again shows only the failures that are new or different, and one line for
  each of the others. `--full` shows everything.
- For anything only a shell can do, such as `$VAR`, `*.rs` or `for`, use `--shell '...'`.
- A command that takes more than 15 seconds goes on in the background. `ash` then returns with
  exit code 75 and prints the `ash wait` command that gets the result. Never start it again.
- To run a server, use `ash start` instead of `&`.
- When you would need several calls and only a part of what they print, use `ash eval`.
- Commands have no input, so one that asks a question does not hang.

Exit codes: that of the command; with several directories, the first that is not 0, in the
order of the command line; 75 still running in the background; 124 the time limit; 125 `ash`
itself, and then nothing was run, or the log was too long; 126 not executable; 127 not found;
128 + N ended by signal N.

## Options of every command

{{options}}
