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
