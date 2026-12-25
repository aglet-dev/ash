---
name: ash-unbind
description: Takes away the short name of a directory with ash unbind. Use it when a name from ash bind is wrong or no longer needed, for example so that ash @all leaves that directory out.
---

# ash unbind

```sh
ash unbind web
```

The directory itself stays as it is, and so do its runs and logs. If there is no such name, the
exit code is 125, and the message lists the names there are.

## Arguments and options

{{options}}
