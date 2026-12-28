---
name: ash-use
description: Chooses the directory, and variables for it, in which the ash run commands that follow are executed, with ash use. Use it instead of cd when several commands in a row belong to the same project, and to go back to the directory before.
---

# ash use

```sh
ash use ./api                            # commands without -C now run in ./api
ash use ./web --env PORT=3000            # now in ./web, and with this variable
ash use -                                # back to the directory before, with its variables
```

```text
[ash] session=task-42 cwd=/repo/web (env: +1)
```

- Only `ash use` changes this directory. A `cd` inside a command ends with that command.
- It holds for calls from the same Git worktree or Jujutsu workspace. Those from another one have a
  directory of their own, or run where they are called.
- `DIR` counts from where `ash` is called, not from the directory chosen before.
- `ash use @api` takes a directory that `ash bind` has given a name, with its variables.
- `--env` can be repeated. Each `ash use` starts anew: variables of the last one are gone.
- `--env-file .env` takes them from a file, which is read at each start. Use it for secrets: values of
  `--env` are kept in files, for up to 7 days after `ash end`. `ash skills run` has the forms that such a file
  can have.
- `ash run -C DIR` and `ash @NAME` take the place of both the directory and its variables, for one
  command.
- Without a directory, it does the same as `ash status`.
- The directory has to exist. Otherwise nothing changes, and the exit code is 125.

Commands that run at the same time should not rely on it, since nobody knows which one comes
first. Name the directory in each of them, with `ash run -C DIR` or `ash @NAME`.

## Sessions

The choice holds for the session: that of `--session ID` or `ASH_SESSION` if it is given, and
otherwise that of Claude Code, or of the Git worktree or Jujutsu workspace that you are in. In one session, each Git
worktree or Jujutsu workspace has a directory of its own. Agents that work at the same time in the
same one, or outside of any repository, change each other's directory. Give each its own `ASH_SESSION`.

A session that nobody has used for 12 hours (`ASH_SESSION_TTL`) ends by itself, with all that
it has started. The next command that needs the directory then fails with 125 and prints the
`ash use` command to go on.

## Arguments and options

{{options}}
