# strike

一个用 Rust 写的 HTTP 压测命令行工具。单二进制、零运行时依赖、跨平台。

![license](https://img.shields.io/badge/license-MIT-blue)

## 特性

- **测量精度**：建连耗时（TCP + TLS 握手）单独统计，不混进请求延迟；测量前自动预热连接池
- **并发模型**：每个连接一个 tokio task，**热路径无锁**——worker 私持直方图，定期 flush 进共享直方图
- **精确分位数**：基于 `hdrhistogram`，p50/p75/p90/p95/p99 计算稳定，不受样本量波动影响
- **实时进度**：压测过程中 stderr 上原地刷新，显示已用时、请求数、实时吞吐、p50/p99、建连耗时
- **两种压测模式**：`--duration` 按时长跑 / `--requests` 按请求数跑
- **延迟分布图**：文本报告里带 ASCII 柱状分布，一眼看出长尾
- **按状态码拆分延迟**：200 的 p99 和 500 的 p99 分开列，一眼看出错误是不是更慢
- **两种输出**：人类可读文本 + 机器可读 JSON，可同时写文件（`-o`）方便接 CI
- **Ctrl+C 优雅中断**：随时停止，保留已测得的部分结果

## 技术栈

### 语言与工具链

| 项 | 值 | 说明 |
| --- | --- | --- |
| 语言 | Rust | 稳定版 1.100.1 实测通过 |
| Edition | 2021 | 见 `Cargo.toml` 的 `edition` |
| MSRV | 1.74 | `Cargo.toml` 里声明的最低支持版本 |
| 包管理 / 构建 | Cargo | 唯一构建入口，无 Makefile / 无构建脚本 |
| 最低平台 | Windows 10+ / macOS / Linux | 仅用标准库跨平台能力 |
| 目标三元组 | `x86_64-pc-windows-msvc` | Windows 走 MSVC，链接 `link.exe` |

`Cargo.toml` 的 release profile 做了针对性调优：

```toml
[profile.release]
opt-level = 3      # 常规优化
lto = "thin"       # 跨 crate 薄链接优化，收益明显且编译时间可控
codegen-units = 1  # 单编译单元，换取更好的跨 crate 优化
strip = true       # 去掉符号表，最终产物 3.4 MB
```

### 直接依赖

只有 9 个直接依赖，锁定后整棵树 187 个包。

| 依赖 | 版本 | 用途 | 为什么是它 |
| --- | --- | --- | --- |
| `clap` | 4.6.10 | 命令行解析 | derive 宏写声明式 CLI；`value_parser(...).range()` 把并发数等参数的下界校验交给框架，不手写 if |
| `tokio` | 1.54.1 | 异步运行时 | 开启 `rt-multi-thread`（多核压测需要）、`macros`（`#[tokio::main]`）、`time`、`signal`（Ctrl+C）、`net`（建连探测要裸 `TcpStream`） |
| `reqwest` | 0.12.28 | HTTP 客户端 | 成熟的连接池 + 超时 + TLS；`ClientBuilder` 能分别控制池大小、超时、证书校验和 keep-alive |
| `native-tls` | 0.2.18 | TLS 握手 | 仅用于建连探测阶段手动完成握手，好把握手耗时单独测出来。Windows 走系统 SChannel，macOS 走 Security.framework，Linux 走 OpenSSL，都不需要额外捆绑证书库 |
| `tokio-native-tls` | 0.3.1 | 异步 TLS | `native-tls` 的 tokio 适配，配合上面的握手探测 |
| `hdrhistogram` | 7.6.0 | 延迟直方图 | HDR 直方图用「等价值」做桶，p99 的相对误差约 0.1%，且内存占用远低于存全量样本 |
| `serde` | 1.0.229 | 序列化 | 给 JSON 报告用的 derive |
| `serde_json` | 1.0.154 | JSON | 报告输出，以及在开压前校验 `--json` 请求体是否合法 |
| `anyhow` | 1.0.105 | 错误处理 | 给 CLI 与引擎的错误加上下文（`with_context`），错误信息能直接告诉用户哪个参数不对 |

### 架构分层

crate 拆成**库 + 瘦二进制**，模块之间是单向依赖，没有环：

```text
              ┌─────────┐
              │   cli   │  参数定义 → 已校验的 Config
              └────┬────┘
                   │ Config
              ┌────▼─────┐
              │   bench  │  并发压测引擎，产出 Summary
              └────┬─────┘
                   │ Summary
        ┌──────────┴──────────┐
   ┌────▼────┐          ┌─────▼────┐
   │  stats  │◄─────────┤  report  │  文本 / JSON 渲染 + 进度行
   └─────────┘          └──────────┘
```

- `cli` 只负责把原始参数变成一份**已校验**的 `Config`，引擎层拿到的永远是合法配置，不需要到处做防御性判断
- `bench` 只负责**产出数据**（`Summary`），不关心怎么显示
- `report` 只负责**渲染**，不关心数据怎么来的；进度行也放在这里，所以换渲染方式不影响压测逻辑
- `stats` 提供统计原语，被引擎和报告共用

### 并发模型

```text
                    ┌──────────────┐
                    │ reqwest      │  共享连接池
                    │ Client       │  pool_max_idle_per_host = concurrency
                    └──────┬───────┘
                           │ 复用
        ┌──────────┬───────┴───────┬──────────┐
        ▼          ▼               ▼          ▼
     worker 1   worker 2        worker 3   worker N     ← 每连接一个 task
        │          │               │          │
        ▼          ▼               ▼          ▼
   WorkerStats(私有) WorkerStats  WorkerStats  WorkerStats
        └──────────┴───────┬───────┴──────────┘
                           │ 每 200ms flush 一次
                    ┌──────▼───────┐
                    │ SharedStats  │  共享直方图（Mutex）
                    └──────┬───────┘
                           │
                    ┌──────▼───────┐
                    │   Summary    │  →  report 渲染
                    └──────────────┘
```

三个关键设计：

1. **热路径无锁**。每个 worker 私持自己的直方图，发请求时只写自己的内存，不碰任何共享可变状态。共享直方图每 200ms 才加一次锁写入，避免了锁争用把并发压下去——这对压测工具是硬要求，因为工具本身的开销会被算进结果里。

2. **连接数即并发数**。`concurrency = N` 表示开 N 条 TCP 连接，每个连接一个 task，请求在这条连接上串行、在连接之间并行。这与 `wrk` / `oha` 的语义一致：测的是 N 条连接能扛多少。

3. **采样精度换内存**。直方图保留 3 位有效数字（相对误差约 0.1%），远高于实际需要；按状态码的分解用更紧凑的 2 位配置，因为状态码数量少、只需要看趋势。

### 测量方法

- **延迟定义**：从发出请求到**读完整个响应体**的墙钟时间，不是只到首字节。包含首字节时间（TTFB）和下载时间。
- **分位数**：`hdrhistogram` 的 `value_at_percentile`（0–100 语义）。注意 `value_at_quantile` 收的是 0.0–1.0，混用会静默得到全错结果——本项目内部已统一走前者。
- **量化误差**：直方图返回的是所在桶的**最高等价值**，读数会略高于真实延迟（3 位有效数字下 < 0.1%）。这是刻意的取舍：换来常数级的内存占用。
- **延迟分桶**：固定 12 档（`<=1ms` 到 `>5s`），用于报告里的 ASCII 分布图。
- **建连耗时**：单独开几条连接直接测 TCP + TLS 握手，**串行**采样——并发建连测到的是突发争抢开销而非单连接成本。该值独立统计，不混进请求延迟。

### 测试策略

| 层次 | 位置 | 数量 | 覆盖内容 |
| --- | --- | --- | --- |
| 单元测试 | 各模块内 `#[cfg(test)]` | 22 | 参数校验与互斥、直方图合并与 flush、分位数位置、分桶边界、按状态码拆解、空结果安全、报告排版 |
| 集成测试 | `tests/cli.rs` | 10 | 真实起本地 HTTP 服务，跑编译出来的二进制，校验 JSON 字段、错误归类、退出码、报告落盘 |

两个值得一提的做法：

- **测试服务器用 `std::net::TcpListener` + 每连接一线程**，并发客户端之间不会互相排队，避免测出的是服务器排队而不是客户端行为。
- **精度回归用例是确定性的**：让测试服务器对每条连接的**首个响应延迟 20ms**，以此建模「建立一条连接要付出的成本」，然后对比 `--warmup 1` 与 `--warmup 0`。断言用**均值和 p95**——双峰分布下中位数恰好落在快慢两半的边界上，区分不出来。

### 平台与 TLS 策略

| 平台 | TLS 后端 | 额外依赖 |
| --- | --- | --- |
| Windows | SChannel（系统自带） | 无 |
| macOS | Security.framework（系统自带） | 无 |
| Linux | OpenSSL | 需系统已装 `libssl-dev` |

`--insecure` 会同时作用于请求客户端和建连探测，两边行为一致。

### 构建产物

| 产物 | 大小 | 说明 |
| --- | --- | --- |
| `target/release/strike.exe` | 3.44 MB | 主程序，已 strip |
| `target/release/bench-target.exe` | 0.47 MB | 自带的压测目标服务 |

### 性能实测

本机 12 逻辑核心，对自带的空服务（tokio 写的 `bench-target`）：

| 并发 | 吞吐 | p50 | p99 |
| --- | --- | --- | --- |
| 1 | 20,717 req/s | 0.04ms | 0.10ms |
| 10 | 80,734 req/s | 0.12ms | 0.23ms |
| **50** | **99,930 req/s** | 0.47ms | 0.95ms |
| 100 | 87,396 req/s | 1.07ms | 2.29ms |
| 200 | 81,287 req/s | 2.23ms | 5.68ms |

50 并发是这台机器的拐点。再往上吞吐不增反降，p99 随并发线性变长——说明瓶颈已经从客户端转移到服务端排队，这正是压测工具应该展示出来的东西。

### 开发环境

```bash
# 装工具链（国内建议配镜像，见下方「国内网络说明」）
rustup toolchain install stable --profile minimal

# 编译
cargo build --release

# 全量测试
cargo test

# 只编译不跑（含测试目标），提交前自查用
cargo check --all-targets

# 跑起来试试
cargo run --release --bin bench-target -- 8080
cargo run --release --bin strike -- http://127.0.0.1:8080 -c 20 -d 10
```

Cargo.toml 里设了 `default-run = "strike"`，所以 `cargo run --release -- <URL>`
也能直接跑压测；跑目标服务时需要显式 `--bin bench-target`。

## 安装

```bash
cargo build --release
# 生成 target/release/strike.exe（Windows）或 target/release/strike（macOS/Linux）
```

或者直接安装到 PATH：

```bash
cargo install --path .
```

## 快速开始

```bash
# 按 10 秒压测，默认 10 并发
strike https://example.com

# 20 并发跑 30 秒
strike https://example.com -c 20 -d 30

# 打满 1000 个请求
strike https://example.com -n 1000 -c 50

# POST 一个 JSON
strike https://api.example.com/items -X POST --json '{"name":"hello"}' -n 500

# 带上认证头和自定义 UA
strike https://api.example.com/items -H "Authorization: Bearer $TOKEN" -H "X-Trace: abc" --user-agent "my-service/1.0"

# 输出 JSON 并存盘，给 CI 用
strike https://example.com -d 10 --format json -o report.json

# 想看建连成本对延迟的影响（关闭预热，首请求包含握手）
strike https://example.com -c 50 --warmup 0
```

## 参数

| 参数 | 说明 | 默认值 |
| --- | --- | --- |
| `<URL>` | 压测目标，必须是 http/https | 必填 |
| `-c, --concurrency <N>` | 并发连接数 | `10` |
| `-d, --duration <SECS>` | 压测时长（秒），与 `--requests` 互斥 | `10` |
| `-n, --requests <N>` | 总请求数，与 `--duration` 互斥 | — |
| `-X, --method <METHOD>` | HTTP 方法 | `GET` |
| `-H, --header <K: V>` | 附加请求头，可重复 | — |
| `-b, --body <DATA>` | 原始请求体 | — |
| `--json <JSON>` | JSON 请求体，自动设 `Content-Type: application/json` | — |
| `-T, --content-type <MIME>` | 请求体的 Content-Type | — |
| `--insecure` | 跳过 TLS 证书校验 | 关 |
| `--timeout <MS>` | 单请求超时（毫秒） | `5000` |
| `--warmup <N>` | 每个 worker 在测量前发出的预热请求数 | `1` |
| `--no-keep-alive` | 关闭长连接，每请求新建连接 | 关 |
| `--user-agent <UA>` | 自定义 User-Agent | `strike/<version>` |
| `--percentiles <LIST>` | 需要输出的分位数，逗号分隔 | `50,75,90,95,99` |
| `--format <text\|json>` | stdout 输出格式 | `text` |
| `-o, --output <FILE>` | 额外把 JSON 报告写入文件 | — |
| `--no-color` | 关闭 ANSI 颜色 | 关 |
| `--no-progress` | 关闭实时进度显示（它写在 stderr） | 关 |

## 报告示例

```text
strike 0.2.0
  http://127.0.0.1:8731/

  concurrency 20   duration 6s   keep-alive on

  requests    16,782   successful 15,961   failed     821   errors     0
  throughput  2,793 req/s   transferred 786.66 KB   avg size    48 B   success rate 95.1%
  latency     min 1.33ms   avg 7.15ms   max 16.51ms   stddev 3.19ms
  p50 7.16ms   p75 9.88ms   p90 11.54ms   p95 12.09ms   p99 12.62ms

Connection setup (measured separately from request latency)
  samples 8   min 90.0us   avg 376.0us   p95 2.03ms   p99 2.03ms   max 2.03ms
  connections were warmed up, so the request latency above excludes the setup cost

Latency distribution
  <=1ms      ██        516    3.1%
  1-2ms      ██████      1,466    8.7%
  2-5ms      █████████████████      4,636   27.6%
  5-10ms     ████████████████████████████      7,668   45.7%
  10-25ms    █████████      2,496   14.9%

Status codes
  200     15,961   95.1%
  500        821    4.9%

Latency by status code
  code      count     share      mean       p50       p99
  200     15,961     95.1%      7.15ms     7.17ms    12.67ms
  500        821      4.9%      7.19ms     7.42ms    12.73ms
```

## 为什么建连耗时要单独算

如果连接是新建的，TCP 握手耗时会混进请求延迟里，让测出来的数字**严重失真**。

在 loopback 上对同一个空服务跑 100 个请求，只改变连接复用方式（v0.1 的行为）：

| 场景 | p50 | p99 |
| --- | --- | --- |
| 1 条连接（1 次握手） | 0.05ms | 0.13ms |
| 50 条连接（50 次握手） | **1.43ms** | 6.10ms |
| 100 次全握手 | **4.47ms** | 9.30ms |

服务端其实 0.05ms 就返回了，p50 却虚高到 4.47ms。

v0.2 的处理：

1. **探测阶段**——串行开几条连接，单独测出握手成本，写进 `Connection setup` 段落
2. **预热阶段**——每个 worker 先发一个不计入统计的请求，把连接池捂热
3. **测量阶段**——请求延迟从此不再包含握手

同样的场景下（`-c 50`），p50 从 **1.43ms 降到 0.63ms**，且剩余部分完全是服务端在 50 并发下的真实开销。

关掉长连接时握手无法剥离，报告会明确提示：

```bash
strike http://target -c 100 --no-keep-alive
#   keep-alive is off, every request pays the connection setup cost again
```

## 实时进度

进度写在 **stderr**（stdout 只放最终报告，所以 `--format json` 可以直接重定向进文件）：

```text
  5.0s │    13,810 req │    2,761 req/s │ 647.34 KB │ p50 7.14ms │ p99 12.56ms │ connect 398.0us
```

## 自带压测目标服务

仓库里带了一个用 tokio 写的空服务，可以用来验证工具本身：

```bash
cargo run --release --bin bench-target -- 8080        # 空响应
cargo run --release --bin bench-target -- 8080 5000   # 每个请求延迟 5ms
```

在 12 核机器上对空服务压测，`strike` 自身的吞吐上限约 **10 万 req/s**（50 并发），
此时测量到的延迟基本就是工具自身的开销，可以用来判断「瓶颈到底在客户端还是服务端」。

## 项目结构

crate 拆成 **库 + 瘦二进制**：`strike` 库负责全部逻辑，`strike` 可执行文件只做参数解析、
跑压测、输出报告。这样各模块可以独立测试与复用。

```text
src/
  lib.rs         库入口，声明并导出各模块
  main.rs        可执行入口，只做参数解析 → 跑压测 → 出报告
  cli.rs         clap 参数定义 + 配置校验
  stats.rs       直方图、分位数、延迟分桶、按状态码拆解
  bench.rs       压测引擎：探测 → 预热 → 测量三阶段
  report.rs      文本 / JSON 报告渲染 + 进度行
  bin/
    bench-target.rs  自带的压测目标服务
tests/
  cli.rs         端到端测试：真实启动本地 HTTP 服务并跑二进制
```

## 测试

```bash
cargo test
```

单元测试覆盖参数校验、直方图合并、分位数与分桶边界；集成测试会真的起一个本地 HTTP 服务，
把编译出来的二进制跑一遍，校验 JSON 报告字段、错误处理、退出码，以及「预热后延迟不再被建连耗时污染」。

## 国内网络说明

`.cargo/config.toml` 把 crates.io 指向了南京大学镜像，避免直连 crates.io 时索引请求超时。
想要直连官方源，删掉这个文件即可。

```toml
[source.crates-io]
replace-with = 'nju-sparse'

[source.nju-sparse]
registry = "sparse+https://mirror.nju.edu.cn/crates.io-index/"
```

如果镜像的索引快照偏旧导致版本解析失败，执行 `cargo generate-lockfile` 重新生成锁文件即可。

## 边界

- 只支持 HTTP/1.1 和 HTTP/2（不支持 HTTP/3）
- 单机压测，没有多机分布式施压
- 不测 WebSocket / gRPC
- 没有历史趋势库，对比要自己存 JSON
- 精度比 `wrk` 略逊——`wrk` 是 C + 多线程零拷贝的极致优化款，`strike` 胜在可读性、可扩展性和跨平台免安装

## 许可证

MIT
