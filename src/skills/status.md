---
name: ash-status
description: Shows the directory of the session, the names of directories, what still runs in the background and the last runs with ash status. Use it when you are not sure where ash run executes commands or what is still running, above all after your context was shortened.
---

# ash status

```sh
ash status
```

```text
[ash] session=task-42 cwd=/repo/api (env: RUST_LOG)
slots: api /repo/api | web /repo/web (env: PORT)
left:  #12 api 1 process (pgid 48210)
runs:  #16 api exit=101 cargo test | #14 web exit=0 git status --short
```

- `cwd` is where `ash run` executes a command that names no directory. If `ash use` was never called, that
  is the directory in which you call `ash`.
- `slots` are the names from `ash bind`, as in `ash @api`.
- `left` are processes that a command has put into the background and that go on. `ash end`
  ends them.
- `runs` are the last 5, the latest first. `ash log 16` prints the output of one.
- Of variables, only the names are shown. Their values may be secrets.
- A line without content is left out. It changes nothing, and the exit code is 0.

## Arguments and options

{{options}}
