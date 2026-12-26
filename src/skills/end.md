---
name: ash-end
description: Ends everything that the session has started and forgets its names and directory with ash end, while the logs stay for 7 days. Use it when a task is done, so that no process is left that holds a port or uses the machine.
---

# ash end

```sh
ash end                  # end all processes, keep the logs
ash end --delete-logs    # delete all logs of the session too
```

```text
[ash] session=task-42 ended (stopped api-srv #13)
[ash] 16 logs stay for 7 days after the run, as in: ash log 16; to delete all: ash end --delete-logs
```

- It ends all jobs in the background, commands that other calls in the same session still wait
  for, and processes that finished commands have left behind. They are asked to end, and killed 5
  seconds later.
- The directory of `ash use`, the names of `ash bind` and those of jobs are forgotten. The next
  `ash run` runs in the directory in which it is called.
- Numbers go on, so `ash log 12` prints the same run as before the end. Name an older run by its number:
  `ash again 12` runs it again where it ran, while `ash again` and the comparison of failures only look
  at what has run since the end.
- A log has everything that the command has printed, also passwords and keys, and the record next to it has
  the values of its variables. If there may be secrets, use `ash end --delete-logs`. It deletes the logs from before earlier ends too, and then numbers start again at 1.
- If there is nothing to end, that is no error.

A daemon that a command has started, such as that of Gradle, ends too. One that was there before stays.

## Arguments and options

{{options}}
