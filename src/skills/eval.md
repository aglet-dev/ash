---
name: ash-eval
description: Runs a short JavaScript that starts commands, looks at their results and returns only what matters, with ash eval. Use it when you would otherwise need several calls and read long outputs in between, such as to run something in many projects and list the failures, to start a server, test against it and stop it, or to do one step only if another has failed.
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

What the script returns is printed as JSON. If it returns nothing, that is what it has written
with `console.log`. `await` works everywhere in it. There is no `require`, `import`, `fetch` or
`setTimeout`, only JavaScript itself and the object `ash`.

## Functions

- `await ash.run(command, { cwd, slot, env, timeoutMs, detachAfterMs })` runs a command and
  returns `{ code, stdout, stderr, status, signal, durationMs, truncated, dir, slot, run, jobId,
  logPath, notes }`.
- `await ash.start(name, command, { cwd, slot, env, waitPort, waitPattern, waitTimeoutMs, keep })`
  starts a server or the like and returns `{ name, run, pid, status, code, dir, slot, command,
  durationMs, logPath }`, with a condition as soon as it is ready.
- `await ash.wait(job, { timeoutMs })` waits for a job and returns the same as `ash.run`. After
  that time, `status` is `'running'` and `code` is `null`.
- `await ash.stop(job)` ends a job, and returns the same as `ash.start`.
- `await ash.status(job)` does too, or `null` if there is no such job. Without a job, it returns
  an array of all.
- `await ash.log(job, lines)` returns the log as a string, or its last lines.
- `ash.slots()` returns the names of `ash bind` as `[{ name, dir, envNames }]`.

`job` is a name or the number of a run.

## Commands

- `['git', 'status']` is a program with its arguments, which reach it as they are.
- `'cargo build && cargo test'` is a command line, as after `ash run`.
- `{ shell: 'echo $HOME' }` goes to the shell.
- `cwd` counts from where you call `ash`, and `slot` is a name from `ash bind`. Without them, it is
  the directory of `-C`, `-s` or `ash use`.
- A command that fails is a result with its `code`, and no exception: 124 is a time limit, 127 an
  unknown program. What throws is a call that is wrong, such as an unknown `slot`, and a job of
  `ash.start` that ends or is not ready in time. The error has a `code` and often a `logPath`.
- `stdout` and `stderr` are the last megabyte of each, without colours. `ash log RUN` has all of
  it. For a job of `ash.start`, both are in `stdout`.
- With `detachAfterMs`, a command that takes longer goes on in the background, also after the
  script: `status` is `'detached'` and `jobId` its name.
- 4 commands run at the same time, or as many as `-j` says. The others wait.

## A server for a test

```js
await ash.start('test-srv', ['python3', '-m', 'http.server', '38472', '--bind', '127.0.0.1'],
  { waitPort: 38472 });
const url = 'http://127.0.0.1:38472/';
return (await ash.run(['curl', '-s', '-o', '/dev/null', '-w', '%{http_code}', url])).stdout;
```

It ends with the script, however that ends. `keep: true` leaves it running.

## The end

- All commands that still run then are ended, and `ash` names them. Do not forget `await`.
- After `--timeout`, 110 seconds by default, the script is ended with exit code 124. A script
  never goes to the background. For long work, use `ash run`, or `detachAfterMs` and `ash.wait`.
- The exit code is 0 even if commands have failed. To fail, `throw new Error('...')`: 1 stands for
  any error in the script. 125 is `ash` itself.
- A result that is longer than `--max-chars` is cut and is no valid JSON any more. The whole is in
  a file, whose path is printed. Better return less.
- Lines that start with `[ash]` go to standard error, so the result can go to another program.

## Arguments and options

{{options}}
