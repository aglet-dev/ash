---
name: ash-bind
description: Gives a directory, with variables if needed, a short name with ash bind, so that ash @NAME runs a command there and ash @all in all of them. Use it when you go back and forth between several directories, or run the same commands in all of them.
---

# ash bind

```sh
ash bind api ./services/api --env RUST_LOG=debug
ash bind web ./web
ash @api -- cargo test                 # the same as: ash run -s api -- cargo test
ash @all -- git status --short         # in every directory that has a name, at the same time
ash @api again                         # the latest build or test there once more
ash run -C @api/src -- ls              # in a directory below it
```

- A name has lowercase letters, digits, `-` and `_`, and at least one letter. `all` is taken.
- The whole path is kept, so the name works wherever you call `ash`.
- `@api` and `@api/src` can stand for a directory wherever `ash` takes one, as for `ard` and `aed`:
  after `ash run -C`, in `ash use`, `ash bind` and `cwd` of `ash eval`. Commands there get the variables of the
  name, but `ash bind web @api/src` takes only the directory. If a directory here is called `@api`
  itself, write `./@api` for that.
- To bind the same again is no error. For something else, the exit code is 125, and the name
  stays as it is, unless you add `--force`.
- `--env` can be repeated. The value is kept as it is. Your own shell can fill it in, as in
  `--env "PATH=$PWD/api/.venv/bin:$PATH"` for a Python environment.
- `--env-file .env` takes variables from a file, which is read at each start. Use it for secrets.
  `ash skills run` has the forms that such a file can have.
- `ash status` lists the names, with those of the variables but without their values.

Names belong to the session and end with it. `ash unbind api` takes one away.

## Arguments and options

{{options}}
