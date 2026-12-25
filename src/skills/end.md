---
name: ash-end
description: Ends everything that the session has started and deletes its logs, names and directory with ash end. Use it when a task is done, so that no process is left that holds a port or uses the machine.
---

# ash end

```sh
ash end                  # end all processes, delete all logs
ash end --keep-logs      # but keep the logs of runs that have failed
```

```text
[ash] session=task-42 ended (stopped api-srv #13, deleted 3 logs)
```

- It ends all jobs in the background, commands that other calls in the same session still wait
  for, and processes that finished commands have left behind. They are asked to end, and killed 5
  seconds later.
- The directory of `ash use` and the names of `ash bind` are forgotten. The next `ash run`
  starts a new session, in the directory in which it is called.
- With `--keep-logs`, it prints the folder that has the logs. They are deleted after 7 days.
- If there is nothing to end, that is no error.

A daemon that a command has started, such as that of Gradle, ends too. One that was there before stays.

## Arguments and options

{{options}}
