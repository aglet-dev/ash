# ash — 需求规格说明书 (REQ.md)

> **所属项目**：[aglet.dev](https://aglet.dev) — 专为 AI Agent 打造的极简 Unix 哲学小工具集
>
> **仓库地址**：`github.com/aglet-dev/ash`
>
> **工具名称**：`ash` (Agent Shell)
>
> **文档版本**：v0.20.0（各版改动见第 9 节）
>
> **目标形态**：单文件、零运行时依赖的 Rust 二进制
>
> **支持平台**：Apple 芯片的 Mac，以及 Linux（x86_64 与 aarch64）。Intel Mac 与 Windows 延后，见附录 A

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

   * 状态与日志只写入按用户和会话隔离的临时目录（见 3.6），可用 `ash end --delete-logs` 一键清理；单独的 `ash end` 保留日志 7 天。唯一的例外是 3.13 的统计：一个只有数字的小文件，可关闭。

3. **防卡死与输出可控（Bounded & Safe Execution）**

   * 所有命令默认自带超时保护、关闭 stdin，运行过久时转入后台而不是一直阻塞，并受单目录与总输出两级字符预算限制；JS 脚本同样自带超时、内存上限与输出预算。

   * **每次执行的完整原始输出都落盘**，发生截断时提示读取命令，绝不因折叠丢失信息。

4. **单二进制（Single-Binary）**

   * Rust 编译为单一可执行文件，零外部运行时依赖（无需宿主机安装 Node.js）。支持 Apple 芯片的 Mac 与 Linux，Linux 的程序静态链接 musl，不依赖发行版。本文规定的行为在各平台相同，差异见 4.4；增加其他平台时也不变。

5. **命令语义可预测（Predictable Execution）**

   * `--` 之后的内容按 argv 直接执行，原样传给子进程；没有 `--` 的单个参数按 3.1 的语法解析；只有显式指定 `--shell`（脚本中为 `{ shell: ... }`）时才经过系统 Shell。凡不支持的语法一律报错，不悄悄按字面传递。

## 3. 功能需求

### 3.1 命令的写法

| 写法 | 行为 |
| ----- | ----- |
| `ash run -C api -- cargo test --lib` | **`--` 之后**：一律按 argv 直接执行，参数逐个原样传递，不解析，即使只有一个参数 |
| `ash run -C api 'RUST_LOG=debug cargo test 2>&1 \| tail -50 && cargo build'` | **没有 `--` 的单个参数**：视为命令行，由 `ash` 自己解析 |
| `ash run -C api --shell 'for f in *.rs; do wc -l "$f"; done'` | **`--shell`**：执行 `sh -c` |

* 命令行必须加引号。未加引号的 `&&`、`|`、`>` 会被外层 Shell 先行解释，`ash` 无法察觉，文档须明确提醒。

* 按 argv 执行时，`'a b'`、`'$HOME'`、`'&&'` 都按字面传递。开头的 `KEY=VAL` 例外，两种写法中都是环境变量赋值：`ash run -- RUST_LOG=debug cargo test`。

* 没有 `--` 但有多个参数时，同样按 argv 执行；第一个非选项参数及其后的内容视为命令。帮助与示例中，argv 形式一律带上 `--`。

* **程序路径含空格**时，用 `--`：`ash run -- '/path/with space/tool' arg`；在命令行中则须再加一层引号：`ash run '"/path/with space/tool" arg'`。

* 写反时给出可直接运行的正确写法，不代为执行：

  * `ash run -- 'npm ci && npm test'` 找不到该名称的程序，以 `127` 退出，提示去掉 `--`。

  * `ash run '/path/with space/tool'` 按命令行解析后找不到 `/path/with`，但整个参数是一个存在的文件时，提示加上 `--`。

* 命令行中没有空白、引号与运算符时，就是程序名本身，与 `--` 加一个参数相同。

* 以上规则对 `ash run`、`ash start`、`ash @<SLOT>` 与 `ash @all` 相同。

* 可执行文件按**子进程的** `PATH`（即已应用环境变量后的值）查找。没有 `#!` 的脚本按 Shell 的惯例交给 `/bin/sh` 执行。子进程的 `PWD` 设为目标目录。

**命令行支持的语法**

| 语法 | 含义 |
| ----- | ----- |
| `a \| b` | 管道，优先级最高 |
| `a && b`、`a \|\| b` | 优先级相同，从左到右结合 |
| `a; b` 或换行 | 依次执行，优先级最低 |
| `KEY=VAL cmd` | 只对该命令生效的环境变量，可以有多个 |
| `>`、`>>`、`<`、`2>`、`2>>`、`&>`、`&>>`、`2>&1`、`>&2` | 重定向。同一命令可有多个，从左到右生效，与 `sh` 一致 |
| `'...'`、`"..."`、`\` | 引用 |

* **引用**：单引号内全部按字面。双引号内 `\` 只转义 `"`、`\`、`$` 与反引号。引号外 `\` 只转义空白、引号与有特殊含义的字符，在其他字符前按字面保留，如 `grep foo\.bar`；这一点与 `sh` 不同。行末的 `\` 表示续行，双引号内也是。

* **重定向的路径**相对于目标目录。重定向到 `/dev/stdout`、`/dev/stderr` 等同于 `>&1`、`>&2`，否则打开的是监管进程自己的流。文件无法打开时，该命令以 `1` 失败。重定向到文件的内容不会出现在 `ash` 的输出与日志中。

* **退出码**：列表取最后执行的命令。管道默认启用 pipefail，取最右侧失败的命令，否则 `cargo test | tail` 会掩盖失败；非末尾的命令因 SIGPIPE 终止不算失败，因此 `| head` 可用。自行处理 SIGPIPE 并报错退出的程序仍算失败。被 `;` 掩盖的失败，在末尾用一行注明命令与退出码。

* **超出范围的语法一律报错**，不按字面悄悄传递：指出是哪一处，给出对应的 `--shell` 写法，以 `125` 退出，不执行任何命令。包括：

  * 展开类：`$VAR`、`$(...)`、反引号、通配符 `*` `?` `[...]`、`{a,b}`、开头的 `~`。需要字面值时加引号或 `\`。`KEY=VAL` 的值中，通配符与 `{a,b}` 按字面保留，与 `sh` 相同；`~` 与 `$VAR` 仍报错。

  * 结构类：`&`（提示改用 `ash start`）、`( )`、`{ }`、heredoc、`!`、`#`、`|&`、其他文件描述符，以及 `if`、`for`、`export`、`source` 等关键字与 Shell 内建命令。

  * `cd <DIR> && ...`：提示改用 `-C <DIR>` 或 `ash use <DIR>`。

* `ash` 只提供语法，不内置命令。输出本来就会折叠，通常不需要 `| tail`；这一点写入 Skill。

* 整条命令行先解析、后执行，由监管进程（见 3.8）运行，其中所有进程共用同一套超时、转后台与终止规则。

### 3.2 `ash run`（执行命令）

`ash run [-C <DIR> | -s <SLOT>]... [--all] [OPTIONS] (-- <CMD> [ARG...] | '<命令行>' | --shell <STRING>)`

* **目标选择**：`-C` 与 `-s` 均可重复，也可混用；`--all` 表示所有已绑定别名。相对路径以调用 `ash` 时的目录为基准。规范化后目录与环境变量均相同的目标只执行一次。

* **省略目标**时，使用 `ash use` 设定的会话目录；会话从未执行过 `use` 时，使用调用 `ash` 时的目录，不报错。会话目录已不存在时，以 `125` 退出。

* **执行前检查**：先确认所有目标都存在。任何一个无效则全部不执行，以 `125` 退出，并一次列出所有无效目标。

* **并发扇出**：多个目标默认并发执行，`-j <N>` 控制并发度，`-j 1` 为串行。单个目标失败不影响其他目标。

* **`--fail-fast`**：首个目标失败后，排队的目标不再启动，仍在运行的予以终止，适合后面的目标都依赖前面目标的情形。

  * 被取消的目标状态为 `cancelled`，已有的输出照常给出。它们既不算成功也不算失败，在末尾汇总中单独列出，不影响退出码。

  * 转入后台后继续有效，由监管进程执行。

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
| `--env-file <PATH>` | 从文件读取环境变量，可重复，见 3.7 |
| `--fail-fast` | 多目标时，任一目标失败就取消其余目标，默认关闭 |
| `--stdin` | 将 `ash` 的 stdin 传给命令，仅允许单个目标，并关闭自动转后台；同时写出 `--detach-after` 时报错 |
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
[ash] 2 error lines recognised, all shown. Full log: ash log 12:22-240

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
| 命令自身的退出码 | 单目标时原样返回；多目标时返回**按命令行顺序**的首个非 `0` 结果，与完成先后无关。被 `--fail-fast` 取消的目标不参与 |
| `75` | 没有失败，但有目标已转入后台或仍在运行（见 3.8）。既有失败又有后台任务时，返回失败的退出码，并在末尾列出后台任务 |
| `124` | 命令达到硬上限 |
| `125` | `ash` 自身出错：参数错误、不支持的语法、目录不存在、别名未绑定、会话过期、日志达到上限等 |
| `126` | 找到命令但无法执行 |
| `127` | 找不到命令 |
| `128 + N` | 命令被信号 N 终止，或 `ash` 收到信号 N 而中止。由 `ash stop` 或 `ash end` 停止的命令为 `143` |

`ash eval` 的退出码见 3.9。

命令自身也可能返回 `75` 或 `124` 至 `127`。需要严格区分时，使用 `--json` 中的 `status` 字段。

### 3.4 输出清洗与折叠（Output Folding）

* **合并采集**：stdout 与 stderr 写入同一管道，按到达顺序合并，不单独优先 stderr。原因是 `pytest`、`cargo test` 等工具的失败详情写在 stdout，优先 stderr 会丢掉关键报错。

* **日志先落盘**：监管进程从命令启动起就把未清洗的原始字节流写入会话日志，`ash` 再从日志生成输出。每次执行的日志都保留，以 `ash log <N>` 读取。

* **清洗**：处理 `\r` 覆盖（保留该行最终状态，`\r\n` 视为普通换行）并剥离 ANSI 序列。

* **短输出**：不超过 2,000 字符时完整显示。省略其中一部分节省不多，却可能多一次调用。

* **较长且失败、超时或被终止**：只显示说明原因的部分，没有超出预算时也一样，不为用满预算而加入无关内容：

  * 识别出的每个报错及属于它的上下文、每个失败用例的说明，以及末尾 10 行。

  * 报错的识别与取舍由 `ard`（`ard::digest`）完成，与 `ard read FILE --log` 相同，`ash` 不另写一套。放不下时，优先不重复的报错，从首尾两端轮流选取。`ard` 为用满预算而加入的行由 `ash` 去掉。

  * 进度条只留最终状态，但被覆盖掉的报错仍会显示；连续相同的行合并为一行并注明次数。

  * 省略处标明行号范围、其中有多少已识别的报错与多少个通过的用例。末尾的日志提示指向最长的一处，如 `ash log 12:22-240`，因为 `ash log 12` 会再次折叠，得到同样的内容。

* **失败用例逐个列出**：日志中写明失败的每个用例，都至少有一行。说明放不下的，在开头列出名称与它在日志中的行号，先保证名称，再把预算给说明：

```
[ash: 37 more failed tests, each with the number of its line in the log]
  1811: tests::parse_header
  1817: tests::read_block
```

  * 连名称也放不下时，末尾写明还差多少个，并给出能全部列出的命令，如 `Not listed: 12 more failed tests, see ash log 12 --max-chars 41000`。

  * 只认格式明确的名称：`cargo test`、nextest、pytest、unittest、`go test`、Jest、Vitest、Mocha、RSpec、PHPUnit、Playwright、Minitest、ExUnit、Gradle、Maven、XCTest、Swift Testing、TAP、.NET、Google Test、CTest、Bazel、Deno、Bun 与 Node。没有认出名称不代表没有失败的用例。

* **合并相同的内容**（成功与失败都适用），只针对格式明确的行，其余保持原样：

  * 通过的用例只计数，如 `[ash: 48 passed tests in lines 6-65 left out]`。全部日志中不足 4 个时不合并。

  * **测试全部通过时只留一行汇总**：命令成功、日志超过 2,000 字符，且没有任何失败的用例或失败的汇总时，通过的用例连同测试工具在其前后打印的内容（如 `Running tests/a.rs (...)`、`running 12 tests`、`test result: ok. ...` 与其间的空行）合为末尾一行，如 `[ash: 414 tests passed in 23 test programs, 6 ignored; their output in lines 2-561 is left out]`。只针对整行格式明确的内容：cargo、`go test`、Jest、pytest 与 Maven。

    * 其余各行都保留：警告、被忽略或跳过的用例、测试自己打印的内容，以及工具自己的汇总。`cargo test` 只有一个测试程序时，保留它自己的 `test result:` 一行。

    * 被忽略与被过滤掉的数量一并写明，因此名称写错而没有执行任何用例时能够看出，如 `0 tests passed in 23 test programs, 414 filtered out`。

    * 合并前就放不下的日志，仍只显示末尾 20 行，此时不再计入通过的用例。

  * 同一种警告，或同一条 Lint 规则，达到 3 处时只显示第一处，其余注明数量与位置，如 `[ash: 24 more like this: src/a.rs:2:15, 3:15]`。编译错误不合并，因为其中的代码可能就是原因。

  * 调用栈中有自己的代码时，省略测试框架、运行时与依赖的部分。

* **失败的用例须写出原因**：选出报错之后，剩余的预算依次用于各失败用例的说明，即使这些行不像报错（Jest、CTest 的 `--output-on-failure`、`node --test` 的 dot 格式），或写在用例名称之前（Bun、`go test -json`）。

* **过长的报错**：预算有余时显示整行，因为断言中不同的值常在末尾。仍须截断时，写明行号与查看整行的命令，如 `Line 81 was cut: ash log 12:81`。

* **识别不保证完整**：报错没有统一格式，可能漏认或误认。没有识别出报错，或认出的只有“某某失败”一类没有原因的行时，须用满预算，按约 1:4 保留开头与末尾；没有识别出报错时写明“不代表成功”。完整日志是最终依据。

* **较长但成功**：合并相同的内容后若能放下，全部显示，否则保留末尾最多 20 行。其中若有识别出的报错行，注明数量，以便发现被脚本吞掉的失败。

* **测试结果文件**：Gradle 默认只在控制台写出失败用例的名称与异常类型，原因写在 JUnit XML 文件中；Maven 通常写出原因，但配置或管道可能去掉它。命令失败，且日志没有写明原因时，从这些文件取出原因，放在对应的失败用例下面：

```
HostTest > amount FAILED
    java.lang.AssertionError at HostTest.java:5
  [ash: result file] amount differs expected:<3> but was:<4>

CalcTest > wrap FAILED
    java.lang.IllegalStateException at CalcTest.java:10
        Caused by: java.lang.ArithmeticException at CalcTest.java:10
  [ash: result file] cannot wrap
  | at com.x.Calc.wrap(Calc.java:3)
  | caused by java.lang.ArithmeticException: / by zero
  | at com.x.Calc.div(Calc.java:2)
```

  * **补充的行都有标记**：第一行以 `[ash: result file]` 开头，其余以 `|` 开头。依次为信息（含期望值与实际值）、自己代码中的位置、`caused by` 及其位置。框架的调用栈不显示。

  * **控制台已写出的不重复**：信息、位置与 `caused by` 分别判断，只补日志中没有的部分。

  * **日志不变**：补充的内容另存在 `logs/<N>.results.json`，不写入日志。`--raw` 与 `ash log <N>:<范围>` 只显示日志本身；`ash log <N>`、`ash wait`、`ash again` 及其变化报告与 `--json` 含补充的内容。信息中的数值改变时，变化报告视为新的失败。

  * **没有名称的失败**：`gradle -q` 或 `| tail` 使日志中没有用例名称时，在开头以 `[ash: 3 failed tests that only the result files name]` 列出名称与原因。

  * **找文件**：依据日志中由 Gradle 或 Maven 自己写出的报告路径，因此 `-p`、`-f`、包装脚本、多模块与自定义的构建目录都适用，不扫描项目。

  * **只用本次的文件**：命令启动之前写成的文件一律不用。用例按任务或模块、类与名称对应，再以异常类型与位置核对；对应不唯一时不补充，不猜测。

  * **限制**：单个文件 16 MB，合计 64 MB，5,000 个文件，2 秒，日志不超过 64 MB。含 `DOCTYPE` 的文件不读，因此不会展开外部实体。文件损坏时使用其中完整的部分。

  * **没有找到时**只加一行说明，写明是没有文件、文件早于本次执行、文件过长或损坏，还是文件中没有这些用例。退出码与其余输出不受影响。

  * 命令以 `0` 退出且没有被掩盖的失败时，不查找文件，也不增加耗时。

  * 补充的内容计入预算，先保证失败用例的名称与报错。放不下时写明省略了多少个，并给出能全部显示的命令。`--env-file` 中的值同样遮盖。

* **`ard` 与 `aed` 的输出不折叠**：命令只执行 `ard` 或 `aed` 时，内容已由它们按自己的预算选取，并写明怎样读取其余部分。再次折叠会丢掉所要的内容，文档中的文字还会被当成报错。因此只清洗与遮盖，其余原样显示，成功与失败相同：不识别报错，不合并，重复失败时也不改用变化报告。

  * **怎样认出**：看程序名，`ard`、`./ard` 与 `/opt/bin/ard` 都算，`cargo run --bin ard` 不算。多个步骤时每一步都须是它们，如 `ard map . && ard read a.rs`。`cargo test; ard read a.rs` 的输出大多是测试日志，照常折叠。

  * **管道**：`cat 修改内容 | aed apply a.rs` 适用，因为显示的只有 `aed` 自己的输出。`cargo test | ard` 不适用：`ard` 此时是在选取别人的日志，与 `ash` 的折叠作用相同，而且不保证列出每个失败的用例。

  * **`--shell`**：文本只由一条接一条的命令组成时同样适用，其中可以有变量、`*` 与 `cd`，如 `ard read src/*.rs`。含有 `for`、`$(...)` 等结构时照常折叠。Windows 上不适用。

  * **预算为 30,000 字符**，单个目标与一次调用的总输出都是如此，多个目录时平分。`--max-chars`、`--max-total-chars` 与对应的环境变量优先。

  * **放不下时**保留开头，标明省略的行号，并给出接着读的命令，如 `ash log 12:421-1300`，依次执行，每行恰好出现一次。`ard` 写在末尾的 `next:` 随其余部分出现，不会先看到它而漏掉中间的内容。

  * **不设置 `ARD_MAX_CHARS` 与 `AED_MAX_CHARS`**：由 `ash` 设置可以让它们自己截断，但会悄悄改变用户的命令所得到的环境，日志中也不再有完整的输出，而 `aed` 已经执行的修改无法重新显示。单个目录时，它们的默认预算本来就小于 30,000 字符。

  * `ash eval` 不折叠 `stdout`，`errors` 仍会识别报错，因此没有变化。

* **不多于原文**：除头部一行、状态说明与上述由测试结果文件补充的原因外，`ash` 显示的字符不多于命令输出的字符（补上的最后一个换行除外），省略标记与日志提示计算在内。省略后剩余超过原文四分之三时，改为显示原文；只省略了通过的用例与框架调用栈时，这一比例为十分之九。头部是固定的代价：输出只有几个字时，加上头部仍会比原文长，因为没有它就不知道目录与退出码。

* **折叠出错时显示原文**：选取过程中出现任何错误，改为显示原文，超出预算时保留首尾，注明原因，退出码仍是命令的。

* **8 MB 以上的日志**不整个读入内存：仍逐段读取，由 `ard` 选取，失败用例照样列出，但不合并相同的内容。

* **遮盖 `--env-file` 中的值**见 3.7。

* **单行过长**时按字符截断并标明，报错位于行内靠后处时显示其附近的部分。

* **预算计算**：以 Unicode 字符计，**包含**头部、省略标记与日志提示。任何情况下单目标输出不超过 `--max-chars`，总输出不超过 `--max-total-chars`。

* **总预算分配**：优先保证末尾汇总、每个目标的头部与日志提示，其次在失败目标间均分，剩余再分给成功目标。预算不足以列出所有头部时，优先列出失败目标，并注明未列出的数量。

* **日志上限**：单次执行的日志达到 1 GB 时终止该命令，状态为 `output_limit`，以 `125` 退出，避免失控的输出占满磁盘。磁盘写满时命令继续运行，并注明输出不完整。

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

* `status` 取值：`exited`、`timeout`、`signaled`、`spawn_error`、`interrupted`、`stopped`、`cancelled`、`output_limit`、`lost`、`running`、`detached`、`queued`。最后三者尚无结果，转入后台的 `job` 为任务名，`exit_code` 为 `null`。

* 命令行中被 `;` 掩盖的失败列在该结果的 `masked_failures` 中，没有时省略。其他说明（如找不到命令的原因与建议写法）列在 `notes` 中，没有时省略。日志中有失败用例时，`failed_tests` 为其数量，`failed_tests_unlisted` 为连名称也没有显示的数量，`reasons_left_out` 为因预算而截短或省略的、来自测试结果文件的原因数量（见 3.4），后两者为 0 时省略。

* **`ash eval`** 的 `data` 为 `{ exit_code, result, console, log, stopped, left, notes }`：`result` 是返回值本身（不是序列化后的字符串），`console` 为收集的文本，`stopped` 列出结束时被终止的命令与后台进程，`left` 列出脚本结束后仍在运行的。`result` 超出预算时为 `null`，外层 `truncated` 为 `true`，完整内容见 `log`；`console` 超出时截断。脚本出错或超时时 `data` 仍然给出，同时 `error.code` 为 `script_syntax`、`script_exception`、`script_result`、`script_memory` 或 `script_timeout`。

* `ash end` 的 `data` 中，`logs` 为保留或删除的日志数量，`logs_kept` 为保留日志的目录，没有保留时为 `null`。`ash status` 的 `ended_runs` 为上次 `end` 之前的执行数量，为 0 时省略。

* 预算只计算 `output`、`result` 与 `console` 的内容，不计 JSON 结构与转义字符。

### 3.6 会话（`ash use` → `ash run` → `ash end`）

每次调用 `ash` 都是瞬时启动、瞬时退出的普通进程，多次调用之间通过一个小的状态文件共享上下文，没有常驻的交互式 Shell。

```sh
ash use ./api --env RUST_LOG=debug     # [ash] session=task-42 cwd=/workspace/api (env: +1)
ash run -- cargo test                  # 在 /workspace/api 中执行
ash use @web                           # 切换到已绑定的别名
ash use -                              # 切回上一个目录
ash end                                # [ash] session=task-42 ended (stopped api-srv #13)
```

**会话 ID**，按以下顺序确定：

1. `ash --session <ID> ...`。

2. `ASH_SESSION`。推荐由 Agent Runner 在每个任务开始时注入。

3. 自动生成：有 `CLAUDE_CODE_SESSION_ID` 时由它生成，否则由当前目录所在 Git worktree 或 jj workspace 的根目录生成（`<目录名>-<路径哈希>`），不在仓库中则用当前目录。查找方式为向上寻找最近的 `.git` 或 `.jj`，不调用 `git` 与 `jj`。根目录相同时，各版本生成的 ID 必须相同，否则升级会丢失会话。

不使用固定的 `default`：会话保存着别名与编号，互不相干的工作不应共用。按工作区生成 ID 时，从另一个仓库调用 `ash` 会进入另一个会话，跨仓库工作应设置 `ASH_SESSION`。同一会话内的子 Agent 按共用会话处理：各在自己的 git worktree 或 jj workspace 中工作时，各有自己的会话目录；在同一工作区中同时工作时，应各自设置 `ASH_SESSION`，或使用 `-C`。

ID 只允许字母、数字、`.`、`_`、`-`，且不得为 `.` 或 `..`，避免逃逸状态目录。

**`ash use <DIR | @SLOT | -> [--env KEY=VAL ...] [--env-file <PATH> ...]`**

* 保存规范化后的绝对路径，输出一行确认。目录不存在或别名未绑定时，以 `125` 退出，会话不变。

* 只有 `ash use` 能改变会话目录。命令内部的 `cd` 随命令结束而失效。

* **每个工作区各有自己的目录**：`use` 只作用于从同一 git worktree 或 jj workspace 发出的调用，从哪个子目录调用都一样。其他工作区没有执行过 `use` 时，命令在调用时的目录执行；`use -` 与过期提示同样各归各的。别名、任务与编号仍由整个会话共用，`ash end` 结束整个会话。

  * 不在任何仓库中的调用共用一个目录；没有选过时，以整个会话最近一次 `use` 为准。在仓库之外选定的目录，只有位于某个工作区之内时，才对该工作区的调用有效。

  * `session.json` 的 `choices` 按工作区保存目录，`current` 仍写最近一次选定的目录，供 0.6.5 之前的版本读取。旧版本选定的目录没有写明工作区，对所有尚未自行选过的调用有效；再次执行 `use` 后，只留给它所在的工作区。

* `use -` 与上一个目录互换，只记住一层；第一次 `use` 之前的目录即调用时的目录。不带参数时等同于 `ash status`。

* `--env` 随目录一起生效，每次 `use` 整体替换，`use -` 一并恢复。`use @<SLOT>` 保存当时的环境变量，之后改绑不影响它。用 `-C` 或 `-s` 指定目标时，会话的目录与 `--env` 都不参与。

* 环境变量优先级：命令前的 `KEY=VAL` > 命令的 `--env-file` > `use` 或别名的设置 > 继承的环境。`use` 或别名同时给出两者时，`--env` 优先于 `--env-file`。

* 会话目录作用于 `ash run`、`ash start` 与 `ash eval`。同一轮中并行发出的多个调用不应依赖它，因为先后顺序不定，应使用 `-C` 或 `@<SLOT>`；这一点须写入 Skill。

**`ash end [--delete-logs]`**

* 终止本会话中仍在运行的所有命令，包括后台进程、已转入后台的命令、其他调用正在前台执行的命令与命令结束后遗留的进程（见 3.8），并列出名称。然后忘掉目录、上一个目录、别名与任务名。

* **日志与执行记录保留**，仍以 `ash log <N>` 读取，执行结束 7 天后删除。原因是结束会话时，往往还需要回头查看失败的原因。输出写明保留了多少份，以及怎样全部删除。

* `--delete-logs` 同时删除本会话的全部日志与记录，包括更早几次 `end` 之前留下的。

* **编号继续递增**，不重新开始，因此一个编号始终指同一次执行。只有 `--delete-logs`，或日志已全部到期删除之后，才从 1 开始。

* **旧的执行只能以编号指定**：`ash log 12`、`ash status 12` 与 `ash again 12` 照常可用，`again` 在当时的目录中执行；任务名已忘掉，以名称查找时报错并写出它的编号。不带编号的 `ash again` 与变化报告只看上次 `end` 之后的执行，`ash status` 也只列出这些，另以一行 `older:` 写明更早的数量。

* `--keep-logs` 是 0.6.1 及以前的选项，仍接受，但没有作用，不再写入帮助；不能与 `--delete-logs` 同时使用。

* 会话不存在时视为成功。`end` 之后再执行 `run`，在调用时的目录中执行，等同于从未 `use`。命令执行期间会话被另一个调用结束时，该命令为 `stopped`，日志照常可读；日志已被 `--delete-logs` 删除时，该次输出注明。

* `end` 中途被终止时，下一次清理会把它做完。

**`ash status`**

```text
[ash] session=task-42 cwd=/workspace/api (env: RUST_LOG)
slots: api /workspace/api | web /workspace/web (env: PORT)
jobs:  api-srv #13 running 4m | web-build-91c0 #15 exited 0
runs:  #16 api exit=101 cargo test | #14 web exit=0 git status --short
```

* 显示会话 ID、目录、环境变量名、别名、后台任务与最近几次执行，供 Agent 在上下文被压缩后重新了解现状。命令结束后遗留的进程也在其中，如 `left:  #12 api 1 process (pgid 48210)`，自成会话的写明程序，如 `(java, pgid 48210)`。每项一行，没有内容的省略，总长受字符预算限制。上次 `end` 之前的执行只计数，如 `older: 3 runs from before the last end, as in: ash log 3`。

* 环境变量只显示名称，不显示值，避免密钥进入 Agent 上下文。会话已过期时，显示原目录与恢复命令。

会话在首次使用时自动创建，因此没有“新建会话”的命令，Agent 也不需要保存 ID。以 `--session` 指定会话时，提示中的后续命令也带上它。

**过期回收**

* 超过 12 小时（`ASH_SESSION_TTL`）没有执行任何 `ash` 命令的会话，自动按 `ash end` 处理，其后台进程一并停止，日志同样保留。需要更久的服务应调大该值，或设为 `off`。

* 由任意 `ash` 命令顺带触发，每 10 分钟最多扫描一次，只比较修改时间；实际清理交给独立进程，不拖慢当前命令。发送信号前须校验进程启动时间，见 3.8。

* 回收后留下一个小标记，记录各工作区的原目录与停止了哪些进程。此后依赖会话目录的命令一律以 `125` 退出，直到从该工作区执行 `use` 或执行 `end`；报错给出可直接运行的 `ash use <原目录>`，环境变量只给出名称，不改用当前目录悄悄执行。标记在 `use`、`end` 或 7 天后清除，不影响日志。

* 自研 Agent Runner 应在对话结束或中断时执行一次 `ASH_SESSION=<ID> ash end`；日志可能含有密钥，或不再需要时加上 `--delete-logs`。写入 README。

**状态文件**：`<系统临时目录>/ash-<UID>/<SESSION>/session.json`

```json
{
  "schema": 1,
  "session_id": "task-42",
  "current": { "cwd": "/workspace/api", "cwd_slot": null, "env": { "RUST_LOG": "debug" } },
  "previous": { "cwd": "/workspace/web", "cwd_slot": "web", "env": {} },
  "slots": { "web": { "dir": "/workspace/web", "env": {} } },
  "next_run": 14,
  "first_run": 9,
  "jobs": { "api-srv": 13 },
  "expired": null,
  "ttl_ms": 43200000
}
```

* 目录权限为 `0700`，文件为 `0600`。使用前须确认目录属于当前用户且不是符号链接，否则以 `125` 退出。`jobs` 只记录名称对应的编号；`first_run` 为上次 `end` 之后的第一个编号，较小的编号属于已结束的部分；每次执行的详情在 `runs/<N>.json`，日志另存。文件损坏时报错，不当作新会话处理。

* **并发安全**：修改须加文件锁，并以“写临时文件后重命名”的方式替换。

* 环境变量的值以明文保存，任何输出都只显示名称。命令行中的 `KEY=VAL` 同样会随执行记录保存，文档须提示不要在其中写长期密钥，改用 `--env-file`（见 3.7）。`--env` 的值也在执行记录中，因此与日志一样，在 `ash end` 之后仍保留至多 7 天。

* **日志保留**：由独立进程删除 7 天前的日志，每 10 分钟最多一次，覆盖当前用户的所有会话；仍在运行的除外。只清理本会话不够，因为自动生成的会话 ID 会不断更换。已结束的会话在最后一份日志删除后，连同目录一并删除。

### 3.7 命名工作区（Named Slots）

当 Agent 需要在多个目录间高频切换，或对多个目录同时执行命令时使用：

* **`ash bind <NAME> <DIR> [--env KEY=VAL ...] [--env-file <PATH> ...] [--force]`**：将目录与可选环境变量绑定为短别名，保存规范化后的绝对路径。

  * 名称须匹配 `[a-z0-9][a-z0-9_-]*`；`all` 为保留字。

  * 内容完全相同的重复绑定视为成功；同名但内容不同则以 `125` 退出并显示现有绑定，须用 `--force` 覆盖。

  * `VAL` 按字面保存，不做变量展开。Python venv 示例：`--env "PATH=$PWD/api/.venv/bin:$PATH"`，由外层 Shell 在绑定时展开。

* **`ash unbind <NAME>`**：解绑。

* **`ash @<NAME> [OPTIONS] <命令>`**：等价于 `ash run -s <NAME> ...`，命令的三种写法见 3.1。

  * **`ash @<NAME> again [OPTIONS]`** 重复最近一次在该别名的目录或其下级执行的构建或测试，见 3.12。名为 `again` 的程序写成 `ash @<NAME> -- again`。

* **`@<NAME>` 与 `@<NAME>/<路径>` 可用于所有接受目录之处**：`-C`、`ash use`、`ash bind`、`ash @<NAME>/<路径> <命令>` 与脚本中的 `cwd`，含义与 `ard`、`aed` 相同，并带上别名的环境变量（`ash bind` 只取目录）。

  * 别名未绑定、别名后有 `..`，或调用处另有同名的真实目录时，以 `125` 退出，不执行任何命令；真实目录写成 `./@<NAME>`。没有这个别名而目录 `@types` 确实存在时，照常使用该目录。

* **`ash @all ...`**：等价于 `ash run --all ...`。没有任何绑定时以 `125` 退出。

**从文件读取环境变量**（`--env-file <PATH>`，用于 `run`、`start`、`use` 与 `bind`）

Agent 因此不必先读出 `.env.local` 再把密钥写进命令行。

* 只记录文件的绝对路径。每次启动命令时重新读取，`ash again` 与 `ash restart` 也一样。`ash` 自己的输出、状态文件与执行记录中都不出现变量的值。

* 文件不存在或格式有误时，以 `125` 退出，不执行任何命令。报错指出文件与行号，不显示该行内容。接受的格式写入 Skill，其余写法一律报错，不猜测。

* **遮盖**：命令自己把文件中的值打印出来时，`ash` 的所有输出都以 `***` 代替，并注明一次。包括 `run`、`again` 及其变化报告、`wait`、`log`、`status`、`start`、`restart`、`eval`，以及 `--json` 与 `--raw`。

  * `ash` 不保存值，每次显示时从文件读取，运行期间改过文件时，新旧两个值都遮盖。之后再看旧日志，只遮盖文件中现在的值；文件已不存在或无法读取时照常显示，并注明没有遮盖。

  * 多行的值逐行遮盖；网址中的密码单独遮盖；JSON 转义后的写法同样识别。

  * **编码后的值**：Base64（标准与 URL 两种字母表，有无 `=` 均可）、十六进制（大小写均可）与网址中的 `%XX` 写法同样遮盖，与其他内容一起编码的也一样，如 `用户名:密码`；Base64 与十六进制被折成多行时，每行各以一个 `***` 代替，行数不变。做法是把看似编码的部分解码后查找，而不是预先算出每个值的各种写法，因此与前后内容、对齐和折行位置无关。只遮住含有该值的字符，其余照常显示。

  * **不遮盖**：不足 8 个字符的值，如端口与 `true`，因为会误伤大量正常内容；`localhost`、`production`、`password` 一类常见的词；确实存在的绝对路径，以及不含登录信息与参数的本机网址，否则无法据此排查；`--env` 与命令行中的 `KEY=VAL`，它们本来就由调用者写出。

  * **脚本**：`ash.run` 的返回值保持原样，否则脚本无法使用命令给出的令牌；脚本的返回值、`console`、报错与落盘的结果中遮盖。

  * **日志保持原样**，与命令的输出逐字节一致（第 7 节第 9 项）。它只有本人可读，但含有命令打印出的一切，包括密钥，而且 `ash end` 之后仍保留至多 7 天；需要立即删除时使用 `ash end --delete-logs`。Skill 与 README 须写明。

  * **已知边界**：拆开、截短、加密、压缩、连续编码两次，或以其他方式编码的值无法识别；日志换新文件时，恰好跨在两个文件之间的也一样。遮盖用于避免无意泄露，不是安全边界。Skill 与 README 须写明以上各点。

### 3.8 后台执行（自动转后台与 `ash start` / `wait` / `stop`）

解决两类问题：长命令要么被超时杀掉、前功尽弃，要么让 Agent 一直等待；多目录联调时“起服务 + 跑测试”互相阻塞。

**监管进程**

每次 `ash run`、`ash start` 或 `ash eval` 都启动一个脱离终端的监管进程（`ash` 自身的副本，以 `setsid` 脱离；`ash eval` 中则为每条命令各启动一个）。命令从第 0 毫秒起就由它启动，因此转后台时没有交接，命令毫无感知。

* 监管进程负责：解析后的命令行逐条执行、并发排队、把输出管道写入日志、执行硬上限、记录退出码。`ash run` 与 `ash start` 每次调用只有一个。其中所有命令结束后即退出，没有全局常驻服务。

* `ash` 与它保持一条连接，按下面的协议通信。

* 输出经由监管进程的管道写入日志，而不是让命令直接写日志文件：日志上限、轮转与分流采集都需要经过监管进程；在 Linux 上，直接写文件还会被 `echo x > /dev/stderr` 重新打开并清空（已实测）。

**连接协议**

连接使用匿名管道或 Socket 对。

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

* **已知边界**：有的宿主会在调用结束时终止整个进程树，此时后台任务显示为 `lost`。

**`ash start <NAME> [-C <DIR> | -s <SLOT>] <命令>`**：从一开始就在后台运行，用于开发服务器这类不会自行结束的命令，没有硬上限。命令的三种写法见 3.1。没有等待条件时观察 300 毫秒后返回，使立即失败的命令能当场看到。

* 同名任务仍在运行时以 `125` 退出，并提示 `ash restart <NAME>`；已结束时可以重用名称，此后该名称指向最新的一次。

* `--wait-port <PORT>`：等待该端口可连接。启动前端口已被占用则直接报错，避免误判就绪。

* `--wait-pattern <REGEX>`：等待日志中出现匹配内容。

* `--wait-http <URL>`：等待该地址返回 2xx 或 3xx，用于先监听端口、之后才初始化完成的服务。

  * 只支持本机的 `http://`（`127.0.0.1`、`localhost`、`::1`），不跟随重定向，也不为此引入 TLS 或 HTTP 库。

  * 启动前端口已被占用时直接报错，与 `--wait-port` 相同。服务接受连接却一直不回应时，仍按 `--wait-timeout` 结束等待。

* `--wait-timeout <DUR>`：等待上限，默认 `30s`。到时以 `75` 退出，进程**继续运行**，并输出日志末尾与停止命令。

* 等待期间进程退出，则立即返回失败与日志末尾；进程以 `0` 退出时，退出码为 `1`。

**`ash restart <N | NAME>`**：停止任务，等其进程全部退出、`--wait-port` 或 `--wait-http` 的端口释放后，以原来的命令、目录、环境变量与就绪条件重新启动，输出与退出码同 `ash start`。用于改完代码后重启服务，省去先 `stop` 再 `again`。

* 停止之前先检查目录与 `--env-file` 是否仍然有效，无效时报错，旧任务继续运行。

* 新任务没有启动成功时，明确说明旧任务已经停止。

* 任务已经结束时直接启动。由 `ash run` 转入后台的任务如何处理，由实现确定并写入 Skill。

**`ash wait <N | NAME>... [--timeout <DUR>]`**：等待任务结束，输出与退出码和直接执行该命令相同。

* 等待上限默认 `110s`；到时任务继续运行，以 `75` 退出，显示最新输出与同样的提示。`75` 表示仍在运行，`124` 表示任务自身达到硬上限。

* 给出多个任务时，退出码规则同多目标的 `run`。

**`ash stop <N | NAME>... [--grace <DUR>]`**、**`ash stop --all`**

* 向进程组发送 SIGTERM，宽限期（默认 `5s`）后发送 SIGKILL。重复停止已结束的任务视为成功。

* `--all` 停止本会话的全部任务，但保留会话；连同会话一起结束使用 `ash end`。

**共同规则**

* **编号与名称通用**：`log`、`wait`、`stop`、`restart`、`again` 与 `status` 都接受两者。纯数字一律视为编号，因此名称至少含一个字母，其余规则与别名相同。

* `wait`、`stop` 与 `restart` 不带参数时不执行任何操作，以 `125` 退出，并列出正在运行的任务与可直接运行的命令，避免误停。

* **`ash status <N | NAME>`** 显示单个任务的状态、PID、目录、命令与运行时长。状态包括 `queued`、`running`、`exited`（含退出码）、`timeout`、`stopped`（由 `ash` 停止）、`cancelled`（因 `--fail-fast` 取消）、`lost`（监管进程消失，结果未知）。已结束的任务随日志一同保留。

* **多久没有输出**：命令仍在运行，且已有一段时间没有输出时，`ash status` 与 `ash wait` 注明时长，如 `no output for 95s`，供 Agent 判断是否卡死。`ash` 不因此终止命令：链接、安静的测试以及缓冲输出的程序，都可能很久没有输出。

* `ash start` 的日志达到 50 MB 时轮转，保留一份旧日志。行号从任务启动起连续计算，不因轮转而改变。

* **命令结束后遗留的进程**：命令自行把进程留在后台，且其输出已重定向到文件时（如 `--shell 'server > out.log 2>&1 &'`），这些进程不随命令结束而终止，因为可能是有意为之。

  * `ash` 在该次执行的输出末尾注明，并提示改用 `ash start`；进程组与其中进程的启动时间记入会话。

  * `ash stop <N>` 以原执行编号终止它们；`ash end` 与会话过期时一律终止，因此不会永久残留。

  * **自成会话的进程**（如 Gradle、Kotlin 与 Bazel 的常驻进程）脱离了命令的进程组。为找到它们，监管进程给每条命令设置环境变量 `ASH_RUN`，值由会话目录的标识与执行编号组成，命令启动的一切进程都会继承。命令结束时，`ash` 在本用户的进程中查找带有该标记、又不在命令进程组中的进程，按上述规则注明、列出与终止。

    * 之后才由这些进程启动的，同样带有标记，由 `ash status`、`ash stop` 与 `ash end` 查找。

    * 没有标记的进程不受影响，例如执行 `ash` 之前已在运行的 Gradle 常驻进程。`ash` 自身的监管进程抹去继承来的标记，因此命令中再调用 `ash` 启动的任务，不算该命令遗留的进程。

    * 命令超时或中止时，自成会话的进程不随之终止，只注明并列出，因为它们往往还服务于其他构建；`ash stop <N>` 停止任务时一并终止。

    * 要让进程在会话结束后继续运行，以 `env -u ASH_RUN <命令> &` 启动，写入 Skill。它即使仍在命令的进程组中，也不随 `ash end`、`ash stop`、会话过期或命令超时而终止，不列为遗留的进程。为与丢失全部变量的进程（如 `env -i`）区分，命令另有变量 `ASH_STARTED`：有它而没有 `ASH_RUN`，才是明确的意愿；两者都没有时照常终止。仍占用命令输出的进程，以及 `ash` 自己启动并等待的命令，不在此列。读不到变量的进程（如 macOS 自带的程序）同样照常终止。

  * 仍占用输出管道的进程按第 4 节终止；命令因超时或中止而结束时，进程组中的全部进程一并终止。

* **防止误杀**：元数据同时记录 PID 与进程启动时间，发送信号前两者须均匹配，避免 PID 被复用后误杀无关进程。

### 3.9 `ash eval`（Code Mode / 嵌入式 JS 脚本执行）

将多轮“执行 → 判断 → 过滤 → 聚合”压缩为单次调用，只在脚本结束时将提炼后的结果返回给 Agent。

`ash eval [-C <DIR> | -s <SLOT>] [--edit <PATH>]... [OPTIONS] (<CODE> | -f <FILE> | -)`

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

* 推荐带引号的 heredoc（`<<'EOF'`）。行内代码若用双引号，其中的 `$` 与反引号会被外层 Shell 先行展开。没有 heredoc 的环境使用 `-f`。

* **顶层异步包装**：引擎自动将脚本包裹在 `(async () => { ... })()` 中，可直接在顶层使用 `await`、`Promise.all` 与 `return`。报错的行号须与用户脚本的行号一致。

**选项**：支持 `--json`、`--timeout`、`--max-chars`、`--raw` 与 `-j`，优先级与默认值同 3.11。`-C` / `-s` 指定脚本内命令的默认目录，只能给出一个；省略时按 3.2 的规则确定。脚本本身不会转入后台。`--edit` 见下文“修改文件的范围”。

**Host API**（全局对象 `ash`）

| 接口 | 说明 |
| ----- | ----- |
| `await ash.run(cmd, opts?)` | 异步执行命令。`opts`：`{ input, slot, cwd, env, envFile, timeoutMs, detachAfterMs }`。返回 `{ code, stdout, stderr, errors, durationMs, slot, logPath }`，另有 `dir`、`status`、`signal`、`truncated`、`run`、`jobId`（转入后台时的任务名）、`notes` |
| `await ash.ard(args, opts?)` | 执行已安装的 `ard`，返回解析后的结果 |
| `await ash.aed(args, opts?)` | 执行已安装的 `aed`，返回解析后的结果。`opts.input` 为 `aed apply` 的修改内容。须以 `--edit` 列出可修改的文件 |
| `ash.slots()` | 同步返回当前会话的所有绑定：`[{ name, dir, envNames }]`。与 `ash status` 相同，不含环境变量的值 |
| `await ash.start(name, cmd, opts?)` | 启动后台任务。`opts`：`{ slot, cwd, env, envFile, waitPort, waitHttp, waitPattern, waitTimeoutMs, keep }`，等待条件的含义同 3.8。返回 `{ name, run, pid, status, dir, logPath }` |
| `await ash.wait(job, opts?)` | 等待任务结束，返回值与 `ash.run` 相同。`opts`：`{ timeoutMs }`，到时 `status` 为 `"running"`，`code` 为 `null` |
| `await ash.stop(job)` | 停止后台任务，规则同 3.8 |
| `await ash.status(job?)` | 给出 `job` 时返回单个任务，不存在则为 `null`；省略时返回所有任务的数组 |
| `await ash.log(job, tail?)` | 以字符串返回日志，`tail` 为末尾行数 |

`job` 为任务名或执行编号，含义同 3.8。

* **命令形式**：由类型决定，与 3.1 的两种写法对应。数组按 argv 直接执行，即使只有一个元素；字符串按命令行解析，如 `'cargo test 2>&1 | tail -50'`；经过系统 Shell 须写成 `{ shell: '...' }`。

* **目标目录**：以 `slot` 或 `cwd` 指定，两者互斥；都省略时使用脚本的默认目录。相对路径以调用 `ash` 时的目录为基准。环境变量优先级：命令前的 `KEY=VAL` > `opts.env` > `opts.envFile` > 默认目录或别名自带的环境变量 > 继承的环境。

* **转后台**：只有传入 `detachAfterMs` 时才会发生，因为脚本通常需要结果。到时返回 `{ status: "detached", jobId: "...", code: null }`，脚本可以继续做别的事，或以 `await ash.wait(jobId)` 等待。

* **何时返回，何时抛出**：命令非 `0` 退出、超时、被信号终止、找不到或无法执行时均**正常返回**，`code` 按 3.3 取值，`status` 按 3.5 取值。只有调用本身有误时才抛出：参数类型不对、含未知选项、命令行语法不支持、别名未绑定、目录不存在等。`ash.start` 启动失败、端口被占用、提前退出或等待超时时抛出，异常带有文字形式的 `code`（如 `port`、`not_ready`）与 `logPath`；未就绪的任务先停止再抛出，`keep: true` 也一样。

* **输出采集**：`stdout` 与 `stderr` 经由两条管道分别采集，因此与 3.4 的合并采集不同，两者之间的先后顺序无法保证。内容只剥离 ANSI 序列并处理 `\r` 覆盖，不经过 3.4 的折叠。`ash.start` 的任务使用合并日志，输出全部在 `stdout`。每个流最多返回 1 MB，超出时保留末尾，并将 `truncated` 置为 `true`。

* **`input`**：字符串，写入命令的 stdin 后关闭；省略时 stdin 仍默认关闭。内容再大也不得与输出互相等待而卡死；命令不读取它不算失败。内容不写入执行记录，因此 `ash again` 时须重新给出。

* **`errors`**：按 `ard` 的规则（见 3.4）识别出的报错，每项为 `{ text, logLine, file, line, column }`。`logLine` 是合并日志中的行号，可用 `ash log <N>:<行号>` 读取。

  * `file`、`line`、`column` 只在能可靠读出时给出：格式明确，且文件确实存在。否则为 `null`，不猜测。

  * 数量与单条长度均有上限，还有更多时注明。可以只对未成功的命令识别，以节省时间。

  * **`failedTests`**：日志中写明失败的每个用例，不设上限，每项为 `{ name, file, line, logLine }`，按日志中的顺序。认得的格式同 3.4。`errors` 最多 50 项，失败多时看不全，因此另列。

    * `file` 与 `line` 取该用例的说明中第一个位置可靠的报错，规则同上，不能确定时为 `null`；只有名称中含文件时（如 `tests/test_a.py::test_b`），`line` 为 `null`。`go test` 的位置不含所在的包，因此不给出。

    * 只有测试结果文件写明的用例列在最后，`logLine` 为 `null`。

  * **`reasons`**：来自测试结果文件的失败原因（见 3.4），每项为 `{ test, logLine, text }`，最多 100 项。日志中没有该用例时 `logLine` 为 `null`。

  * 识别不保证完整，空数组**不代表成功**，成功与否只看 `code`。

* **命令日志**：脚本内每条命令同样有执行编号与合并日志（见 3.8 的分流模式），`logPath` 始终有效。脚本过滤掉的内容因此仍可查阅，不必重跑。

* **并发**：`Promise.all` 发起的命令同样受 `-j` / `ASH_CONCURRENCY` 约束，超出的排队等待。后台进程不占名额。

**与 `ard`、`aed` 的分工**

`ash` 执行命令并找出报错，`ard` 取回相关代码，`aed` 修改。通常两次调用最合适，因为中间需要 Agent 判断怎样修改：

```sh
# 第一次：找到报错，取回所在的代码
ash eval - <<'EOF'
const test = await ash.run(['cargo', 'test']);
const at = test.errors.find(e => e.file);
if (!at) return { code: test.code, errors: test.errors, log: test.logPath };
const code = await ash.ard(['read', `${at.file}:${Math.max(1, at.line - 15)}-${at.line + 15}`]);
return { code: test.code, error: at.text, file: at.file, lines: code.lines };
EOF

# 第二次：修改并验证
ash eval --edit src/lib.rs - <<'EOF'
await ash.aed(['apply', 'src/lib.rs'], { input: `@@ replace
n < max
@@ with
n <= max
` });
const test = await ash.run(['cargo', 'test']);
return { code: test.code, errors: test.errors };
EOF
```

已经知道怎样修改时，一次调用即可。

* **`ash.ard` 与 `ash.aed`** 是薄封装：启动 `PATH` 中的程序，加上 `--json`，解析后返回其 `data`。两者不链接进 `ash`，可以单独升级。结果被截断时须注明，不得让脚本误以为完整。

* 工具报告 `error` 时抛出，异常带有它的 `code` 与 `message`，`aed` 的还带有各处问题与重试所需的信息。未安装或版本过旧时同样抛出，并说明需要的版本。

* **修改文件的范围**：`--edit <PATH>` 可重复，每次给出一个文件或目录，相对路径以调用 `ash` 时的目录为基准。没有 `--edit` 时，`ash.aed` 抛出异常并写明应加的选项；涉及范围以外的文件时同样抛出，且不修改任何文件。比较前先解析 `..` 与符号链接，执行后再核对 `aed` 报告的已修改文件。

* **`--edit` 与别名**：`@lib/a.rs` 这类路径在 `--edit`、`ash.aed` 的参数与 `aed` 的报告中含义相同，需要 `aed` 0.4.0 或更高版本。

  * 别名指向哪里由 `aed` 判断，`ash` 不另写一套规则：修改之前，先以 `aed diff` 询问该目录下一个新文件的位置，此命令不写入任何文件。没有别名的路径不增加这一步。`aed` 版本过旧、别名未知或含义不明时，抛出异常，不修改任何文件。

  * `ash.ard` 与 `ash.aed` 使用脚本所在的会话，即使命令在另一个仓库中执行，或会话由 `--session` 指定。

  * `--edit` 中的别名以脚本开始时的绑定为准。脚本随后把别名改绑到其他目录，不会扩大可修改的范围。检查在命令即将启动时进行，而不是在它开始排队时。

  * 报错中建议的 `--edit` 必须可以直接使用。如果文件在检查之后的瞬间仍被改到范围以外，异常须写明实际路径与撤销的命令。

* `--edit` 的用途是让批准命令的人看到会改哪些文件。它**只限制 `ash.aed`**，脚本仍可用 `ash.run` 修改任何文件，因此文档不得把它说成保护措施。

* 脚本随后失败或超时时，已完成的修改保留，不自动撤销，可用 `aed undo` 恢复。

* `aed` 的试用表明，帮助中没有示例的功能，Agent 很少使用。因此上面两次调用与一次调用的写法都须作为示例写入 `eval` 的 Skill，总 Skill 用几行说明三个工具各在何时使用。修改内容含反引号、`\` 或 `${` 时如何书写，也须说明。

**超时**

* `--timeout`（默认取 `ASH_TIMEOUT`）是整个脚本的墙钟时间，含排队时间。`timeoutMs` 只约束单条命令，从其实际启动时计时，省略则仅受脚本剩余时间约束。已转入后台的命令不再受脚本超时约束，改用 30 分钟的硬上限（`ASH_JOB_TIMEOUT`）。先到者生效：命令超时只使该命令返回 `code: 124`，脚本超时则终止整个脚本。

* 脚本超时须由两处共同保证：QuickJS 的中断回调处理 `while(true){}` 这类持续占用 CPU 的代码；Rust 侧的计时器处理正在 `await` 的脚本，此时没有 JS 在执行，中断回调不会触发。

* 既没有待执行的 JS 任务，也没有进行中的宿主操作，而脚本仍未结束时（如 `await new Promise(() => {})`），立即报错，不等到超时。

**结束与清理**

* 脚本以任何方式结束时，仍在运行或排队的命令（如遗漏了 `await`）一律终止或取消，并在提示中列出。

* 由本脚本以 `ash.start` 启动的后台进程在脚本结束时自动停止；以 `keep: true` 启动的除外。已按 `detachAfterMs` 转入后台的命令继续运行，并在提示中列出任务名。清理由监管进程完成，不依赖 JS 的 `finally`，因为脚本被中断或内存超限时 `finally` 不会执行。脚本启动前已在运行的后台进程不受影响。

**输出与预算**

* `return` 的值经 `JSON.stringify` 序列化后写入 stdout。没有返回值（或返回 `undefined`、函数）时，改为输出收集到的 `console.log` 内容。`console` 的其他方法一并收集。

* 有返回值时，`console` 内容不写入 stdout，而是落盘并提示行数与路径，最多保留 16 MB；`--json` 时见 `data.console`。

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

  * 含有与 `ard`、`aed` 分工的一段，三个工具的文字相同，标题写明只在已安装时适用：读代码与历史用 `ard`，修改用 `aed`，构建与测试用 `ash run`；直接调用 `ard` 与 `aed`，不经过 `ash run`，也不把测试接到 `ard`；修改与测试写在同一次调用中。

* **命令 Skill**：`run`、`log`、`again`、`use`、`end`、`status`、`start`、`restart`、`wait`、`stop`、`bind`、`unbind`、`eval`、`stats` 各一份，每份不超过 8,000 字符。`eval` 的一份包含完整的 Host API；命令行语法、转后台后的做法、`@<SLOT>` 与 `@all` 在 `run` 中说明，`ash @api --help` 输出 `run` 的 Skill。

* **选项列表由 `clap` 定义生成**，不手写，避免与实现不一致。

* **随版本发布**：Skill 只写当前版本已实现的命令，后续阶段的命令随其阶段加入。本文要求提示某个命令、而它尚未实现时，注明由后续版本提供，并给出现在能用的写法。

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
| `ASH_MAX_CHARS` | `8000` | 单个目标或单个脚本的输出字符预算；`ash log <N>:<范围>`（见 3.12）与 `ard`、`aed` 的输出（见 3.4）未设置时为 `30000` |
| `ASH_MAX_TOTAL_CHARS` | `24000` | 单次调用的总输出字符预算；其中有 `ard` 或 `aed` 的输出时，未设置为 `30000` |
| `ASH_CONCURRENCY` | `4` | 多目标执行与脚本内 `ash.run` 的默认最大并发数 |
| `ASH_DIFF` | `on` | 是否输出变化报告（见 3.12），`off` 表示关闭 |
| `ASH_STATS` | `on` | 是否累计输出的字节数（见 3.13），`off` 表示关闭 |
| `ASH_JS_MEM_MB` | `64` | `ash eval` 的 JS 堆内存上限（MB） |

`ash` 自己设置的 `ASH_RUN` 与 `ASH_STARTED` 不是配置，见 3.8。这些环境变量只作用于 `ash` 程序，不影响把 `ash` 作为库的程序（见 3.14）。

### 3.12 重复执行与变化报告

Agent 在一轮中会反复执行同一条命令，重复的输出占用大量 Token。

**执行编号**：会话内每次执行的每个目标都有一个递增编号，显示在头部（`#12`）。编号在加锁时分配，并发调用不会重复；`end` 之后继续递增，只有 `ash end --delete-logs` 之后，或日志已全部到期删除时才重新开始。

* **`ash log [N | NAME][:<START>-[<END>]] [--tail N]`**：读取一次执行的日志，已结束的与仍在运行的都用它。已结束的默认按 3.4 折叠，仍在运行的默认显示末尾 20 行；`--tail` 与行号范围只输出对应的行。省略编号时为本会话最近一次执行。受字符预算限制，未完时给出下一条命令。`--raw` 原样输出。

  * **行号范围的预算为 30,000 字符**，其余写法仍为 8,000，因为给出范围的人已经知道要看哪些行。`--max-chars` 与 `ASH_MAX_CHARS` 优先。范围内的行不折叠；仍放不下时，给出从下一行开始的命令，依次执行，每行恰好出现一次。单独一行就超出时截断，并给出能取得整行的命令，如 `ash log 12:700 --raw`。

  * **只看新增的日志**：`ash start`、`restart`、`wait`、`status <NAME>` 与 `ash log` 的输出都写明任务日志已到第几行，并给出接着读的命令，如 `ash log 13:381-`。省略 `<END>` 表示到目前为止，同样按预算折叠。例如先发一个请求，再看它触发了哪些日志。

  * 提示中使用编号而不是名称，因为重启后同名任务是另一次执行，行号重新开始。

  * 没有新内容时写明，并以 `0` 退出。所求的行已因轮转删除时也写明，不以其他行代替。末尾尚未写完的一行，既不遗漏也不重复。

  * **不设隐藏的读取位置**（如 `--new`）：多个 Agent 共用会话，或上下文被压缩后，会漏看日志而不自知。

* **`ash again [N | NAME]`**：以相同的命令、目录与选项再次执行，由 `ash start` 启动的仍以同名在后台启动，可另加执行类选项。省略编号时重复最近一次构建、测试、检查或 lint 的全部目标，给出编号时只重复那一个；头部注明重复的是哪条命令。环境变量按当前的会话与别名重新取值；会话已换到别的目录时，仍在原目录执行，使用当时的环境变量；别名已改绑到其他目录或已解除时报错。读过 `--stdin` 的命令须重新给出输入。`ash` 无法判断命令是否适合重复执行，Skill 中须说明。

  * **省略编号时不重复 `ard` 与 `aed`**：`ash again` 用于修改之后再次构建或测试，如 `aed apply FILE <<'AED' && ash again`。因此跳过只执行 `ard` 或 `aed` 的调用（怎样认出见 3.4），取最近一次其他命令。否则同一处修改会再做一遍，且每次都报告成功。

  * **省略编号时只重复构建与测试一类的命令**：按以下依据认出，其余一律跳过。一个也没有时不执行任何命令，列出最近几次的编号。

    * 工具本身，如 `cargo test`、`tsc`、`make`；脚本或任务的名称中有这类词，如 `./run-tests.sh`、`npm run lint:css`。`env`、`timeout`、`uv run`、`npx`、`sh -c` 等只看其后的命令。

    * 名称看不出的脚本（如 `sh t.sh`）：输出末尾有测试工具的汇总，或在本会话中已于同一目录执行过两次（例如用过一次 `ash again <N>`）。比认出的那次更新、却认不出的命令，在末尾注明编号。

    * `ash start` 的任务通常是服务，看不出时不算。

  * **一行中还有会造成改动的命令**，如 `git push`、发布、部署、`sed -i`：与 `aed` 同样去掉，头部注明，如 `again #12 without git push: cargo test`。

  * **只看本工作区**：多个 Agent 常共用一个会话，各用一个 git worktree 或 jj workspace。省略编号时只考虑从同一工作区调用的执行，不论命令在哪个目录中执行（如 `-C ../lib`、`@lib`）。记录中的 `caller` 写明从哪个工作区调用；旧记录没有它，以执行的目录为准。不在任何仓库中时，以目录本身及其上下级为准。没有可重复的时，列出其他工作区的执行及其目录。变化报告同样不与其他工作区的执行比较。

  * **分布在几个工作区时不猜**：会话开始（或上次 `end`）以来，可选的构建与测试在不止一个工作区执行过时，省略编号的 `ash again` 以 `125` 退出，不执行任何命令，逐个列出各工作区最近的一次，并给出 `ash @<NAME> again`，没有别名的给出 `ash again <N>`。否则改了 a，重跑的却是 b 的测试，通过了也看不出错。

    * 有别名的目录与仓库的根目录各算一个工作区，执行所在目录以最内层的为准。因此同一仓库中的两个别名是两个工作区。

    * 一次调用涉及多个目录时（如 `ash @all`）视为整体：最近一次已覆盖其他各次的工作区时，照常全部重复。

  * **`ash @<NAME> again`**（也可写成 `ash again @<NAME>`）只看该别名的工作区，不论由谁、从哪里调用；没有可重复的时报错，绝不改用其他工作区的执行。

  * **一行中既有 `aed` 又有其他命令**：去掉含 `aed` 的步骤，执行其余部分，头部注明，如 `again #12 without aed: cargo test`。其余步骤按 `aed` 已成功处理：`A && aed ... && B` 成为 `A && B`，`A; aed ... && B` 成为 `A; B`。由 `aed` 读取的 `--stdin` 不必重新给出。`ard` 的步骤保留，因为重复读取没有害处。

  * **去掉之后的含义不明确时**，如含有 `||`，或 `--shell` 中的 `for` 与 heredoc，报错并给出带编号的写法，不执行任何命令。脚本文件或 `sh -c` 中的 `aed` 无法认出。

  * **没有其他命令时**报错，同样给出带编号的写法。

  * **给出编号时照原样重复**，包括其中的修改，因为这是明确的要求。

**变化报告**：命令再次失败时，只详细显示与上次不同之处。

```text
[api] #14 /repo/api exit=101 (9.9s)
[ash] same command as #12: 1 new, 2 unchanged, 1 not seen this time; 320 lines
new:
  test parse_header ... FAILED
  thread 'parse_header' panicked at src/a.rs:40:5:
  assertion `left == right` failed
summary, which has changed:
  test result: FAILED. 211 passed; 3 failed; 0 ignored; finished in 9.80s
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

  * 两份完整日志中都识别出报错，且报错没有多到无法全部保存，日志均不超过 16 MB；

  * 报告比正常输出短；或不超过 2,000 字符，且短于命令的原文。

* **比较单位是一处失败**，即一条报错行、属于它的上下文，以及紧接其后的报错行，而不是单独的行。有名称的失败（如 `---- name stdout ----`、pytest 的 `___ name ___`、Gradle 的 `Class > name FAILED`）整段作为一处，其中任何一行改变都完整显示。比较基于完整日志，不是折叠后的文本。

* **每个失败的用例只算一次**，不论它的名称出现几次：运行时的结果行、详情的标题与末尾的列表合为一处，用例的识别与 3.4 相同。编译器的报错被构建工具重复打印时同样只算一次。

* **汇总行不算失败**：只说明数量或哪一部分失败的行（如 `test result: FAILED...`、`=== 1 failed, 2 passed ===`、`BUILD FAILED`、`make: *** [test] Error 1`）不计入三个数字，另行列出：有变化的在 “summary, which has changed”，其余在 “summary, as in #N”，各最多 10 行。只认整行形式明确的写法，其余仍算失败；一份日志中只有汇总行时不做比较，照常显示输出。因此工具报告了 `ash` 认不出的失败时，仍能从汇总看出。

* **匹配**只忽略行号、行首的时间、耗时、内存地址、线程号、列表中的序号与临时路径，不考虑先后顺序；其他任何差异，包括断言中的数值，都视为新的报错并完整显示。因此只在表示耗时的位置忽略时间，断言中的 `3s` 与 `4s` 不同。

* 未识别为报错、但上次没有出现过的行，另列一节 “new, but not recognised as an error”，最多 10 行，避免漏掉识别不出的报错。

* 不再出现的报错写作“not seen this time (fixed, or not reached)”，不声称已修复，因为构建可能提前中止。

* 命令成功时不做变化报告：`git status`、`git diff` 这类命令的输出本身就是结果。

* `--full` 或 `ASH_DIFF=off` 关闭比较。`--json` 与 `ash eval` 始终返回完整结果，不做比较。

**实测**：在 `ard` 0.7.0 中引入两处错误，连续运行 `cargo test --no-fail-fast`（5 个测试目标）5 次，第 2 次之后修复一处。以 8,000 字符预算折叠，共输出 35,134 字符；第 2 至 5 次改用变化报告的原型后为 14,392 字符，减少 59%，且每次报告都包含当次所有失败的测试名。逐行比较的原型则没有节省，因此以一处失败为单位。

### 3.13 `ash stats`（统计节省）

```text
[ash] since 2026-12-01: 412 calls, 3.1 MB printed, 402.7 KB shown (87% less)
      about 674,000 tokens less, at 4 bytes each
today:   12 calls, 230.1 KB printed, 14.0 KB shown (93% less)
...
[ash] only these numbers are kept, on this machine: ...; ASH_STATS=off stops it
```

* **统计什么**：命令写入日志的字节数，与 `ash` 实际显示的字节数（含头部与提示），按日期与子命令累计。计入 `run`、`again`、`wait`、`eval` 与 `log`；转入后台的命令在结束时计入。`ash log` 只增加显示的一方，因为它是省略的代价。

* **只存数字**：文件中只有日期、子命令、次数与两个字节数，没有命令、输出、目录或会话。只存于本机，`ash` 不发送任何数据，也没有发送数据的代码。删除该文件即清空。

* **位置**：`$XDG_STATE_HOME/ash/stats`；未设置时，在 macOS 上为 `~/Library/Application Support/ash/stats`，在 Linux 上为 `~/.local/state/ash/stats`。不放在会话目录，因为要跨会话累计。

* 每次调用只追加一行，达到 32 KB 时合并，60 天以前的按月累计。写入失败时不提示，不影响命令。

* Token 按每 4 字节一个估算，只反映量级。没有 `ash` 时 Agent 本会读到多少，无从得知。Skill 须写明这两点。

### 3.14 作为库使用（`ash::embed`）

其他程序可以把 `ash` 作为 Rust 库，由它启动命令，自己决定状态放在哪里、以什么名义说话。第一个使用者是 `arc`：它经 SSH 在远端机器上执行命令，断线后命令继续。

**范围**：公开的接口只有 `ash::embed` 一个模块，其余模块供 `ash` 程序自己使用，不在文档中列出，可随时改动。`ash` 命令行的行为不因此改变。

```rust
fn main() -> Result<(), embed::Error> {
    embed::init(); // 必须是 main 的第一步
    let host = Host::open(Path::new("/home/me/.local/state/arc"), "arc", |hint| {
        format!("arc {} linux#{}{}", hint.verb, hint.run, hint.rest)
    })?;
    let run = host.start(Command::line(Path::new("/repo/api"), "cargo test"))?;
    // 从这里起，本进程可以结束或被终止
    let run = host.wait(run.number, Some(Duration::from_secs(15)))?;
    print!("{}", host.text(run.number, 8000)?);
    Ok(())
}
```

| 调用 | 作用 |
| ----- | ----- |
| `embed::init()` | 本进程若是监管进程或清理进程，则在此完成工作并退出；否则立即返回 |
| `Host::open(目录, 名称, 写提示的函数)` | 打开状态目录，没有则创建 |
| `Command::program` / `line` / `shell` | 3.1 的三种写法，另有 `dir`、`label`、`env`、`env_files`、`tag`、`ready` 与 `time_limit` |
| `start` | 启动，返回时命令已独立运行 |
| `run`、`runs`、`wait`、`stop` | 查询一次、列出全部、等待、终止 |
| `wait_until_ready` | 等到服务就绪、结束或到时 |
| `text`、`lines`、`raw` | 折叠后的输出、指定的行、原始日志 |
| `printed` | 与前两项内容相同，但输出、省略数量、报错行数、注意事项等各为单独的字段，可序列化为 JSON |
| `count_lines` | 日志现有多少行，会读取整份日志 |

* **监管进程**：`ash run` 的监管进程是 `ash` 自身的副本（`fork`），只能用于单线程的进程。作为库时，调用方可能有多个线程，因此总是重新启动调用方自己的程序，由 `init` 接管。没有调用过 `init` 时，`open` 报错，不启动任何进程。在 Linux 上，程序文件已被新版本替换时，仍启动正在运行的那一份。

* **一启动就独立**：监管进程写好记录、确认之后，`start` 才返回，命令也才开始执行。此后调用方退出、被 SIGKILL 终止或连接断开，都不影响它。`start` 返回错误时，没有任何命令在运行；调用方在 `start` 期间被终止时，或者有一条记录且命令照常执行，或者什么都没有启动。监管进程在写记录之前发现调用方已不在时放弃启动，因此调用方死后，查到没有记录即可放心重新启动，不会过一会儿又冒出来。

* **标记**：`Command::tag` 是调用方的任意文字，在命令启动前随记录写入，由 `Run::tag` 取回，不显示，也不传给命令。请求编号可以放在这里。`ash` 不检查重复：两个调用方同时查询再启动时，须由它们自己加锁。

* **环境变量文件**：`Command::env_files` 的格式与 `ash run --env-file` 相同，在启动时读取，有误则不启动。`env` 优先于文件。记录中只有路径，其中的值在 `text`、`lines`、`raw`、`printed` 与 `Run::command` 中显示为 `***`，规则见 3.7；本机上的日志文件仍是原文。

* **就绪**：条件随命令给出（`port`、`http`、`pattern`，须同时满足），与 `ash start` 的规则相同，启动前检查端口是否空闲。条件保存在记录中，因此断线后可由另一个进程继续等待。

* **何时结束**：命令自己结束、到达 `time_limit`（默认 30 分钟）、日志达到 1 GB，或调用 `stop`。`time_limit` 为 `None` 时视为服务，没有时间上限，日志按 50 MB 轮转。没有会话过期：多久没有人查询都不会终止。

* **编号**：同一个状态目录中从 1 递增，不重复，跨调用、跨进程与线程。

* **状态目录**：`ash` 只使用其中的 `jobs/`，权限为 `0700`，同一目录中的其他文件不读取也不改动。已结束的执行，日志与记录保留 7 天，由 `open` 顺带启动的独立进程清理，每 10 分钟至多一次。

* **重启**：`ash` 程序的状态在临时目录中，作为库时则可能跨过重启。记录中写有系统启动的标识（仅 Linux；macOS 的进程启动时间是绝对时间，不需要），重启前未结束的显示为 `lost`，其中的进程编号不再使用，不会误终止其他进程。重启时 init 先发出 SIGTERM 的，可能显示为 `stopped`。

* **名称与提示**：`[ash]`、`[ash: … left out]` 与报错中的 `ash` 换成调用方的名称；`ash log 12:22-240` 这类命令由调用方的函数写出，得到动词（`log`、`wait` 或 `stop`）、编号与其后的文字。只属于 `ash` 命令行的建议（`ash end`、`ash start NAME`、`--timeout`）省略。

* **`ash eval` 是可选的 Cargo feature**，名为 `eval`，默认开启。`default-features = false` 时不编译 `rquickjs`。`ash` 程序本身总是带有它，关闭时只能构建库。

* **调用方须自行保证**：状态目录在本机磁盘上，多台机器共用主目录时各用各的；系统会在用户注销时终止其全部进程的（systemd 的 `KillUserProcesses=yes`），`ash` 无法避免；`env` 与命令中的值以明文存于记录，仅本用户可读。

* **新旧版本共用状态目录**：旧版本启动的服务可能在升级后仍在运行，也可能有另一台电脑上的旧版本来查询，因此两个方向都必须可行：互相查询、读取日志、等待与终止。`runs/<N>.json`、`session.json` 与日志旁的文件按以下规则固定为第 1 版格式（`"schema": 1`），0.6.0 至 0.6.2 写出的记录也符合：

  * 已有字段的名称、类型、含义不变，必有的字段一直写出。

  * 可以增加可省略的字段。不认识它的版本忽略它，且不能因此做错事；改写 `session.json` 时原样保留顶层的未知字段。

  * 其他改变（例如新的 `status` 取值）须使用更高的 `schema`，且只用于确实包含这种内容的记录。旧版本遇到时报错并说明需要新版本，`runs()` 也报错而不是漏掉它，以免调用方误以为没有执行过；清理时不删除这样的记录与日志，不改动这样的会话。

  * 停止的方式（`runs/<N>.stop` 与信号）、`ASH_RUN` 的写法与以编号开头的文件名同样固定。

  * `ash` 命令行使用同一格式，读写现有文件的行为没有改变。

**尚未提供**，等使用者的设计确定后再加：输入（stdin）、任务名、`restart`、`again` 与变化报告、可调的保留时间。

## 4. 非功能需求

1. **极致性能与低开销**：`ash` 自身调度开销 `< 10ms`（Release 构建，单目标，不含子进程自身耗时与折叠）。第 1 阶段在 CI 的 Apple 芯片上实测，中位数增加 6.6ms；Linux 的数字见 4.4；v0.6.1 在 5 至 10ms 之间，随运行机的负载变化。折叠只在输出超过 2,000 字符时发生，在 Linux 上实测 109 KB 日志约 30ms，8 MB 约 0.7 秒，20 MB 约 0.3 秒（不合并相同的内容）。读取测试结果文件只在 Gradle 或 Maven 的测试失败时发生，同样实测 40 个失败约 15ms，1,000 个文件共 5,000 个失败约 0.6 秒，最多 2 秒。嵌入式 JS 引擎冷启动 `< 5ms`，且只在 `ash eval` 时加载。超过 8 MB 的日志以流式处理，内存占用不随输出总量增长。

2. **进程树清理**：

   * 前台命令或 JS 脚本超时，或 `ash` 收到 SIGINT / SIGTERM / SIGHUP 时，终止整个子进程组，脚本则终止其启动的所有进程组（`setpgid` + `killpg`，先 SIGTERM，2 秒后 SIGKILL），并输出已采集的内容。

   * 主命令已退出但组内仍有进程占用输出管道时，最多再等待 500ms，随后终止剩余进程并返回，避免无限等待。不占用输出管道的进程不在此时终止，按 3.8 记入会话，由 `ash stop`、`ash end` 或会话过期终止。

   * `ash` 自身被 SIGKILL 时，由监管进程完成清理。

   * 管道中的进程共用一个进程组；命令行依次产生的多个进程组由监管进程一并记录与终止。

   * **已知边界**：自行调用 `setsid` 脱离进程组的后代进程，按 3.8 以环境中的标记查找；清空了环境变量的，以及 macOS 自带的程序（系统不允许读取其环境变量），不保证能清理；命令转入后台后，监管进程自身被 SIGKILL 时同样不保证。文档须如实说明。

3. **名称冲突处理**：

   * macOS 没有自带名为 `ash` 的命令。Alpine Linux 与 BusyBox 自带的 `ash` 是 Almquist Shell：只要本工具所在目录在 `PATH` 中靠前，即使没有覆盖 `/bin/ash`，也会遮蔽系统命令。安装脚本若发现已有其他 `ash`，安装到 `~/.aglet/bin/ash` 且不修改 `PATH`，提示以完整路径调用。任何情况下都不得写入 `/bin`。

   * crates.io 上的 `ash` 已被 Vulkan 绑定库占用。如需发布，包名使用 `aglet-ash`，二进制名仍为 `ash`；但前提是 `ard` 先发布到 crates.io，因为发布的包不能依赖子模块。预编译二进制的分发不受影响。

4. **平台差异**：

   * **Linux 的程序**以 `x86_64-unknown-linux-musl` 与 `aarch64-unknown-linux-musl` 构建，静态链接，在 Alpine 与使用 glibc 的发行版上相同。

   * **状态目录**在 `/tmp/ash-<UID>`。部分发行版会定期清理 `/tmp`，或在重启时清空，日志可能早于 7 天消失。

   * **没有 init 的容器**：监管进程会收养并回收命令留下的孤儿进程，因此终止与残留检查不受影响。监管进程自己结束后，若 1 号进程不回收子进程，会留下僵尸进程，与任何后台程序相同；以 `docker run --init` 启动可避免。

   * **注销时终止用户进程的系统**（systemd 的 `KillUserProcesses=yes`）会一并终止后台任务，显示为 `stopped` 或 `lost`。

   * **开销**：与 Mac 相同，中位数须低于 10ms，由 CI 在两种架构上检查，实测 x86_64 增加 4.7ms，aarch64 增加 4.8ms。

## 5. 技术架构与核心依赖

独立仓库，采用 **Library (`src/lib.rs`) + Binary (`src/main.rs`)** 架构：

```
ash/
├── Cargo.toml
├── vendor/ard        # 子模块，与 aed 的做法相同
└── src/
    ├── lib.rs        # 调度引擎与统一结果数据结构
    ├── embed.rs      # 供其他程序使用的接口，见 3.14
    ├── voice.rs      # 以谁的名义输出：名称与提示中的命令
    ├── main.rs       # clap CLI 入口（含 @slot 语法糖预处理，以及区分有无 `--`）
    ├── session.rs    # 会话 ID、状态文件、文件锁、use / end / status / bind 与过期回收
    ├── cmdline.rs    # 命令行解析，不支持的语法给出改写建议
    ├── supervisor.rs # 监管进程：执行命令行、排队、硬上限
    ├── protocol.rs   # ash 与监管进程的连接、帧与断开处理
    ├── capture.rs    # 输出采集：合并与分流两种模式
    ├── process/      # 进程组、进程身份校验；平台相关的代码只放在这里
    ├── fold.rs       # 调用 ard 折叠日志、预算分配
    ├── chosen.rs     # 认出 ard 与 aed 的输出，原样显示
    ├── focus.rs      # 从整份日志中选取要显示的部分
    ├── excerpt.rs    # 按行号显示日志的一部分
    ├── condense.rs   # 合并通过的用例与同类警告
    ├── passing.rs    # 测试全部通过时的一行汇总
    ├── failures.rs   # 失败用例的名称
    ├── results.rs    # 把测试结果文件中的原因对应到失败用例
    ├── results/      # 读取 JUnit XML
    ├── secrets.rs    # 遮盖 --env-file 中的值
    ├── encoded.rs    # 查找编码后的值
    ├── stats.rs      # 本地统计
    ├── rerun.rs      # 变化报告与 again
    ├── summary.rs    # 只说明数量的汇总行
    ├── output.rs     # 文本与 JSON 输出
    ├── hints.rs      # 写错时给出的正确写法
    ├── jobs.rs       # start / restart / wait / stop / log，就绪等待与日志轮转
    ├── eval.rs       # 嵌入式 JS 引擎（Code Mode）、Host API 绑定、超时与内存中断
    ├── skills.rs     # 帮助信息：填入由 clap 生成的选项列表
    └── skills/       # 每个命令一份 SKILL.md 模板
```

**核心 Crates**：

* CLI 解析：`clap` (v4)

* 并发与超时：标准库的线程，不用 `tokio`，启动更快、依赖更少。JS 引擎在一个线程中，耗时的操作在其他线程中

* 序列化：`serde`, `serde_json`

* 日志折叠：`ard`，以子模块 `vendor/ard` 引入并固定提交，设 `default-features = false`，不含 PDF 与各语言语法。原型实测二进制约增加 0.6 MB。`ard::digest::read_file` 现已公开，流式读取，无需先改动 `ard`；若 `ard` 提供直接读取折叠结果各行的接口，可省去经由 JSON 的转换。升级 `ard` 时须重跑第 7 节第 10、11 项

* ANSI 清洗：与 `ard` 相同的代码，用于未超出预算的输出与 `ash.run` 的返回内容。不用 `strip-ansi-escapes`，因为它会删除制表符。`ard` 若公开 `digest::feed`，可去掉这份副本

* 命令行解析：自行实现，范围见 3.1

* 平台接口：`libc`

* 就绪匹配：`regex`

* 嵌入式 JS 引擎：`rquickjs`（Phase 5，可选的 feature `eval`；QuickJS-NG，增量约 1–2 MB，原生支持 `async/await`、内存上限与超时中断；备选纯 Rust 方案 `boa_engine`）。与 `ard` 依赖的 `tree-sitter` 一样，编译时需要 C 编译器，用户使用时不需要

* 发布构建启用 LTO，程序约 5.5 MB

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

* [ ] 在 Apple 芯片的 CI 上运行单元测试与集成测试，覆盖第 7 节 Phase 1 各项。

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

* [ ] 实现 `input`、`errors`、`ash.ard`、`ash.aed` 与 `--edit`。CI 中安装 `ard` 与 `aed` 以测试两者。

* [ ] 增加 `eval` 的 Skill，含与 `ard`、`aed` 配合的示例；覆盖第 7 节 Phase 5 各项。

### Phase 6 — 联调与多目标 (v0.6.0)

* [ ] 实现 `ash log <N>:<START>-`，并在任务输出中写明日志已到的行。

* [ ] 实现 `ash restart`、`--wait-http`、`--env-file` 与 `--fail-fast`。

* [ ] 在 `ash status` 与 `ash wait` 中显示多久没有输出。

* [ ] 更新相应的 Skill；覆盖第 7 节 Phase 6 各项。

以下三项评估后未收入：

* **由 `ash` 分配空闲端口**：有的框架不读取 `PORT`，等实际需要时再做。

* **`ash log --grep`**：`ard search` 已能搜索日志文件。

* **`ash wait --any`**：脚本中以 `Promise.race` 配合 `ash.wait` 实现。

### Phase 6.1 — 试用反馈 (v0.6.1)

* [ ] 失败用例逐个列出；遮盖 `--env-file` 中的值；较短的失败输出不再用满预算。

* [ ] 合并通过的用例与同类警告；不多于原文；折叠出错时显示原文；`ash stats`。

* [ ] 以真实的 Gradle 项目测试，并能清理自成会话的常驻进程。

* [ ] 更新相应的 Skill；覆盖第 7 节 Phase 6.1 各项。

### Phase 6.2 — 日志与失败原因取得全 (v0.6.2)

范围：3.4 的测试结果文件、3.6 的 `ash end` 与 3.12 的行号范围预算，来自 0.6.1 的试用反馈。

* [ ] `ash end` 保留日志，`--delete-logs` 删除；编号继续递增。

* [ ] `ash log <N>:<范围>` 默认显示 30,000 字符。

* [ ] 从 Gradle 与 Maven 的测试结果文件补充失败原因。

* [ ] 更新相应的 Skill；覆盖第 7 节 Phase 6.2 各项。

Phase 6.1 中的合并、不多于原文、出错时显示原文与本地统计参考了 [rtk](https://github.com/rtk-ai/rtk) 的思路，没有使用它的代码。以下各项评估后未收入：

* **改写命令的钩子**（在宿主调用 Bash 之前把命令换成 `ash run`）：按要求暂不加入。

* **各命令专用的过滤器**：`git`、`ls`、`grep` 等逐个编写的摘要维护量大，且会丢失内容。`ash` 只处理通用格式，其余依靠预算与日志。

* **代理模型请求、以便宜的模型压缩输出**：超出命令执行器的范围。

### Phase 6.3 — Linux 与作为库使用 (v0.6.3)

* [ ] 正式支持 Linux x86_64 与 aarch64，CI 在三个平台上运行全部测试，另在没有 init 的 Alpine 容器中测试进程清理。

* [ ] 实现 `ash::embed`，示例 `examples/remote.rs` 按 `arc` 的方式使用它，在 CI 中构建并运行。

* [ ] `ash eval` 改为可选的 feature。覆盖第 7 节 Phase 6.3 各项。

### Phase 6.4 — 数量准确与编码后的密钥 (v0.6.3)

范围：3.7 的遮盖与 3.12 的变化报告，来自 0.6.2 的试用反馈。

* [ ] 汇总行不计入失败，每个失败的用例只算一次；以各工具的实际输出测试。

* [ ] 遮盖 Base64、十六进制与 `%XX` 写法的值。

* [ ] 更新相应的 Skill；覆盖第 7 节 Phase 6.4 各项。

### Phase 6.5 — 与 `ard`、`aed` 配合 (v0.6.4)

范围：3.4 中 `ard` 与 `aed` 的输出，来自 `ard` 的反馈。

* [ ] 命令只执行 `ard` 或 `aed` 时原样显示，预算为 30,000 字符。

* [ ] 更新相应的 Skill；覆盖第 7 节 Phase 6.5 各项。

### Phase 6.6 — 改完接着测 (v0.6.4)

范围：3.4、3.9、3.10 与 3.12，来自三个工具配合使用的实测。

* [ ] `ash again` 不重复 `ard` 与 `aed`。

* [ ] 测试全部通过时只留一行汇总；`ash.run` 返回全部失败的用例。

* [ ] Skill 写明三个工具的分工；覆盖第 7 节 Phase 6.6 各项。

### Phase 6.7 — `--edit` 与别名 (v0.6.5)

范围：3.9 中修改文件的范围，来自与 `aed` 0.4.0 配合使用的实测。

* [ ] `--edit` 与 `ash.aed` 认得 `ash bind` 的别名，范围以外的文件在写入前拒绝。

* [ ] CI 改用 `aed` 0.4.0 与 `ard` 0.10.0 的安装包；覆盖第 7 节 Phase 6.7 各项。

### Phase 6.8 — 只重复该重复的，不漏失败的原因 (v0.6.5)

范围：3.4、3.6、3.8 与 3.10，来自试用反馈。

* [ ] 不带编号的 `ash again` 只重复本工作区的构建与测试。

* [ ] `ash use` 选定的目录按工作区保存，不影响其他工作区。

* [ ] `env -u ASH_RUN` 启动的后台进程不被终止。

* [ ] 折叠输出不漏失败的用例及其原因；覆盖第 7 节 Phase 6.8 各项。

### Phase 6.9 — 没有 `.git` 的 jj workspace (v0.6.6)

范围：3.6 中的会话 ID，来自读代码时的发现。

* [ ] 只有 `.jj` 的工作区，各子目录使用同一个会话；覆盖第 7 节 Phase 6.9 各项。

### Phase 6.10 — 按别名重复，按别名指定目录 (v0.6.7)

范围：3.7 与 3.12，来自试用反馈。

* [ ] `ash again` 不在几个工作区之间猜测，`ash @<NAME> again` 指定其中一个。

* [ ] `-C` 等处接受 `@<NAME>/<路径>`；覆盖第 7 节 Phase 6.10 各项。

### Phase 7 — 分发与生态 (v0.7.0)

* [ ] 由 GitHub Actions 自动构建 `aarch64-apple-darwin`、`x86_64-unknown-linux-musl` 与 `aarch64-unknown-linux-musl` 的二进制。

* [ ] 接入 `aglet-dev/homebrew-tap` 与 `aglet.dev/install/ash.sh` 一键安装脚本，含第 4 节的名称冲突检测。安装脚本在其他平台上直接报错，说明尚不支持。

### Phase 8 — 其他平台 (v0.8.0)

* [ ] 按附录 A 支持 Intel Mac 与 Windows，每个平台都须通过第 7 节全部各项。

## 7. 验收标准 (Acceptance Criteria)

**Phase 1**

1. **多目录隔离**：并发对 3 个目录执行命令，其中 2 个以不同退出码失败，且命令行中靠后的先结束。输出按命令行顺序分组、无混行，各目录退出码准确，`ash` 返回靠前那个失败目录的退出码。

2. **执行前检查**：3 个目录中有 1 个不存在时，返回 `125`，且另外 2 个目录中的命令均未执行。

3. **参数原样传递**：`ash run -C <DIR> -- <打印参数的程序> 'a b' '$HOME' '&&'` 中，子进程收到的 3 个参数与输入完全一致。路径含空格的程序以 `--` 加单个参数、以及在命令行中加引号，均能执行；3.1 所列写反的两种情况都给出正确写法，且不执行任何命令。

4. **命令行**：除 3.1 注明的差异外，同一组命令行的结果与 `sh` 相同，覆盖 3.1 语法表的每一行、优先级，以及 `> f 2>&1` 与 `2>&1 > f` 的区别。测试使用自带的小程序，不依赖系统命令。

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

20. **会话过期**：过期后，依赖会话目录的 `run` 在执行 `use` 或 `end` 之前都返回 `125` 并给出 `ash use <原目录>`，命令未执行；从未 `use` 的会话则在当前目录执行。

21. **`ash end`**：执行后没有残留进程，目录、别名与任务名已忘掉，日志仍可读（见第 56 项）。命令结束后遗留、且输出写入文件的进程，在该次输出与 `ash status` 中列出，`ash end` 与会话过期后不再存在。

**Phase 3**

22. **自动转后台**：命令运行 3 秒后以 `7` 退出，`--detach-after 1s` 时 `ash` 约 1 秒后返回 `75`。随后 `ash wait` 返回 `7`，日志包含全部输出，没有缺失；以编号代替任务名结果相同。时长分布在软阈值前后的短命令执行 1,000 次，日志与退出码全部正确，没有命令被误终止。1 秒内结束的命令与关闭该功能时结果相同。

23. **转后台后的硬上限**：`--detach-after 1s --timeout 2s` 执行长命令，约 2 秒后命令被终止，`ash wait` 返回 `124`。`wait` 自身到时则返回 `75`，命令继续运行。

24. **多目标转后台**：8 个长命令以 `-j 2 --detach-after 1s` 执行，约 1 秒后返回，之后同时运行的始终不超过 2 个，全部执行完毕。另有目标已失败时，返回该失败的退出码，末尾同时列出失败与 `ash wait` 的完整命令；`--json` 的 `next` 为同一条 `ash wait`。

25. **命令行转后台**：`'sleep 2 && <写文件>'` 转后台后，第二条命令仍会执行。

26. **退出码保留**：以 `ash start` 启动一个 1 秒后以 `7` 退出的命令，之后 `ash status <NAME>` 显示 `exited` 与退出码 `7`。`ash start` 对命令三种写法的处理与第 3 项相同。

27. **停止与端口释放**：启动会派生子进程的服务，`ash stop`、`ash end` 与会话过期后，子进程全部退出、端口可重新绑定；`ash stop <N>` 能终止第 N 次执行遗留的进程；元数据中的 PID 与启动时间不匹配时，不发送任何信号。`ash stop` 不带参数时，不停止任何任务。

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

38. **`input`**：10 MB 的 `input` 传给边读边输出的命令时完整到达，且不会卡死；命令不读取 `input` 时正常返回其退出码；执行记录与日志中没有 `input` 的内容（命令自己输出的除外）。

39. **`errors`**：对第 10 项的日志，`errors` 与同版本 `ard` 识别出的报错行一致。`cargo test`、`pytest` 与 `tsc` 的报错能给出正确的文件与行号；格式不明确或文件不存在时均为 `null`。

40. **与 `ard`、`aed` 配合**：对一个测试失败的小项目，3.9 的两次调用能取回报错处的代码，修改并通过测试。工具报错时，异常带有它的 `code`；未安装时，异常写明缺少哪个工具与所需版本。

41. **`--edit`**：没有 `--edit` 时，`ash.aed` 抛出异常并写明该选项；修改范围以外的文件，包括经由 `..` 或符号链接，同样抛出。两种情况下文件均未改变。

**Phase 6**

42. **新增日志**：依次以输出中给出的命令读取一个持续输出的任务，各次内容拼接后与完整日志一致，没有遗漏或重复，包括读取时恰有一行尚未写完的情况。没有新内容时以 `0` 退出并写明；轮转后行号仍指向原来的行，已删除的行有说明。

43. **`ash restart`**：重启带子进程且占用端口的服务，旧进程全部退出，新任务的命令、目录、环境变量与就绪条件不变，就绪后才返回。新任务启动失败时，输出写明旧任务已停止；目录已不存在时，旧任务不受影响。

44. **`--env-file`**：`run`、`start`、`use` 与 `bind` 启动的命令都能读到其中的变量，修改文件后下一次启动读到新值，优先级符合 3.6。除命令自己的输出与日志外，`ash` 的输出、`--json` 与会话目录中的任何文件都不含变量的值。格式有误时给出行号而不显示内容，且不执行任何命令。

45. **`--wait-http`**：服务先返回 503、后返回 200 时，返回 200 后才算就绪；接受连接而不回应的服务在 `--wait-timeout` 到时返回 `75`；非本机地址与 `https://` 报错，且不启动任何命令。

46. **`--fail-fast`**：8 个目标以 `-j 2` 执行，首个失败后，运行中的被终止、排队的没有启动，没有残留进程。退出码为真正失败的目标的退出码，被取消的目标单独列出。不加该选项时全部执行。

47. **没有输出的时长**：长时间没有输出的命令，`ash status` 与 `ash wait` 显示时长，且命令继续运行；持续输出的命令不显示。

**Phase 6.1**

48. **失败用例逐个列出**：`cargo test` 与 Gradle 的日志中各有 11 个以上失败用例，默认预算下每个都以名称出现，或在列表中附有正确的行号，靠前的带有原因。900 个失败用例放不下时，写明的数量与显示的相加正好是 900，按提示的命令能看到全部名称。

49. **遮盖**：命令打印 `--env-file` 中的值时，第 3.7 节列出的每种输出都只有 `***`，并有说明；日志仍是原文；脚本能取得真实的值。文件已删除时注明。

50. **不显示无关内容**：第 10 项的日志，默认预算下输出不超过 1,500 字符，仍含该报错、上下文与末尾。v0.6.0 能显示的报错，仍然都能显示。

51. **合并**：通过的用例与同类警告只有数量与位置；格式不明确的行，以及带代码的编译错误保持原样；每一行不是显示出来，就是计入某处省略标记。

52. **不多于原文**：对空输出、几个字、中等长度与超长的输出，成功与失败时，除头部外都不比原文长。选取过程崩溃时显示原文，退出码不变。

53. **自成会话的进程**：命令启动的常驻进程，在该次输出与 `ash status` 中列出，`ash stop <N>` 只终止该次执行的，`ash end` 与过期后全部终止；它后来启动的进程也一样。不是由 `ash` 启动的同名进程、命令中再调用 `ash` 启动的任务不受影响。

54. **统计**：各子命令的次数与字节数与实际一致，文件中只有数字与子命令名；`ASH_STATS=off` 时不创建文件，目录不可写时命令照常。多个进程同时写入时没有遗漏。

55. **Gradle**：真实项目中，30 个用例有 15 个失败、编译错误、转入后台后 `wait`、`ash again` 四种情况，退出码与内容正确；常驻进程按第 53 项处理；事先已在运行的常驻进程保持运行。

**Phase 6.2**

56. **结束后的日志**：`ash end` 与会话过期后，以及再次执行命令、再次 `end` 后，`ash log <N>` 仍显示原来那次执行的内容，新的执行不重用编号。`--delete-logs` 之后没有任何日志与记录，编号从 1 开始。7 天前的日志按期删除，之后空的会话目录也删除。

57. **结束后的重复执行**：`end` 之后，不带编号的 `ash again` 报错并给出带编号的写法，不启动任何命令；`ash again <N>` 在当时的目录中执行；相同的命令再次失败时，不与 `end` 之前的比较。

58. **行号范围**：默认显示不超过 30,000 字符，`--max-chars` 与 `ASH_MAX_CHARS` 优先。依次执行给出的命令直到结束，每行恰好出现一次，包括很长的行与一次放不下的多个范围。

59. **测试结果文件**：Gradle 与 Maven 的真实项目中，失败用例的信息、期望值与实际值、自己代码中的位置都出现在该用例之下；多模块中同名的类与用例不混淆。日志与原始输出逐字节一致。控制台已写出原因时不重复。

60. **不可用的结果文件**：早于本次执行、损坏、过长、含 `DOCTYPE` 或不存在的文件，都不使退出码与其余输出改变，且有一行说明；旧文件中的原因从不出现。

61. **补充内容的预算与遮盖**：40 个失败的用例，默认预算下每个都有原因；100 个时输出仍不超过预算，写明省略的数量，按提示的命令能看到全部。原因中 `--env-file` 的值以 `***` 代替。

**Phase 6.3**

62. **Linux**：前面各项在 x86_64 与 aarch64 上全部通过。第 7、8、16 至 28 项另在 1 号进程不回收子进程的 Alpine 容器中通过。

63. **独立运行**：启动命令的进程组收到 SIGHUP、其输出流关闭后，命令照常执行完毕，另一个进程能读到结果。在 `start` 前后的任意时刻以 SIGKILL 终止调用方，每个编号至多出现一次；有记录的都执行完毕，没有记录的都没有执行；调用方死后立即查到的，就是最后的全部。

64. **不因无人查询而结束**：所有状态文件的时间改为一年以前并执行清理后，服务仍在运行，已结束的旧执行被删除，编号继续递增。`ASH_*` 环境变量不影响结果。没有任何 `ash` 进程关注时，时间上限仍按时生效。

65. **名称与提示**：输出、省略标记与报错中没有 `ash` 一词；依次执行给出的命令，每行恰好读到一次。

66. **只动自己的部分**：状态目录中调用方的其他文件与空目录在清理后原样保留；临时目录与主目录中没有新文件。

67. **重启之后**：系统启动标识不同的记录显示为 `lost`，对它执行 `stop` 不影响现在使用该编号的进程。

68. **多线程与长时间运行的调用方**：8 个线程同时启动命令，编号不重复，结果各归各处，不留下僵尸进程。程序文件在运行中被删除后仍能启动命令（Linux）。`main` 没有调用 `init` 时报错，没有任何命令在运行。

69. **不带脚本引擎**：`default-features = false` 时，依赖中没有 `rquickjs`，第 63 至 68 项与第 70 至 72 项通过。

70. **环境变量文件与标记**：文件中的值不出现在任何输出与记录中，文件缺失或有误时没有命令启动。标记原样取回，不出现在输出、日志与命令的环境中。

71. **就绪与分开的结果**：端口已被占用时不启动任何命令；另一个进程能等到就绪，超时与提前结束可以区分。`printed` 的输出中没有 `ash` 或调用方名称开头的说明行，按其中给出的命令能读到省略的部分。

72. **新旧版本**：0.6.2 与首个库版本实际写出的记录，读入后再写出时没有任何差别；当前版本写出的记录包含第 1 版格式的全部必有字段，且没有新的取值。旧版本留下的状态目录可以列出、读取日志、终止，编号继续递增。`schema` 更高的记录与会话在查询时报错，清理后原样保留；未知字段不影响读取。

**Phase 6.4**

73. **变化报告的数量**：`cargo test`、pytest、unittest、Go、Jest、Vitest、Mocha、Bun、`node --test`、Gradle 与 Maven 的实际输出中，两个失败的用例修复一个后，报告为 0 个新的、1 个未变、1 个不再出现；反过来为 1 个新的、1 个未变；断言中的数值改变时为 1 个新的。汇总行的变化单独列出。只有汇总行，或含有认不出的失败时，仍然显示。

74. **编码后的值**：`--env-file` 中的值以第 3.7 节列出的写法出现时，在 `run`、`log`、`again` 及其变化报告、`eval`、`--json`、`--raw` 与 `ash::embed` 中都以 `***` 代替，无论前后是什么内容、在何处折行；行数不变，日志仍是原文。相似但不同的内容照常显示。

**Phase 6.5**

75. **`ard` 与 `aed` 原样显示**：除头部外，经 `ash run` 执行的输出与直接执行 `ard`、`aed` 时相同，无论成功还是失败，重复失败时也一样；文档中形似报错的文字不影响结果。`--env-file` 的值仍以 `***` 代替。以程序的路径执行时相同，其他程序的输出照常折叠。

76. **放不下时**：输出不超过 30,000 字符，`--max-chars` 与 `ASH_MAX_CHARS` 优先。依次执行给出的命令直到结束，每行恰好出现一次；单独一行就超出时，给出能取得整行的命令。`--json` 的 `error_lines` 为 0，`next` 指向省略的部分。

77. **只执行它们时才适用**：`ard ... && aed ...`、`cat ... | aed ...` 原样显示；另有其他命令的输出时，如 `A; ard ...`、`A | ard` 与 `ard ... | A`，照常折叠。

78. **各处一致**：多个目录平分 30,000 字符；`ash wait`、`ash log <N>`、`ash again` 与 `ash::embed` 的显示方式与 `ash run` 相同。

**Phase 6.6**

79. **`ash again` 与修改**：执行测试后再经 `ash` 执行 `aed` 与 `ard`，不带编号的 `ash again` 重复的是测试，连续多次也一样，文件只被修改一次。`aed ... && 测试` 只重复测试，多个目录时各自重复。含义不明确，或没有其他命令时，不执行任何命令，并给出带编号的写法；照此执行时，修改再做一次。

80. **测试全部通过**：12 个测试程序全部通过时，除警告、被忽略的用例与其他输出外只有一行汇总，数量与各程序之和相同，每一行不是显示出来，就是在汇总写明的行号范围内。退出码不为 0，或日志中有失败的用例或汇总时，不出现这样的汇总。不超过 2,000 字符的日志原样显示。

81. **全部失败的用例**：70 个用例失败、`errors` 已满时，`failedTests` 仍有 70 项，名称与行号正确。以 cargo、pytest、Vitest、unittest、`go test` 与 Jest 的实际输出测试，位置正确或为 `null`。

82. **分工**：`ash --help` 含第 3.10 节所述的一段，且不超过 4,500 字符。

**Phase 6.7**

83. **`--edit` 与别名**：`lib` 绑定到 `../b` 后，脚本修改 `@lib/n.txt` 时，`--edit` 写成 `@lib/n.txt`、`@lib`、`../b/n.txt`、`../b` 或完整路径都能执行；写成 `.`、其他文件或省略时抛出异常，所有文件均未改变，报错中建议的写法可以直接使用。`apply`（含多个文件、新文件与 `--file`）、`replace`、`retry` 与 `undo` 相同。

84. **会话与改绑**：命令在另一个仓库中执行，或以 `--session` 指定会话时，别名的含义不变。脚本把别名改绑到其他目录后，该目录中的文件不会被修改，排队中的命令也一样。在检查与写入之间改绑时，异常写明实际改动的文件，所给命令能够撤销。

85. **不是别名的情况**：名为 `@types` 的真实目录照常使用；与别名重名时报错，并提示写成 `./@types`。未知的别名、别名后的 `..`、不认得别名的旧版 `aed` 与未安装 `aed` 时均报错，不修改任何文件。

**Phase 6.8**

86. **比会话更久的进程**：`env -u ASH_RUN <命令> > 文件 &` 启动的进程，在 `ash end`、`ash stop`、会话过期与命令超时之后仍在运行，同一命令留下的其他进程均已终止，`ash status` 与末尾的说明不把它算作遗留。`ash` 自己启动的命令、仍占用输出的进程与 `env -i` 启动的进程照常终止。

87. **`ash again` 重复什么**：测试之后再执行 `git --version` 或 `echo x >> log.txt`，`ash again` 仍重复测试，文件不增加一行。只有这类命令时不执行任何命令，列出编号。`cargo test && git push` 只重复测试。认不出名称的脚本，以编号重复一次之后不再需要编号。

88. **工作区**：两个工作区共用一个会话并同时使用时，`ash again` 各自重复自己的命令。从子目录调用时相同；命令以 `-C` 在别处执行时，仍属于调用它的工作区。没有自己的执行时报错，列出其他工作区的编号与目录。

89. **失败的原因**：`go test -json`、test-unit、Bun、CTest、`node --test` 与 Jest 的实际输出中，预算足够时每个失败的用例都有名称与原因。`x ... FAIL`、`[FAIL] x`、`Test x failed`、`失败: x` 等脚本自用的写法也认作报错，`0 failed` 一类不算。

90. **过长的报错**：3,000 字符的报错显示整行；20,000 字符的截断，并给出能看到整行的命令。

91. **各工作区的会话目录**：两个工作区共用一个会话并同时执行 `use` 时，`run` 与 `again` 各自使用自己选定的目录与环境变量，`use -`、`status` 与过期提示也不混淆。从子目录调用时相同；没有选过的工作区在调用时的目录执行。0.6.5 之前写下的 `session.json` 照常使用，旧版本也能读取新的。

**Phase 6.9**

92. **没有 `.git` 的 jj workspace**：没有 `--session`、`ASH_SESSION` 与 `CLAUDE_CODE_SESSION_ID` 时，从只有 `.jj` 的工作区的根目录与子目录调用，使用同一个会话，`bind` 的别名、`use` 的目录与编号都相同；另一个工作区使用另一个会话。根目录的会话 ID 与 0.6.5 相同。

**Phase 6.10**

93. **不猜工作区**：同一目录中先后执行 `ash @a` 与 `ash @b` 的测试，修改 a 之后，`ash again` 以 `125` 退出，不执行任何命令，列出两者及各自的命令；照此执行 `ash @a again`，读到修改后的内容。只在一个工作区执行过，或最近一次为 `ash @all` 时照常重复。

94. **`ash @<NAME> again`**：从任何目录调用都相同，选项可写在前后；包括下级目录中的执行，不包括更内层别名的；没有可重复的时不执行任何命令。`ash @a -- again` 执行名为 `again` 的程序。

95. **以别名开头的目录**：`-C @a`、`-C @a/sub`、`ash @a/sub` 与 `ash start -C @a/sub` 在正确的目录中执行，并带上别名的环境变量，重复执行时取当时的值；`use`、`bind` 与脚本中的 `cwd` 相同。未知的别名、`@a/../b` 与重名的真实目录均报错，且不执行任何命令；`./@a` 指真实目录。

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
| `ash log <N>:<范围>` 的预算 | 30,000 字符 | 约 7,500 个 Token；过小时要多次调用才能读完，过大则一次占用过多上下文 |
| `ard` 与 `aed` 的预算 | 30,000 字符 | 与行号范围相同；它们自己的默认预算更小，只有明确要求更多时才会用到 |
| 总输出预算 | 24,000 字符 | 相当于 3 个目标的完整预算 |
| JS 堆内存上限 | 64 MB | 须容纳多个命令的返回内容；聚合大量输出的脚本可能需要调大 |
| 脚本内单个流的返回上限 | 1 MB | 过大容易触及内存上限，过小会截断 `npm ls --json` 这类输出 |
| 日志保留 | 7 天，`ash end` 之后也一样 | 受系统临时目录清理策略影响，可能更早被删除；磁盘占用因此增加，不需要时用 `--delete-logs` |
| `ash start` 的日志轮转 | 50 MB | 高频日志的服务可能需要更大 |

## 9. 改动记录

### 9.1 v0.20.0（相对 v0.19.0）

根据试用反馈修改，作为 Phase 6.10：

| 改动 | 原因 |
| ----- | ----- |
| 构建与测试分布在几个工作区时，不带编号的 `ash again` 不执行，逐个列出 | 改了 a，重跑的却是 b 的测试，通过后看起来像 a 改好了 |
| 新增 `ash @<NAME> again` | 会话目录不动、以别名切换工作区时，没有办法只重复其中一个 |
| `-C`、`use`、`bind` 与脚本中的 `cwd` 接受 `@<NAME>/<路径>` | `ard` 与 `aed` 认得这种写法，`ash` 却报告没有这个目录 |

### 9.2 v0.19.0（相对 v0.18.0）

补全对 jj 的支持，作为 Phase 6.9：

| 改动 | 原因 |
| ----- | ----- |
| 自动生成会话 ID 时，向上寻找最近的 `.git` 或 `.jj` | 只有 `.jj` 的工作区中，每个子目录曾各有一个会话，`bind` 的别名、`use` 的目录与后台任务换个目录就找不到 |

### 9.3 v0.18.0（相对 v0.17.0）

根据试用反馈修改，作为 Phase 6.8，与 Phase 6.7 一同在 0.6.5 发布：

| 改动 | 原因 |
| ----- | ----- |
| 不带编号的 `ash again` 只重复构建、测试、检查一类命令，省去 `git push` 一类有副作用的部分 | 曾重复执行刚运行过的任何命令，包括修改文件与推送的命令 |
| `ash again` 与 `ash use` 的目录按 git worktree 或 jj workspace 区分 | 多个 Agent 共用会话时，重复过别人的命令，也会被别人的 `use` 带到另一个目录 |
| 命令多一个环境变量 `ASH_STARTED`，只有它而没有 `ASH_RUN` 的进程不随会话终止 | 说明中写的 `env -u ASH_RUN` 并不管用，`ash end` 仍会终止 |
| 折叠输出补上失败用例的名称与原因 | `go test -json`、test-unit、Jest、Bun 与 CTest 的失败曾只剩数量或名称 |
| 报错过长时尽量显示整行，否则给出查看整行的命令 | 截断处之后的内容无从得知 |

### 9.4 v0.17.0（相对 v0.16.0）

根据与 `aed` 0.4.0 配合使用的实测修改，作为 Phase 6.7：

| 改动 | 原因 |
| ----- | ----- |
| `--edit` 认得 `ash bind` 的别名，范围以外的文件在写入前拒绝 | `--edit .` 时，`@lib/n.txt` 曾被当成当前目录下的路径，先改了文件再报错；报错建议的写法也不能用 |
| 由 `aed diff` 判断别名指向哪里 | `ash` 另写一套规则，迟早会与 `aed` 不一致 |
| `ash.ard` 与 `ash.aed` 使用脚本所在的会话 | 在另一个仓库中执行时，`aed` 会使用那里的会话，同一个别名可能指向别处 |

### 9.5 v0.16.0（相对 v0.15.0）

根据三个工具配合使用的实测修改，作为 Phase 6.6：

| 改动 | 原因 |
| ----- | ----- |
| 不带编号的 `ash again` 跳过 `ard` 与 `aed`，混合的命令行去掉 `aed` 的步骤 | 重复执行 `aed` 会把同一处修改再做一遍；改完接着测是最常见的用法 |
| 测试全部通过时只留一行汇总 | 通过时每次仍有约 6,500 字符，几乎都是各测试程序的标题与空行 |
| `ash.run` 返回 `failedTests` | 17 个用例失败时，`errors` 的 50 项只看得出 10 个 |
| 总 Skill 写明与 `ard`、`aed` 的分工 | `ard` 与 `ash` 的说明都建议由自己处理测试输出，也都没有写明读、改、测各用哪个工具 |

### 9.6 v0.15.0（相对 v0.14.0）

根据 `ard` 的反馈修改，作为 Phase 6.5：

| 改动 | 原因 |
| ----- | ----- |
| 命令只执行 `ard` 或 `aed` 时原样显示，预算为 30,000 字符 | 已选取的内容又被折叠，读取 300 行只剩不到一成，文档中的文字被当成报错 |

### 9.7 v0.14.0（相对 v0.13.0）

根据 0.6.2 的试用反馈修改，作为 Phase 6.4：

| 改动 | 原因 |
| ----- | ----- |
| 汇总行不算失败，变化单独列出 | 只剩 1 个失败时，曾报“1 new, 1 unchanged”；汇总紧跟在失败之后时，没修好的旧失败曾被报成新的 |
| 每个失败的用例只算一次 | pytest、Vitest 与 Go 会多次打印同一个用例，曾算作两三处 |
| 变化报告忽略列表序号与 pytest 的进度百分比 | 修复一个用例后，其余用例的序号改变，曾被报成新的 |
| 遮盖 Base64、十六进制与 `%XX` 写法的值 | 调试时常见的 `base64` 与 `Authorization: Basic` 会露出密钥 |

### 9.8 v0.13.0（相对 v0.12.0）

固定记录的格式，仍属于 Phase 6.3，不改变 `ash` 命令行：

| 改动 | 原因 |
| ----- | ----- |
| 记录与 `session.json` 固定为第 1 版格式，并以旧版本的文件作测试 | `arc` 升级后，旧版本启动的服务可能仍在运行，两个版本共用一个状态目录 |
| `Host::runs` 返回 `Result` | 有读不了的记录时，漏掉它会使调用方重复执行 |
| 清理时不动更高格式的记录与会话 | 旧版本无法判断它们是否仍在运行 |
| Linux 上直接向内核查询目录的创建时间 | 静态链接 musl 时标准库不提供；删除会话后立即重建的目录可能得到同一编号，此时输出为空却没有说明 |

### 9.9 v0.12.0（相对 v0.11.0）

根据 `arc` 的需求补充 3.14，仍属于 Phase 6.3，不改变 `ash` 命令行：

| 改动 | 原因 |
| ----- | ----- |
| `Command::env_files`，值以 `***` 显示 | 远端命令需要密钥，且不能进入 Agent 的上下文 |
| `Command::tag` 与 `Run::tag`；调用方死后不再启动 | 断线后重试时，能确定原来的请求是否已经执行 |
| `Command::ready` 与 `wait_until_ready` | 远端服务也要等到就绪 |
| `printed` | 调用方需要把结果放进自己的 JSON |
| `Run` 增加 `pid` 与 `silent_ms`；`count_lines`；可省略 `Command:` 一行 | 供调用方自己显示状态 |

### 9.10 v0.11.0（相对 v0.10.0）

供 `arc` 作为库使用，并正式支持 Linux，作为 Phase 6.3。`ash` 命令行在 Mac 上的行为没有改变：

| 改动 | 原因 |
| ----- | ----- |
| Linux x86_64 与 aarch64 成为支持的平台，规则从附录 A 移入正文 | `arc` 的远端主要是 Linux |
| 新增 3.14 `ash::embed`，其余模块不再是公开接口 | 使用者只依赖少量稳定的调用，`ash` 内部可以继续改动 |
| 命令可以一启动就独立运行，没有会话过期 | 连接断开时任务须继续，服务没有时间上限 |
| 状态目录由调用方指定 | 临时目录可能被清理，且 `arc` 有自己的目录 |
| 名称与提示中的命令可以替换 | 读者看到的命令必须能直接执行 |
| `ash eval` 改为可选的 feature | 只执行命令的程序不需要脚本引擎 |
| 记录中增加系统启动的标识 | 状态目录可以跨过重启，旧的进程编号可能已属于其他进程 |
| 清理进程只处理调用时给出的目录 | 同一台机器上可以有多个状态目录 |

### 9.11 v0.10.0（相对 v0.9.0）

根据 0.6.1 的试用反馈修改，作为 Phase 6.2：

| 改动 | 原因 |
| ----- | ----- |
| `ash end` 保留日志 7 天，`--delete-logs` 才删除 | 结束会话后仍要查看失败的原因，此前只能重跑 |
| 编号在 `end` 后继续递增 | 日志既然保留，同一编号不能指两次执行 |
| `--keep-logs` 保留但不再有作用 | 它只保留失败的日志，且只能以路径读取；现已是默认行为 |
| 不带编号的 `ash again` 与变化报告不看 `end` 之前的执行 | `end` 表示一项任务结束，新任务不应受其影响 |
| `ash log <N>:<范围>` 默认 30,000 字符 | 8,000 字符常不足以显示提示中给出的范围，要多次调用 |
| 从测试结果文件补充 Gradle 与 Maven 的失败原因 | 控制台通常只有用例名称，Agent 要另外寻找并读取 XML 文件 |
| Maven 各模块中同名的失败用例分别列出 | 真实项目中发现，此前只列出第一个 |
| “不多于原文”增加一处例外 | 补充的原因不在命令的输出中，但省去一次或多次调用；仍受预算限制 |

### 9.12 v0.9.0（相对 v0.8.0）

根据 0.6.0 的试用反馈修改，作为 Phase 6.1，不改变已有的命令：

| 改动 | 原因 |
| ----- | ----- |
| 失败用例至少各占一行，放不下时写明还差多少 | 11 个失败的用例默认只列出 7 个 |
| 以 `***` 遮盖 `--env-file` 中的值 | 命令自己打印密钥时，会进入 Agent 的上下文 |
| 失败时只显示报错、上下文与末尾，不再用满预算 | 报错只有几行时，仍带出大段无关内容 |
| 通过的用例只计数，同类警告与 Lint 结果合并 | 占用大部分篇幅，却没有新的信息 |
| 除头部外不多于原文；折叠出错时显示原文 | 折叠不应让结果更差 |
| 新增 `ash stats` | 用实际数字判断是否真的节省 |
| 以环境中的标记找到自成会话的进程 | 实测 Gradle 的常驻进程脱离了命令的会话，0.6.0 既列不出，也不能终止 |
| 变化报告不超过 2,000 字符时优先使用；分别比较 Gradle、Maven 与 Vitest 的用例 | 正常输出变短后，报告会很少出现；Gradle 的多个失败曾被算作一处 |
| 改写命令的钩子暂不加入 | 按要求 |

### 9.13 v0.8.0（相对 v0.7.0）

首次发布前增加六项，作为新的 Phase 6；分发与其他平台顺延为 Phase 7 与 Phase 8：

| 改动 | 原因 |
| ----- | ----- |
| `ash log <N>:<START>-` 只读新增的日志 | 用 `--tail` 只能猜行数，容易漏掉报错或看到旧的报错 |
| 新增 `ash restart` | 改完代码后，一次调用即可重启服务 |
| 新增 `--env-file` | 密钥不必经过 Agent 的上下文与命令行 |
| 新增 `--wait-http` | 端口可连接时，服务未必已能处理请求 |
| 新增 `--fail-fast` | 避免连带失败浪费时间与输出 |
| 显示多久没有输出，不自动终止 | 帮助判断是否卡死，又不误伤安静的命令 |

### 9.14 v0.7.0（相对 v0.6.1）

Code Mode 按要求增加四项，使 `ash`、`ard`、`aed` 能在一个脚本中配合：

| 改动 | 原因 |
| ----- | ----- |
| `ash.run` 增加 `input` | 此前脚本中的命令没有输入，无法使用 `aed apply` |
| 结果增加 `errors` | 脚本可直接找到报错所在的文件与行 |
| 增加 `ash.ard` 与 `ash.aed` | 省去解析 JSON 与判断错误的代码 |
| 增加 `--edit` | 批准命令的人能看到会改哪些文件 |

同时采纳第 2 至第 5 阶段实现中的发现，主要有：

| 改动 | 原因 |
| ----- | ----- |
| 会话过期后，在 `use` 或 `end` 之前一律拒绝 | 只拒绝一次时，下一条命令会在错误的目录执行 |
| 新增状态 `stopped`，退出码 `143` | 与命令自行失败区分 |
| `ash start` 没有等待条件时观察 300 毫秒 | 立即失败的命令能当场看到 |
| 变化报告将有名称的失败整段作为一处，并另列未识别的新行 | 避免遗漏改变的内容与识别不出的报错 |
| `ash again` 省略编号时重复全部目标；会话换目录后仍在原目录执行 | 与“再次执行”的含义一致 |
| `session.json` 只保存会话状态，每次执行的详情在 `runs/` | 状态文件不随执行次数增大 |
| `ash eval` 中每条命令各有一个监管进程；不使用 `tokio` | 效果相同，实现更简单 |

### 9.15 v0.6.1（相对 v0.6.0）

| 改动 | 原因 |
| ----- | ----- |
| 命令结束后遗留、且输出写入文件的进程不立即终止，改为注明并记入会话，由 `ash stop`、`ash end` 或会话过期终止 | 可能是有意留在后台；记入会话后不会永久残留 |

### 9.16 v0.6.0（相对 v0.5.1）

范围缩减为只支持 Apple 芯片的 Mac。其他平台的规则没有删除，集中到附录 A，由新增的 Phase 7（现为 Phase 8）实现。

同时采纳第 1 阶段实现中的发现：

| 改动 | 原因 |
| ----- | ----- |
| 不用 `tokio` 与 `strip-ansi-escapes` | 线程已经够用；后者会删除制表符 |
| 日志提示指向被省略的行 | `ash log 12` 会再次折叠，得到同样的内容 |
| 行末 `\` 续行；赋值中的通配符按字面保留 | 与 `sh` 相同 |
| 重定向到 `/dev/stdout`、`/dev/stderr` 等同于 `>&1`、`>&2` | 否则打开的是监管进程自己的流 |
| 没有 `#!` 的脚本交给 `/bin/sh`；设置 `PWD` | 与在 Shell 中执行时相同 |
| 提示尚未实现的命令时，注明由后续版本提供 | 否则会提示一个不存在的命令 |
| JSON 增加 `notes`；`ash` 收到信号时退出码为 `128 + N` | 原文未规定 |
| 过期日志按所有会话清理，每 10 分钟最多一次 | 会话 ID 不断更换，只清理本会话会留下旧日志 |

### 9.17 v0.5.1（相对 v0.5.0）

根据开工前评审提出的四处实现细节：

| 改动 | 原因 |
| ----- | ----- |
| `--` 之后一律为 argv，即使只有一个参数；只有没有 `--` 的单个参数才是命令行 | 原规则下，路径含空格的程序即使加 `--` 也会被拆开 |
| 连接协议改为显式的 `DETACH` / `DETACHED` / `DONE` 等帧，由监管进程裁定结果 | 命令恰在软阈值前后结束时，不得误判为异常断开，也不得丢失输出 |
| 监管进程异常退出时，由 `ash` 终止剩余进程 | 原型实测：监管进程被 SIGKILL 后，命令仍会继续运行 |
| 输出采集从 Phase 1 起支持合并与分流两种模式 | 避免 Phase 5 改动底层；分流时合并日志的顺序只是近似 |
| 既有失败又有后台任务时，末尾同时列出两者 | 退出码不是 `75`，否则 Agent 容易忘记后台任务 |

### 9.18 v0.5.0（相对 v0.4.0）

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

### 9.19 v0.4.0（相对 v0.3.0）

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

### 9.20 v0.3.0（相对 v0.2.0）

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

### 9.21 v0.2.0（相对 v0.1.0）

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

## 附录 A：其他平台（Phase 8）

Intel Mac 与 Windows 延后。以下规则已经确定。正文规定的行为在所有平台上相同，这里只列出差异。

第 1 阶段的代码曾在 CI 中于 Intel Mac 与 Windows 上通过测试，可作为起点。此后的改动没有兼顾 Windows，其代码仍保留，但已不能编译。

### A.1 各平台的状态

| 平台 | 单次执行增加的耗时（CI 中位数） | 待办 |
| ----- | ----- | ----- |
| Intel Mac | 未单独测量 | 与 Apple 芯片相同，只需构建与测试 |
| Windows x86_64 | 26.9ms，未达到 10ms 的目标，原因未分析 | 见 A.2 |

### A.2 Windows

* **`--shell`** 执行 `cmd /C <STRING>`。

* **查找程序**：还需按 `PATHEXT` 查找，以支持 `npm.cmd` 这类脚本。

* **路径**：引号外的 `\` 在普通字符前按字面保留，因此 `.\build.cmd` 与 `C:\tools\x.exe` 可直接使用。含空格的路径与 UNC 路径须加单引号。`/dev/null` 对应 `NUL`。

* **缺少的命令**：没有 `tail`、`cat` 时返回 `127`，并提示输出本来就会折叠，通常不需要 `| tail`。

* **状态目录**使用用户自己的临时目录。

* **监管进程**以 `CREATE_NEW_PROCESS_GROUP` 启动并持有 Job Object，应尝试脱离宿主的 Job Object；不允许时，后台任务可能随宿主的调用结束而终止，显示为 `lost`。连接使用管道，帧的格式不变。

* **终止**：先发送 CTRL_BREAK，再终止 Job Object。监管进程异常退出时，Job Object 随句柄关闭而终止全部命令。没有信号，因此 `128 + N` 与 SIGPIPE 的规则不适用。

* **PowerShell**：`@api` 会被解析为 splatting 语法，文档须注明应加引号（`ash '@api' ...`）或使用 `-s api`。没有 heredoc，`ash eval` 使用 `-f`，或 `@'...'@ | ash eval -`。

* 平台接口使用 `windows-sys`。

### A.3 验收

* 第 7 节全部各项在每个平台上通过。依赖信号与 `sh` 的测试，在 Windows 上以等价的方式验证。

* 同一组命令行在所有平台上结果相同。测试使用自带的小程序，不依赖系统命令。

* 单次执行增加的耗时在每个平台上都低于 10ms。
