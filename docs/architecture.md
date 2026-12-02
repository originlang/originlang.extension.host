# 架构与设计决策

## 定位

宿主是**编排层**：发现包、校验完整性、检查授权、启动实例、路由 Host API、持久化状态、调度定时器、分发事件。它不实现运行时，也不实现网络协议之上的业务语义。

非目标（当前版本明确不做）：

- 不做容器级或系统调用级隔离（Seccomp、AppContainer、受限令牌），也不做进程外执行。
- 不做扩展市场与远程分发。
- 不做多租户：一份安装目录对应一个用户。
- 不做协议网关：HTTP/WebSocket、流式调用、负载均衡。

## 依赖图

```
protocol ── permission
    │           │
    ├── manifest┘
    │      │
    │      └── signing
    │
    ├── storage   scheduler   session
    │      │          │          │
    └──── runtime ────┴──────────┘
              │
      ┌───────┴────────┐
      │                │
runtime-quickjs   runtime-dylib
      │                │
      └───────┬────────┘
            host
              │
   bootidea.cli（独立仓库）
```

依赖方向严格单向：`host` 只经 `runtime` trait 触达执行后端，不认识任何具体引擎。两个后端都在宿主进程内运行，区别只在代码形态与信任级别，不在隔离边界。

## 执行后端

| 后端 | crate | 代码形态 | 用途 |
| --- | --- | --- | --- |
| `quickjs` | `runtime-quickjs` | `main.js`，同进程工作线程 | 一般脚本插件、调试 |
| `dylib` | `runtime-dylib` | `main.dll` / `.so` / `.dylib` | 一等方原生插件 |

两者的 `Runtime` 实现等价，`host` 无从区分。`quickjs` 用独立工作线程、堆/栈上限与墙钟中断约束实例；`dylib` 与宿主共享地址空间，只用于可信代码，能力检查对它只是约定而非边界。宿主不提供进程外执行体，也不声称进程隔离。

## 一次调用的完整链路（QuickJS 后端）

```
客户端 ──NDJSON──> serve::dispatch
                     │  host.extension.call {id, method, params}
                     ▼
                Host::call ──> 未加载则 load（哈希校验 → 能力授权 → 启动工作线程 → register）
                     │
                     ▼
              Slot.runtime(Mutex)  ── 串行化同一扩展的所有调用
                     │
                     ▼
        QuickJsRuntime::call ── mpsc 请求──> 扩展工作线程
                     │                          │
                     │                    __oextInvoke(...)
                     │                          │
                     │           扩展代码调用 Origin.host.storage.get()
                     │                          │
                     │           宿主桥接按策略裁决：能力 → 存储 / 日志 / 定时器
                     │                          │
                     │<──── 回执（result 或 error）──┘
                     ▼
               响应沿原路返回，超时由中断处理器结束本次调用
```

关键点：**授权决策发生在宿主内**。扩展代码只能通过宿主桥接发起 Host API 请求，每次请求都按策略裁决；QuickJS 内没有文件、网络或进程绑定。

## 线程模型

| 线程 | 职责 | 同步方式 |
| --- | --- | --- |
| 主线程（stdio） | 读帧、分发、写回 | 单线程顺序处理 |
| 连接线程（TCP） | 每连接一个，鉴权后分发 | `Host` 为 `Arc` 共享 |
| 扩展工作线程（quickjs 后端） | 每实例一个，独占 Runtime/Context | `mpsc` 通道 + `SyncSender` 回执 |
| 调度线程 | 串行执行到期任务 | `Mutex + Condvar` |

锁顺序：`slots(RwLock)` → `Slot.runtime(Mutex)` → 运行时内部通道。定时器与事件投递使用 `try_lock`，实例繁忙时跳过并记日志，不阻塞调度线程，也就不存在跨线程锁倒置。

调用链随调用一起传递（`CallChain`），`ExtensionBridge` 按扩展 id 归一化，`a → b → a` 会被识别为重入并拒绝，而不是阻塞在实例锁上。

## 生命周期

```
未安装 ──install──> 已安装(enabled)
                       │  ▲
             disable   │  │ enable
                       ▼  │
                    已禁用
                       │
        load（哈希+授权）│  ▲ unload / 崩溃退役
                       ▼  │
                     已加载 ──call/事件──> 运行中
```

- 加载失败的实例不留残骸：`register` 失败会先 `shutdown` 再返回错误。
- 运行时报告 `is_running=false` 或返回超时，宿主剔除该实例（retire），下次调用重新加载。
- 卸载时先取消该扩展的全部定时器，再清空订阅，最后执行清理钩子。

## 设计决策

| 编号 | 决策 | 理由 | 代价 |
| --- | --- | --- | --- |
| D1 | 运行时抽象为 `RuntimeProvider` | 宿主与引擎解耦，便于引入 WASM 等新后端 | 多一层 trait 与 `Box<dyn Runtime>` |
| D2 | 能力"声明 + 授予"双门 | 声明是包的意图，授予是人的同意；单靠任一都不足以表达授权 | 管理员需在安装后显式授权 |
| D3 | 事件投递不排队 | 无界队列会被慢消费者拖垮内存；有界队列会静默丢事件且难以观测 | 繁忙实例会跳过事件，仅记日志 |
| D4 | 安装后校验内容哈希 | 磁盘上的包是攻击面；不校验则"安装时审查过的内容"与"实际运行的代码"可能不同 | 原地修改需重新安装 |
| D5 | CLI 迁出到独立仓库 `bootidea.cli` | 入口与库的发布节奏不同：入口要独立发版与分发，而库消费者不该被迫引入 clap、config 与 tiny_http | 宿主 crate 以 git rev 依赖，升级需显式改 rev；彻底不依赖网络则要先发布到 registry |

### CLI 归属

命令入口已迁到独立仓库 `bootidea.cli`。判断标准是**消费者边界**，不是"是否可执行文件"：

- 库消费者不该为一个命令行引入 clap、config、tiny_http；
- 入口需要独立发版与独立分发渠道；
- 宿主协议与入口适配可以各自演进，不必互相绑版本。

集成测试不跟着走：验证库的留在本仓库 `crates/host/tests/`（`host.rs`、`signing.rs`），验证真实进程与传输的跟着入口走（`bootidea.cli/tests/transports.rs`）。

## 安装与签名校验

```
bootidea ext install <dir>
        │
        ├─ 复制到 .staging-<id>-<pid>-<ts>
        ├─ 重读清单、计算内容哈希（extension.json + 入口脚本）
        ├─ 读 extension.sig ──有──> 验签(发布者, id, 版本, 哈希)
        │                        ├─ 失败 ──> 拒绝（即使签名非必需）
        │                        └─ 成功 ──> 记 publisher，查信任库得 trusted
        ├─ 无 ──> require_signature ? 拒绝 : 记"未签名"
        └─ 通过 ──> rename 到 extensions/<id>，写 registry.json
```

校验发生在**暂存副本**上，用的是暂存副本自己的哈希：先验源目录再复制，中间有一个"验的和拷的不是同一份"的窗口，这里刻意不留。被拒绝的安装不会触碰已有版本。

## 扩展点

| 扩展点 | 做法 |
| --- | --- |
| 新执行后端 | 实现 `Runtime` + `RuntimeProvider`；`ol-host --backend` 增加一个取值即可 |
| 新 Host API | 在 `protocol::method` 增常量、`api::required_capability` 增映射、`dispatch_host_call` 增分支；三处改动即可，缺任一处会被测试捕获 |
| 新传输 | 复用 `protocol::read_message/write_line`，实现自己的帧循环，调用 `serve::dispatch` 同级逻辑 |
| 新存储后端 | 实现 `storage::Storage`，`ScopedStorage` 自动获得命名空间隔离 |
