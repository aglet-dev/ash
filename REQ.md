# ash — 需求规格说明书 (REQ.md)

> **所属项目**：[aglet.dev](https://aglet.dev) — 专为 AI Agent 打造的极简 Unix 哲学小工具集
>
> **仓库地址**：`github.com/aglet-dev/ash`
>
> **工具名称**：`ash` (Agent Shell)
>
> **文档版本**：v0.5.1（各版改动见第 9 节）
>
> **目标形态**：单文件、零运行时依赖、跨平台 Rust 二进制

## 1. 项目背景与定位

在 Monorepo、前后端分离或多 Git Worktree 并行开发场景中，AI Coding Agent 使用原生 Bash/Shell 执行命令时面临五大核心痛点：

1. **目录状态漂移（`cd` Drift）**：无状态 Shell 每次调用都会重置工作目录，迫使 Agent 反复拼接 `cd path/to/pkg && ...`；有状态 Shell 则容易在多次 `cd` 后迷失当前目录，导致命令在错误路径下执行。

2. **多目录串行低效与输出混乱**：同时在多个子项目执行检查（如 `git status`、单测、Lint）时，串行耗时过长；手动并发又会导致输出交错混行，Agent 无法分辨报错归属。

3. **构建与测试日志撑爆上下文**：`cargo test`、`npm run build`、`pytest` 等命令动辄输出数百行进度条、ANSI 颜色码和通过日志，真正关键的报错往往只有十几行。

4. **后台进程阻塞与僵尸残留**：启动 Dev Server（如后端 API）后再去另一个目录跑 E2E 测试时，原生 Shell 极易因前台阻塞卡死，或任务结束后残留孤儿进程占用端口。

5. **多轮往返开销过高**：涉及“多目录检查 → 条件过滤 → 聚合结果”的编排任务时，Agent 被迫发起多次 Tool Call，不仅延迟高，中间原始输出也会白白消耗大量 Token。

**`ash` 的定位**：

作为 `aglet.dev` 继 `ard`（读）、`aed`（改）之后的第三个核心工具，`ash` 是一款**面向 AI Agent 的多目录命令调度与执行器**。它通过显式目录绑定、并发扇出（Fan-out）、智能输出折叠、长命令自动转后台、跨调用的会话以及嵌入式 JS 脚本（Code Mode），让 Agent 在多个工作目录间高效、可控地完成命令执行与逻辑编排。

**不做什么**：`ash` 不是 POSIX Shell，只解析 3.1 列出的少量语法，不提供交互式会话，也不是沙箱，不限制命令能访问什么。Code Mode 内嵌的是精简 JS 引擎，不是 Node.js，也不改变这一点。

## 2. 核心设计原则（不可妥协的边界）

1. **显式上下文，拒绝隐式漂移（Explicit Context）**

   * 目标目录只来自明确的指定：`-C <DIR>`、命名别名（`-s <SLOT>` / `@<SLOT>`），或此前的 `ash use <DIR>`。命令内部的 `cd` 永远不会改变后续命令的目录。每次输出的头部都标注目录的**绝对路径**与退出码。

   * 目标有误时报错，不猜测：别名未绑定、重复绑定到不同目录、目录不存在、会话已过期，都不执行任何命令。从未执行过 `ash use` 时，使用调用 `ash` 时的目录。

2. **零全局污染（Zero Global Pollution）**

   * 绝不修改宿主机 Shell 配置（`.bashrc` / `.zshrc`）或劫持系统 `/bin/sh`、`/bin/ash`。

   * 状态与日志只写入按用户和会话隔离的临时目录（见 3.6），可用 `ash end` 一键清理。

3. **防卡死与输出可控（Bounded & Safe Execution）**

   * 所有命令默认自带超时保护、关闭 stdin，运行过久时转入后台而不是一直阻塞，并受单目录与总输出两级字符预算限制；JS 脚本同样自带超时、内存上限与输出预算。

   * **每次执行的完整原始输出都落盘**，发生截断时提示读取命令，绝不因折叠丢失信息。

4. **单二进制跨平台（Single-Binary & Cross-Platform）**

   * Rust 编译为单一可执行文件，零外部运行时依赖（无需宿主机安装 Node.js），原生支持 macOS、Linux 与 Windows。

5. **命令语义可预测（Predictable Execution）**

   * `--` 之后的内容按 argv 直接执行，原样传给子进程；没有 `--` 的单个参数按 3.1 的语法解析，三个平台行为相同；只有显式指定 `--shell`（脚本中为 `{ shell: ... }`）时才经过系统 Shell。凡不支持的语法一律报错，不悄悄按字面传递。

## 3. 功能需求

### 3.1 命令的写法

| 写法 | 行为 |
| ----- | ----- |
| `ash run -C api -- cargo test --lib` | **`--` 之后**：一律按 argv 直接执行，参数逐个原样传递，不解析，即使只有一个参数 |
| `ash run -C api 'RUST_LOG=debug cargo test 2>&1 \| tail -50 && cargo build'` | **没有 `--` 的单个参数**：视为命令行，由 `ash` 自己解析，三个平台行为相同 |
| `ash run -C api --shell 'for f in *.rs; do wc -l "$f"; done'` | **`--shell`**：Unix 执行 `sh -c`，Windows 执行 `cmd /C` |

* 命令行必须加引号。未加引号的 `&&`、`|`、`>` 会被外层 Shell 先行解释，`ash` 无法察觉，文档须明确提醒。

* 按 argv 执行时，`'a b'`、`'$HOME'`、`'&&'` 都按字面传递。开头的 `KEY=VAL` 例外，两种写法中都是环境变量赋值：`ash run -- RUST_LOG=debug cargo test`。

* 没有 `--` 但有多个参数时，同样按 argv 执行；第一个非选项参数及其后的内容视为命令。帮助与示例中，argv 形式一律带上 `--`。

* **程序路径含空格**时，用 `--`：`ash run -- '/path/with space/tool' arg`；在命令行中则须再加一层引号：`ash run '"/path/with space/tool" arg'`。

* 写反时给出可直接运行的正确写法，不代为执行：

  * `ash run -- 'npm ci && npm test'` 找不到该名称的程序，以 `127` 退出，提示去掉 `--`。

  * `ash run '/path/with space/tool'` 按命令行解析后找不到 `/path/with`，但整个参数是一个存在的文件时，提示加上 `--`。

* 命令行中没有空白、引号与运算符时，就是程序名本身，因此 `ash run 'C:\tools\x.exe'` 可直接使用。

* 以上规则对 `ash run`、`ash start`、`ash @<SLOT>` 与 `ash @all` 相同。

* 可执行文件按**子进程的** `PATH`（即已应用环境变量后的值）查找。Windows 上还需按 `PATHEXT` 查找，以支持 `npm.cmd` 这类脚本。

**命令行支持的语法**

| 语法 | 含义 |
| ----- | ----- |
| `a \| b` | 管道，优先级最高 |
| `a && b`、`a \|\| b` | 优先级相同，从左到右结合 |
| `a; b` 或换行 | 依次执行，优先级最低 |
| `KEY=VAL cmd` | 只对该命令生效的环境变量，可以有多个 |
| `>`、`>>`、`<`、`2>`、`2>>`、`&>`、`&>>`、`2>&1`、`>&2` | 重定向。同一命令可有多个，从左到右生效，与 `sh` 一致 |
| `'...'`、`"..."`、`\` | 引用 |

* **引用**：单引号内全部按字面。双引号内 `\` 只转义 `"`、`\`、`$` 与反引号。引号外 `\` 只转义空白、引号与有特殊含义的字符，在其他字符前按字面保留，因此 `.\build.cmd` 可用；这一点与 `sh` 不同。含空格的路径与 UNC 路径须加单引号。

* **重定向的路径**相对于目标目录。`/dev/null` 在 Windows 上对应 `NUL`。文件无法打开时，该命令以 `1` 失败。重定向到文件的内容不会出现在 `ash` 的输出与日志中。

* **退出码**：列表取最后执行的命令。管道默认启用 pipefail，取最右侧失败的命令，否则 `cargo test | tail` 会掩盖失败；非末尾的命令因 SIGPIPE 终止不算失败，因此 `| head` 可用。自行处理 SIGPIPE 并报错退出的程序仍算失败。被 `;` 掩盖的失败，在末尾用一行注明命令与退出码。

* **超出范围的语法一律报错**，不按字面悄悄传递：指出是哪一处，给出对应的 `--shell` 写法，以 `125` 退出，不执行任何命令。包括：

  * 展开类：`$VAR`、`$(...)`、反引号、通配符 `*` `?` `[...]`、`{a,b}`、开头的 `~`。需要字面值时加引号或 `\`。

  * 结构类：`&`（提示改用 `ash start`）、`( )`、`{ }`、heredoc、`!`、`#`、`|&`、其他文件描述符，以及 `if`、`for`、`export`、`source` 等关键字与 Shell 内建命令。

  * `cd <DIR> && ...`：提示改用 `-C <DIR>` 或 `ash use <DIR>`。

* `ash` 只提供语法，不内置命令。Windows 上没有 `tail`、`cat` 时返回 `127`，并提示输出本来就会折叠，通常不需要 `| tail`。

* 整条命令行先解析、后执行，由监管进程（见 3.8）运行，其中所有进程共用同一套超时、转后台与终止规则。

### 3.2 `ash run`（执行命令）

`ash run [-C <DIR> | -s <SLOT>]... [--all] [OPTIONS] (-- <CMD> [ARG...] | '<命令行>' | --shell <STRING>)`

* **目标选择**：`-C` 与 `-s` 均可重复，也可混用；`--all` 表示所有已绑定别名。相对路径以调用 `ash` 时的目录为基准。规范化后目录与环境变量均相同的目标只执行一次。

* **省略目标**时，使用 `ash use` 设定的会话目录；会话从未执行过 `use` 时，使用调用 `ash` 时的目录，不报错。会话目录已不存在时，以 `125` 退出。

* **执行前检查**：先确认所有目标都存在。任何一个无效则全部不执行，以 `125` 退出，并一次列出所有无效目标。

* **并发扇出**：多个目标默认并发执行，`-j <N>` 控制并发度，`-j 1` 为串行。单个目标失败不影响其他目标。

* **分组输出**：全部结束或转入后台后，按命令行中目标的顺序逐组输出，绝不混行。

**执行类选项**（`@<SLOT>` 语法糖同样支持，须写在命令之前；`ash eval` 支持的部分见 3.9）：

| 选项 | 说明 |
| ----- | ----- |
| `--json` | 输出一个 JSON 对象（见 3.5），与 `--raw` 互斥 |
| `--detach-after <DUR>` | 软阈值，默认 `15s`：到时仍未结束的命令转入后台，见 3.8。`off` 表示关闭 |
| `--timeout <DUR>` | 硬上限，从该命令实际启动时计时，转后台后继续有效；`0` 表示不限时。默认值见下 |
| `--max-chars <N>` | 单个目标的输出字符预算 |
| `--max-total-chars <N>` | 本次调用的总输出字符预算 |
| `-j <N>` | 最大并发数 |
| `--stdin` | 将 `ash` 的 stdin 传给命令，仅允许单个目标，并关闭自动转后台 |
| `--raw` | 关闭清洗、折叠与两级预算，多目标时仍按目录分组 |
| `--full` | 关闭与上次执行的比较，见 3.12 |

* **硬上限的默认值**：自动转后台开启时为 30 分钟（`ASH_JOB_TIMEOUT`），关闭时为 110 秒（`ASH_TIMEOUT`）。

* **时长**：所有时长都接受 `500ms`、`15s`、`2m`、`1h`，纯数字表示秒。

**输出格式**：

```
[api] #12 /repo/api exit=101 (3.2s)
...
[ash: lines 22-240 left out]
...
[ash] 2 error lines recognised, all shown. Full log: ash log 12

[web] #13 /repo/web exit=0 (1.1s)
...
[ash] 2 targets: 1 ok, 1 failed (api)
```

* 头部方括号内为别名；用 `-C` 指定时为目录名。`#12` 是会话内的执行编号，每个目标一个，见 3.12。**绝对路径始终显示**，不因重复而省略。

* 超时、信号终止与启动失败分别显示 `timeout`、`signal=<NAME>`、`spawn-error`，代替 `exit=<CODE>`。

* 末尾汇总仅在多目标时输出。只要有失败或转入后台的目标，就分别列出，先失败后后台，两者同时存在时缺一不可：

```
[ash] 4 targets: 1 ok, 1 failed (api), 2 in background (web, worker)
      Failed: `ash log 12`
      Wait:   `ash wait 13 14`
```

* 此时退出码是失败目标的退出码，而不是 `75`，因此后台任务以这段汇总为准。它优先于其他内容占用总预算，不会被截断。

* 命令的输出与汇总写入 stdout；`ash` 自身的错误写入 stderr（`--json` 时见 3.5）。

### 3.3 退出码

| 退出码 | 含义 |
| ----- | ----- |
| `0` | 所有目标成功 |
| 命令自身的退出码 | 单目标时原样返回；多目标时返回**按命令行顺序**的首个非 `0` 结果，与完成先后无关 |
| `75` | 没有失败，但有目标已转入后台或仍在运行（见 3.8）。既有失败又有后台任务时，返回失败的退出码，并在末尾列出后台任务 |
| `124` | 命令达到硬上限 |
| `125` | `ash` 自身出错：参数错误、不支持的语法、目录不存在、别名未绑定、会话过期、日志达到上限等 |
| `126` | 找到命令但无法执行 |
| `127` | 找不到命令 |
| `128 + N` | 命令被信号 N 终止（Unix） |

`ash eval` 的退出码见 3.9。

命令自身也可能返回 `75` 或 `124` 至 `127`。需要严格区分时，使用 `--json` 中的 `status` 字段。

### 3.4 输出清洗与折叠（Output Folding）

* **合并采集**：stdout 与 stderr 写入同一管道，按到达顺序合并，不单独优先 stderr。原因是 `pytest`、`cargo test` 等工具的失败详情写在 stdout，优先 stderr 会丢掉关键报错。

* **日志先落盘**：监管进程从命令启动起就把未清洗的原始字节流写入会话日志，`ash` 再从日志生成输出。每次执行的日志都保留，以 `ash log <N>` 读取。

* **未超出预算**：只处理 `\r` 覆盖（保留该行最终状态，`\r\n` 视为普通换行）并剥离 ANSI 序列，然后完整输出。

* **超出预算且失败、超时或被终止**：由 `ard` 的日志折叠（`ard::digest`）处理，规则与 `ard read FILE --log` 相同，`ash` 不另写一套：

  * 保留开头（约 10%）、末尾（约 25%）以及中间识别出的报错行，报错行带上属于它的上下文。

  * 放不下时，优先不重复的报错，从首尾两端轮流选取；其次是上下文；最后是只含 `failed` 一类字眼的疑似行。

  * 进度条只留最终状态，但被覆盖掉的报错仍会显示；连续相同的行合并为一行并注明次数。

  * 省略处标明行号范围，以及其中有多少已识别的报错。

* **识别不保证完整**：报错没有统一格式，可能漏认或误认。没有识别出报错时须写明“不代表成功”，并改为按约 1:4 保留开头与末尾，用满预算。完整日志是最终依据。

* **超出预算但成功**：保留末尾最多 20 行。其中若有识别出的报错行，注明数量，以便发现被脚本吞掉的失败。

* **单行过长**时按字符截断并标明，报错位于行内靠后处时显示其附近的部分。

* **预算计算**：以 Unicode 字符计，**包含**头部、省略标记与日志提示。任何情况下单目标输出不超过 `--max-chars`，总输出不超过 `--max-total-chars`。

* **总预算分配**：优先保证末尾汇总、每个目标的头部与日志提示，其次在失败目标间均分，剩余再分给成功目标。预算不足以列出所有头部时，优先列出失败目标，并注明未列出的数量。

* **日志上限**：单次执行的日志达到 1 GB 时终止该命令，状态为 `output_limit`，以 `125` 退出，避免失控的输出占满磁盘。

* **编码**：非法 UTF-8 字节在显示时替换为 `U+FFFD`，日志中保持原样。二进制输出不折叠，只注明大小。

### 3.5 JSON 输出

`--json` 时 stdout 只包含一个对象，成功与失败均是如此。外层结构与 `ard`、`aed` 相同，所有命令共用：

```json
{
  "schema": 1,
  "ok": false,
  "command": "run",
  "data": {
    "exit_code": 101,
    "results": [
      {
        "run": 12,
        "job": null,
        "slot": "api",
        "dir": "/repo/api",
        "status": "exited",
        "exit_code": 101,
        "signal": null,
        "duration_ms": 3204,
        "output": "...",
        "truncated": true,
        "omitted_lines": 412,
        "error_lines": 2,
        "error_lines_shown": 2,
        "log": "/tmp/ash-501/task-42/logs/12.log"
      }
    ]
  },
  "truncated": true,
  "next": ["ash", "log", "12:22-240"],
  "error": null
}
```

* **外层字段**始终全部存在，不适用时为 `null`。`ok` 仅在退出码为 `0` 时为 `true`；`next` 为可继续读取的命令参数数组，有任务转入后台时为 `ash wait` 及其全部编号，即使同时有失败的目标，失败见各结果；否则只有一个结果被截断时给出，多个时为 `null`，改用各结果中的 `run`。同一 `schema` 版本内只增加字段。

* **命令失败**不是 `ash` 的错误：此时 `ok` 为 `false`，`error` 为 `null`，详情见 `data`。

* **`ash` 自身出错**时，`error` 为含 `code` 与 `message` 的对象，`data` 为 `null`，进程以 `125` 退出。`code` 为 snake_case，参数错误与 `ard`、`aed` 同为 `usage`。

* `status` 取值：`exited`、`timeout`、`signaled`、`spawn_error`、`interrupted`、`output_limit`、`lost`、`detached`、`queued`。最后两者的 `job` 为任务名，`exit_code` 为 `null`。

* 命令行中被 `;` 掩盖的失败列在该结果的 `masked_failures` 中，没有时省略。

* **`ash eval`** 的 `data` 为 `{ exit_code, result, console, log, stopped }`：`result` 是返回值本身（不是序列化后的字符串），`console` 为收集的文本，`stopped` 列出结束时被终止的命令与后台进程。`result` 超出预算时为 `null`，外层 `truncated` 为 `true`，完整内容见 `log`；`console` 超出时截断。脚本出错或超时时 `data` 仍然给出，同时 `error.code` 为 `script_syntax`、`script_exception`、`script_result`、`script_memory` 或 `script_timeout`。

* 预算只计算 `output`、`result` 与 `console` 的内容，不计 JSON 结构与转义字符。

### 3.6 会话（`ash use` → `ash run` → `ash end`）

每次调用 `ash` 都是瞬时启动、瞬时退出的普通进程，多次调用之间通过一个小的状态文件共享上下文，没有常驻的交互式 Shell。

```sh
ash use ./api --env RUST_LOG=debug     # [ash] session=task-42 cwd=/workspace/api (env: +1)
ash run -- cargo test                  # 在 /workspace/api 中执行
ash use @web                           # 切换到已绑定的别名
ash use -                              # 切回上一个目录
ash end                                # [ash] session=task-42 ended (stopped 1 job, cleaned 3 logs)
```

**会话 ID**，按以下顺序确定：

1. `ash --session <ID> ...`。

2. `ASH_SESSION`。推荐由 Agent Runner 在每个任务开始时注入。

3. 自动生成：有 `CLAUDE_CODE_SESSION_ID` 时由它生成，否则由当前目录所在 Git worktree 的根目录生成（`<目录名>-<路径哈希>`），不在仓库中则用当前目录。查找方式为向上寻找 `.git`，不调用 `git`。

不使用固定的 `default`：会话保存着目录，多个 Agent 共用时，一个 Agent 的 `use` 会改变另一个 Agent 的 `run`。按 worktree 生成 ID 时，从另一个仓库调用 `ash` 会进入另一个会话，跨仓库工作应设置 `ASH_SESSION`。同一会话内的子 Agent 按共用会话处理，应各自设置 `ASH_SESSION`，或使用 `-C`。

ID 只允许字母、数字、`.`、`_`、`-`，且不得为 `.` 或 `..`，避免逃逸状态目录。

**`ash use <DIR | @SLOT | -> [--env KEY=VAL ...]`**

* 保存规范化后的绝对路径，输出一行确认。目录不存在或别名未绑定时，以 `125` 退出，会话不变。

* 只有 `ash use` 能改变会话目录。命令内部的 `cd` 随命令结束而失效。

* `use -` 与上一个目录互换，只记住一层。不带参数时等同于 `ash status`。

* `--env` 随目录一起生效，每次 `use` 整体替换，`use -` 一并恢复。用 `-C` 或 `-s` 指定目标时，会话的目录与 `--env` 都不参与。

* 环境变量优先级：命令前的 `KEY=VAL` > `use --env` > 别名的 `--env` > 继承的环境。

* 会话目录作用于 `ash run`、`ash start` 与 `ash eval`。同一轮中并行发出的多个调用不应依赖它，因为先后顺序不定，应使用 `-C` 或 `@<SLOT>`；这一点须写入 Skill。

**`ash end [--keep-logs]`**

* 终止本会话中仍在运行的所有命令，包括后台进程、已转入后台的命令与其他调用正在前台执行的命令，并列出名称。然后删除会话状态与日志。

* `--keep-logs` 保留失败命令的日志，并输出其所在目录。

* 会话不存在时视为成功。`end` 之后再执行 `run`，等同于从未 `use`。

**`ash status`**

```text
[ash] session=task-42 cwd=/workspace/api (env: RUST_LOG)
slots: api /workspace/api | web /workspace/web (env: PORT)
jobs:  api-srv #13 running 4m | web-build-91c0 #15 exited 0
runs:  #16 api exit=101 cargo test | #14 web exit=0 git status --short
```

* 显示会话 ID、目录、环境变量名、别名、后台任务与最近几次执行，供 Agent 在上下文被压缩后重新了解现状。每项一行，没有内容的省略，总长受字符预算限制。

* 环境变量只显示名称，不显示值，避免密钥进入 Agent 上下文。会话已过期时，显示原目录与恢复命令。

会话在首次使用时自动创建，因此没有“新建会话”的命令，Agent 也不需要保存 ID。

**过期回收**

* 超过 12 小时（`ASH_SESSION_TTL`）没有执行任何 `ash` 命令的会话，自动按 `ash end` 处理，其后台进程一并停止。需要更久的服务应调大该值，或设为 `off`。

* 由任意 `ash` 命令顺带触发，每 10 分钟最多扫描一次，只比较修改时间；实际清理交给独立进程，不拖慢当前命令。发送信号前须校验进程启动时间，见 3.8。

* 回收后留下一个小标记，记录原目录与停止了哪些进程。此后首个依赖会话目录的命令以 `125` 退出，说明会话已过期，并给出可直接运行的 `ash use <原目录>`，不改用当前目录悄悄执行。标记在 `use`、`end` 或 7 天后清除。

* 自研 Agent Runner 应在对话结束或中断时执行一次 `ASH_SESSION=<ID> ash end`，写入 README。

**状态文件**：`<系统临时目录>/ash-<UID>/<SESSION>/session.json`（Windows 使用用户自己的临时目录）

```json
{
  "schema": 1,
  "session_id": "task-42",
  "cwd": "/workspace/api",
  "cwd_slot": null,
  "env": { "RUST_LOG": "debug" },
  "prev": { "cwd": "/workspace/web", "cwd_slot": "web", "env": {} },
  "slots": { "web": { "dir": "/workspace/web", "env": {} } },
  "next_run": 14,
  "jobs": {
    "api-srv": {
      "run": 13,
      "kind": "start",
      "cwd": "/workspace/api",
      "supervisor": { "pid": 48209, "start_time": 1766640000 },
      "pgids": [48210]
    }
  },
  "updated_at": 1766640120
}
```

* 目录权限为 `0700`，文件为 `0600`。使用前须确认目录属于当前用户且不是符号链接，否则以 `125` 退出。每次执行的记录与日志另存为单独的文件，不写入 `session.json`。

* **并发安全**：修改须加文件锁，并以“写临时文件后重命名”的方式替换。

* 环境变量的值以明文保存，任何输出都只显示名称。命令行中的 `KEY=VAL` 同样会随执行记录保存，文档须提示不要在其中写长期密钥。

* **日志保留**：每次运行时顺带删除 7 天前的日志；仍在运行的除外。

### 3.7 命名工作区（Named Slots）

当 Agent 需要在多个目录间高频切换，或对多个目录同时执行命令时使用：

* **`ash bind <NAME> <DIR> [--env KEY=VAL ...] [--force]`**：将目录与可选环境变量绑定为短别名，保存规范化后的绝对路径。

  * 名称须匹配 `[a-z0-9][a-z0-9_-]*`；`all` 为保留字。

  * 内容完全相同的重复绑定视为成功；同名但内容不同则以 `125` 退出并显示现有绑定，须用 `--force` 覆盖。

  * `VAL` 按字面保存，不做变量展开。Python venv 示例：`--env "PATH=$PWD/api/.venv/bin:$PATH"`，由外层 Shell 在绑定时展开。

* **`ash unbind <NAME>`**：解绑。

* **`ash @<NAME> [OPTIONS] <命令>`**：等价于 `ash run -s <NAME> ...`，命令的三种写法见 3.1。

* **`ash @all ...`**：等价于 `ash run --all ...`。没有任何绑定时以 `125` 退出。

* **PowerShell**：`@api` 会被解析为 splatting 语法，文档须注明应加引号（`ash '@api' ...`）或使用 `-s api`。

### 3.8 后台执行（自动转后台与 `ash start` / `wait` / `stop`）

解决两类问题：长命令要么被超时杀掉、前功尽弃，要么让 Agent 一直等待；多目录联调时“起服务 + 跑测试”互相阻塞。

**监管进程**

每次 `ash run`、`ash start` 或 `ash eval` 都启动一个脱离终端的监管进程（同一二进制的隐藏子命令，Unix `setsid`，Windows `CREATE_NEW_PROCESS_GROUP`）。命令从第 0 毫秒起就由它启动，因此转后台时没有交接，命令毫无感知。

* 监管进程负责：解析后的命令行逐条执行、并发排队、把输出管道写入日志、执行硬上限、记录退出码，在 Windows 上持有 Job Object。一次调用只有一个，其中所有命令结束后即退出，没有全局常驻服务。

* `ash` 与它保持一条连接，按下面的协议通信。

* 输出经由监管进程的管道写入日志，而不是让命令直接写日志文件。否则脚本中常见的 `echo x > /dev/stderr` 会重新打开并清空日志（已在 Linux 上实测）。

**连接协议**

Unix 用匿名管道或 Socket 对，Windows 用管道，帧的格式与含义相同。

| 帧 | 方向 | 含义 |
| ----- | ----- | ----- |
| `STARTED` | 监管进程 → `ash` | 每启动一个进程组就发送一次，附 PID、启动时间与进程组 |
| `DETACH` | `ash` → 监管进程 | 到达软阈值，请求转后台 |
| `CANCEL` | `ash` → 监管进程 | `ash` 收到终止信号，请求终止全部命令 |
| `DETACHED` | 监管进程 → `ash` | 已转后台，附每个目标当时的状态 |
| `DONE` | 监管进程 → `ash` | 全部结束，附每个目标的结果 |

* **`DONE` 的时机**：输出管道已读完、日志已写完、退出记录已原子落盘之后才发送。收到 `DONE` 时，日志与退出码必然完整。

* **由监管进程裁定**：每次调用以 `DONE` 或 `DETACHED` 之一告终，且只有一个。命令恰在 `DETACH` 到达前结束时，监管进程回复 `DONE`，`ash` 按正常结束返回。`ash` 发出 `DETACH` 后必须等到回复，不得自行以 `75` 退出。

* **连接断开**：监管进程在收到 `DETACH` 或发出 `DONE` 之后，对方断开属于正常；此前断开（如 `ash` 被 SIGKILL）属于异常，立即终止全部命令。`ash` 在 `DONE` 之后退出或崩溃，不影响已落盘的结果。

* **监管进程异常退出**：`ash` 读到连接关闭而没有收到 `DONE` 或 `DETACHED` 时，按 `STARTED` 中的进程组终止剩余进程（先核对启动时间），状态记为 `lost`，以 `125` 退出，并给出已写入的日志。连接未断但 5 秒内没有回复 `DETACH` 或 `CANCEL` 时，同样处理。

* 连接的句柄不得被子进程继承，否则断开无法被察觉。

原型实测（Linux）：以 55 毫秒为软阈值，执行 3,000 次时长在 30 至 70 毫秒之间的命令，约各半正常结束与转入后台，退出码与日志全部正确。

**输出采集**

监管进程以同一个接口提供两种模式，从 Phase 1 起就都实现：

| 模式 | 用于 | 做法 |
| ----- | ----- | ----- |
| 合并 | `ash run`、`ash start` | stdout 与 stderr 共用一条管道，原样写入日志，两者的先后顺序准确 |
| 分流 | `ash eval` 中的 `ash.run` | 两条管道分别采集，同时以行为单位写入同一份合并日志 |

* 分流模式下，每个流自身的内容与顺序完整，但两个流之间的先后只是近似。`ash log` 对两种模式的用法相同，分流的日志注明这一点。

**自动转后台**

```text
$ ash run -C ./api --detach-after 15s -- cargo build --release
[api] #12 /workspace/api DETACHED -> job: api-build-7f3a (running 15.0s)
   Compiling serde v1.0.215
   Compiling tokio v1.42.0
   ...
[ash] Command still running in background.
      Logs: `ash log api-build-7f3a --tail 30`
      Wait: `ash wait api-build-7f3a --timeout 60s`
      Stop: `ash stop api-build-7f3a`
```

* 软阈值从**本次调用开始**计时。到时已结束的目标正常输出结果，仍在运行与排队的目标全部转入后台，显示已有输出的末尾最多 20 行。因此无论多少目标，调用都在约 15 秒后返回，低于宿主的命令超时。排队的目标继续由监管进程按 `-j` 依次执行，标为 `queued`。

* **退出码**：没有失败、但有目标转入后台时为 `75`，因此 `ash run ... && 下一步` 不会提前继续。已有目标失败时，返回该失败的退出码，并按 3.2 同时列出失败与后台任务。

* **硬上限**到时仍会终止命令，默认 30 分钟，见 3.2。

* **任务名**由别名或目录名、子命令名与 4 位随机十六进制组成，如 `api-build-7f3a`，与 `ash start` 的名称共用命名空间，重复时重新生成。它与执行编号指向同一条记录，因此 `ash wait 12` 与 `ash wait api-build-7f3a` 相同。

* 同一会话中，同一目录已有相同命令在后台运行时，在输出中注明其编号，但不阻止执行。

* **已知边界**：有的宿主会在调用结束时终止整个进程树，此时后台任务显示为 `lost`。Windows 上应尝试脱离宿主的 Job Object，不允许时同样如此。

**`ash start <NAME> [-C <DIR> | -s <SLOT>] <命令>`**：从一开始就在后台运行，用于开发服务器这类不会自行结束的命令，没有硬上限。命令的三种写法见 3.1。确认命令已启动或启动失败后返回。

* 同名任务仍在运行时以 `125` 退出；已结束时可以重用名称，此后该名称指向最新的一次。

* `--wait-port <PORT>`：等待该端口可连接。启动前端口已被占用则直接报错，避免误判就绪。

* `--wait-pattern <REGEX>`：等待日志中出现匹配内容。

* `--wait-timeout <DUR>`：等待上限，默认 `30s`。到时以 `75` 退出，进程**继续运行**，并输出日志末尾与停止命令。

* 等待期间进程退出，则立即返回失败与日志末尾。

**`ash wait <N | NAME>... [--timeout <DUR>]`**：等待任务结束，输出与退出码和直接执行该命令相同。

* 等待上限默认 `110s`；到时任务继续运行，以 `75` 退出，显示最新输出与同样的提示。`75` 表示仍在运行，`124` 表示任务自身达到硬上限。

* 给出多个任务时，退出码规则同多目标的 `run`。

**`ash stop <N | NAME>... [--grace <DUR>]`**、**`ash stop --all`**

* Unix 上向进程组发送 SIGTERM，宽限期（默认 `5s`）后发送 SIGKILL；Windows 上先发送 CTRL_BREAK，再终止 Job Object。重复停止已结束的任务视为成功。

* `--all` 停止本会话的全部任务，但保留会话与日志；连同会话一起结束使用 `ash end`。

**共同规则**

* **编号与名称通用**：`log`、`wait`、`stop`、`again` 与 `status` 都接受两者。纯数字一律视为编号，因此名称至少含一个字母，其余规则与别名相同。

* `wait` 与 `stop` 不带参数时不执行任何操作，以 `125` 退出，并列出正在运行的任务与可直接运行的命令，避免误停。

* **`ash status <N | NAME>`** 显示单个任务的状态、PID、目录、命令与运行时长。状态包括 `queued`、`running`、`exited`（含退出码）、`timeout`、`stopped`（由 `ash` 停止）、`lost`（监管进程消失，结果未知）。已结束的任务随日志一同保留。

* `ash start` 的日志达到 50 MB 时轮转，保留一份旧日志。

* **防止误杀**：元数据同时记录 PID 与进程启动时间，发送信号前两者须均匹配，避免 PID 被复用后误杀无关进程。

### 3.9 `ash eval`（Code Mode / 嵌入式 JS 脚本执行）

将多轮“执行 → 判断 → 过滤 → 聚合”压缩为单次调用，只在脚本结束时将提炼后的结果返回给 Agent。

`ash eval [-C <DIR> | -s <SLOT>] [OPTIONS] (<CODE> | -f <FILE> | -)`

```sh
ash eval - <<'EOF'
const results = await Promise.all(ash.slots().map(async ({ name }) => {
  const r = await ash.run(['git', 'status', '--porcelain'], { slot: name });
  return { name, code: r.code, changed: r.stdout.split('\n').filter(Boolean) };
}));
return results.filter(r => r.code !== 0 || r.changed.length > 0);
EOF
```

**输入方式**

* 支持行内代码（`ash eval '<CODE>'`）、脚本文件（`-f script.js`）与标准输入（`-`），三者必须且只能给出一种。

* 推荐带引号的 heredoc（`<<'EOF'`）。行内代码若用双引号，其中的 `$` 与反引号会被外层 Shell 先行展开。没有 heredoc 的环境使用 `-f`；PowerShell 也可用 `@'...'@ | ash eval -`。

* **顶层异步包装**：引擎自动将脚本包裹在 `(async () => { ... })()` 中，可直接在顶层使用 `await`、`Promise.all` 与 `return`。报错的行号须与用户脚本的行号一致。

**选项**：支持 `--json`、`--timeout`、`--max-chars`、`--raw` 与 `-j`，优先级与默认值同 3.11。`-C` / `-s` 指定脚本内命令的默认目录，只能给出一个；省略时按 3.2 的规则确定。脚本本身不会转入后台。

**Host API**（全局对象 `ash`）

| 接口 | 说明 |
| ----- | ----- |
| `await ash.run(cmd, opts?)` | 异步执行命令。`opts`：`{ slot, cwd, env, timeoutMs, detachAfterMs }`。返回 `{ code, stdout, stderr, durationMs, slot, logPath }`，另有 `dir`、`status`、`signal`、`truncated`、`run`、`jobId`（转入后台时的任务名） |
| `ash.slots()` | 同步返回当前会话的所有绑定：`[{ name, dir, envNames }]`。与 `ash status` 相同，不含环境变量的值 |
| `await ash.start(name, cmd, opts?)` | 启动后台任务。`opts`：`{ slot, cwd, env, waitPort, waitPattern, waitTimeoutMs, keep }`，等待条件的含义同 3.8。返回 `{ name, run, pid, status, dir, logPath }` |
| `await ash.wait(job, opts?)` | 等待任务结束，返回值与 `ash.run` 相同。`opts`：`{ timeoutMs }`，到时 `status` 为 `"running"`，`code` 为 `null` |
| `await ash.stop(job)` | 停止后台任务，规则同 3.8 |
| `await ash.status(job?)` | 给出 `job` 时返回单个任务，不存在则为 `null`；省略时返回所有任务的数组 |
| `await ash.log(job, tail?)` | 以字符串返回日志，`tail` 为末尾行数 |

`job` 为任务名或执行编号，含义同 3.8。

* **命令形式**：由类型决定，与 3.1 的两种写法对应。数组按 argv 直接执行，即使只有一个元素；字符串按命令行解析，如 `'cargo test 2>&1 | tail -50'`；经过系统 Shell 须写成 `{ shell: '...' }`。

* **目标目录**：以 `slot` 或 `cwd` 指定，两者互斥；都省略时使用脚本的默认目录。相对路径以调用 `ash` 时的目录为基准。环境变量优先级：命令前的 `KEY=VAL` > `opts.env` > 默认目录或别名自带的环境变量 > 继承的环境。

* **转后台**：只有传入 `detachAfterMs` 时才会发生，因为脚本通常需要结果。到时返回 `{ status: "detached", jobId: "...", code: null }`，脚本可以继续做别的事，或以 `await ash.wait(jobId)` 等待。

* **何时返回，何时抛出**：命令非 `0` 退出、超时、被信号终止、找不到或无法执行时均**正常返回**，`code` 按 3.3 取值，`status` 按 3.5 取值。只有调用本身有误时才抛出：参数类型不对、命令行语法不支持、别名未绑定、目录不存在等。`ash.start` 启动失败、端口被占用、提前退出或等待超时时抛出，异常带有 `code` 与 `logPath`。

* **输出采集**：`stdout` 与 `stderr` 经由两条管道分别采集，因此与 3.4 的合并采集不同，两者之间的先后顺序无法保证。内容只剥离 ANSI 序列并处理 `\r` 覆盖，不经过 3.4 的折叠与报错识别。命令的 stdin 同样默认关闭。每个流最多返回 1 MB，超出时保留末尾，并将 `truncated` 置为 `true`。

* **命令日志**：脚本内每条命令同样有执行编号与合并日志（见 3.8 的分流模式），`logPath` 始终有效。脚本过滤掉的内容因此仍可查阅，不必重跑。

* **并发**：`Promise.all` 发起的命令同样受 `-j` / `ASH_CONCURRENCY` 约束，超出的排队等待。后台进程不占名额。

**超时**

* `--timeout`（默认取 `ASH_TIMEOUT`）是整个脚本的墙钟时间，含排队时间。`timeoutMs` 只约束单条命令，从其实际启动时计时，省略则仅受脚本剩余时间约束。已转入后台的命令不再受脚本超时约束，改用 30 分钟的硬上限（`ASH_JOB_TIMEOUT`）。先到者生效：命令超时只使该命令返回 `code: 124`，脚本超时则终止整个脚本。

* 脚本超时须由两处共同保证：QuickJS 的中断回调处理 `while(true){}` 这类持续占用 CPU 的代码；`tokio` 计时器处理正在 `await` 的脚本，此时没有 JS 在执行，中断回调不会触发。

* 既没有待执行的 JS 任务，也没有进行中的宿主操作，而脚本仍未结束时（如 `await new Promise(() => {})`），立即报错，不等到超时。

**结束与清理**

* 脚本以任何方式结束时，仍在运行或排队的命令（如遗漏了 `await`）一律终止或取消，并在提示中列出。

* 由本脚本以 `ash.start` 启动的后台进程在脚本结束时自动停止；以 `keep: true` 启动的除外。已按 `detachAfterMs` 转入后台的命令继续运行，并在提示中列出任务名。清理由监管进程完成，不依赖 JS 的 `finally`，因为脚本被中断或内存超限时 `finally` 不会执行。脚本启动前已在运行的后台进程不受影响。

**输出与预算**

* `return` 的值经 `JSON.stringify` 序列化后写入 stdout。没有返回值（或返回 `undefined`、函数）时，改为输出收集到的 `console.log` 内容。`console` 的其他方法一并收集。

* 有返回值时，`console` 内容不写入 stdout，而是落盘并提示行数与路径；`--json` 时见 `data.console`。

* 循环引用、`BigInt` 等无法序列化的返回值视为脚本出错，不静默替换。

* `ash` 自身的提示全部写入 stderr，使 stdout 只含结果。

* 结果与提示合计受 `--max-chars` 约束。超出时完整结果落盘，stdout 保留开头部分，并提示路径。被截断的 JSON 不再是合法 JSON，提示中须说明。`--raw` 只取消这一限制。

**退出码**

| 退出码 | 含义 |
| ----- | ----- |
| `0` | 脚本正常结束。脚本内命令的失败**不影响**退出码，由脚本自行判断；需要以失败结束时使用 `throw` |
| `1` | 脚本出错：语法错误、未捕获的异常、未处理的 Promise 拒绝、无法序列化的返回值、内存超限 |
| `124` | 脚本超时 |
| `125` | `ash` 自身出错：未给出脚本、文件不存在、`-s` 未绑定、会话过期等 |

脚本出错或超时时，错误信息与行号写入 stderr，已收集的 `console` 内容照常写入 stdout。

**隔离与资源护栏**

* 默认**不暴露** `fs`、`net`、`child_process` 等 Node.js 模块，也没有 `require`、`import`、`fetch` 与 `setTimeout`。所有外部能力均通过 `ash.*` 受控注入。

* 这种隔离用于让脚本行为可控，**不是安全边界**：`ash.run` 可以执行任何命令，与第 1 节“不是沙箱”一致。不可信的脚本不应交给 `ash eval` 执行。

* JS 堆内存上限由 `ASH_JS_MEM_MB` 控制，默认 `64` MB。超限时脚本立即终止，不保证 `catch` 能捕获。该上限不含 `ash` 自身与子进程的内存。

### 3.10 帮助信息

`ash` 与 `ard`、`aed` 同为面向 Agent 的工具，帮助信息采用同一设计：**只写给 Agent 看，不另设面向人的格式**。给人看的说明只放在 README。

| 命令 | 输出 |
| ----- | ----- |
| `ash --help`、`ash -h`、`ash help`、`ash skills` | `ash` 的总 Skill |
| `ash skills run`、`ash run --help`、`ash help run` | 单个命令的完整 Skill，含所有选项 |
| `ash skills run --json` | 同样的文本，位于 `data.text`，命令名位于 `data.topic` |

* **格式**：每份都是完整的 `SKILL.md`，符合 [Agent Skills 规范](https://agentskills.io/specification)，带 `name` 与 `description` 的 frontmatter。总 Skill 名为 `ash`，其余为 `ash-<COMMAND>`。`description` 说明做什么、何时使用（含 `Use it ...`）。语言与 `ard`、`aed` 一样用英文。

* **总 Skill**：不超过 4,500 字符，开头即是可直接运行的示例，随后说明何时用哪个命令、输出被截断后如何继续、各退出码的含义，并指向 `ash skills <COMMAND>`。因此只需保存这一份。

* **命令 Skill**：`run`、`log`、`again`、`use`、`end`、`status`、`start`、`wait`、`stop`、`bind`、`unbind`、`eval` 各一份，每份不超过 8,000 字符。`eval` 的一份包含完整的 Host API；命令行语法、转后台后的做法、`@<SLOT>` 与 `@all` 在 `run` 中说明，`ash @api --help` 输出 `run` 的 Skill。

* **选项列表由 `clap` 定义生成**，不手写，避免与实现不一致。

* **随版本发布**：Skill 只写当前版本已实现的命令，后续阶段的命令随其阶段加入。

* **归属**：命令之后的 `--help` 属于被执行的命令。`ash run -C api -- cargo --help` 与省略 `--` 的 `ash run -C api cargo --help` 都原样传给 `cargo`。

* **无参数调用**：总 Skill 写入 stderr，以 `125` 退出。

* **纠正猜错的写法**：能推断意图时，报错中给出可直接运行的完整命令。例如 `ash cargo test` 提示 `ash run -- cargo test`，`ash skills rnu` 提示 `ash skills run`。常见的猜测须覆盖下表，并保留用户给出的参数。只提示，不代为执行。

  | 猜测 | 提示 |
  | ----- | ----- |
  | `ash cd`、`enter`、`entry` | `ash use <DIR>` |
  | `ash exit`、`quit`、`close`、`clean` | `ash end` |
  | `ash list`、`ls`、`ps`、`jobs` | `ash status` |
  | `ash logs`、`tail` | `ash log <N>` |
  | `ash kill` | `ash stop <N>` |
  | `ash exec`、`ash bg`、`ash rerun` | `ash run`、`ash start`、`ash again` |
  | `ash daemon start`、`logs`、`wait`、`status`、`stop` | 去掉 `daemon`，`logs` 改为 `log` |
  | `ash sessions new`、`ash new` | 会话自动创建，直接执行 `ash use <DIR>` 或 `ash run` |

* 以 `ash -c ...` 或 `ash script.sh` 的形式调用时，以 `125` 退出，并提示这是 aglet 的 `ash`，不是 Almquist Shell。

**保存与接入**（写入 README）：

```sh
mkdir -p ~/.claude/skills/ash
ash --help > ~/.claude/skills/ash/SKILL.md
```

供写入 `AGENTS.md` / `CLAUDE.md` 的片段须带示例。`aed` 的试用表明，只告知工具存在时，Agent 大多仍沿用原来的做法。各阶段只写入已实现的命令，完整版如下：

````text
Run commands with `ash`, not `cd dir && ...`. Long output is folded around the
errors it recognises, and the exit code is that of the command. Quote a command that has `&&`, `|` or `>`.

  ash use ./api
  ash run 'npm ci && npm test'
  ash run -C api -C web -- git status --short

Exit code 75 means that it still runs in the background: use the `ash wait` command
that is printed. Run `ash end` when the task is done, and `ash --help` once to learn the rest.
````

### 3.11 环境变量

优先级：**CLI 参数 > 环境变量 > 默认值**。

| 环境变量 | 默认值 | 说明 |
| ----- | ----- | ----- |
| `ASH_SESSION` | 自动生成，见 3.6 | 会话 ID，隔离目录、别名、后台任务与日志 |
| `ASH_SESSION_TTL` | `12h` | 会话多久没有活动后自动回收，`off` 表示不回收 |
| `ASH_DETACH_AFTER` | `15s` | 命令多久未结束时转入后台，`off` 表示关闭 |
| `ASH_JOB_TIMEOUT` | `30m` | 自动转后台开启时的硬上限，`0` 表示不限时 |
| `ASH_TIMEOUT` | `110s` | 自动转后台关闭时的硬上限，以及 JS 脚本的默认超时时间，`0` 表示不限时 |
| `ASH_MAX_CHARS` | `8000` | 单个目标或单个脚本的输出字符预算 |
| `ASH_MAX_TOTAL_CHARS` | `24000` | 单次调用的总输出字符预算 |
| `ASH_CONCURRENCY` | `4` | 多目标执行与脚本内 `ash.run` 的默认最大并发数 |
| `ASH_DIFF` | `on` | 是否输出变化报告（见 3.12），`off` 表示关闭 |
| `ASH_JS_MEM_MB` | `64` | `ash eval` 的 JS 堆内存上限（MB） |

### 3.12 重复执行与变化报告

Agent 在一轮中会反复执行同一条命令，重复的输出占用大量 Token。

**执行编号**：会话内每次执行的每个目标都有一个递增编号，显示在头部（`#12`）。编号在加锁时分配，并发调用不会重复；`end` 后重新开始。

* **`ash log [N | NAME][:<START>-<END>] [--tail N]`**：读取一次执行的日志，已结束的与仍在运行的都用它。已结束的默认按 3.4 折叠，仍在运行的默认显示末尾 20 行；`--tail` 与行号范围只输出对应的行。省略编号时为本会话最近一次执行。受字符预算限制，未完时给出下一条命令。`--raw` 原样输出。

* **`ash again [N | NAME]`**：以相同的命令、目录与选项再次执行，由 `ash start` 启动的仍以同名在后台启动，可另加执行类选项。省略编号时为本会话最近一次执行，头部注明重复的是哪条命令。环境变量按当前的会话与别名重新取值；别名已改绑到其他目录时报错。`ash` 无法判断命令是否适合重复执行，Skill 中须说明。

**变化报告**：命令再次失败时，只详细显示与上次不同之处。

```text
[api] #14 /repo/api exit=101 (9.9s)
[ash] same command as #12: 1 new, 2 unchanged, 1 not seen this time; 320 lines
new:
  test parse_header ... FAILED
  thread 'parse_header' panicked at src/a.rs:40:5:
  assertion `left == right` failed
unchanged since #12, first line of each:
  test read_block ... FAILED
  test write_block ... FAILED
not seen this time (fixed, or not reached):
  test open_file ... FAILED
[ash] full log: ash log 14
```

* **原则：报告必须单独可用。** `ash` 无法知道读者是否还看得到之前的输出，上下文可能已被压缩，会话也可能由多个 Agent 共用。因此目录、退出码、各类数量、每处剩余报错的一行，以及读取完整日志的命令，始终都在。

* **适用条件**，须同时满足，否则按 3.4 正常输出：

  * 命令（argv 或命令行）、目录与显式设置的环境变量都相同；

  * 本次与上次都自行退出且失败。超时、被终止与尚未结束的执行不参与比较；

  * 两份完整日志中都识别出报错，且报错没有多到无法全部保存；

  * 报告比正常输出短。

* **比较单位是一处失败**，即一条报错行、属于它的上下文，以及紧接其后的报错行，而不是单独的行。比较基于完整日志，不是折叠后的文本。

* **匹配**只忽略行号、耗时、内存地址、线程号与临时路径，不考虑先后顺序；其他任何差异，包括断言中的数值，都视为新的报错并完整显示。

* 不再出现的报错写作“not seen this time (fixed, or not reached)”，不声称已修复，因为构建可能提前中止。

* 命令成功时不做变化报告：`git status`、`git diff` 这类命令的输出本身就是结果。

* `--full` 或 `ASH_DIFF=off` 关闭比较。`--json` 与 `ash eval` 始终返回完整结果，不做比较。

**实测**：在 `ard` 0.7.0 中引入两处错误，连续运行 `cargo test --no-fail-fast`（5 个测试目标）5 次，第 2 次之后修复一处。以 8,000 字符预算折叠，共输出 35,134 字符；第 2 至 5 次改用变化报告的原型后为 14,392 字符，减少 59%，且每次报告都包含当次所有失败的测试名。逐行比较的原型则没有节省，因此以一处失败为单位。

## 4. 非功能需求

1. **极致性能与低开销**：`ash` 自身调度开销 `< 10ms`（Release 构建，单目标，不含子进程自身耗时与折叠）。监管进程的原型实测约增加 1.6ms。折叠只在输出超出预算时发生，原型实测 120 KB 日志约 5 至 20ms，86 MB 约 1 秒。以上原型只在 Linux 上验证过，macOS 与 Windows 须在 CI 中测量。嵌入式 JS 引擎冷启动 `< 5ms`，且只在 `ash eval` 时加载。日志以流式处理，内存占用不随输出总量增长。

2. **进程树清理**：

   * 前台命令或 JS 脚本超时，或 `ash` 收到 SIGINT / SIGTERM / SIGHUP 时，终止整个子进程组，脚本则终止其启动的所有进程组（Unix `setpgid` + `killpg`，先 SIGTERM，2 秒后 SIGKILL；Windows Job Object），并输出已采集的内容。

   * 主命令已退出但组内仍有进程占用输出管道时，最多再等待 500ms，随后终止剩余进程并返回，避免无限等待。

   * `ash` 自身被 SIGKILL 时，由监管进程完成清理。

   * 管道中的进程共用一个进程组；命令行依次产生的多个进程组由监管进程一并记录与终止。

   * **已知边界**：自行调用 `setsid` 脱离进程组的后代进程，在 Unix 上不保证能清理；命令转入后台后，监管进程自身被 SIGKILL 时同样不保证（Windows 上由 Job Object 随句柄关闭而终止）。文档须如实说明。

3. **跨平台兼容性**：统一处理 Unix 与 Windows 的路径及换行符；行为差异仅限 3.1、3.8、3.9 与本节中列出的部分。

4. **名称冲突处理**：

   * Alpine Linux / BusyBox 自带的 `ash` 是 Almquist Shell。只要本工具所在目录在 `PATH` 中靠前，即使没有覆盖 `/bin/ash`，也会遮蔽系统命令。

   * 安装脚本发现系统已有其他 `ash` 时，安装到 `~/.aglet/bin/ash` 且不修改 `PATH`，提示以完整路径调用。任何情况下都不得写入 `/bin`。

   * crates.io 上的 `ash` 已被 Vulkan 绑定库占用。如需发布，包名使用 `aglet-ash`，二进制名仍为 `ash`；但前提是 `ard` 先发布到 crates.io，因为发布的包不能依赖子模块。预编译二进制的分发不受影响。

## 5. 技术架构与核心依赖

独立仓库，采用 **Library (`src/lib.rs`) + Binary (`src/main.rs`)** 架构：

```
ash/
├── Cargo.toml
├── vendor/ard        # 子模块，与 aed 的做法相同
└── src/
    ├── lib.rs        # 调度引擎与统一结果数据结构
    ├── main.rs       # clap CLI 入口（含 @slot 语法糖预处理，以及区分有无 `--`）
    ├── session.rs    # 会话 ID、状态文件、文件锁、use / end / status / bind 与过期回收
    ├── cmdline.rs    # 命令行解析，不支持的语法给出改写建议
    ├── supervisor.rs # 监管进程：执行命令行、排队、硬上限
    ├── protocol.rs   # ash 与监管进程的连接、帧与断开处理
    ├── capture.rs    # 输出采集：合并与分流两种模式
    ├── process.rs    # 进程组 / Job Object、进程身份校验
    ├── fold.rs       # 调用 ard 折叠日志、预算分配
    ├── rerun.rs      # 变化报告与 again
    ├── output.rs     # 文本与 JSON 输出
    ├── jobs.rs       # start / wait / stop / log，就绪等待与日志轮转
    ├── eval.rs       # 嵌入式 JS 引擎（Code Mode）、Host API 绑定、超时与内存中断
    ├── skills.rs     # 帮助信息：填入由 clap 生成的选项列表
    └── skills/       # 每个命令一份 SKILL.md 模板
```

**核心 Crates**：

* CLI 解析：`clap` (v4)

* 异步并发与超时：`tokio`（`process`、`time`、`sync`、`signal`、`io-util`、`rt`）

* 序列化：`serde`, `serde_json`

* 日志折叠：`ard`，以子模块 `vendor/ard` 引入并固定提交，设 `default-features = false`，不含 PDF 与各语言语法。原型实测二进制约增加 0.6 MB。`ard::digest::read_file` 现已公开，流式读取，无需先改动 `ard`；若 `ard` 提供直接读取折叠结果各行的接口，可省去经由 JSON 的转换。升级 `ard` 时须重跑第 7 节第 10、11 项

* ANSI 清洗：`strip-ansi-escapes`，用于未超出预算的输出与 `ash.run` 的返回内容（`\r` 覆盖须在调用它之前自行处理）

* 命令行解析：自行实现，范围见 3.1

* 平台接口：`rustix` 或 `nix`（Unix）、`windows-sys`（Windows）

* 就绪匹配：`regex`

* 嵌入式 JS 引擎：`rquickjs`（Phase 5；QuickJS-NG，增量约 1–2 MB，原生支持 `async/await`、内存上限与超时中断；备选纯 Rust 方案 `boa_engine`）。与 `ard` 依赖的 `tree-sitter` 一样，编译时需要 C 编译器，用户使用时不需要

## 6. 里程碑规划 (Roadmap)

每个阶段都可独立发布使用。监管进程从 Phase 1 起就是 `ash run` 的底层，后续阶段在其上增加功能，不需要重写。

### Phase 1 — 执行命令 (v0.1.0)

范围：3.1 至 3.5、3.10，以及 `ash log`。此阶段目标由 `-C` 或当前目录给出，自动转后台尚未提供，硬上限为 110 秒。

* [ ] 实现监管进程、3.8 的连接协议与两种输出采集模式、进程组清理、超时与 stdin 默认关闭。

* [ ] 实现 `ash run` 的三种命令写法，含命令行解析器、管道与重定向。

* [ ] 实现单目录与多目录并发、分组输出、退出码约定与 `--json`。

* [ ] 接入 `ard` 的日志折叠，实现两级预算与日志落盘。

* [ ] 实现会话 ID、状态目录、执行编号、`ash log` 与日志保留。

* [ ] 实现 `ash --help`、`ash skills` 与 `ash help`，覆盖本阶段的所有命令；README 含保存方法与 `AGENTS.md` 片段。

* [ ] 在 Linux、macOS、Windows 的 CI 上运行单元测试与集成测试，覆盖第 7 节 Phase 1 各项。

### Phase 2 — 会话 (v0.2.0)

* [ ] 实现 `ash use` / `end`、`--session` 与过期回收。

* [ ] 实现 `ash status` 与 `ash bind` / `unbind`，以及 `-s`、`--all`、`@<slot>`、`@all`。

* [ ] 增加相应的 Skill，README 加入 Runner 钩子；覆盖第 7 节 Phase 2 各项。

### Phase 3 — 后台执行 (v0.3.0)

* [ ] 实现 `--detach-after`，默认开启。

* [ ] 实现 `ash start` / `wait` / `stop` 与 `ash status <N>`，以及 `--wait-port`、`--wait-pattern` 与 `--wait-timeout`。

* [ ] `ash end` 与过期回收纳入后台任务。

* [ ] 增加 `start`、`wait`、`stop` 的 Skill；覆盖第 7 节 Phase 3 各项。

### Phase 4 — 重复执行 (v0.4.0)

* [ ] 实现变化报告与 `ash again`。

* [ ] 增加 `again` 的 Skill；覆盖第 7 节 Phase 4 各项。

### Phase 5 — Code Mode / JS 脚本支持 (v0.5.0)

* [ ] 集成 `rquickjs`，实现 `ash eval`（行内代码、文件与 stdin heredoc）及顶层 `async/await` 包装。

* [ ] 绑定 3.9 列出的 Host API，实现 `console` 收集与返回值序列化。

* [ ] 实现内存上限（`ASH_JS_MEM_MB`）、两种场景下的脚本超时、结束时清理与返回值预算截断。

* [ ] 增加 `eval` 的 Skill；覆盖第 7 节 Phase 5 各项。

### Phase 6 — 分发与生态 (v0.6.0)

* [ ] 配置 GitHub Actions (`cargo-dist`) 自动构建 macOS / Linux / Windows 三端二进制。

* [ ] 接入 `aglet-dev/homebrew-tap` 与 `aglet.dev/install/ash.sh` 一键安装脚本，含第 4 节的名称冲突检测。

## 7. 验收标准 (Acceptance Criteria)

**Phase 1**

1. **多目录隔离**：并发对 3 个目录执行命令，其中 2 个以不同退出码失败，且命令行中靠后的先结束。输出按命令行顺序分组、无混行，各目录退出码准确，`ash` 返回靠前那个失败目录的退出码。

2. **执行前检查**：3 个目录中有 1 个不存在时，返回 `125`，且另外 2 个目录中的命令均未执行。

3. **参数原样传递**：`ash run -C <DIR> -- <打印参数的程序> 'a b' '$HOME' '&&'` 中，子进程收到的 3 个参数与输入完全一致。路径含空格的程序以 `--` 加单个参数、以及在命令行中加引号，均能执行；3.1 所列写反的两种情况都给出正确写法，且不执行任何命令。

4. **命令行**：同一组命令行在三个平台上结果相同，覆盖 3.1 语法表的每一行、优先级，以及 `> f 2>&1` 与 `2>&1 > f` 的区别。测试使用自带的小程序，不依赖系统命令。

5. **命令行的退出码**：`失败 | 成功` 返回失败的退出码；上游因 SIGPIPE 终止时不算失败；`失败; 成功` 返回 `0` 并注明前一条失败。

6. **超出范围的语法**：3.1 列出的每一类都以 `125` 退出，指出位置并给出可用写法，且不执行任何命令。

7. **超时与防残留**：对会启动子进程的 `--shell 'sleep 30 & sleep 30'` 设置 `--timeout 1`，约 1 秒后（含清理不超过 4 秒）返回 `124`，保留超时前的输出，且没有残留的 `sleep` 进程。对管道与 `&&` 列表同样成立。

8. **异常退出**：命令运行中以 SIGKILL 终止 `ash`，1 秒内命令的所有进程收到终止信号，之后没有残留。以 SIGKILL 终止监管进程，`ash` 立即以 `125` 退出，命令的进程同样没有残留。

9. **输出护栏**：命令输出 50,000 字符且包含 ANSI 颜色码与 `\r` 进度条，分别以成功和失败退出。两种情况下输出均无乱码、含头部与提示在内不超过 `ASH_MAX_CHARS`，日志文件与原始输出逐字节一致。命令中途执行 `echo x > /dev/stderr` 时，此前的日志不丢失。

10. **中间的报错**：3,000 行的失败日志，唯一的报错位于正中且只写入 stdout，折叠后的输出包含该报错及其上下文。

11. **与 `ard` 一致**：对同一份日志与同样的预算，`ash` 识别出的报错行与同版本 `ard read FILE --log` 相同。没有识别出报错时，输出注明这不代表成功。

12. **总预算**：10 个目录各输出 50,000 字符，其中 1 个失败。总输出不超过 `ASH_MAX_TOTAL_CHARS`，10 个目录的头部齐全，失败目录包含报错内容。

13. **stdin**：读取 stdin 的命令在默认设置下立即得到 EOF，不会等到超时。

14. **帮助信息**：总 Skill 与每个命令的 Skill 均有合法的 frontmatter，且不超过 3.10 的长度上限；3.10 表中同一行的各种写法输出完全一致；每个命令都有 Skill，其中列出的选项与实际支持的一致；Skill 与 README 中的每个示例都能运行。3.10 列出的猜测写法都得到对应提示，且不执行任何操作。`ash run -C <DIR> -- cargo --help` 输出的是 `cargo` 的帮助。

15. **JSON 外层结构**：每个命令在成功、命令失败与 `ash` 自身出错三种情况下，`--json` 均输出 3.5 规定的全部外层字段。

**Phase 2**

16. **跨进程的会话**：`ash use <DIR> --env A=1` 之后，另一个进程中的 `ash run` 在该目录执行且能读到 `A`。`ash run 'cd 子目录'` 报错；`ash run --shell 'cd 子目录'` 之后，会话目录不变。`use -` 恢复上一个目录及其环境变量。

17. **会话隔离**：两个会话并行执行 `use` 与 `run`，互不影响；各自绑定 `api` 到不同目录，也互不影响。在同一会话中将 `api` 改绑到另一目录时返回 `125`，原绑定不变。

18. **命名工作区与状态**：绑定两个目录及不同环境变量，`ash @api`、`ash run -s api` 与 `ash @all` 均在正确目录和对应环境变量下执行；`ash use` 与 `ash status` 不显示环境变量的值。`ash @<SLOT>` 与 `ash @all` 对命令三种写法的处理与第 3 项相同。

19. **并发写入**：同一会话中并行执行 20 个 `ash bind`，全部保留，状态文件始终是合法 JSON；并行的 20 个 `ash run` 编号互不重复。

20. **会话过期**：过期后首个依赖会话目录的 `run` 返回 `125` 并给出 `ash use <原目录>`，命令未执行；从未 `use` 的会话则在当前目录执行。

21. **`ash end`**：执行后没有残留进程，会话状态与日志已删除；`--keep-logs` 时失败命令的日志仍在。

**Phase 3**

22. **自动转后台**：命令运行 3 秒后以 `7` 退出，`--detach-after 1s` 时 `ash` 约 1 秒后返回 `75`。随后 `ash wait` 返回 `7`，日志包含全部输出，没有缺失；以编号代替任务名结果相同。时长分布在软阈值前后的短命令执行 1,000 次，日志与退出码全部正确，没有命令被误终止；三个平台均须通过。1 秒内结束的命令与关闭该功能时结果相同。

23. **转后台后的硬上限**：`--detach-after 1s --timeout 2s` 执行长命令，约 2 秒后命令被终止，`ash wait` 返回 `124`。`wait` 自身到时则返回 `75`，命令继续运行。

24. **多目标转后台**：8 个长命令以 `-j 2 --detach-after 1s` 执行，约 1 秒后返回，之后同时运行的始终不超过 2 个，全部执行完毕。另有目标已失败时，返回该失败的退出码，末尾同时列出失败与 `ash wait` 的完整命令；`--json` 的 `next` 为同一条 `ash wait`。

25. **命令行转后台**：`'sleep 2 && <写文件>'` 转后台后，第二条命令仍会执行。

26. **退出码保留**：以 `ash start` 启动一个 1 秒后以 `7` 退出的命令，之后 `ash status <NAME>` 显示 `exited` 与退出码 `7`。`ash start` 对命令三种写法的处理与第 3 项相同。

27. **停止与端口释放**：启动会派生子进程的服务，`ash stop`、`ash end` 与会话过期后，子进程全部退出、端口可重新绑定；元数据中的 PID 与启动时间不匹配时，不发送任何信号。`ash stop` 不带参数时，不停止任何任务。

28. **就绪等待**：`--wait-port` 在服务可连接后返回；端口已被占用时直接报错；服务提前退出时立即返回失败与日志末尾。

**Phase 4**

29. **变化报告的节省**：同一失败的测试执行 5 次，其间修复一处。与 `--full` 相比，第 2 至 5 次的总字符数至少减少一半，且每次输出都包含当次所有失败的测试名。

30. **变化报告的正确性**：断言中的数值改变时，该报错完整显示；仅行号、耗时或顺序改变时视为未变；构建提前中止时，消失的报错不标为已修复；上次超时或被终止时正常输出。

31. **`ash again`**：以相同的命令、目录与选项执行；别名改绑后报错。

**Phase 5**

32. **脚本编排与并发**：通过 `ash eval -` 执行以 `Promise.all` 调用 10 个 `ash.run` 的脚本，正确返回过滤后的 JSON 结果，且同时运行的命令不超过 `ASH_CONCURRENCY`。

33. **脚本超时**：`--timeout 1` 下，`while(true){}` 与 `await ash.run(['sleep', '30'])` 均在约 1 秒后（含清理不超过 4 秒）返回 `124`，没有残留进程，且保留此前的 `console` 内容。`timeoutMs` 到期时只有该命令返回 `code: 124`，脚本继续执行。

34. **返回与抛出**：非 `0` 退出与找不到命令时返回结果；未绑定的别名与超出范围的命令行语法均抛出异常，消息中给出可用写法；数组参数原样传给子进程，字符串与 3.1 的命令行结果相同。`stdout` 与 `stderr` 各自完整，`ash log` 能读到两者。

35. **脚本出错**：语法错误、未捕获的异常、返回循环引用或 `BigInt`、超出 `ASH_JS_MEM_MB` 时均以 `1` 退出，`error.code` 各不相同，语法错误与异常的行号与用户脚本一致。

36. **结束时清理**：脚本正常结束、抛出异常与超时三种情况下，由它以 `ash.start` 启动的后台进程均已停止、端口已释放；以 `keep: true` 启动的与已按 `detachAfterMs` 转入后台的仍在运行。未 `await` 的命令被终止并列出。

37. **结果预算**：返回值超过 `--max-chars` 时，输出不超过预算，落盘的结果完整且为合法 JSON。单个命令输出 5 MB 时，`truncated` 为 `true`，日志与原始输出一致。

## 8. 待确认的默认值

以下数值为建议值，不影响架构，可在试用后调整：

| 项目 | 当前取值 | 考虑 |
| ----- | ----- | ----- |
| 自动转后台 | 15 秒 | 过短会让普通测试也转入后台，多一次 `wait`；过长则 Agent 干等 |
| 硬上限（可转后台） | 30 分钟 | 大型 `docker build` 可能超过 |
| 前台超时（不转后台） | 110 秒 | 低于 Claude Code 的 Bash 工具默认的 120 秒，使 `ash` 先超时并返回 `124`；再调大时须同步调大宿主超时 |
| `ash wait` 的等待上限 | 110 秒 | 同上 |
| 会话过期 | 12 小时 | 过短会停掉仍在使用的服务 |
| 单次执行的日志上限 | 1 GB | 正常构建远低于此 |
| 总输出预算 | 24,000 字符 | 相当于 3 个目标的完整预算 |
| JS 堆内存上限 | 64 MB | 须容纳多个命令的返回内容；聚合大量输出的脚本可能需要调大 |
| 脚本内单个流的返回上限 | 1 MB | 过大容易触及内存上限，过小会截断 `npm ls --json` 这类输出 |
| 日志保留 | 7 天 | 受系统临时目录清理策略影响，可能更早被删除 |
| `ash start` 的日志轮转 | 50 MB | 高频日志的服务可能需要更大 |

## 9. 改动记录

### 9.1 v0.5.1（相对 v0.5.0）

根据开工前评审提出的四处实现细节：

| 改动 | 原因 |
| ----- | ----- |
| `--` 之后一律为 argv，即使只有一个参数；只有没有 `--` 的单个参数才是命令行 | 原规则下，路径含空格的程序即使加 `--` 也会被拆开 |
| 连接协议改为显式的 `DETACH` / `DETACHED` / `DONE` 等帧，由监管进程裁定结果 | 命令恰在软阈值前后结束时，不得误判为异常断开，也不得丢失输出 |
| 监管进程异常退出时，由 `ash` 终止剩余进程 | 原型实测：监管进程被 SIGKILL 后，命令仍会继续运行 |
| 输出采集从 Phase 1 起支持合并与分流两种模式 | 避免 Phase 5 改动底层；分流时合并日志的顺序只是近似 |
| 既有失败又有后台任务时，末尾同时列出两者 | 退出码不是 `75`，否则 Agent 容易忘记后台任务 |

### 9.2 v0.5.0（相对 v0.4.0）

统一命令名，去掉 `daemon` 这一层。除下表注明的以外，行为不变：

| 改动 | 原因 |
| ----- | ----- |
| `ash entry` 改为 `ash use` | 与 `nvm use` 的含义相同：选定之后一直使用的对象 |
| `ash quit` 改为 `ash end` | 表示结束整个会话。不用 `exit`，它是 Shell 内建命令，容易误解为只退出当前进程 |
| 新增 `ash status`，取代 `ash list` 与 `ash daemon status` | 一次显示目录、别名、后台任务与最近的执行；给出编号或名称时显示单个任务 |
| `ash daemon start / wait / stop` 改为 `ash start / wait / stop` | 少一层，命令更短 |
| `ash daemon logs` 并入 `ash log` | 已结束的与仍在运行的日志用同一个命令 |
| 执行编号与任务名处处通用，名称不得为纯数字 | `ash wait 12` 比任务名更短 |
| `ash wait`、`ash stop` 不带参数时只列出任务 | 避免误停全部任务 |
| Code Mode 的 `ash.daemon.*` 改为 `ash.start`、`wait`、`stop`、`status`、`log` | 与命令行一致。原始需求使用的是 `ash.daemon.*` |
| 旧名与其他常见猜测给出正确写法，不作为别名执行 | 只保留一套名称 |

### 9.3 v0.4.0（相对 v0.3.0）

按要求增加五项：复用 `ard` 的报错识别规则、长命令自动转后台、命令行语法、`ash use` / `run` / `end` 会话，以及减少重复输出的变化报告。本节的命令已按 v0.5.0 的名称书写。以下为与原始设计不同或自行补充之处：

| 改动 | 原因 |
| ----- | ----- |
| **折叠**：没有识别出报错时，改回按约 1:4 保留首尾 | `ard` 此时只用约三分之一的预算 |
| **转后台**：由监管进程启动命令，而不是 `ash` 启动后再登记 PID | `ash` 退出后无人回收子进程，拿不到退出码，也无法执行硬上限 |
| 输出经管道写入日志，而不是直接重定向到文件 | 实测：命令执行 `echo x > /dev/stderr` 会清空直接重定向的日志 |
| 硬上限在可转后台时默认 30 分钟 | 沿用 110 秒会杀掉需要转后台的构建 |
| 转后台以 `75` 退出 | 避免 `&&` 后的命令提前执行；`75` 在 sysexits 中表示稍后再试，且 `xargs` 占用了 `123` |
| 软阈值按整次调用计时，排队的目标一并转后台 | 否则目标多时，调用总时长会超过宿主的限制 |
| 头部沿用 `[api] #12 <绝对路径>` 的格式，不用 `=== ===` | 与其他输出一致，且始终显示绝对路径 |
| **命令行**：单个参数视为命令行，多个参数仍为 argv（v0.5.1 起，`--` 之后一律为 argv） | 两种需求都保留。取代 v0.3.0 中“含空白的单个参数报错” |
| 自行实现解析器，不用 `deno_task_shell` | 实测其 0.33.3 版不支持同一命令有多个重定向（`> f 2>&1`），并会接受子 Shell、`&` 等范围外的语法 |
| 管道默认 pipefail；范围外的语法报错 | 避免 `\| tail` 掩盖失败，避免悄悄按字面传递 |
| **会话**：缺省 ID 自动生成，不用 `default` | 会话保存目录，共用会使命令在错误目录执行 |
| 过期后首个依赖会话目录的命令报错 | 悄悄改用当前目录会在错误目录执行 |
| 只记住上一个目录，不用目录栈 | `use -` 只需要一层，与状态文件中的 `prev_cwd` 一致 |
| 状态仍放在 `ash-<UID>` 下，不用 `/tmp/ash-sessions/` | 多用户共享的目录须隔离权限 |
| 去掉 `ash clean` | 与 `ash end` 重复 |
| `-C`、`-s` 优先于会话目录，且不带会话的环境变量 | 环境变量属于 `use` 选定的目录 |
| **变化报告**：只用于再次失败的命令，以一处失败为单位 | 成功命令的输出往往就是结果；实测逐行比较没有节省 |
| `detachAfterMs` 转入后台的命令在脚本结束后继续运行 | 传入该参数即明确要求转后台；`ash.start` 仍须 `keep: true` |
| 里程碑由 4 个阶段改为 6 个，别名移到 Phase 2 | 新增内容会让第一阶段过大；先发布可用的 `ash run` |

### 9.4 v0.3.0（相对 v0.2.0）

合入修订后的原始需求中的 Code Mode：`ash eval`、`ASH_JS_MEM_MB`、`eval.rs`、`rquickjs` 与新的 Phase 3，分发顺延至 Phase 4。帮助信息改为与 `ard`、`aed` 同一设计。以下为合入时补充或调整之处：

| 改动 | 原因 |
| ----- | ----- |
| `ash.run` 以数组执行，经过 Shell 须写 `{ shell }`，含空白的字符串报错 | 与 3.1 一致，避免引号与 `&&` 的行为不可预测 |
| 目录须由 `slot`、`cwd` 或 `ash eval` 的 `-C` / `-s` 给出 | 与“拒绝隐式漂移”一致 |
| 脚本内 stdout 与 stderr 分开采集 | 原始需求要求两个字段；代价是失去两者之间的顺序 |
| 命令失败时返回结果，调用有误时才抛出 | 失败是编排中的正常分支，不应迫使脚本到处 `try` |
| 每个流的返回内容限 1 MB，脚本内的命令日志一律保留 | 避免大输出耗尽 64 MB；被脚本过滤的内容仍可查阅 |
| 脚本超时同时使用中断回调与 `tokio` 计时器 | 原型实测：脚本在 `await` 时，中断回调不会触发 |
| 后台进程默认随脚本结束而停止，新增 `keep: true` | 原型实测：脚本被中断时不执行 `finally`，只靠脚本清理会残留进程 |
| 结束时终止未 `await` 的命令并提示 | 避免残留进程或静默丢失结果 |
| 规定 `ash eval` 的退出码与无法序列化的返回值 | 原始需求只要求超时报错，其余未定义 |
| `ash eval` 的提示写入 stderr，被忽略的 `console` 内容落盘 | 使 stdout 只含结果，且不丢失信息 |
| “沙箱”改称“隔离” | `ash.run` 可执行任何命令，不构成安全边界 |
| `ash.slots()` 只返回环境变量名 | 与 `ash list` 一致，避免密钥进入 Agent 上下文 |
| `--json` 外层改为 `ok`、`command`、`data`、`truncated`、`next`、`error` | 与 `ard`、`aed` 相同，Agent 只需学一种结构 |
| 帮助信息补充三种等价写法、长度上限、生成的选项列表与 `AGENTS.md` 示例 | 与 `ard`、`aed` 一致 |

### 9.5 v0.2.0（相对 v0.1.0）

| 改动 | 原因 |
| ----- | ----- |
| 默认按 argv 执行，新增 `--shell` | 原文未定义何时经过 Shell，引号与 `&&` 的行为不可预测 |
| 合并 stdout 与 stderr，失败时保留开头与末尾 | 优先 stderr 会丢掉写在 stdout 的测试失败详情 |
| 会话 ID 默认由 worktree 生成；重复绑定报错；头部显示绝对路径 | 共用 `default` 会话会使命令在错误目录执行 |
| 每个 daemon 配一个监管进程，并校验进程启动时间 | 否则拿不到退出码，且可能误杀复用 PID 的进程 |
| 明确退出码 `124` 至 `127`，多目标按命令行顺序取值 | 原文未定义，按完成顺序则结果不稳定 |
| 成功但被截断时也落盘 | 避免 Agent 为看完整输出而重跑 |
| 新增总输出预算 | 仅有单目录上限时，目录越多输出越大 |
| 前台命令默认关闭 stdin | 避免交互提示一直等到超时 |
| 前台默认超时由 60 秒调到 110 秒 | 冷启动的构建与依赖安装容易超过 60 秒，且须低于宿主常见的 120 秒超时 |
| 新增 `-s` / `--all` | `@api` 在 PowerShell 中是 splatting 语法 |
| 状态目录加权限与归属检查，`ash list` 隐藏环境变量的值 | `/tmp` 为多用户共享，绑定的值可能含密钥 |
| 新增 `ash clean` | 原文提到“一键清理”，但没有对应命令 |
| 新增供 Agent 阅读的 `--help` | 与 `ard`、`aed` 一致 |
| 说明进程清理的边界，“彻底清理”改为可验证的描述 | 脱离进程组的后代进程无法保证清理 |
| 补充 Alpine 与 crates.io 的名称冲突处理 | 名称保留为 `ash` |
