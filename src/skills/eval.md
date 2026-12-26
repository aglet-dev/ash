---
name: ash-eval
description: Runs a short JavaScript that starts commands, looks at their results and returns only what matters, with ash eval. Use it when you would otherwise need several calls and read long outputs in between, such as to run something in many projects and list the failures, to start a server, test against it and stop it, or to do one step only if another has failed. A script can also find the code of an error with ard, change files with aed and run the tests again.
---

# ash eval

```sh
ash eval 'return (await ash.run("git status --short", { cwd: "api" })).stdout'
```

For more than one line, use a heredoc with quotes around `EOF`, or `-f script.js`:

```text
ash eval - <<'EOF'
const dirs = ['api', 'web'];
const results = await Promise.all(dirs.map(cwd => ash.run(['cargo', 'test'], { cwd })));
return results.map(r => [r.dir, r.code, r.code === 0 ? null : r.stderr.slice(-500), r.logPath]);
EOF
```

What the script returns is printed as JSON, or else what it has written with `console.log`.
`await` works everywhere. There is only JavaScript itself and the object `ash`, no `require`,
`import`, `fetch` or `setTimeout`.

## Functions

- `await ash.run(command, { input, cwd, slot, env, envFile, timeoutMs, detachAfterMs })` runs a
  command and returns `{ code, stdout, stderr, errors, moreErrors, reasons, status, signal, durationMs, truncated,
  dir, slot, run, jobId, logPath, notes }`.
- `await ash.ard(args, { input, cwd, slot, timeoutMs })` and `await ash.aed(args, ...)` run these
  programs and return the `data` of their answer.
- `await ash.start(name, command, { input, cwd, slot, env, envFile, waitPort, waitHttp, waitPattern,
  waitTimeoutMs, keep })` starts a server or the like and returns `{ name, run, pid, status, code,
  dir, slot, command, durationMs, logPath }`, with a condition as soon as it is ready.
- `await ash.wait(job, { timeoutMs })` waits for a job and returns the same as `ash.run`. After
  that time, `status` is `'running'` and `code` is `null`.
- `await ash.stop(job)` ends a job, and returns the same as `ash.start`.
- `await ash.status(job)` does too, or `null` if there is no such job. Without a job, it returns
  an array of all.
- `await ash.log(job, 50)` returns the log as a string, here its last 50 lines.
- `ash.slots()` returns the names of `ash bind` as `[{ name, dir, envNames }]`.

`job` is a name or the number of a run. `status` is `'running'`, `'exited'`, `'signaled'`, `'timeout'`,
`'stopped'`, `'detached'`, `'spawn_error'`, `'output_limit'` or `'lost'`.

## Commands

- `['git', 'status']` is a program with its arguments.
- `'cargo build && cargo test'` is a command line, as after `ash run`.
- `{ shell: 'echo $HOME' }` goes to the shell.
- `cwd` counts from where you call `ash`, and `slot` is a name from `ash bind`. Without them, it is
  the directory of `-C`, `-s` or `ash use`.
- A command that fails is a result with its `code`, and no exception: 124 is a time limit, 127 an
  unknown program. What throws is a wrong call, and a job that ends or is not ready in time. The
  error has a `code` and often a `logPath`.
- `stdout` and `stderr` are the last megabyte of each, without colours. `ash log RUN` has all of
  it. For a job of `ash.start`, both are in `stdout`.
- `errors` has the lines that look like errors, 50 at most, as `{ text, logLine, file, line,
  column }`, also titles and summaries. `moreErrors` counts the others. `file` is `null` unless the
  form is clear and the file is there, so use `errors.filter(e => e.file)`. Only `code` tells
  whether it was a success. `logLine` is for `ash log RUN:LINE`.
- `reasons` says why tests of Gradle or Maven have failed, as `{ test, logLine, text }`, from their result files.
- Values from files with variables reach the script, but what it returns or prints has `***` instead.
- `input` is a string that the command reads. It is not kept, so it can hold a secret.
- With `detachAfterMs`, a command that takes longer goes on in the background: `status` is
  `'detached'` and `jobId` its name.
- 4 commands run at the same time, or as many as `-j` says. The others wait.

## Find, change, test

`ard` reads code, and `aed` changes files. Most often, that takes two calls, since you have to see
the code first:

```text
ash eval - <<'EOF'
const test = await ash.run(['cargo', 'test']);
const at = test.errors.find(e => e.file);
if (!at) return { code: test.code, errors: test.errors, log: test.logPath };
const code = await ash.ard(['read', `${at.file}:${Math.max(1, at.line - 15)}-${at.line + 15}`]);
return { errors: test.errors.map(e => e.text), file: at.file, lines: code.lines.map(l => l.text) };
EOF
```

```text
ash eval --edit src/lib.rs - <<'EOF'
const edit = await ash.aed(['apply', 'src/lib.rs'], { input: String.raw`
@@ replace
n > max
@@ with
n >= max
` });
const test = await ash.run(['cargo', 'test']);
return { code: test.code, errors: test.errors, diffs: edit.files.map(f => f.diff) };
EOF
```

If you know the change already, the second one is enough. `aed skills apply` explains the text.

- The array has what stands after `ard` or `aed` on a command line, with their options, as in
  `ash.ard(['symbol', 'src/a.rs', 'open_file'])` or `ash.aed(['replace', 'old', 'new', 'a.rs'])`.
- `--edit` names each file or directory that `ash.aed` may change, once for each: `--edit a.rs
  --edit docs`. It counts from where you call `ash`, and paths in the script from `-C`. It shows
  what will change, but is no protection: `ash.run` can still change any file.
- `ard read` returns `{ path, lines: [{ n, text }] }`, or `{ files }` with several of these. `aed`
  returns `{ files: [{ path, diff }], undo }` and more.
- What a tool reports as an error is thrown, with its `code` and `data`. After `aed` has failed,
  nothing was written, `error.data.problems` has every edit that did not fit, and
  `ash.aed(error.data.retry, { input })` takes only the correction.
- If an answer was cut short, it has `truncated: true` and `next`: `ash.ard(data.next)` has more.
- `String.raw` keeps every backslash. For a backtick or `${`, call `aed apply` itself.
- Changes stay if the script fails later. `aed undo` takes them back.

## A server for a test

```js
const url = 'http://127.0.0.1:38472/';
await ash.start('test-srv', 'npm run dev -- --port 38472', { waitHttp: url });
return (await ash.run(['curl', '-s', '-w', '\\n%{http_code}', url])).stdout;
```

It ends with the script, however that ends. `keep: true` leaves it running. For the first of several
jobs, use `Promise.race` with `ash.wait`: the others go on.

## The end

- All commands that still run then are ended, and `ash` names them. Do not forget `await`.
- After `--timeout`, 110 seconds by default, the script is ended with exit code 124. For long work,
  use `ash run`, or `detachAfterMs` and `ash.wait`.
- The exit code is 0 even if commands have failed. To fail, `throw new Error('...')`: 1 stands for
  any error in the script. 125 is `ash` itself.
- A result longer than `--max-chars` is cut, and the path of a file with all of it is printed.
- Lines that start with `[ash]` go to standard error.

## Arguments and options

{{options}}
