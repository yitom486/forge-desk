# ForgeDesk Agent Guide

ForgeDesk 是基于 **GPUI (`gpui-kit`)** 构建的原生 Rust 编程桌面客户端，通过相邻仓库 `../turnforge`（传递依赖 `../acp-client-rs`）驱动本地智能体 CLI。

## 必读规划与对齐文档

在规划或实施任何交互、流式输出、性能、架构重构或跨仓能力增强前，**必须先阅读并遵循以下文档**：

- **总演进蓝图与差距清单**：[`docs/opencode-alignment-plan.md`](docs/opencode-alignment-plan.md)
  - 包含与 OpenCode 的 6 大维度源码级差距分析、不可破坏的自身优势红线，以及 Phase 1–4 渐进式里程碑与进度追踪表。
  - **每次完成某个里程碑（M1.1–M4.3）后，务必同步更新该文档第 4 节的「进度追踪表」并记录实测数据。**
- **运行时边界与迁移上下文**：[`docs/turnforge-runtime-feedback.md`](docs/turnforge-runtime-feedback.md)
  - 记录 ForgeDesk 与 TurnForge 之间的接口契约、旧库迁移兼容性与已知 P1 需求。

## 架构与工程约束

1. **严格依赖边界**：
   - `forge-desk` 只通过 `turnforge` 接入智能体，**禁止**在生产代码或测试中重新引入对 `acp-client` 或 `agent-client-protocol` 的直接 Cargo 依赖。
   - 修改底层运行时或协议能力时，按 `acp-client-rs -> turnforge -> forge-desk` 自底向上联调。
2. **显式状态机优先**：
   - 新增或重构交互流程（流式吐字、滚动跟随、弹窗/面板覆盖层、折叠动画、任务生命周期）时，使用显式 `enum State` + 纯转换函数 `step(&mut State, Event) -> Effects`，避免继续向 `struct Desk` 堆叠零散的 `bool` / `Option` 标志。
3. **流式与渲染性能红线**：
   - 严禁在热路径（流式 token 到达、滚轮事件、每帧动画）中执行同步磁盘 I/O、全量 Markdown 重复解析或不必要的整窗 `cx.notify()`。
   - 所有动画和流式渐显必须尊重 `cx.reduce_motion()`，且后台窗口/非跟随态不得无故空转请求动画帧。
4. **安全与隐私边界不变**：
   - 保留默认只读、单次审批、不自动代答表单、不落盘审批详情/表单答案以及不盲目重发状态不明请求的约束。
5. **零 `unsafe` 硬红线**：
   - 严禁在 `forge-desk` 的生产代码、构建脚本或测试中引入任何 `unsafe` 代码（`Cargo.toml` 已通过 `[lints.rust] unsafe_code = "forbid"` 在编译器层面强制锁死，禁止降级或移除该规则）。
   - 如确需新增平台级系统能力，必须优先选用成熟的 safe crate 或下沉至独立安全封装，不得在应用层手写 FFI。

## 本地开发与验证命令

- **Windows 三仓开发热重启**：`pwsh .\scripts\dev.ps1`
- **Windows 完整验证（构建模拟端 + 全部测试）**：`pwsh .\scripts\test-windows.ps1`
- **格式与静态检查**：
  ```sh
  cargo fmt --package forge-desk --check
  cargo clippy --all-targets --features ui-tests,dev-reload --locked -- -D warnings
  ```
- **流式渲染帧率基准（高刷屏验收）**：
  ```sh
  cargo run --release --locked --features frame-profiler -- "$PWD"
  ```
  关注本轮结束输出的 `draw` 与 `present_interval` 的 P50 / P95 / P99。
