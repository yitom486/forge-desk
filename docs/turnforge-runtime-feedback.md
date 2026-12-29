# ForgeDesk 原生运行时迁移反馈

## 当前开发依赖

ForgeDesk 通过 `[patch.crates-io]` 使用相邻的 TurnForge 0.1.9 和本次扩展，由 TurnForge 引入 acp-client 0.1.4。独立检出时按 [启动说明](../README.md#启动) 准备同版源码。[TurnForge 补丁](../scripts/turnforge-0.1.9.patch) 与 [acp-client 补丁](../scripts/acp-client-0.1.4.patch) 从固定版本还原运行时扩展。待相关接口正式发布，移除本地覆盖、准备脚本与 CI 准备步骤，更新版本和锁文件。

## 实际接入

ForgeDesk 通过 TurnForge 的 `Agent::start_pooled` 复用会话连接，无连接池时使用 `Agent::start`。Cargo 只直接引用 [turnforge 0.1.9](../Cargo.toml) 作为智能体运行层，并开启 `native`、`chord` 和默认的 SQLite。应用与测试不直接引用 acp-client 或 ACP SDK。两者仍是 TurnForge 的传递依赖。

| 桌面场景 | 当前实现 |
| --- | --- |
| 目录和探测 | [profiles.rs](../src/profiles.rs) 消费 `runtime::discover`、目录的 `Feature::Steer` 和本机路径候选。握手与 Codex 可见模型由 `Agent::probe` 返回。候选、协议实现、已登录和当前轮可操作分别判断。 |
| 运行配置 | [native.rs](../src/agent/native.rs) 设置 Codex 沙箱、审批策略、计划模式、MCP、模型和超时。[acp.rs](../src/agent/acp.rs) 设置单次授权策略、MCP 和 `Setting`。配置校验、连接、恢复和清理由 TurnForge 负责。 |
| 执行和恢复 | [agent.rs](../src/agent.rs) 将已有 Key、请求 ID、同一数据库的 Harness 和 Text、Media 或 QueueHead 交给 TurnForge。文本和队首回调唤醒原窗口。已保存结果静默回放，不产生新用量。 |
| 取消与追加 | 只保留本次任务的取消和追加句柄。取消后继续等待 `finish`。未确认的中断保持待核对。仅在有追加实现和本轮句柄时显示追加，成功后才清空未变化的草稿。 |
| 交互和工具 | [forms.rs](../src/agent/forms.rs) 将 `Interaction` 转为有显示上限的桌面表单。单次答复句柄留在所属窗口，已撤回的交互失效。[events.rs](../src/agent/events.rs) 本地化 `ToolEvent`，按 ID 合并工具摘要。 |
| 使用量 | 上下文通过 `with_context` 更新。最终用量来自 `Reply.usage`，保留统计范围，未报告字段不补零。会话累计、最后一次调用和推理用量均不叠加到本轮合计。 |
| 多窗口 | [任务中心](../src/view/tasks.rs) 为每个窗口独立克隆 Chord `TurnObserver`。`changed()` 唤醒 GPUI，`snapshot()` 读取最新阶段。只有当前任务所属窗口持有控制句柄。关闭观察窗口只释放它自己的订阅。 |

### 连接和工具活动

- Codex 新建及恢复线程均校验返回的沙箱与审批策略。只读、工作区可写可搭配 `never` 或 `on-request`。完全访问仅经用户明确开启，映射到 `danger-full-access` 与 `never`。三档沙箱在池中分别标识，配置不匹配时禁止提交。前台和独立后台进程使用同一权限枚举。
- 新项目默认只读。完全访问按工作区、启动配置（含账号与 MCP）、已授权项目环境绑定，当前会话和该项目新建会话记录同一授权 ID。撤销时清理工作区连接并使旧 ID 失效，后续发送重新校验，已运行的任务继续使用原权限。新建窗口提交前重新比对授权范围和 ID。ACP 的单次审批仍由各适配器处理，本地编辑器和 Git 操作独立授权。

- 连接状态由 TurnForge 的 `SessionPool::connection_state` 提供。窗口订阅 `subscribe_connections` 变更后只刷新侧栏。连接池保留最近 128 个已释放会话的状态。空闲时每 5 秒检查本地传输，不发送指令、不刷新空闲期限。回收、失联和预连接失败有不同提示，只有真实请求可以触发下一轮执行。
- Codex 按线程、轮次、消息 ID 归并。普通增量直接追加。同一消息的完成快照只补缺少的后缀，内容不一致时用快照替换。交错分片在消息或轮次结束时统一校正。明确属于本轮的重试撤回未完成消息，只有线程号的重试提示不直接撤稿。重复完成事件不再追加正文。
- 原生终态如含完整消息列表，按列表重建。若重试后仍有未确认正文，或存在未结束的分片和另一条已确认正文，最多用 1.5 秒查询本线程、本轮的 `thread/items/list`。不读取整条线程，也不重新投递。无法确认时保留待核对状态。模型选择的事后核验另限 1.5 秒，失败只标记核验失败。
- ForgeDesk 通过 TurnForge 的 `with_message_history` 和 `with_reply_reset` 接收公开进度及正文校正。Codex 明确标注的 `commentary` 单独显示，未标注内容保留正文。v11 的 `TurnParts` 增加可缺省的公开进度、轮次摘要标识和正文消息起始字节偏移与标识摘要。旧记录按缺省值读取，不迁移、不回写。记录不含原始协议 ID，展示字段截断不影响正文。
- 标准 ACP 按当前 session 的通知顺序保留文本，`messageId` 只标记分段。相同分片可以是合法重复。以对应的 `session/prompt` 回应判断停止原因，分别处理正常结束、令牌上限、调用上限、拒绝、取消。断线或取消未确认时不按成功结算。沿用旧会话的绑定和自定义标准 ACP 配置，不从程序名猜测方言。
- 内置 OpenCode 的重试和上下文压缩、Antigravity 的重试、鉴权和额度、Cursor 的账单提示只在相应方言路由解释。Copilot、DeepSeek 与其他路由继续使用各自已有的事件和错误映射。提示只更新活动，不代表结束，不能据此撤回 ACP 正文。
- 匹配的 Codex 成功终态和 ACP 非取消停止回应触发 `DeliveryNotice::Finalizing`。前台立即显示剩余文本，关闭中断和追加入口。后台分开核对正文与进度版本，等长替换同样生效。收尾期间仍保留会话占用，只有回执落定才允许推进队列。两份运行时补丁需要同步发布。
- 任务阶段由 `TurnObserver` 提供，另用 `Activity` 传递去重后的活动变化。按最近启动且仍运行的工具显示操作类别，审批、待回答和停止优先。无明确进度时不推断正在思考。后台任务列表只传递活动枚举。
- `TurnPart::Tool.details` 是兼容旧数据的可选展示信息，包含受限操作名、耗时、退出码、输出字节数、诊断类别和原因。耗时优先取原生值，缺失时仅在收到开始和结束事件后以本地时间差补充。拒绝、取消、中断分别记录，未知终态与缺少完成事件均标为未确认。工具记录不保存原始命令、输出正文或交互答案。运行中仅保留最近 64 条结束记录以及仍在执行的调用，完成后按轮恢复，截断时提示。

### 多窗口状态与关闭

- 同一数据目录的桌面窗口由单一 GPUI 主进程管理。进程在打开会话库前取得系统文件锁，重复启动通过独立的本机通道转交激活或项目目录请求。接口只接受可选的目录路径。该通道复用后台任务的通信实现，端点和凭据独立，不转发提示词、权限或任务命令。热重启与更新接管等待旧进程释放文件锁。显式后台任务入口不参与桌面单实例竞争。

- 任务列表不保存提问、回复、工具参数或交互句柄。发起窗口从本地读取问题标题。其他窗口的任务卡片展示任务编号、项目、智能体、访问模式、阶段和时间信息，点击运行中的任务可切回发起窗口。同一工作区原有的 SQLite 历史共享与刷新逻辑保持不变。
- 「后台发送」通过匿名管道把本轮参数交给同一可执行文件的独立进程。工作区和会话锁覆盖前后台，任务状态文件仅保存请求标识与阶段。运行期间使用本机命名管道（Windows）或 Unix 域套接字，连接凭据在用户数据目录的临时 .link 文件中，正常退出时移除。任务中心仅请求摘要，打开会话后按已接收的 UTF-8 字节偏移读取增量。审批和表单由后台进程持有一次性回复通道，按交互 ID 在同一把锁内核对并消费，拒绝过期、重复或不允许的授权。断开窗口不代答。界面通过独立进程持有的系统锁判断任务是否存活，释放后重读 TurnForge 回执。进程丢失后不重发 `Opening` 或 `Sent`。
- 普通任务正常关窗时会尝试将当前和已停放的任务一起移交其他会话窗口。进度和完成回调用任务序号查找当前所属窗口。没有可用接收窗口或存在待处理表单、审批时提供三个选择，可留在窗口、最小化或请求停止当前窗口的普通任务并等待结束后关闭。重复关闭不重复发起取消。原始任务不重发，按现有流程等待 `finish()`、清理任务并释放工作区占用。强制退出后仍按已有回执核对。观察到阶段变化不会触发投递或推进队列。
- 仅在需要完成通知且已开启预览时，桌面端在后台调用 `Harness::completed_input`，按工作区、主体、通道、话题和请求 ID 精确读取已完成轮次的原始输入。SQLite 不读取输出或其他轮次。预览不进入任务列表、进程间发现协议或应用偏好文件。系统通知中心可能保留预览。
- [独立任务中心](../src/view/tasks/center.rs) 按结束顺序在内存中保留最近 50 条摘要，回放单独计数，退出后清空。`Completed` 显示“已结束”，包括拒答等正常返回。`Replayed` 显示“已回放”。只有 `Cancelled` 显示“已取消”。`CheckReceipt` 提示“核对回执”，不能视为取消成功。
- “查看回执”按原工作区、会话和请求调用 `Harness::status`，只展示当前本地状态，保留结束时的阶段。“定位轮次”在对应会话按请求 ID 查找已保存消息。如果没有窗口正在展示该会话，则另开窗口，保持队列暂停。

## 身份与队列

- 原工作区规范路径、`local`、`Channel::Topic`、原 topic 和请求 ID 保持不变。旧话题使用 `Scope::LegacyForgeDesk`，旧 Codex 保持 `codex-app-server`，旧 ACP 仍按原 ID、程序与参数选择标准 ACP。没有对旧库批量改写或重建。
- ACP 命令、协议方言与兼容配方由 acp-client-rs 的运行时目录管理。ForgeDesk 通过 TurnForge 读取目录，保留桌面显示名与历史 ID 映射。`LEGACY_ACP` 独立于内置目录，避免改变既有会话身份。
- 显式确认新建 Codex 会话后，`Agent::prepare_codex` 将初始化与线程创建调度到连接池工作线程。预连接只接受全新槽位，既不申请回执，也不绑定已有线程。一个提前到达的前台请求可接续正在准备的槽位，按正式发送时的配置指纹、原生 ID 和进程存活状态决定复用。准备失败时仍由原来的发送路径处理用户的首次提交。空会话被清理时撤销缓存。
- `Agent::probe` 只握手。显式创建内置 ACP 会话或手动加载自定义配置时，`Agent::prepare_acp` 在连接池内打开未绑定会话，读取 `AcpControls`，不发送提示、不认领队列、不写入执行回执。首个前台请求仅在同一会话、配置指纹匹配且连接存活时复用。历史会话继续严格核对绑定的原生 ID。独立后台进程不共享连接池。
- 新话题带 `~tf~` 标记，使用 `Scope::Account`。新内置 ACP 由 `Agent::builtin_acp` 接收目录 ID，自定义 ACP 走 `Agent::acp`。保留旧配置名和已安装的 Gemini、Claude ACP 兼容路径。不会自动将 Claude ACP 会话转给原生 Claude。
- 可在 [agents.json](../README.md#自定义-acp-和-mcp) 的 `accounts` 中为每个配置填写稳定的账号与存储标识。默认假定每个 CLI 使用一个本机账号和存储。标识不能验证登录归属，用户切换账号时需更新配置并新建会话。旧库没有账户证明。
- 启动时通过 SQLite `recent_workspaces` 按本地 topic 最新轮次找回项目，排除其他主体。保留已有的记忆偏好和主动清空的列表。旧配置可从欢迎页显式恢复。自动恢复跳过不可用目录和归档会话，不恢复本轮写入授权。
- 桌面队列先执行 Harness 的 FIFO，再处理排在其后的本地附件任务。`queued_text` 只读取仍在排队的普通记录，`replace_queued_text` 按会话、旧请求 ID 和排队状态更新并更换请求 ID，保留原序号。旧请求不能再认领新内容。已开始执行或已结束的任务不可编辑。
- 文字任务补图后，SQLite 仅保存文字和附件回执。带媒体的请求 ID 记录正文 UTF-8 字节数，普通正文中的回执样式不会触发读取图片。`Submission::QueuedAttachments` 在发送时核对队首、文字和全部附件回执。编辑本地附件队列使用临时文件替换，取消不会移除原任务。编辑后需手动继续。
- 入队和执行通过同一工厂取得 `Agent::profile`。指定队首由 TurnForge 核对。拒答、达到上限、无正文和异常会暂停后续队列。不自动换入口重发。

## P1 · 按工具事件定位文件

**M4.1 本地实现**　桌面端通过 TurnForge 的 `Agent::with_summary` 获取智能体发布的文本摘要，完成后通过 `Harness::turn_parts` 读取按请求分组的工具和文件记录。Codex 使用公开摘要、文件操作快照和可识别的整轮 Git 差异头，ACP 使用当前会话的 `agent_thought_chunk` 与 `ToolDiffSnapshot`。仅处理已上报的证据，文件变更跳到当前工作区版本。未提供文件路径或无法识别的变更仍由用户通过项目审查核对。以下保留原有需求背景。

ForgeDesk 已支持用户主动设置 Git 审查基准，按分组比较前后两次本地预览。TurnForge 0.1.5 的 `ToolEvent.files` 只有可选数量，手工编辑、其他窗口及智能体操作可能同时发生，不能通过 Git 差异确认本轮写入了哪些文件。

希望 TurnForge 在引擎明确提供时，向发起窗口提供与执行请求、原生轮次和工具调用关联的工作区相对路径、变更类型和结果。重命名请保留旧路径和新路径，区分拟议、已应用、失败和未确认。允许缺失或截断，缺失时沿用全项目审查。无需返回原始命令、参数、补丁正文或工作区外的绝对路径，Chord 只读观察者继续只接收状态。

## 验证记录

- 正式依赖验收使用 Linux 和本地缓存的 crates.io 发行包。TurnForge `e7d8d92` 与 acp-client `b5877b3` 的归档校验和均与本地索引及锁文件一致。格式检查、Clippy 和调试构建通过。原 Git 模拟端与正式版模拟端分别通过 91 项桌面测试，0 失败、0 忽略。
- `migration.py --published` 在临时 SQLite 中通过旧版建库 50 项、正式包重开 92 项（含附加的迁移用例），独立应用通过回放、只读观察、用量、交互和附件验证。首次用旧模拟端并行重开曾触发测试辅助函数的 8 秒超时，旧端串行复测和正式端并行复测均通过，未调整超时。未使用真实账号或用户数据库。

- 独立任务中心接入后，Linux 离线测试 67 项通过，0 失败、0 忽略。Xvfb 下使用模拟 Codex 连续执行两轮，验证窗口内定位、跨窗口重开、草稿保留和查看回执，模拟端共收到两次执行请求。并行运行模拟 ACP 表单和 Codex 任务时，待回答任务优先显示，未确认中断显示“核对回执”，查询后没有额外投递。
- 迁移阶段在 Linux 本地工作区运行 55 项测试，0 失败、0 忽略。保留迁移前 48 项，追加目录与旧身份、统计口径、跨工作区交互、不同账户的排队与回放、关闭视图时取消、任务阶段显示、独立观察与静默回放等 7 项。通过格式检查、Clippy、调试构建和 Cargo 直接依赖检查。
- 旧版 ForgeDesk 使用 TurnForge `1051d50` 和 acp-client `29ad5a2` 创建临时 SQLite。在固定 acp-client `cae28e8` 的隔离副本中，用迁移后应用重新打开同一文件。55 项桌面测试和 1 项额外的 `turnforge_upgrade` 均通过，0 忽略。测试核对 Codex 和 ACP 回放与严格恢复、参数变化、错误队首、FIFO、断线待核对和原生线程缺失。模拟程序保持旧版，使用原路径。验证只访问临时数据库。
- Linux Xvfb 实测 Codex 连续两轮，模拟端记录一次新建、一次恢复和两次提示。另用三个窗口验证自定义 ACP 表单。两个观察窗口显示“待回答”，关闭其中一个后，发起窗口仍能回答，模拟端只收到一次提问和一次答复，第三个窗口显示“已结束”。
- 底层强制移除发起窗口的两条回归路径仍验证取消行为。ACP 等待审批时，观察窗口不展示工具标题，确认取消后显示“已取消”。Codex 模拟端忽略中断时，观察窗口显示“核对回执”，会话保留未完成记录。未验证真实 CLI 登录、多账号切换或 Windows、macOS 桌面。

## 给 TurnForge 的反馈

**P0 发布依赖**　已切换到正式包。桌面 CI 和本地回归使用同一份锁文件。

**P0 旧库验收**　如需跨版本验收，在 [TurnForge v0.1.5](https://github.com/yitom486/turnforge/tree/v0.1.5/validation/forgedesk) 根目录运行 `python3 validation/forgedesk/migration.py --published --legacy-desk <旧版源码目录> <当前源码目录>`。脚本在临时副本中附加 `turnforge_upgrade`，旧版建库和新版重开共用同一组模拟端路径。此专项不访问用户数据库。

**P1 长连接与其他引擎**　当前由 `SessionPool` 管理可复用的原生连接。若后续切换 TrackedGroup，需要支持同一持久队首的原子领取、现有附件回执格式和与单轮入口等价的交互、停止、清理语义。原生 Claude 和 Pi 暂时只显示目录结果，等待可靠投递入口。现阶段不新增桌面协议适配器。

---

## 迁移前的调用清单与验收要求（历史归档）

以下内容描述旧版 ForgeDesk 的直连代码。文件名和调用点用于对照旧的行为，当前接入状态以上文为准。

**核对基线**　ForgeDesk `ce8a120` 加本地修改和未跟踪源码，含 `src/agent/`、`src/turn.rs`、`src/acp_tests.rs`。仅查看 Git HEAD 会遗漏 ACP 路径。以 [Cargo.toml](../Cargo.toml) 和 [Cargo.lock](../Cargo.lock) 为准。

| 依赖 | 实际使用 |
|---|---|
| [acp-client 0.1.0](https://github.com/yitom486/acp-client-rs/tree/29ad5a2b6eb1dfac901339d4d907d4cbbe86e2e4) | `29ad5a2`，`codex` 和 `stdio` |
| agent-client-protocol | `=5.9.0`，直接引用 v1 schema |
| [turnforge 0.1.4](https://github.com/yitom486/turnforge/tree/v0.1.4) | `1051d50`，默认 SQLite，桌面提供 Runtime 和 Session |

相邻仓库开发版的 `runtime::BUILTINS`、`SessionGroup`、TurnForge Chord 与拟议的 `native-runtime` 均未被当前桌面调用。下文的字段来自现有代码，不能当作已发布的 TurnForge API。

## 1. acp-client 的直接调用清单

表中 `codex`、`stdio`、`mcp`、`runtime`、`events` 均位于 `acp_client::adapters`。列出生产代码直接引用及通过返回值调用的成员。迁移时保留行为即可，无需逐个导出这些 Rust 类型。

| 位置 | 调用、类型和读取字段 |
|---|---|
| [profiles.rs](../src/profiles.rs)、[agent.rs](../src/agent.rs) | `runtime::find_program`，`stdio::AcpAgentConfig::new(program).args(args)`。用户配置反序列化为 `Vec<mcp::McpServer>`，匹配 `McpServer::Stdio` 检查 `command` 绝对路径，按 agent ID 注入。 |
| 两条运行路径 | `acp_client::OpenMode::{New, RestoreOnly}`，`opened().id`。直接匹配或构造的 `acp_client::Error` 见第 4 节。 |
| [attachment.rs](../src/attachment.rs) | `acp_client::prompt::{ContentBlock, ImageContent, AudioContent}`。文本用 `String::into`，随后拼接 `ContentBlock::Image(ImageContent::new(data, mime))` 或 `Audio(AudioContent::new(data, mime))`。 |
| [agent/native.rs](../src/agent/native.rs) | `codex::Config::default`，`with_user_input`、`with_mcp_form`、`with_openai_form`、`with_tool_events`。字段 `program, model, effort, collaboration_mode, mcp_servers, limits.setup, limits.turn, sandbox, approval`。`CollaborationMode::Plan`、`Sandbox::{ReadOnly, WorkspaceWrite}`、`ApprovalPolicy::Never`。`codex::list_models`，`codex::Model.{model, display_name, efforts, hidden}`。 |
| Codex 会话 | `codex::Conversation::open`，`opened`、`models`、`select_model`、`model`、`input_modalities`（`image, audio`）、`subscribe`、`prompt_blocks_until`、`prompt_steerable`、`context_usage`、`verify_selection`、`disconnect`。订阅只消费 `events::SessionEvent::Context { used, capacity }`。 |
| [agent.rs](../src/agent.rs) | `codex::steering()` 返回 `Steering` 与 `SteeringReceiver`，克隆发送端，异步等待 `Steering::steer(&draft)`。 |
| [agent/events.rs](../src/agent/events.rs) | `codex::{ToolEvent, ToolActivity, ToolInfo}`。处理 `Started, Completed, PatchUpdated`。`stdio::ToolEvent` 与 `stdio::ToolCallStatus::{Completed, Failed}`。字段和过滤见第 4 节。 |
| [agent/acp.rs](../src/agent/acp.rs) 探测 | `stdio::probe`、`stdio::Limits { setup, turn, ..Default }`。读取 `auth_methods.len()`、`agent_capabilities.load_session`、`prompt_capabilities.{image,audio,embedded_context}` 和 `mcp_capabilities.{http,sse}`。只做握手，不创建会话、发消息或推断已登录。 |
| ACP 连接 | `stdio::SessionOptions { permissions, limits, mcp_servers, forms }`，`Permissions::new(PermissionMode::Manual 或 Auto).with_reviewer`，`FormHandler::new`。`stdio::Connection::{open, opened, run, disconnect}`。 |
| ACP 会话 | 在 `Connection::run` 内借用 `stdio::Conversation`，调用 `set_mode`、`set_config_option`、`prompt_capabilities`、`on_tool_event`、`prompt_blocks_until`、`context_usage`、`config_options`、`session_modes`、`available_commands`。`stdio::StopReason` 处理见第 4 节。 |
| ACP 配置 | `SessionConfigKind::{Boolean, Select}`，`SessionConfigSelectOptions::{Grouped, Ungrouped}`，`SessionConfigOptionValue::{value_id, boolean}`。读配置 `id/name/kind/current_value`，选项 `name/value`，模式 `current_mode_id/available_modes[].{id,name}`，命令 `name/description`。 |
| [agent/forms.rs](../src/agent/forms.rs)、[agent/acp.rs](../src/agent/acp.rs) | `stdio::{Review, CreateElicitationRequest, FormAnswer, Field}`，`codex::{UserInput, Answers, McpForm}`。转换见第 5 节。 |

**仅测试额外引用**　[acp_tests.rs](../src/acp_tests.rs) 用 `mcp::McpServerStdio::new`、`codex::with_session`、`Conversation::prompt_blocks` 验证 MCP 注入与图像编码。[tests.rs](../src/tests.rs) 构造 `ToolEvent { thread_id, turn_id, item_id, activity }` 和 `ToolActivity::{Output, Progress}` 验证过滤。无需为测试单独新增生产 API。

## 2. 为什么直接依赖 ACP SDK

仅以下两处直接引入 `agent_client_protocol::v1::schema`。进程、握手、RPC 和通知均由 acp-client 处理。

| 位置 | 直接使用的符号 | 去依赖所需信息 |
|---|---|---|
| `src/agent/acp.rs` | `PermissionOptionKind::{AllowOnce, RejectOnce}` | 区分选项语义、唯一性、实际 option ID，或提供已校验的单次决策句柄。 |
| `src/agent/forms.rs` | `ElicitationMode::Form`、`ElicitationSchema`、`ElicitationPropertySchema::{String, Boolean, Number, Integer, Array}` | 识别可展示的表单，保留必填项、类型、选项标签和实际值，能明确拒绝或取消不支持的请求。 |

**P0**　TurnForge 可用自有类型、受支持的重导出或不透明响应句柄。桌面只需依赖 TurnForge 就能构造请求、读字段、匹配结果和答复。校验与协议转换尽量留在底层。

## 3. 必须保留的 Codex 原生行为

- **P0**　使用本机 App Server。模型发现不建立线程。过滤隐藏模型，显式选择时开会话后再校验唯一可见的模型和可选推理档位。失败则在提交前停止。执行后的选择核验失败只给警告，已完成回复仍保存，绝不重发。
- **P0**　新建 Codex 会话默认勾选工作区写入，可取消勾选改为只读。额外权限默认使用 `Never`，开启「额外权限先询问」后使用 `OnRequest`。计划模式独立于文件权限。保留原生提问、MCP 标准表单、OpenAI 表单三条路径及按配置注入的 MCP 服务。
- **P0**　纯文本轮次支持明确追加并等待确认，过期句柄不能影响下一轮。只在确认且草稿未变化时清空输入。追加不新建回执。附件轮次不追加。
- **P0**　按模型确认图像或音频能力，未知即停止。读取原生模型名、工具状态、补丁涉及文件数和上下文占用。保留严格恢复、取消确认及不确定结果处理。
- **P1**　原生目录分页、分支、压缩、回退、用量明细和长连接按底层支持开放。当前桌面没有这些调用。

## 4. 当前请求、事件和结果

[agent.rs](../src/agent.rs) 的 `Request` 含 `db, cwd, key, program, acp, servers, attachment, plan, write, selection, input, id`。`acp: Option<Launch>` 为 `None` 时走 Codex。`Launch` 含 `agent, args, auto, selection: Vec<Choice>`。Codex 的 `Selection` 含 `model: String, effort: Option<String>`。数据库路径和窗口设置可留在宿主。

[turn.rs](../src/turn.rs) 读取的 `Progress` 是待消费变化的集合。以下为实际字段，`?` 表示 Option。

| 字段 | 含义与消费方式 |
|---|---|
| `claimed: String?` | 从 TurnForge 领取的真实输入，替换排队预览。 |
| `status: String`、`text: String` | 最新状态和自上次读取以来按序累积的文本增量。 |
| `report: Report?` | 最新快照，含 `model: String, context: (u64,u64)?, steps: VecDeque<Step>, omitted: usize, verification_failed: bool`。ACP 当前显示智能体标签。`context` 是 used/capacity，仅容量大于零时展示。 |
| `Step` | `id: String, label: String, state: Running/Done/Failed/Unconfirmed, files: usize?`。按工具 ID 合并，保留最近 64 项，结束时仍运行的标记为未确认。 |
| `controls: Controls?` | `groups: Vec<Group>`、`commands: Vec<(name,description)>`。`Group { label, values: Vec<(显示名, Choice, 当前选中)> }`。`Choice` 为 `Mode(id)`、`Select(key,value)`、`Toggle(key,bool)`。当前 ACP 在轮次返回后读取，选择在下一次提交前应用。 |
| `approval: Approval?`、`form: Form?` | 单次交互，见第 5 节。 |
| `stop_note: String?` | 已知非正常结束或无正文的展示提示，暂停自动继续。 |

**工具事件**　Codex 使用 `item_id` 和 `activity`。读 `ToolInfo.{kind,server,tool,status}`，`PatchUpdated(n)` 表示文件数量。`completed/success/succeeded` 归为完成，`failed/declined/cancelled/interrupted` 归为失败，其余终态未确认。ACP 读 `id/name/kind/status`，完成、失败以外先记运行中。普通时间线不接收原始命令、参数、输出、补丁正文或表单答案。

**结果与错误**　当前 `Job::finish` 单独返回 `Result<String, String>` 给 UI。应用内部区分 `QueueChanged / Storage / Agent / Worker`。直接引用的 `acp_client::Error` 变体如下。

| 场景 | 变体和处理 |
|---|---|
| 取消 | 仅 `Cancelled` 使 `RuntimeError::is_cancelled` 返回 true。`CancelUnconfirmed` 提示核查工作区和原会话。 |
| 输入 | `UnsupportedBlock(_)`、`UnconfirmedBlock(_)` 阻止不支持或未经确认的附件。`InvalidBlock` 表示快照标记不匹配。 |
| 设置与登录 | `Configuration`、`AuthenticationRequired` 分别提示配置与 CLI 登录。 |
| 生命周期 | `SessionClosed`、`TurnFailed`，其他底层错误透传。是否待核对由回执状态决定。 |

**ACP 的特殊终态**　`EndTurn` 有正文直接保存。空正文、`Refusal`、`MaxTokens`、`MaxTurnRequests` 生成不同说明，保留已有部分文本，并满足 `Harness::complete` 的非空限制。其余未识别停止原因走 `TurnFailed`。明确拒答与断线要能区分。文案归 ForgeDesk，底层应保留停止原因。

**P0**　可用每次调用独立的流或显式关联字段。至少能定位逻辑会话、请求、工具和交互，原生会话 ID 用于绑定。原生轮次 ID 在有值时透传。允许合并状态快照，正文、待答交互与最终结果需要可靠交付。回放和启动失败也必须有确定的结束信号。

**P1**　计划步骤、子智能体状态、命令退出码、精确变更路径、实时配置通知、单轮与累计用量、费用和额度。未知留空，不能用上下文占用代替消耗。

## 5. 审批与表单交互

**P0 审批**　[approval.rs](../src/view/approval.rs) 使用 `Approval { id: Uuid, title: String, details: String, allow: Option<String>, deny: Option<String>, respond: oneshot::Sender<Option<String>> }`。

- `Review.request.tool_call.fields.title` 缺失时回退到 `name`。从 `request.options[].{kind,option_id}` 选择唯一匹配的单次选项。拒绝选项不唯一时返回 `None`。手动允许需要唯一的 `AllowOnce` 和完整可核对的详情。
- `Review.params` 含扩展警告，作为临时 JSON 展示。超过 16 KiB 的详情禁止手动批准。自动模式交由 acp-client 的单次许可策略判断，不替用户选择永久许可或回答表单。
- UUID 由桌面生成，只防过期点击。底层仍需把决定绑定到发起它的会话和交互。普通订阅者只需知道正在等待审批。

**P0 表单**　[form.rs](../src/view/form.rs) 和 [agent/forms.rs](../src/agent/forms.rs) 消费以下结构。

```text
Form      { id: Uuid, message: String, fields: Vec<Question>,
            reply: oneshot::Sender<Option<Answers>> }
Question  { id: String, label: String, required: bool, secret: bool,
            choices: Vec<(String, String)>, custom: bool, kind: Kind }
Kind      Text | Boolean | Integer | Number | List
Answers   BTreeMap<String, Field>
Field     String | Boolean | Integer | Number | StringArray
```

- Codex `UserInput.questions[]` 读取 `id/header/question/is_secret/is_other/options[].{label,description}`。选项展示标签和说明，返回标签。支持掩码和自由输入。回传 `codex::Answers = BTreeMap<String, Vec<String>>`，关闭时为空映射。
- ACP `CreateElicitationRequest` 读取 `mode/message/requested_schema`。Codex 两类 `McpForm` 读取 `server_name/message/requested_schema`。读取 `required/properties`、标题和描述、字符串 `enum_values` 及 `one_of[].{title,value}`。可选空值省略，数值必须有限，列表为字符串数组。
- 显式提交用 `FormAnswer::Submit`，拒绝用 `Decline`，不支持的模式或属性用 `Cancel`。当前桌面最多 32 个字段，每字段 128 个选项，单项回答 16 KiB。显示限制归宿主。
- 交互撤回时关闭应答通道并唤醒 UI，即使轮次仍在继续。迟到回复无效。当前每轮各有一个审批槽和表单槽。底层若允许同时发来多项，应串行交付或提供按 ID 取回的待答集合，避免覆盖。答案不作为单独消息、日志或回执字段保存。

**P1**　会话级工具信任和撤销、URL 交互、更复杂的表单类型。

## 6. 会话与任务恢复

[dispatch.rs](../src/agent/dispatch.rs) 实现 `Runtime` 包装器，两条引擎路径实现 `Runtime::{profile,check_cancelled,open}` 和 `Session::{id,run,close}`。以下为 [v0.1.4 执行流程](https://github.com/yitom486/turnforge/blob/v0.1.4/src/application/execution.rs)。

1. **领取**　普通请求生成 UUID，`Harness::ask` 以逻辑 Key、运行配置、请求 ID 和输入领取。相同已完成请求直接返回结果，内容冲突拒绝。排队任务沿用原 ID。
2. **恢复**　首次用 `New`，有绑定时只用 `RestoreOnly(native_id)`。恢复失败不换新会话。设置、媒体能力及取消检查在发送前完成。打开失败按未发路径释放预留或确认取消。
3. **派发**　`bind(ticket, session.id())` 成功后才 `run`。绑定表示获准发送，不能证明引擎已收到。当前每轮 `close/disconnect` 成功后写 `complete`。只有确认停止并完成清理才可 `confirm_cancel`。已派发后断线、关闭失败或取消未确认保留待核对状态。
4. **重开**　通过 `unfinished` 区分排队和未决状态。目前 UI 对未决会话暂停发送并提示核查，尚未提供补录或放弃按钮。后续可复用 `pending.dispatched`。确认未派发且旧执行已停才 `cancel_open`。已获准发送则先核对外部结果，有可靠完整结果才补录，确认停止且决定放弃才 `abandon`。不确定时不重发。
5. **队列**　当前只有 TurnForge 的显式文本 FIFO，`enqueue` 必须返回 `State::Queued`。`run_next` 领取后由 `Next::open_turn` 核对 `Claim.request` 与用户看到的队首 ID，变化时在打开智能体前退出，保留实际队首。重启、换会话、失败、停止或收到停止说明后暂停，手动继续使用当前模型与权限。`cancel_queued` 移除指定请求。

**P0**　保留上述去重和核对边界。区分追加本轮、原生入队、宿主已保存、忙碌和结果未知。原生入队只有在底层明确支持且确认时使用。一个请求只交给一个队列，未收到确认不得自动换路径补发。没有可靠原生队列时可保留草稿，或由宿主明确选择现有 Harness 队列。桌面缓存的标题和本次授权 ID 不构成第二份任务。

**P1**　可选的原生入队、精细恢复界面和多会话长连接。连接复用时需要与本轮释放等价的结束确认，不能要求每轮都销毁共享进程。

## 7. SQLite、身份和迁移兼容性

**P0**　[store.rs](../src/store.rs) 通过 `ProjectDirs::from("dev", "TurnForge", "ForgeDesk").data_local_dir()` 定位 `sessions.sqlite`。Unix 将目录权限设为 0700。当前只使用 TurnForge 管理的 SQLite，按操作 `Harness::open`，没有自建会话表、手写 SQL 或自定义 `ExecutionStore`。应用设置文件 `agents.json` 单独保存在用户配置目录。

| 兼容项 | 当前值与迁移要求 |
|---|---|
| 逻辑会话 | `Key::new(规范化绝对路径的 UTF-8 字符串, "local", Channel::Topic, topic)`。路径最多 512 字节，无首尾空白。旧 Codex topic 为 20 位毫秒时间戳、连字符和 UUID，ACP 另加 `~<agent-id>`。不能用新目录 ID 重算旧 Key。 |
| 运行配置 | Codex 固定 `codex-app-server`。ACP 为 `acp:<agent-id>:<小写十六进制摘要>`。SHA-256 先写 `program.as_os_str().as_encoded_bytes()`，每个参数依次写一个零字节和参数 UTF-8 字节。改变程序或参数不能复用旧线程。 |
| 旧配置缺口 | `local` 是桌面主体，不能证明 CLI 的登录账户。旧 profile 未标识账号与存储根。未来应区分账号和原生存储范围。无法证明兼容时保留历史，提示核对，禁止猜测后接续。 |
| 目录替换 | 新会话使用底层目录，旧 ID 只作兼容解析。`antigravity` 与 `antigravity-cli`、`cursor` 与 `cursor-cli` 等需核对实际启动配置。`claude-acp` 不可自动改走原生 Claude。底层没有对应条目时保留历史，允许原有受信任的自定义 ACP 配置，不补造内置项。 |
| 历史与状态 | `list` 与 `unfinished` 合并去重，按 topic 倒序。`history` 取各会话第一条输入首行前 45 字作为标题，选中会话保留完整 `Vec<Turn>`。`Snapshot { sessions, turns, queued, pending }` 仅为界面快照。 |
| 附件隐私 | 当前只允许带文本的单份 ≤4 MiB PNG/JPEG/WebP/WAV/MP3。快照驻内存，`ask` 的输入回执仅追加 MIME、大小、SHA-256。发送时去掉标记，按文本、媒体顺序递交。输入回执不写文件名或原始字节。不要无提示换成保存附件原文的路径。 |

**P1**　如果有摘要列表或历史分页能力，桌面可避免为了生成标题逐个读取完整历史。无需因此引入第二个聊天库。

## 8. 多窗口共享与订阅

**现状**　[view/tasks.rs](../src/view/tasks.rs) 使用 GPUI 全局 `Tasks(Vec<Running>)`，`Running { window, id, root, topic, write, title, agent, phase }` 的 `id` 是请求 ID。任务阶段分为连接、执行、等待审批、等待回答和停止中。任务结束时通过 `Finished { root, window }` 通知同项目的其他空闲窗口刷新会话，阶段更新无需重读 SQLite。每个窗口持有自己的 `Job` 和交互状态，执行期间不能在同一窗口切换会话。

| 优先级 | 共享范围 |
|---|---|
| P0 | 同一进程内，同工作区同会话禁止重复执行。相同或父子目录最多一个可写智能体，外部 ACP 一律按可写处理。此策略与定位窗口由 ForgeDesk 保留。不同会话独立执行和取消。 |
| P0 | 底层能查询或通知会话忙闲、当前请求、终态、取消是否确认、待核对和队列变化。现阶段可由宿主汇总各 Job 及 Harness 结果。交互绑定到唯一处理者，过期、取消或已应答后其他窗口不得重复提交。 |
| P1 | 跨窗口实时镜像、切换后重新订阅、后台托管任务。可用 Chord 的 watch 获取快照、subscribe 订阅变化。订阅落后时重新取快照。可靠结果由回执确认。 |

窗口句柄、布局、输入草稿、选择、滚动位置、工作区信任及队列继续授权均留在桌面。普通跨窗口状态只传播必要摘要，审批详情及答案不得进入全局广播。

## 9. 异步、线程和生命周期

- **P0 当前运行方式**　每轮一个 `forge-turn` 工作线程，线程内 `tokio::runtime::Builder::new_current_thread().enable_all()`。同步 Harness 调用由 `Rc<Runtime>` 和 `block_on` 桥接。探测和模型发现走后台任务。探测时限 12 秒，连接 20 秒，单轮 600 秒。时限由宿主设置。
- **P0 线程边界**　允许连接及非 Send 对象留在所属线程。宿主需跨线程传递请求、取消、追加、交互答复和结果。可采用可发送的句柄与通道，无需强制所有 Future 都是 Send，也无需 TurnForge 引用 GPUI。同步数据库操作与进程等待应可移出 UI 线程。
- **P0 流量与结束**　当前 `Feed` 以 `Arc<Mutex<Progress>>` 累积变化，容量 1 的 Tokio mpsc 只负责 `try_send` 唤醒，UI 按 GPUI 窗口帧合并刷新，结束时直接收齐剩余变化，不等待下一帧。`watch<bool>` 通知取消，`oneshot` 承载应答。回调不能等待 UI 绘制。当前发送端全部释放后，UI 再读最后一次变化并收取结果。若改为长连接，必须有独立的单轮结束信号，静默回放、启动失败和取消同样结束。
- **P0 释放**　当前关窗触发 `Job::drop`，请求取消并同步 join，存在 UI 等待风险。希望暴露可等待的清理结果，允许宿主后台回收，区分请求取消、确认停止、结果未知。关闭某一会话不得误停其他会话。等待交互的回调必须可撤回。不要把订阅者消失当成底层确认停止。
- **P1**　同一信任范围共享进程或连接，独立订阅、空闲回收、窗口退出后继续执行。由宿主决定任务所有权，连接复用不是首版前提。

## 10. 移除直接依赖前的回归验收

**基线**　Linux 本地锁定版本，使用 `codex-test-server` 和 `acp-test-agent`，包含 ignored 测试，48 通过、0 失败、0 忽略。原有 29 项全部保留，其中 17 项使用模拟端。新增 19 项覆盖 Git 程序查找、桌面源码依赖检查、表单类型校验、最近项目持久化、损坏偏好保护、文件筛选、任务阶段优先级、编辑标签关闭顺序、对话轮次查找、任务筛选、草稿隔离与历史去重、长提问预览、Git 审查路径、标题置顶及草稿备份、损坏的会话设置保护、文件操作边界、Git 暂存与提交核对，以及仓库子目录限制。下表列出原有 29 项归属，测试名省略 Rust 模块前缀。这是旧路径基线，迁移后需要通过 TurnForge 入口重跑。

| P0 验收行为 | 当前测试 |
|---|---|
| Codex 严格恢复、重放、取消、崩溃、不能确认中断时阻断重发 | `app_server_resume_replay_cancel_and_crash`、`unconfirmed_interrupt_keeps_receipt_pending` |
| 合并唤醒不丢文本，回放与启动失败无事件也结束 | `slow_consumer_keeps_all_chunks_and_silent_replay_closes` |
| 无线程模型发现、配置校验、核验警告、上下文与工具状态 | `catalog_and_dispatch_respect_selection_and_usage` |
| 追加只进当前轮，过期句柄无效 | `codex_steering_stays_in_one_turn` |
| ACP 只握手、恢复、取消、去重、配置身份变化时拒绝旧会话 | `capability_check_does_not_open_a_conversation`、`acp_stream_restore_replay_and_cancel`、`changing_the_agent_cannot_reuse_a_bound_thread` |
| 配置、模式、工具状态与 MCP 注入 | `configuration_and_tool_events_are_confirmed`、`mode_and_mcp_servers_are_negotiated` |
| 审批一次性、审批中取消、旧答复失效、自动许可不能代答表单 | `permission_replies_are_scoped_and_never_choose_always`、`cancelling_during_review_closes_the_prompt`、`even_auto_mode_requires_explicit_form_answers` |
| 拒答与断线分离，持久 FIFO 不误发变化后的队首 | `refusal_is_distinct_from_interrupted_delivery`、`durable_fifo_survives_restart_and_never_dispatches_the_wrong_head` |
| 媒体顺序、快照、能力不足零发送、输入回执不含附件原文 | `media_is_a_typed_snapshot_and_unsupported_agents_get_no_prompt`、`codex_converts_ordered_blocks_to_native_image_input` |
| 工作区、旧 topic、MCP 与可写任务隔离 | `pending_is_scoped_to_one_topic_in_one_project`、`legacy_and_acp_topics_have_distinct_owners`、`user_config_scopes_mcp_to_its_profile`、`parallel_sessions_do_not_collide` |
| 时间线脱敏与附件校验 | `timeline_drops_raw_output_and_marks_unconfirmed_steps`、`file_type_size_and_receipt_are_checked` |
| Git、终端、文件、引用的桌面回归 | `preview_staged_unstaged_and_untracked`、`startup_query_can_span_reads_and_only_matches_at_start`、`interactive_shell_accepts_input_and_is_reaped`、`respects_ignores_and_detects_conflicts`、`references_reject_escape_and_never_embed_data`、`completion_only_uses_a_trailing_word` |

**P0 迁移时补测，尚未完成**

1. 用旧版生成的临时数据库覆盖完成、队列、未决三种记录。新入口重开，检查旧 Key、原生 ID、请求 ID、历史与队首。恢复失败零新建，回放零发送，未知状态零重试。
2. 同时跑两个会话，交错审批、表单与取消，关闭其中一个窗口，确认没有跨会话回复或重复投递。覆盖 Codex 计划模式的原生问题、两类 MCP 表单、掩码字段和拒绝，检查日志及回执不新增答案。
3. 验证下层目录缺项、旧别名、自定义 ACP、受信任的 Git 路径查找。若启用原生队列，验证原生接受后宿主不再次排队，确认丢失时不改道重发。

**P0 构建与测试切换**　[build-test-peer.sh](../scripts/build-test-peer.sh) 已独立固定模拟端提交 `29ad5a2b6eb1dfac901339d4d907d4cbbe86e2e4`，无需从应用依赖图解析版本。迁移时仍需改写直接构造协议类型的测试，保留协议日志、发送次数和真实落盘断言。最终验收要求主程序、测试和 Cargo 直接依赖均不再引用 acp-client 或 ACP SDK，允许它们作为 TurnForge 传递依赖。现有 [CI](../.github/workflows/forge-desk.yml) 的 Linux、macOS、Windows 检查应继续通过。

旧路径复现命令，需先具备两个模拟端和本机图形开发库。

```sh
bash scripts/build-test-peer.sh
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
FORGEDESK_TEST_CODEX="$PWD/target/test-peer/bin/codex-test-server" cargo test --locked -- --include-ignored
```

本次复跑复用了已安装的锁定模拟端、离线缓存和本机 `target/ui-test/lib` 链接目录。未运行真实账号、跨平台 GUI 或尚未交付的新运行时。**P1** 在可选长连接、原生多会话或 Chord 启用后，补测订阅落后、重订阅、空闲回收与断线影响范围。

## 项目配置联调

- ForgeDesk 在 [project_env.rs](../src/project_env.rs) 核对工作区内容摘要并合并 MCP。每次启动在子进程应用变量。后台任务通过匿名管道传递快照。配置文件与实际生效顺序见 [项目环境与 MCP](../README.md#项目环境与-mcp)。
- TurnForge 的 `Agent::with_environment` 同时覆盖探测、首次连接、恢复与池化。进程环境参与内存中的复用判断，保持旧回执与账号标识。相同环境连续发送复用连接，更改变量后必须重新连接。
- acp-client 通过 ACP SDK 的 `envs` 和 Codex 的进程启动参数设置环境。显式调用 `mcp::probe_stdio` 校验初始化握手，连接测试不调用业务工具。
