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

- **The directory is always known.** `ash use DIR` holds for later calls, and `-C` for one. A
  `cd` inside a command changes nothing for the next, and the output says where the command has
  run. Several directories run at the same time, and their outputs never mix.
- **Long output costs little.** Of a failure, the lines that look like errors are shown with
  what belongs to them, wherever they are, and every failed test by its name. Tests that have
  passed and warnings of the same kind are only counted, and if all tests have passed, one line stands
  for them. The whole output stays in a log, so nothing has to run twice.
- **What was chosen already stays whole.** [ard](https://github.com/aglet-dev/ard) and
  [aed](https://github.com/aglet-dev/aed) have a limit of their own, so their output is shown as it is.
- **Failures say why.** Gradle writes the reason of a failed test into a file and not on the screen. `ash`
  looks it up and puts it below the test.
- **What repeats is not repeated.** If the same command fails again, only the failures that are
  new or different are shown, and one line for each of the others.
- **Several steps are one call.** A script in JavaScript runs commands, looks at their results
  and returns only what matters.
- **Nothing hangs, and nothing is lost.** Commands have no input. One that takes longer than 15
  seconds goes on in the background, and `ash wait` gets its result as if nothing had happened.
- **Nothing is left.** When a command reaches its time limit, or when `ash` is interrupted or
  killed, everything it has started is ended. `ash end` ends all the rest, and keeps the logs for 7 days.
- **Command lines have one meaning.** `ash` reads `&&`, `|` and `>` by itself. What it does
  not know, it refuses instead of guessing.

**Status: in development.** All of this works, but options may still change before version 1.0.
[REQ.md](REQ.md) (in Chinese) has the whole plan.

**macOS on Apple silicon (arm64), and Linux on x86_64 and aarch64, are officially supported.** Every
change is tested on all three. macOS on Intel and Windows are not supported; the code for Windows
is not up to date and does not build.

It is the third tool of [aglet.dev](https://aglet.dev), after
[ard](https://github.com/aglet-dev/ard) (read) and [aed](https://github.com/aglet-dev/aed)
(edit). This `ash` is not the Almquist shell, which some systems have under the same name.
It is no shell at all, and no sandbox.

## Building

It takes [Rust](https://rustup.rs) and a C compiler for the JavaScript engine.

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

  ash use ./api
  ash run 'cargo build && cargo test'
  ash run -C api -C web -- git status --short

Exit code 75 means that it still runs in the background: use the `ash wait`
command that is printed, and do not start it again. Start servers with
`ash start NAME --wait-port PORT -- PROGRAM`.

After a fix, `ash again` runs the last build or test once more. If lines are left out,
read them with the `ash log` command that is printed, instead of running it
again. Run `ash end` when the task is done, and `ash --help` once to learn the
rest.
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

## Installing

From 0.6.3 on, each [release](https://github.com/aglet-dev/ash/releases) has a package for each system that is
officially supported:

| System | Package |
| :-- | :-- |
| macOS on Apple silicon | `ash-VERSION-aarch64-apple-darwin.tar.gz` |
| Linux on x86_64 | `ash-VERSION-x86_64-unknown-linux-musl.tar.gz` |
| Linux on aarch64 | `ash-VERSION-aarch64-unknown-linux-musl.tar.gz` |

This takes version 0.6.7 for the system that it runs on, checks it, and puts the program into
`~/.local/bin`, which has to be on your `PATH`:

```sh
version=0.6.7
check() { sha256sum "$@"; }
case "$(uname -s) $(uname -m)" in
  "Darwin arm64") system=aarch64-apple-darwin; check() { shasum -a 256 "$@"; } ;;
  "Linux x86_64") system=x86_64-unknown-linux-musl ;;
  "Linux aarch64") system=aarch64-unknown-linux-musl ;;
  *) system=not-supported ;;
esac
name=ash-$version-$system
url=https://github.com/aglet-dev/ash/releases/download/v$version
curl -fsSL -O "$url/$name.tar.gz" -O "$url/SHA256SUMS" &&
  grep " $name.tar.gz\$" SHA256SUMS | check -c - &&
  tar -xzf "$name.tar.gz" &&
  mkdir -p ~/.local/bin &&
  mv "$name/ash" ~/.local/bin/
```

- `SHA256SUMS` has the checksums of all packages. If you download by hand, `shasum -a 256 -c SHA256SUMS
  --ignore-missing` checks what is there, and `sha256sum` takes the same options on Linux.
- The programs for Linux are linked statically, so they run on every distribution, also on Alpine.
- Alpine and other systems with BusyBox have [another `ash`](#building). There, put this one into a folder
  that is not before the others on `PATH`, or give it another name.
- The program for macOS is not signed or notarized. After a download with a browser, macOS refuses to
  open it until you remove the mark: `xattr -d com.apple.quarantine ash`. With `curl`, there is no mark.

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
| `-s NAME`, `--all` | Run in the directory with this name, or in all that have one |
| `--shell TEXT` | Let the shell of the system run this text |
| `--detach-after DURATION` | Time until a command goes on in the background, 15 seconds by default, or `off` |
| `--timeout DURATION` | Time until a command is ended, 30 minutes by default, `0` for none |
| `-j N` | Commands that run at the same time, 4 by default |
| `--max-chars N` | Characters shown of one command, 8000 by default |
| `--max-total-chars N` | Characters shown of all commands together, 24000 by default |
| `--env-file PATH` | Read variables for the command from this file, can be repeated |
| `--fail-fast` | End the other commands of the call as soon as one has failed |
| `--stdin` | Let the command read the input of `ash` |
| `--session ID` | Use this session |
| `--full` | Show the output even if it is mostly that of the last time |
| `--raw` | Print the output as it came, except for values from `--env-file` |
| `--json` | One JSON object |

| Exit code | Meaning |
| :-- | :-- |
| That of the command | With several directories, the first that is not 0, in the order given |
| 75 | Nothing has failed, but something still runs in the background |
| 124 | The time limit |
| 125 | `ash` itself: a mistake in the call, or a log of more than 1 GB |
| 126, 127 | The program cannot be executed, or was not found |
| 128 + N | Ended by signal N |

These variables take the place of options: `ASH_SESSION`, `ASH_DETACH_AFTER`,
`ASH_JOB_TIMEOUT`, `ASH_CONCURRENCY`, `ASH_MAX_CHARS`, `ASH_MAX_TOTAL_CHARS`, and `ASH_DIFF` and
`ASH_STATS`, which are `on` or `off`. With `--detach-after off`, the time limit is 110 seconds or
`ASH_TIMEOUT`, so that `ash` is faster than the 120 seconds of many hosts.

### Variables from a file

```sh
ash run --env-file .env -- cargo test
ash use ./api --env-file .env
```

Only the path is recorded, and the file is read at each start. The values are in no record. If a
command prints one, `ash` shows `***` in its place, also in what a script of `ash eval` returns and
with `--raw`. This is against accidents, and no protection against somebody who wants to see them:

- A value of less than 8 characters is shown, such as a port, and so are common words like
  `production`, paths that exist, and addresses of this machine without a login.
- In Base64, in hexadecimal and with `%2F` as in an address, a value is hidden too, also if it was
  encoded together with something else, as in `Authorization: Basic`, or goes over several lines.
- A value that is split, cut, encrypted, compressed, encoded twice or encoded in any other way is not
  recognised, nor one that the file does not have any more.
- What you type as `KEY=VALUE` or with `--env` is not hidden.
- The log on your machine has the output as it was. Scripts get the real values from `ash.run`.

Of two values, that
of `KEY=VALUE` before the command counts, then that of its `--env-file`, then `--env` of `ash use`
and `ash bind`, their `--env-file`, and then what `ash` itself has. `ash skills run` lists the forms
that such a file can have. What programs read in different ways, such as a `$` without quotes, is
refused.

## Once more

```sh
ash again              # the latest build, test or the like, in all of its directories
ash again 12           # run 12, in its one directory
ash again --full       # with the whole output
ash @web again         # the latest one in the directory with this name
```

`ash again` takes the command, the directory and the limits of an earlier run. Variables are
those that the session or the name of the directory has now.

Without a number, it is for going on after a change, so it only repeats a build, a test, a check or a
linter, whatever else has run since. `ash` knows one

- by its tool, such as `cargo test`, `tsc`, `pytest` or `make`,
- by a word in the name of a script or a task, as in `./run-tests.sh` or `npm run lint:css`,
- by its output, if that ends with what a test runner says, or
- because it has run twice already, such as with `ash again 12`.

If there is none, nothing runs, and the latest runs are listed with their numbers. If something newer could have been
meant, a line says so. A server of `ash start` is none: use `ash restart`.

Nothing that changes something happens twice: of `aed undo && cargo test && git push`, only `cargo test` runs, and
the first line says what was left out. If it is not clear what is left, as after `||` or in a loop of a
shell, nothing runs. `ash again 12` repeats run 12 as it was, with everything in it. Whether that may run twice, only
you can know.

Agents that work at the same time often share a session, each in a worktree of its own. So `ash again` only looks at
what was called from the same Git worktree or Jujutsu workspace, also if it ran somewhere else, as with `-C ../lib`.
Outside of any repository, the directory and those in it count.

If builds or tests have run in several workspaces since the session began, `ash again` runs nothing. The tests of
another one would pass without your change, and look as if it was right. The message has a command for each:

```text
$ ash again
[ash] nothing was run: builds or tests ran in 2 workspaces, and nothing says which one is meant
to repeat the latest of one:
ash @web again  # as #14 npm test in /repo/web
ash @api again  # as #13 cargo test in /repo/api
```

A directory with a name counts as a workspace here, and so does the top of a repository; the innermost one around a
run is its own. A call for several directories at once, as with `ash @all`, is repeated in all of them. `ash @web again`
repeats the latest build or test in this directory, whoever ran it and from wherever, and never one of another
name. `ash @web -- again` runs a program called `again`.

A change and its test are one call. With names, it ends in `&& ash @web again`:

```text
aed apply src/lib.rs <<'AED' && ash again
@@ replace
n > max
@@ with
n >= max
AED
```

If a command fails that has failed before in the same directory, its output is compared with
that of the last time:

```text
[ash] same command as #12: 1 new, 2 unchanged, 1 not seen this time; 320 lines
```

A failed test counts once, however often its name is printed. A line that only counts, such as `test
result: FAILED. 211 passed; 3 failed`, is no failure. It has a place of its own in the report, so that you
see it if the tool counts more than `ash` has recognised.

New is every failure that says something else than before. Only line numbers, times, addresses,
numbers of threads and of items in a list, temporary paths and the order do not count. A failure that is missing may be
fixed, or a build may have broken off before it, so `ash` does not call it fixed. Each report
stands for itself: it names all failures that are left. It is only used if it is shorter than
the usual output, or short and less than the command has printed, and never with `--json`, `--raw` or `--full`.

## In the background

```sh
ash run --detach-after 1s -- sleep 2 || ash wait 13    # exit code 75, and then that of the command
ash start api-srv -C api --wait-port 38471 -- npm run dev -- --port 38471
ash log api-srv --tail 30
ash log api-srv:1-                                     # its lines from the first, and later only new ones
ash restart api-srv                                    # after a change of the code
ash status                                             # all jobs
ash stop api-srv
```

A command is started by the supervisor from the first moment. If it takes long, only `ash`
leaves, so nothing about the command changes. In `ash run ... && NEXT`, `NEXT` does not run,
because exit code 75 is not 0.

`ash start` is for what does not end by itself. It can wait until a port accepts connections
(`--wait-port`), an address on this machine answers with 2xx or 3xx (`--wait-http`) or a line of
the output matches (`--wait-pattern`). `ash stop` returns once all processes are gone, and `ash
restart` then starts the same command with the same variables again.

What `ash` prints about a job says which line its log has reached, in the form of the command that
shows what comes later, such as `ash log 13:381-`. So nothing has to be read twice. If a command has
printed nothing for more than 30 seconds, `ash status` and `ash wait` say for how long.

Some hosts end all processes below them after each call, also those that have moved away. Then
a job is `lost`.

## Scripts

An agent often runs a command, reads its output, and runs the next one. With `ash eval`, it writes
that down once, and only reads the end:

```sh
ash eval 'return (await ash.run("git status --short", { cwd: "api" })).stdout'
ash eval -f script.js
```

```js
const results = await Promise.all(ash.slots().map(async ({ name }) => {
  const r = await ash.run(['git', 'status', '--porcelain'], { slot: name });
  return { name, code: r.code, changed: r.stdout.split('\n').filter(Boolean) };
}));
return results.filter(r => r.code !== 0 || r.changed.length > 0);
```

`ash.run`, `start`, `wait`, `stop`, `status`, `log` and `slots` do the same as the commands with
these names. `ash skills eval` describes them. The script is run by
[QuickJS-NG](https://github.com/quickjs-ng/quickjs), which is part of `ash`: there is no Node.js,
no `require`, no network and no timer. That keeps scripts simple. It protects nothing, since
`ash.run` can run any command.

When a script ends, for whatever reason, everything that it has started ends too, apart from what
it was told to leave running. It has 110 seconds (`--timeout` or `ASH_TIMEOUT`) and 64 MB for its
values (`ASH_JS_MEM_MB`).

| Exit code | Meaning |
| :-- | :-- |
| 0 | The script has ended. Whether commands have failed is up to the script |
| 1 | An error in the script |
| 124 | The time limit |
| 125 | `ash` itself |

### With ard and aed

The three share the work: `ard` reads code and history, `aed` changes files, and `ash run` builds and tests. Call
the first two directly. Do not pipe a test into `ard`: that loses its exit code and most of its log, and `ash`
already shows what matters.

`ash @web -- ard read src/a.ts` still shows what `ard` prints as it is, up to 30,000 characters for the whole
call, and nobody looks for errors in it. The same holds for `aed`. If the command runs something else too, as in
`cargo test; ard read a.rs` or `cargo test | ard`, the output is cut as that of any other command.

With [ard](https://github.com/aglet-dev/ard) and [aed](https://github.com/aglet-dev/aed)
installed, a script can also go from an error to its code, and from a change to the next test. Most often,
that takes two calls, since an agent has to see the code before it knows what to change:

```text
ash eval - <<'EOF'
const test = await ash.run(['cargo', 'test']);
const at = test.errors.find(e => e.file);
if (!at) return { code: test.code, errors: test.errors, log: test.logPath };
return [at, await ash.ard(['read', `${at.file}:${Math.max(1, at.line - 15)}-${at.line + 15}`])];
EOF

ash eval --edit src/lib.rs - <<'EOF'
await ash.aed(['replace', 'n > max', 'n >= max', 'src/lib.rs']);
return (await ash.run(['cargo', 'test'])).code;
EOF
```

- `errors` has the lines that ard recognises as errors, 50 at most, and `failedTests` every failed test with its
  name, file and line. The file and the line are only given if they are sure.
- `ash.ard` and `ash.aed` start the installed programs, 0.7.0 and 0.3.0 or newer, and return what
  they answer. An error of theirs is an exception.
- `--edit` names the files and directories that `ash.aed` may change. Whoever approves the command
  sees them. It is no protection, since `ash.run` can change any file.
- With aed 0.4.0 or newer, names of `ash bind` work in both, as in `--edit @lib` and
  `ash.aed(['replace', 'old', 'new', '@lib/a.rs'])`. In `--edit`, a name stands for the directory that it had
  when the script began. For a directory that is called `@lib` itself, write `./@lib`.

## Sessions

```sh
ash use ./api --env RUST_LOG=debug       # commands that follow run here
ash run -- cargo test
ash use -                                # back to the directory before
ash bind web ./web                       # a name for a directory
ash @web -- git status --short           # run there; ash @all for all names
ash run -C @web/src -- ls                # in a directory below it
ash status                               # where am I, what runs, what ran last
ash end                                  # end all processes, keep the logs
ash end --delete-logs                    # delete the logs too
```

`ash` starts and ends with every call. What the calls share is in a small file for each
session: the directories, the names, the numbers of runs. The session is that of `--session ID`
or `ASH_SESSION`. Otherwise it is the session of Claude Code, and otherwise the Git worktree
or Jujutsu workspace that you are in. Values of variables are kept there in plain text, but never printed.

The directory of `ash use` holds for calls from the same Git worktree or Jujutsu workspace, so that agents
with a worktree each do not send each other elsewhere. Calls from outside of any repository go by what was
chosen last, unless something was chosen there.

A directory can start with a name wherever `ash` takes one, as for `ard` and `aed`: `-C @web/src`, `ash use @web/src`,
`ash bind src @web/src`, or `cwd` in a script. A name that nobody has given is an error, and so is one that is also
the name of a directory right there. For the latter, write `./@web`.

The names are shared by all of a session, and `ash end` ends it for all.

`ash end` forgets the directories and the names, and `ash run` then runs where it is called. The logs stay
for 7 days after each run, and the numbers go on, so `ash log 12` still prints run 12, and `ash again 12`
runs it again. `ash again` without a number and the comparison of failures only look at what has run
since then. Once all logs are deleted, numbers start again at 1.

A session that nobody has used for 12 hours ends by itself, and its logs stay too. `ASH_SESSION_TTL` sets another
time, or `off`. The next command that needs its directory then fails and says how to go on,
instead of running somewhere else.

If you write a program that runs agents, give each task its own session, and end it when the
task is over or was interrupted:

```sh
export ASH_SESSION="task-$ID"            # before the agent starts
ash end                                  # afterwards, whatever has happened
```

Use `ash end --delete-logs` if nobody will read the logs, or if they may have secrets.

## Logs

```sh
ash log 12:22-240        # lines 22 to 240 of run 12
ash log 12 --tail 50     # its last 50 lines
ash log                  # the latest run
```

Every run has a number and a log with every byte that the command has written. Logs are kept
for 7 days, also after `ash end`, in a folder for temporary files that only you can read. The system may
delete them earlier.

**A log has every secret that the command has printed**, also values from `--env-file`. The record next to it has
the whole command and its variables, those of `KEY=VALUE` and of `--env`. So do not write lasting secrets
there, and delete the logs with `ash end --delete-logs` if there may be some.

Runs are counted for each session. A range of lines prints up to 30,000 characters, and so does what `ard`
or `aed` has printed. Everything else gets 8000.
`--max-chars` and `ASH_MAX_CHARS` set another limit. If more is left, the last line has the command that goes on.

Errors are found by [ard](https://github.com/aglet-dev/ard), with the rules of `ard read
--log`. There is no common form for errors, so it can miss some. If it finds none in a failure,
`ash` says so.

### Reasons from result files

Of a failed test, Gradle only prints the name and the kind of the exception. The rest is in an XML
file, and `ash` takes it from there:

```text
CalcTest > wrap FAILED
    java.lang.IllegalStateException at CalcTest.java:10
        Caused by: java.lang.ArithmeticException at CalcTest.java:10
  [ash: result file] cannot wrap
  | at com.x.Calc.wrap(Calc.java:3)
  | caused by java.lang.ArithmeticException: / by zero
  | at com.x.Calc.div(Calc.java:2)
```

- The lines with `[ash: result file]` and `|` are not from the command. The log does not have them, and neither do
  `ash log 12:1-50` and `--raw`.
- It does the same for Maven, if the log does not have the reason. What the log says already is not repeated.
- Only files that were written during the run count. If there is none, or none that can be read, a line says so.
- If the log does not even name the tests, as with `gradle -q`, they are listed on top.
- Nothing is looked up if the command has succeeded.

## What it saves

```sh
ash stats
```

It adds up how many bytes commands have printed, and how many of them `ash` has shown with its own
lines. Only these numbers are kept, by day and command, in one small file on your machine. It has no
command and no output, and `ash` sends nothing anywhere. `ASH_STATS=off` keeps none.

These are the characters shown of some real logs with the usual limits:

| Log | Printed | Shown |
| :-- | --: | --: |
| `cargo test`, 2 of 500 tests failed | 28,508 | 1,133 |
| `cargo test`, all 414 tests passed | 30,843 | 824 |
| `cargo clippy`, 125 warnings of 5 kinds | 42,855 | 3,232 |
| `ruff check`, 60 findings | 4,220 | 949 |
| `cargo check`, 2 errors after 54 crates | 2,869 | 1,317 |
| `cargo test`, 12 of 60 tests failed | 4,404 | 3,109 |
| `vitest`, 15 of 30 tests failed | 6,101 | 6,141 |

The last one has little else than failures, so all of it is shown, and the first line of `ash` is on top.

## What is ended, and what is not

Each command runs under a small process of its own, the supervisor, which ends with it. After
the time limit, all processes of the command are asked to end, and killed 2 seconds later.

- If the command has ended but another process still holds its output, that one gets half a
  second, and is ended then.
- A process that was put into the background with its output in a file goes on. `ash` says
  so, `ash status` lists it, and `ash stop`, `ash end` or the end of the session by time ends it.
- If the supervisor of a job in the background is killed with SIGKILL, the job goes on without
  one. `ash status` lists it as `lost`, and `ash stop` ends it.
- A daemon starts a session of its own, as that of Gradle does. `ash` finds it by the variable
  `ASH_RUN`, which every process of a command inherits, and treats it in the same way. A daemon that ran
  before is left alone.
- `env -u ASH_RUN COMMAND &` starts something in the background that has to outlive the session. Neither `ash end`
  nor `ash stop` or the time limit ends it, and `ash` does not list it. Send its output to a file or to
  `/dev/null`: as long as it holds that of the command, it is a part of it.
- That does not hold for the command that `ash` itself waits for, for a program that overwrites its own variables, such as
  a server that changes its title, or for the programs of macOS itself, such as `/bin/sleep`, whose variables nobody
  can read. On Linux, `env -u ASH_RUN setsid COMMAND` works for all of them.
- A process that has lost all of its variables ends with the others, but like the programs of macOS, it is out of
  reach once it has left the command.

- On Linux, some systems end everything of a user who logs out, such as systemd with
  `KillUserProcesses=yes`. That also ends jobs in the background.
- In a container without an init process, nobody takes note of the end of a supervisor. Start it with
  `docker run --init`.

## Use as a library

Another program in Rust can start commands with `ash` that go on whatever becomes of it, such as after
the end of an SSH connection. It has its own folder for the state, and its own name and commands
in the texts. The module `ash::embed` is the whole interface, and its documentation says what holds:

```toml
ash = { path = "vendor/ash", default-features = false }
```

Without the default features, there is no script engine to build. [examples/remote.rs](examples/remote.rs) is a
small program that does all of it.

## Developing

```sh
cargo test
cargo test --release --test performance -- --ignored --nocapture
```

`tests/tools.rs` needs `ard` and `aed` on `PATH`. Real builds take a JDK, `gradle` or `mvn`, and the network:

```sh
cargo test --test gradle -- --ignored --nocapture --test-threads=1
cargo test --test maven -- --ignored --nocapture
```

The library alone, as another program has it:

```sh
cargo build --no-default-features --example remote      # which the tests run
cargo test --no-default-features --lib --test embed --test embed_threads --test format
```

A log is read with the code in `vendor/ard`, a submodule. After an update of it, run the tests
again: `tests/output.rs` compares the errors that both find.

After a change of `Cargo.lock`, run `tools/notices.py`, which writes `THIRD-PARTY-LICENSES`.

## License

To count tests that have passed, to group warnings, to print no more than the command, and to add up what
was saved are ideas of [rtk](https://github.com/rtk-ai/rtk). None of its code is in here.

[MIT](LICENSE). [THIRD-PARTY-LICENSES](THIRD-PARTY-LICENSES) has the licenses of the code by others
that the program contains.
