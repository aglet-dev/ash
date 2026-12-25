# ash

Agent Shell: a command-line tool that lets AI agents run commands in several directories,
with output of a bounded size.

```console
$ ash run -C api -C web -- cargo test
[api] #12 /repo/api exit=101 (3.2s)
running 214 tests
[ash: lines 2-180 left out]
test parse_header ... FAILED
[ash: lines 182-240 left out]
thread 'parse_header' panicked at src/http.rs:40:5:
assertion `left == right` failed
...
[ash] 4 error lines recognised, all shown. Full log: ash log 12:2-180

[web] #13 /repo/web exit=0 (1.1s)
test result: ok. 12 passed; 0 failed

[ash] 2 targets: 1 ok, 1 failed (api)
      Failed: `ash log 12`
```

- **The directory is always named.** `-C` takes the place of `cd DIR &&`, and the output
  says where the command has run. Several `-C` run at the same time, and their outputs never
  mix.
- **Long output costs little.** Of a failure, the lines that look like errors are shown with
  what belongs to them, wherever they are. The whole output stays in a log, so nothing has to
  run twice.
- **Nothing hangs, and nothing is left.** Commands have no input and a time limit. When it is
  over, or when `ash` is interrupted or killed, everything they have started is ended.
- **Command lines have one meaning.** `ash` reads `&&`, `|` and `>` by itself. What it does
  not know, it refuses instead of guessing.

**Status: in development.** This is the first of six parts: `ash run`, `ash log` and `ash
skills`. There is no release yet, and options may still change. [REQ.md](REQ.md) (in Chinese)
has the whole plan.

**The only supported platform is macOS on Apple silicon (arm64).** The others come later.
There is code for Linux and Windows, but nobody checks any more that it works.

It is the third tool of [aglet.dev](https://aglet.dev), after
[ard](https://github.com/aglet-dev/ard) (read) and [aed](https://github.com/aglet-dev/aed)
(edit). This `ash` is not the Almquist shell, which some systems have under the same name.
It is no shell at all, and no sandbox.

## Building

It takes [Rust](https://rustup.rs) and a C compiler.

```sh
git clone --recurse-submodules https://github.com/aglet-dev/ash
cd ash
cargo build --release --bin ash
```

The program is `target/release/ash`, and needs nothing else. If your system has another
`ash`, as Alpine Linux does, do not put this one before it on `PATH`: scripts may need the
other.

## Use by agents

`ash --help` is written for agents, not for people. It prints an [Agent
Skill](https://agentskills.io/specification), that is a whole `SKILL.md`. `ash skills COMMAND`
prints one for each command, with all of its options. Agents tend to go on with the commands
they know, so it helps to put examples into their instructions, such as `AGENTS.md`:

````text
Run commands with `ash`, not `cd dir && ...`. Long output is folded around the
errors it recognises, and the exit code is that of the command. Quote a command
that has `&&`, `|` or `>`.

  ash run -C api 'cargo build && cargo test'
  ash run -C api -C web -- git status --short

If lines are left out, read them with the `ash log` command that is printed,
instead of running it again. Run `ash --help` once to learn the rest.
````

Or save the skill where the agent looks for skills, so that it is only read when it is
needed. For Claude Code, that is:

```sh
mkdir -p ~/.claude/skills/ash
ash --help > ~/.claude/skills/ash/SKILL.md
```

This one leads to the others, so they do not have to be saved.

| Command | Prints |
| :-- | :-- |
| `ash --help`, `ash skills`, `ash help` | The skill of `ash` as a whole |
| `ash skills run`, `ash run --help`, `ash help run` | All about one command |
| `ash skills run --json` | The same, in the field `text` of `data` |

## Running

```sh
ash run -C api -- cargo test --lib                       # a program and its arguments
ash run -C api 'cargo build && cargo test'               # a command line
ash run --shell 'for f in *.rs; do wc -l "$f"; done'     # a text for sh, or for cmd
```

After `--`, everything is passed on as it is. A single argument without `--` is a command line
with `|`, `&&`, `||`, `;`, `KEY=VALUE`, quotes and the usual redirections. Variables,
patterns, subshells, `&` and the rest are refused with the command to use instead, and then
nothing runs. Two things differ from `sh`: a pipeline fails if any part of it does, and a
backslash before a letter stays, so that `.\build.cmd` works.

| Option | Meaning |
| :-- | :-- |
| `-C DIR` | Run in this directory, can be repeated |
| `--shell TEXT` | Let the shell of the system run this text |
| `--timeout DURATION` | Limit such as `90s` or `10m`, 110 seconds by default, `0` for none |
| `-j N` | Commands that run at the same time, 4 by default |
| `--max-chars N` | Characters shown of one command, 8000 by default |
| `--max-total-chars N` | Characters shown of all commands together, 24000 by default |
| `--stdin` | Let the command read the input of `ash` |
| `--raw` | Print the output as it came |
| `--json` | One JSON object |

| Exit code | Meaning |
| :-- | :-- |
| That of the command | With several directories, the first that is not 0, in the order given |
| 124 | The time limit |
| 125 | `ash` itself: a mistake in the call, or a log of more than 1 GB |
| 126, 127 | The program cannot be executed, or was not found |
| 128 + N | Ended by signal N |

These variables take the place of options: `ASH_TIMEOUT`, `ASH_CONCURRENCY`, `ASH_MAX_CHARS`
and `ASH_MAX_TOTAL_CHARS`.

## Logs

```sh
ash log 12:22-240        # lines 22 to 240 of run 12
ash log 12 --tail 50     # its last 50 lines
ash log                  # the latest run
```

Every run has a number and a log with every byte that the command has written. Logs are kept
for 7 days, in a folder for temporary files that only you can read. The record next to a log
has the whole command, also variables such as `KEY=VALUE` before it, so do not write lasting
secrets there.

Runs are counted for each session. That is `ASH_SESSION` if it is set. Otherwise it is the
session of Claude Code, and otherwise the Git worktree that you are in.

Errors are found by [ard](https://github.com/aglet-dev/ard), with the rules of `ard read
--log`. There is no common form for errors, so it can miss some. If it finds none in a failure,
`ash` says so.

## What is ended, and what is not

Each command runs under a small process of its own, the supervisor, which ends with it. After
the time limit, all processes of the command are asked to end, and killed 2 seconds later. On
Windows, they are ended at once.

- If the command has ended but another process still holds its output, that one gets half a
  second, and is ended then.
- A process that was put into the background with its output in a file goes on. `ash` says
  so, with the command that ends it. On Windows, it is ended as well: it still holds the output of `ash`,
  because processes inherit more there.
- On Linux and macOS, a process that starts a session of its own, as daemons do, is out of
  reach.

## Developing

```sh
cargo test
cargo test --release --test performance -- --ignored --nocapture
```

A log is read with the code in `vendor/ard`, a submodule. After an update of it, run the tests
again: `tests/output.rs` compares the errors that both find.
