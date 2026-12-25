---
name: ash-stats
description: Shows how many bytes commands have printed and how many of them ash has shown, with ash stats, by day and by command. Use it when somebody asks how much ash saves, or whether its limits suit the work.
---

# ash stats

```sh
ash stats
ash stats --json
```

```text
[ash] since 2026-12-01: 412 calls, 3.1 MB printed, 402.7 KB shown (87% less)
      about 674,000 tokens less, at 4 bytes each
today:   12 calls, 230.1 KB printed, 14.0 KB shown (93% less)
7 days:  96 calls, 1.2 MB printed, 120.4 KB shown (89% less)
30 days: 412 calls, 3.1 MB printed, 402.7 KB shown (87% less)
by command
  log:   31 calls, 0.0 KB printed, 60.2 KB shown (more)
  run:   381 calls, 3.1 MB printed, 342.5 KB shown (88% less)
[ash] only these numbers are kept, on this machine: /home/me/.local/state/ash/stats; ASH_STATS=off stops it
```

- "Printed" is what commands have written, and "shown" is all that `ash` has answered, with its own
  lines. `ash log` only adds to what is shown, because its command was counted when it ended.
- `run`, `again`, `wait`, `eval` and `log` are counted, in all sessions.
- Nobody knows how many tokens a text has without the model, so that number is only an estimate.
- It is not known what an agent would have done without `ash`. With `| tail`, it might have read less.
- Only these numbers are kept, by day: no command, no output, no path. Nothing is sent
  anywhere. `ASH_STATS=off` keeps none, and to forget them, delete the file.

## Arguments and options

{{options}}
