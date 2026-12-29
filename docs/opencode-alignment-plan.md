# ForgeDesk × TurnForge × acp-client-rs 对齐 OpenCode 演进计划

> 本文档记录当前三仓 Rust Agent 体系（`forge-desk` / `turnforge` / `acp-client-rs`）与 `opencode`（尤其是 `packages/desktop` Rune 客户端与 `packages/core` Session Core）之间的具体差距分析、必须守住的自身优势，以及可逐阶段落地的优化路线图。
>
> 后续每完成一个子里程碑，请同步更新文末的「进度追踪表」，并用实测数据（测试结果、`frame-profiler` P50/P95/P99 等）验收。

---

## 0. 核心目标与必须保留的自身优势

### 目标
在保持 **Rust 原生 GPU 客户端（GPUI）+ 严格执行安全语义 + 多本地 CLI 协议聚合** 的架构特色下，将流式输出顺滑度、交互跟手度、切会话响应速度、时间线信息密度与工作台体验打磨至 **OpenCode 级别**（60/120 Hz 匀速落墨、0 ms 切会话、零漂移折叠动画、结构化思考/工具/Diff 历史回放、毫秒级全文检索）。

### 不可妥协的护城河（改任何代码都不得退化）
1. **TurnForge 强事务执行回执**：`begin -> bind -> complete / abandon / check_receipt` 幂等状态机、队首原子校验（`claim_expected`）、状态不明绝不盲目重发。
2. **最小权限与显式审批边界**：新建 Codex 会话默认勾选工作区写入，恢复窗口和本地编辑器默认只读、单次授权（`AllowOnce`/`RejectOnce`）、审批详情截断拦截、表单绝不自动代答、跨窗口只读观察者不泄露敏感正文与审批详情。
3. **acp-client-rs 多 CLI 聚合能力**：统一接入本机 8 个 CLI（Codex App Server / 标准 ACP / Claude Code / Pi），复用用户既有订阅与工具链。
4. **自动化测试兜底**：继续保持 `forge-desk`（含 `ui-tests` 模拟端回归）、`turnforge`、`acp-client-rs` 的完整离线集成测试与 `clippy -D warnings` 门禁。

---

## 1. 全维度现状差距分析（对标 OpenCode）

### 1.1 流式输出体感（影响最直接）

| 维度 | 现状（ForgeDesk） | OpenCode 参考实现 | 差距表现 |
| --- | --- | --- | --- |
| **吐字节奏平滑** | `src/turn.rs` 的 `ProgressFrame` 仅按下一帧合并原始文本，收到多少字节就直接 `TextViewState::push_str` 全量塞入 | `crates/session-view/src/line_reveal/{mod,drip}.rs`：**Causal Adaptive Drip 连续漏桶**，根据 EMA 到达率与未显示积压量动态变速，按 60/120 Hz 匀速吐字，结束时 90 ms 线性排空 | 上游 CLI 每 80–200 ms 突发吐出一大段时，视觉呈现“一顿一顿”的跳跃感，缺乏匀速落墨质感 |
| **Markdown 语法防闪烁** | 收到原始 delta 直接喂给 Markdown 渲染器，无语法边界扣留 | `crates/session-view/src/line_reveal/snap.rs`：词边界对齐、扣留未闭合裸块标记（`### `、`- `、`1. `、```` ``` ````）、暂缓未换行表格行（最多 180 ms）、Mermaid 按行/围栏提交 | 流式期间偶发半截 `**`、裸标题井号、残缺表格列数跳变，下一帧排版突变 |
| **长回复增量切分** | `src/view/conversation/parts.rs`：凑满 `GAPS_PER_PROBE = 12` 个空行才全量跑一次 `markdown::to_mdast`（上限 16 KiB）；超过 16 KiB 后 `skip_probes = true` 彻底放弃分段；每次切出新分段都 `self.reply = cx.new(...)` **重建整个尾部 `TextViewState`** | `crates/session-view/src/timeline/stream_prefix.rs` + `opencode-kit/.../append_proof.rs`：仅追加证明 `TextAppendProof` + 单遍增量行扫描 `Cursor`，在每个安全空行即时切分并 memo 已沉淀前缀 | 触发分段瞬间会丢失尾部渐显状态并导致 `splice + remeasure` 抖动；超长回复跳过探测后会退化为整块重算 |

### 1.2 会话切换、冷启动与多任务并发

| 维度 | 现状（ForgeDesk + TurnForge） | OpenCode 参考实现 | 差距表现 |
| --- | --- | --- | --- |
| **每轮连接冷启动** | 逐轮启停 CLI 子进程（`docs/turnforge-runtime-feedback.md`），每次发送都要重新建立连接并恢复线程 | 常驻后台 Server / 长连接复用，消息直入 `session_inbox` | 每次提问前都有“正在连接…”冷启等待 |
| **运行期切换会话** | `src/main.rs` 禁止 `job.is_some()` 时切换工作区或会话，多任务只能多开 OS 窗口 | 单窗口多 Tab 并发执行，后台任务继续运行，随时切走再切回并实时镜像流式输出 | 单窗口内无法流畅地“发完一个任务立刻切去另一个会话” |
| **切会话加载与内存** | `src/store.rs` 每次切换会话重新 `Harness::open` 全量读取 `store.history(...)`，重建 `AnswerParts` 并 `reset_with_uniform_height`；无分页、无冷压缩 | `features/cold-pack/src/cold_pack.rs`：打开的 Tab 保留 24–48 条热尾常驻内存，更早离屏轮次后台 zstd 冷打包，上滚 `< 0.5 ms` 无感解压 | 切换会话存在可见 `loading` 闪烁；超长会话全量常驻内存压力大 |

### 1.3 UI 状态架构与每帧重绘粒度

| 维度 | 现状（ForgeDesk） | OpenCode 参考实现 | 差距表现 |
| --- | --- | --- | --- |
| **状态机模型** | `struct Desk`（`src/main.rs`）包含 50+ 零散 `bool`/`Option` 字段；`src/turn.rs` 与 `src/view.rs` 靠多达 10+ 项布尔拼接控制互斥、焦点和快捷键 | 全显式 `enum State + step(Event) -> Effects` 状态机；`OverlayDispatcher` 声明式注册图层、快捷键优先级 band 和 Escape 层级 | 随着功能增长，弹窗/面板/重命名/查找/审批/队列间的焦点与 Esc 交互越来越难维护 |
| **重绘范围** | `apply_progress` 每帧直接调用根视图 `Desk` 的 `cx.notify()`，导致侧栏、顶栏、输入框、停靠栏一起重绘 | `Tracked<T>` 细粒度订阅 + 按会话隔离的 `session_stamp` + 高频叶节点 `RetainedRegion` | 流式输出期间存在大量与对话文本无关的整窗 UI 重建开销 |
| **帧内消费预算** | `apply_progress` 一次性 drain 全部待处理更新，未限制单帧事件处理耗时，滚动时未让路后台刷新 | 四阶段帧循环（`Ingest -> Derive -> React -> Persist`）+ 每帧 `800 µs` 共享流时间片 + 滚动/拖拽期自动延后非关键轮询与持久化 | 大量工具事件或高吞吐日志涌入时可能挤占绘制预算造成掉帧 |

### 1.4 交互微动效与“零漂移”滚动

| 维度 | 现状（ForgeDesk） | OpenCode 参考实现 | 差距表现 |
| --- | --- | --- | --- |
| **折叠/展开动画** | `src/view/conversation.rs` 折叠回复与内联工具展开直接修改 `HashSet` + `resize_answer` + `show_row`，瞬间硬切 | `crates/session-view/src/disclosure.rs`：200 ms 临界阻尼高度弹簧（无回弹）+ 24 pt 移动边缘羽化 | 折叠与展开生硬，缺少空间连续感 |
| **滚动跟随与行高预估** | `src/view/conversation/scroll.rs` 统一用 `ROW_HINT = px(250.)` 估算所有未测量行；缺少展开/折叠时的精细锚点保持 | `Follow::{Following, Detached, Anchored}` 三态机 + `keep_on_screen` 锚定 + 轻量文本行高扫描预估（`row_height/text_scan`） | 长短混排历史快速滚动时滚动条易跳动；展开/收起长内容时阅读位置不够稳 |

### 1.5 结构化数据模型与时间线信息密度

| 维度 | 现状（ForgeDesk + TurnForge + acp-client-rs） | OpenCode 参考实现 | 差距表现 |
| --- | --- | --- | --- |
| **Turn 持久化粒度** | `turnforge::Turn` 仅持久化 `(input, output)` 纯文本；工具摘要仅驻留当轮内存（最多 64 条），思考过程与文件改动轨迹未落库 | 结构化 Parts 模型（`Text` / `Reasoning` / `Tool` / `TurnDiff` / `Notice` / `Subagent`）完整持久化并可折叠回放 | 切换会话或重启后，工具调用记录、思考过程与单轮改动文件全部丢失，无法复盘 |
| **按工具归因的文件变更** | 依赖全工作区 Git 基准对比（`docs/turnforge-runtime-feedback.md` 已列为 P1） | 每轮工具调用直接关联结构化 `TurnDiff` 与内联 Diff 折叠视图 | 并行编辑或多任务时无法精准确认某一轮、某次工具改了哪些文件 |

### 1.6 开发者工作台能力与视觉系统

| 维度 | 现状（ForgeDesk） | OpenCode 参考实现 | 差距表现 |
| --- | --- | --- | --- |
| **内嵌终端** | `src/view/terminal.rs`：`vt100` 固定 `38×24` / `80×24`、16 ms 轮询、无完整真彩与 IME、粘贴限单行 4 KiB | `libghostty-vt` GPU 网格渲染、自适应尺寸、完整真彩/IME/选区/链接/多工作区保活 | 终端仅够跑简单命令，无法作为日常高频交互终端 |
| **历史全文搜索** | `src/view/history.rs`：无索引逐会话读取 SQLite 全量 `history()` 做正则扫描 | 本地 **SQLite FTS5** 增量全文索引 + 统一 Command/File/Session Switcher | 会话数量增长后全文搜索延迟线性上升，缺少全局命令面板 |
| **主题与富内容** | `src/view.rs` 写死 8 个暗色 RGB 常量；Markdown 图片占位为 `icons/file.svg`、链接被禁用 | 语义化主题 Token 体系（内置多套深浅色主题）+ 真实图片/媒体/Mermaid 图表预览与灯箱 | 视觉定制能力与富内容展示能力较弱 |

---

## 2. 分阶段演进路线图

按 **投入产出比（ROI）由高到低、先前端体感后跨仓联动** 划分为 4 个阶段，每个子里程碑均可独立交付、独立验证。

---

### Phase 1：流式输出丝滑化与增量解析（纯 `forge-desk`）

> 目标：不改动底层协议与存储，先让单会话流式吐字与长回复滚动达到“如丝般顺滑、零符号闪烁、高刷稳帧”。

- [x] **M1.1 因果自适应漏桶吐字（Adaptive Drip）**
  - **归属**：`forge-desk`（新增 `src/view/conversation/drip.rs`）
  - **设计要点**：
    - 在 `apply_progress` 与 `append_reply` 之间引入漏桶状态机：`Streaming` / `Holding` / `Draining` / `Done`。
    - 根据到达间隔与增量字节数计算 EMA 到达率 `arr_rate` 和积压量 `backlog`，按目标刷新率（60/120 Hz）平滑推进显示游标 `cursor <= arrived`。
    - 轮次结束或异常停顿超过阈值（如 250 ms）进入 `Draining`，在 **90 ms** 内线性排空剩余字节；开启系统 `reduce_motion()` 或后台窗口时直通零缓冲。
    - 精确计算下一次跨词唤醒时间，避免词中空转重绘帧。
  - **验收**：上游按 100 ms 批次推送长回复时，前台观感连续匀速，无批量跳字；`reduce_motion` 下行为不变；流式结束无尾部截断或重复。

- [x] **M1.2 Markdown 语法安全边界对齐（Snap）**
  - **归属**：`forge-desk`（新增 `src/view/conversation/snap.rs`）
  - **设计要点**：
    - 将 Drip 放行的游标对齐到合法 UTF-8 与词边界。
    - 扣留末尾裸块级前缀（`#`、`##`、`- `、`* `、`1. `、`> `、未完整代码围栏开闭行）。
    - 暂缓未以 `\n` 结尾的 Markdown 表格行（最长暂缓 180 ms 或超过单行字节阈值后放行，防止永久卡住）。
    - 补充针对中英文混排、Emoji、表格、嵌套代码围栏的单元测试。
  - **验收**：流式输出标题、列表、加粗、行内代码、表格、代码块时，肉眼无原始 Markdown 标记闪烁或列数抖动。

- [x] **M1.3 单遍流式行扫描 Cursor 重构 `parts.rs`**
  - **归属**：`forge-desk`（新增 `src/view/conversation/parts/cursor.rs`，重构 `parts.rs` 与 `parts/fence.rs`）
  - **设计要点**：
    - 引入增量行扫描 `Cursor`（仅记录字节偏移、当前围栏状态、列表/引用/数学/HTML 容器状态与安全空行候选点），在追加时从上次 `pos` 继续增量扫描，消除 `GAPS_PER_PROBE = 12` 批量全量 `to_mdast` 和 `MAX_PROBE_BYTES = 16 KiB` 放弃分段的限制。
    - 优化分段切出时的尾部交接：减少不必要的 `TextViewState` 全量重置与整行重测抖动，保留渐显连贯性。
    - 仍保留引用定义（`]:`）等跨块语法的安全回退路径。
  - **验收**：生成 20 KB+ 含多段长代码块的回复，`frame-profiler` P95/P99 `draw` 耗时不随回复长度线性恶化。

- [x] **M1.4 虚拟列表行高智能预估**
  - **归属**：`forge-desk`（新增 `src/view/conversation/estimate.rs`，接入 `parts.rs` & `scroll.rs`）
  - **设计要点**：
    - 按每段文本的字节/行数、是否为代码块/折叠态计算轻量预估高度，替代固定 `ROW_HINT = px(250.)`。
  - **验收**：在长短轮次混排的 50+ 轮会话中拖动滚动条或点击“本轮开头/最新”，滚动条比例稳定、无剧烈跳跃。

---

### Phase 2：渲染粒度隔离、物理动效与显式状态机（纯 `forge-desk`）

> 目标：把每帧渲染开销降到局部叶节点，消灭硬切跳动，建立可扩展的交互状态机底座。

- [x] **M2.1 拆分巨型 `Desk` 为独立 GPUI `Entity`**
  - **归属**：`forge-desk`（新增 `src/view/panes.rs`，更新 `src/main.rs`、`src/view.rs`、`src/turn.rs`、`dock.rs`、`navigation.rs`、`conversation.rs`、`parts.rs`、`scroll.rs`、`mentions.rs`、`history.rs`、`tasks.rs`、`turn_bar.rs`）
  - **设计要点**：
    - 将左侧栏（`SidebarView`）、顶栏（`HeaderView`）、对话时间线（`TimelineView`）、右侧停靠栏（`SidePanelView`）与输入区（`ComposerView`）拆分为 5 个独立 GPUI `Entity`，对 4 个定尺寸区域启用 `Entity::cached(style)` 复用 prepaint 与 GPU paint 缓存（`ComposerView` 保持内容自适应高度），子视图仅持 `WeakEntity<Desk>` 避免引用环。
    - 结构性 `Desk::notify()` 通过 `observe_self` 自动广播至 5 个子视图保证零陈旧 UI；高频热路径（流式增量、自适应漏桶、弹簧折叠、滚动跟随、输入区打字、侧栏筛选）通过 O(1) 摘要比对仅定向通知发生变化的子视图；并将 `list(transcript_list)` 迁入 `TimelineView` 内部使滚轮滚动不再脏化整窗。
  - **验收**：新增 GPUI UI 实测验证流式增量/折叠仅重绘 `TimelineView`、打字跳过时间线/顶栏/侧栏/停靠栏、侧栏筛选仅重绘 `SidebarView`、关闭窗口零 `Entity` 泄漏。

- [x] **M2.2 显式交互状态机与 Overlay / 快捷键路由**
  - **归属**：`forge-desk`（新增 `src/view/state.rs`，更新 `view.rs`、`scroll.rs`、`turn.rs`、`conversation.rs`）
  - **设计要点**：
    - 收敛 `Desk` 中零散的全屏表面互斥标志（`form`、`changes`、`agents.panel`、`workspace_panel`）为唯一真值 `enum ActiveSurface`，通过单一 `match` 渲染主栏并用 `resolve_shortcut` / `EscapeLayer` 统一处理快捷键、Esc 逐层退栈（含 Agents/Review 面板）与焦点归还。
    - 将滚动跟随显式建模为 `Follow::{Following, Detached { far }, Anchored { row, far }}`。
  - **验收**：消除 `turn.rs::send` 等处冗长布尔链；新增面板或对话框无需修改多处中心 `if/else`。

- [x] **M2.3 折叠/展开临界阻尼弹簧与零漂移锚定**
  - **归属**：`forge-desk`（新增 `src/view/conversation/disclosure.rs`，接入 `conversation.rs`、`activity.rs`、`view.rs`）
  - **设计要点**：
    - 为长回复折叠、长提问展开与内联工具调用面板引入 200 ms 闭式临界阻尼弹簧高度过渡（无回弹、帧率无关、中途反转保留瞬时速度）+ 24 pt 移动底部羽化渐变。
    - 在 `Detached` 态展开/收起上方或当前区块时锁定锚点行，防止视线漂移；在 `Following` 态折叠保持贴底不脱钩；静止态 0 活跃动画条目、0 闲置帧。
  - **验收**：开关长回复/工具详情视觉平滑，开启 `reduce_motion()` 时立即瞬切，阅读位置零意外跳变。

- [x] **M2.4 帧内事件时间片预算与滚动期降频**
  - **归属**：`forge-desk`（`src/view/state.rs`、`src/agent.rs`、`src/turn.rs`、`src/main.rs`、`scroll.rs`）
  - **设计要点**：
    - 给 `apply_progress` 引入单帧时间片上限（目标 `<= 800 µs`）与突发事件分片消费，超出预算的积压顺延下一帧，绝不卡死输入与滚动。
    - 用户滚动/拖拽面板期间，延后草稿磁盘备份、非当前项目刷新等低优后台任务。
  - **验收**：高频工具事件模拟测试下，滚动和打字仍保持 60/120 Hz 流畅响应。

---

### Phase 3：0 ms 切会话、单窗多任务与长连接常驻（`forge-desk` + `turnforge`）

> 目标：彻底消除“正在连接…”与切会话 `loading` 闪烁，实现单窗口内多会话无缝并行。

- [x] **M3.1 会话热缓存（LRU）与单窗口运行中自由切会话**
  - **归属**：`forge-desk`（新增 `src/view/session_cache.rs`，更新 `src/main.rs`、`src/turn.rs`、`agents.rs`、`conversation.rs`、`parts.rs`、`scroll.rs`、`navigation.rs`、`new_session.rs`、`tasks.rs`、`tasks/center.rs`、`dev.rs`）
  - **设计要点**：
    - 通过 `SessionCache`（按 `(root, topic)` 索引的 park/unpark 机制）将活跃 `Job` 与完整会话视图状态（`Snapshot`、`AnswerParts`、折叠/原文态、滚动锚点与 `follow_tail`、流式 `TextViewState`、表单/审批与会话权限）从当前显示槽解耦，运行中可自由切去阅读其他会话、新建会话、编辑草稿甚至发起兼容并行任务。
    - 保留最近 12 个空闲会话的 LRU 热缓存（活跃/含待响应交互的会话自动 pin 不被淘汰），切回热会话 **0 ms 直出、无 `loading` 闪烁与 SQLite 同步阻塞**；后台运行中的任务持续在离屏槽累积流式增量并在完成后后台预解析热更新，切回瞬间平滑接续流式输出。
    - 升级 `Tasks` 按唯一任务序号 `task_serial` 精确追踪同窗多任务，复用 `chord::TurnObserver` 实时镜像侧栏“后台运行 / 待审批”状态，并保持 `Tasks::check` 写锁冲突守卫与切会话自动暂停队列的安全边界。
  - **验收**：单测与 GPUI UI 实测验证 LRU 淘汰与 pin 保护、0 ms 热切保留轮次/折叠/滚动锚点，以及基于本地 `codex-test-server` 的运行中切换、离屏流式累积、切回追平与后台完成清理。

- [x] **M3.2 历史分页加载与离屏冷压缩（Cold Pack）**
  - **归属**：`turnforge`（`domain.rs`、`ports/storage.rs`、`adapters/sqlite/ledger.rs`、`application/mod.rs`、`lib.rs`）+ `forge-desk`（新增 `src/view/cold_pack.rs`，更新 `store.rs`、`session_cache.rs`、`main.rs`、`conversation.rs`、`parts.rs`、`scroll.rs`、`session.rs`）
  - **设计要点**：
    - `turnforge` 新增 `HistoryPage` 与按 `(before, limit)` 倒序分页查询的 `Harness::history_page`（SQLite 层 `ORDER BY seq DESC LIMIT ?+1` 仅解码当前页媒体清单、不触碰更早轮次，且提供 `ConversationStore` 默认兼容实现，无需变更 schema 版本）。
    - `forge-desk` 初始仅加载最新 `36` 轮热尾（`HOT_TAIL_TURNS = 36`），顶部提供“还有 N 轮更早对话 / 加载更早 / 加载全部”横幅并在上滚触顶时自动增量回填，`prepend_older_turns` 按精确新增行数平移 `ListOffset` 实现零视觉跳变；`Ctrl+F` 查找、任务中心定位与“复制整个会话”自动补齐完整历史不丢内容。
    - `SessionCache` 升级为双层 LRU（热层 `4` 槽 0 ms 直出 + 冷层 `8` 槽经 `ColdPack` deflate 压缩并释放派生 `AnswerParts`/`references` 缓存，返回时无损秒级解压重建，活跃/含待响应交互会话永不压缩或淘汰）。
  - **验收**：`turnforge` 69 项测试与 doctests 全过（验证倒序分页不解码损坏旧行）；`forge-desk` 168 项测试全过（验证 60 轮热尾首开、整窗复制、向上零跳变回填及 >3x 冷块压缩无损还原）。

- [x] **M3.3 TurnForge `TrackedGroup` 长连接复用接入**
  - **归属**：`acp-client-rs`（`jsonl.rs`、`codex/{wire,mod,config}.rs`、`stdio/{permissions,connection}.rs`）+ `turnforge`（新增 `src/native/pool.rs`，更新 `domain.rs`、`native.rs`、`native/{connection,controls,interaction}.rs`、`tracked.rs`、`tests/desktop.rs`）+ `forge-desk`（`src/agent.rs`、`src/turn.rs`、`src/main.rs`、`src/tests.rs`、`src/acp_tests.rs`）
  - **设计要点**：
    - `acp-client-rs` 补齐 `codex::Conversation::is_live` / `stdio::Connection::is_live` 空闲存活探测与配置指纹只读访问器（`Sandbox`/`ApprovalPolicy`/`CollaborationMode`/`Permissions::mode`/`trusted_tools`/`has_custom_callbacks`），在复用前精准识别已退出子进程并回退恢复。
    - `turnforge` 新增线程安全可克隆的 `native::SessionPool`（`PoolConfig` 默认 5 分钟空闲 TTL 与 8 槽 LRU 上限）与 `Agent::start_pooled`；通过 `TurnRouter` 动态回调槽按轮次隔离工具事件/审批/表单并自动在轮次结束清槽，按 `(Key, profile, bound native_id, full runtime fingerprint)` 精准匹配复用；参数变更前先完整断连释放旧子进程，ACP 暖连接仅对变更项动态应用 `Setting`；同时为 `TrackedGroup` 补齐 `with_queue_claim` 队首预览回调。
    - 严格保留原有队首原子领取（`claim_expected`）、附件回执格式、静默回放零 RPC、确认取消后复用、未确认取消/断线立即淘汰并保留 `State::Sent` 待核对等全部安全边界。
    - `forge-desk` 注入全局 `AgentPool`，全量桌面轮次经 `Job::submit_pooled` 接入长连接复用，热命中跳过“正在连接”直出“正在发送给 …”，关窗退出时调用 `shutdown_and_wait` 优雅释放全部空闲子进程；保持 `forge-desk` 对 `acp-client` 与 `agent-client-protocol` 零直接依赖。
  - **验收**：`acp-client-rs` 11 项 lib 单测 + `clippy -D warnings` 全过；`turnforge` 单元/集成/11 项 doctests + 23 项 `desktop` 模拟端集成测试全过（验证 Codex/ACP 连续多轮 `initialize=1, thread/resume=0, session/load=0`、in-turn steering、交互重绑定、配置切换重开、崩溃待核对、空闲 TTL 回收与 LRU 淘汰）；`forge-desk` 172 项全量测试（含 `ui-tests` 与双模拟端）全过。

- [x] **M3.4 SQLite FTS5 全文检索索引与全局 Switcher**
  - **归属**：`turnforge`（SQLite FTS5 迁移与增量维护）+ `forge-desk`（统一命令/文件/会话模糊面板）
  - **设计要点**：
    - SQLite v10 新增 FTS5 trigram 外部内容索引，仅覆盖已完成轮次的 `input` 和 `output`。迁移回填历史，触发器同步增量。少于三个字符时在当前范围逐行匹配。
    - 在 `forge-desk` 整合统一的快捷键 Switcher（模糊搜索会话、项目文件、斜杠命令与快捷动作）。
  - **验收**：数百个会话库下全文搜索 `< 20 ms` 返回结果。

---

### Phase 4：结构化时间线、工作台升级与视觉体系（三仓协同）

> 目标：补齐对话结构化信息密度、专业终端体验与主题系统，达成完整形态对标。

- [x] **M4.1 结构化 Turn Parts 与精确 TurnDiff 持久化**
  - **归属**：`acp-client-rs` -> `turnforge` -> `forge-desk`
  - **设计要点**：
    - `acp-client-rs` 统一透传思考过程增量（`Reasoning/Thinking`）、工具调用生命周期与受影响工作区相对路径/变更类型（对应反馈文档 P1「按工具事件定位文件」）。
    - `turnforge` 扩展 SQLite Schema 存储结构化轮次分段（兼容旧库纯文本 `Turn` 读取，零破坏升级），严格不落库原始敏感审批参数与表单答案。
    - `forge-desk` 时间线渲染可折叠的思考块、分组工具调用轨迹卡片和按轮次归因的 `TurnDiff` 快速跳转。
  - **验收**：重启或切会话后，历史轮次仍完整展示思考折叠块、工具调用轨迹与本轮文件变更列表。

- [x] **M4.2 终端能力全面升级**
  - **归属**：`forge-desk`（`src/view/terminal.rs`、`src/shell.rs`）
  - **设计要点**：
    - 终端网格随面板尺寸动态 resize PTY（取消写死 `38×24` / `80×24`）。
    - 补齐 16/256/TrueColor ANSI 颜色渲染、完整选区复制、IME 中文输入、多行安全粘贴确认（带 bracketed paste）及独立高亮刷新。
  - **验收**：在内置终端流畅运行 `git status`、`cargo test`、`vim`/交互式 CLI 无错位、无乱码。

- [x] **M4.3 语义化主题 Token 体系与富内容渲染**
  - **归属**：`forge-desk`（`src/view.rs`、`src/view/conversation.rs`）
  - **设计要点**：
    - 抽出语义化 `ThemePalette` 替代 `view.rs` 中 8 个硬编码 RGB 常量，支持内置暗色/浅色切换并跟随系统外观。
    - 接入真实 Markdown 图片渲染与灯箱预览、安全外链点击确认、以及基础 Mermaid 图表渲染能力。
  - **验收**：深/浅主题全页面一致无硬编码残留；常见富媒体内容可正常查看。

---

## 3. 工程守卫与验收规范

每次推进上述里程碑时，统一遵守以下约束：

1. **三仓职责严格分层**：
   - `acp-client-rs`：只负责外部 CLI 进程、协议编解码、能力协商与事件标准化，不耦合 UI 或业务落库策略。
   - `turnforge`：只负责逻辑会话边界、执行回执、持久化存储、排队/恢复、长连接治理与 Chord 发布订阅，不依赖 GPUI。
   - `forge-desk`：只通过 `turnforge` 接入智能体（不重新引入对 `acp-client` 或 `agent-client-protocol` 的直接依赖），负责交互状态机、渲染性能、动效与本地工作台。
2. **性能基线门禁**：
   - 涉及流式渲染、虚拟列表、重绘拆分或内存管理的改动，必须使用 `cargo run --release --locked --features frame-profiler` 实测长回复 + 多代码块场景的 `draw` 与 `present_interval`（P50 / P95 / P99），确保优于改造前基线。
3. **测试与静态检查**：
   - `forge-desk`：提交前运行 `cargo fmt --check`、`cargo clippy --all-targets --features ui-tests,dev-reload --locked -- -D warnings` 及 `.\scripts\test-windows.ps1`（或 Linux 等价脚本）。
   - `turnforge` / `acp-client-rs`：保持各自 `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings` 与完整测试集全绿。

---

## 4. 进度追踪表

| 阶段 | 里程碑 | 归属仓库 | 状态 | 备注 / 验收记录 |
| --- | --- | --- | --- | --- |
| Phase 1 | M1.1 因果自适应漏桶吐字（Adaptive Drip） | `forge-desk` | ✅ 已完成 | 新增 `src/view/conversation/drip.rs` 并接入 `parts.rs`/`turn.rs`/`view.rs`；`clippy -D warnings` 零警告，148 项测试（含 `ui-tests` 与模拟端）全过 |
| Phase 1 | M1.2 Markdown 语法安全边界对齐（Snap） | `forge-desk` | ✅ 已完成 | 新增 `src/view/conversation/snap.rs`（中英文词界、裸块标记、残缺表格行、短行内符号与 Mermaid 按行提交）；单测与端到端 UI 测试全过 |
| Phase 1 | M1.3 单遍流式行扫描 Cursor 重构 `parts.rs` | `forge-desk` | ✅ 已完成 | 新增 `parts/cursor.rs` 替代 `GAPS_PER_PROBE=12` 反复 `to_mdast` 与 16 KiB 放弃阈值，40 KiB+ 长文流式/重开字节级一致；153 项测试全过 |
| Phase 1 | M1.4 虚拟列表行高智能预估 | `forge-desk` | ✅ 已完成 | 新增 `estimate.rs` 按短问答/折叠/原文/代码块/表格动态估算会话行高，替代固定 `ROW_HINT=250px`；`clippy -D warnings` 与 153 项测试全过 |
| Phase 2 | M2.1 拆分 `Desk` 为独立 GPUI `Entity` | `forge-desk` | ✅ 已完成 | 新增 `src/view/panes.rs` 拆分 5 个独立子视图 `Entity`（4 定尺寸区域启用 `.cached()`）+ O(1) 摘要定向通知 + `scroll::tick_return` 离渲染化；162 项测试（含渲染隔离与零泄漏测试）全过 |
| Phase 2 | M2.2 显式交互状态机与 Overlay/Follow 路由 | `forge-desk` | ✅ 已完成 | 新增 `src/view/state.rs`（`ActiveSurface`/`EscapeLayer`/`ShortcutAction`）与 `scroll::Follow` 三态机，收敛 `view.rs`/`turn.rs`；158 项测试全过 |
| Phase 2 | M2.3 折叠/展开临界阻尼弹簧与零漂移锚定 | `forge-desk` | ✅ 已完成 | 新增 `disclosure.rs`（200 ms 闭式临界阻尼弹簧 + 24 pt 羽化渐变 + 反转速度连续），接入工具/提问/回复折叠并联动 `Follow::Anchored`；161 项测试全过 |
| Phase 2 | M2.4 帧内事件时间片预算与滚动期降频 | `forge-desk` | ✅ 已完成 | 接入 `800 µs` `FrameBudget` + 16 KiB UTF-8 分片 `take_progress_bounded` 跨帧续接 + 180 ms 滚动静默期延后磁盘备份/他窗重载；158 项测试全过 |
| Phase 3 | M3.1 会话热缓存与单窗口运行中自由切会话 | `forge-desk` | ✅ 已完成 | 新增 `session_cache.rs`（12 槽 LRU + 活跃任务 pin + park/unpark 热命中不进入加载态），升级 `Tasks` 序号级多任务追踪与 `turn.rs` 离屏流式/完成回写；165 项测试全过 |
| Phase 3 | M3.2 历史分页加载与离屏冷压缩 | `turnforge` + `forge-desk` | ✅ 已完成 | `turnforge` 新增 `HistoryPage`/`history_page`（69 项测试+doctests 全过）；`forge-desk` 接入 36 轮热尾分页、触顶零跳变回填与 `cold_pack.rs` 双层 LRU 压缩（168 项测试全过）。M1.1–M3.2 收尾后 175 项测试全过，详见 4.1 |
| Phase 3 | M3.3 `TrackedGroup` 长连接复用接入 | 三仓 | ✅ 已完成 | 三仓落地 `SessionPool` + `Agent::start_pooled` + `TurnRouter` 动态回调隔离 + `TrackedGroup::with_queue_claim` 与 `forge-desk` 全局 `AgentPool`；`acp-client-rs` 11 项、`turnforge` `desktop` 23 项、`forge-desk` 172 项全过。2026-12-29 增补显式新建 Codex 会话预连接，首发前已建线程、零提问。增补连接池状态和任务活动订阅，详见下方复测。新增 Codex 重试与路由故障提示，模拟跨会话、跨轮次错误时只计入本轮 2 次重试，实际提交 1 次，失败后保留待核对回执。标准 ACP 与五个内置方言已接入原生结束事件。三档 Codex 沙箱已分开复用，前后台 5 次模拟请求的沙箱、审批和推理强度均符合预期。见文末跨协议与权限复测。 |
| Phase 3 | M3.4 SQLite FTS5 索引与全局 Switcher | `turnforge` + `forge-desk` | ✅ 已完成 | v10 旧库迁移和增量维护、侧栏检索、Ctrl / ⌘ + Shift + P 统一面板。500 会话样本查询 P95 最高 9.37 ms，详见 4.2 |
| Phase 4 | M4.1 结构化 Turn Parts 与精确 TurnDiff 持久化 | 三仓 | ✅ 已完成 | v11 按轮保存公开摘要、工具状态和可确认的文件变更。已验证重开、分页、缓存恢复与原生窗口跳转，详见 4.3。2026-12-29 增补单次工具详情、终态分类和历史筛选，Linux 295 项测试通过。新增公开进度与正文消息边界，见文末跨协议复测。 |
| Phase 4 | M4.2 终端能力全面升级 | `forge-desk` | ✅ 已完成 | 自适应 PTY、ANSI 真彩色、选区复制、IME 和粘贴确认。Windows 182 项测试通过，详见 4.4 |
| Phase 4 | M4.3 语义化主题 Token 体系与富内容渲染 | `forge-desk` | ✅ 功能完成 | 三种外观、本机图片预览、外链确认、离线 Mermaid。189 项测试通过，呈现间隔未达标，详见 4.5 和 4.6。2026-12-29 增补 Mermaid 流式预览和长图展开，Linux 292 项测试通过。多分组样例画布从 2477 × 1842 缩至 1897 × 1610。宽图展开、缩放平移、主题和 PNG/SVG 导出通过回归测试。增补按消息栏自适应排版和五档显示缩放验证，Linux 320 项通过。 多分组留白修正后 Linux 324 项通过，见文末复测。 |
| 后续 | 流式帧回调与 Windows 更新 | `forge-desk` | 🟡 本机验收通过 | 195 项测试通过，120 Hz 与线上发布仍待验收，详见 4.6 和第 5 节 |

### 2026-12-29 · M3.3 与 M4.1 会话和工具状态复测（Linux）

- TurnForge 使用本机 Codex 和 ACP 模拟端，启用 `native,chord` 串行运行 147 项（含 11 项文档测试），全部通过。覆盖预连接通知、准备中首发、同一会话连续复用、配置切换、异常退出和空闲回收。分别关闭默认功能运行 `session-controls`、`acp-runtime`、`chord` 测试通过。
- ForgeDesk 启用 `ui-tests,dev-reload` 串行运行 295 项，41.50 秒，全部通过。并发活动测试覆盖重复通知抑制、工具完成后恢复仍在执行的调用、待审批与停止优先。历史测试重开包含 10 次工具调用的会话，先显示 8 次，展开后定位第 10 次，筛选保留第 3、4 次，打开详情并返回后可跳转已确认写入的文件。
- 旧工具记录按原结构反序列化和回写，未知结果与缺少结束事件分别验证。三仓格式及严格 Clippy 检查通过。使用 GPUI 测试窗口和模拟端，未测试真实账户、系统通知横幅、Windows 或 macOS 实机。

### 2026-12-29 · M4.3 Mermaid 聊天布局与流式预览复测（Linux）

使用原生图表组件按列宽和图像比例占位，预览区最高占窗口高度的 70%，可原位展开。图片加载或展开导致高度改变时重新测量对应的对话行。完整行到达后开始预览，后续变化按 300 ms 合并，围栏闭合和回复结束时跳过等待，沿用本地渲染及资源限制。

GPUI 无界面测试使用 880 × 760 窗口，验证长图预览高于旧上限 340 且不超过 533 个逻辑像素（含取整误差），后续表格位于图下方。展开后正文列宽由 720 缩至 360，图高等比例变化。另测未闭合占位、临时错误保留有效图、停止后回退源码。启用 `ui-tests,dev-reload` 并使用本地模拟端串行运行 292 项，全部通过。未复测 Windows 实机和帧间隔。

### 2026-12-29 · M3.3 首轮预连接与完成通知复测（Linux）

确认创建 Codex 会话后，GPUI 模拟点击和本机模拟端记录到首条消息前 `thread/start=1`、`turn/start=0`，没有待处理回执。首次发送完成后累计 `initialize=1`、`thread/start=1`、`turn/start=1`，连接池命中 1 次。另测初始化期间立即发送，同样只有一个线程和一次投递。

GPUI 测试平台通过独立后台任务结束事件验证同会话三轮中的第二轮预览、隐藏预览、静音和点击回到目标会话。ForgeDesk 启用 `ui-tests,dev-reload` 串行运行 287 项，TurnForge 启用 `native,chord` 运行 146 项（含 11 项文档测试），全部通过。两仓严格 Clippy 通过。未使用真实账号，未测操作系统实际横幅或真实首字延迟。

### 4.1 M1.1–M3.2 收尾验收（2026-12-21，Windows）

- **流式输出**。修复中文和 emoji 跨分片的 UTF-8 边界。代码围栏和未结束的行从游标继续扫描，复用已完成回复的行高估算。时间线局部刷新时仍能继续吐字和折叠动画。
- **输入和多任务**。同窗各会话轮流消费进度，共享每帧 800 µs 软预算，每次最多取约 16 KiB 文本。上一轮收尾时按回车会暂存一次发送意图，核对成功且输入、附件和会话仍匹配才继续发送。编辑或切换会话可取消，过期回调不能覆盖新请求。
- **历史与缓存**。压缩、解压和重建移到后台，切回时校验任务版本。仅打开查找框不再加载全部历史，输入有效查询后仍需补齐历史。任务定位按页读取，复制整段会话时读取失败会明确提示。草稿写入检查版本，重新识别智能体后清除受影响的离屏授权。
- **验证**。`cargo fmt --package forge-desk --check`、`cargo clippy --locked --offline --all-targets --features ui-tests,dev-reload -- -D warnings` 和 `pwsh scripts/test-windows.ps1` 通过，175 项测试全部通过。本机使用 `RUSTUP_TOOLCHAIN=1.100.1-x86_64-pc-windows-gnu`。因缺少 `fxc`，用 Windows D3DCompiler 编译 16 个 GPUI 着色器，将 `GPUI_SHADERS_DIR` 指向本仓库 `target/desk-shaders` 的绝对路径。

**原生窗口回放**。同机 120 Hz、1152 × 768、Release + `frame-profiler`，在临时副本中绕过 CLI，每隔 65 ms 向回复追加一段中文、Rust 代码和表格，共 100 段。三次均在强制收尾前显示全部 26,200 字节。以下为 P50 / P95 / P99，单位 ms。

| 版本（按运行顺序） | 帧数 | 绘制耗时 draw | 呈现间隔 present_interval |
| --- | ---: | ---: | ---: |
| 工作区第 1 次 | 1028 | 2.78 / 3.93 / 4.53 | 8.43 / 9.41 / 10.11 |
| 基线 `688df47` | 1031 | 3.75 / 5.55 / 6.92 | 8.34 / 10.19 / 11.33 |
| 工作区第 2 次 | 1029 | 2.69 / 4.19 / 5.20 | 8.40 / 10.11 / 11.15 |

基线到工作区的绘制 P95 降低约 25%–29%，包含此前已有的改动。两次呈现间隔 P95 均超过 120 Hz 的 8.33 ms，尚不能认定稳定满帧。回放没有覆盖真实 CLI 延迟和多会话长时间并发。

**热切换**。在隔离 SQLite 库中创建 500 轮会话，验证首次只读最近 36 轮。预热后与空会话交替切换 50 次，均未进入加载态。`select` 同步耗时 P50 / P95 / P99 为 0.388 / 0.672 / 0.755 ms，从发起切换到下一次 GPUI 帧回调为 3.507 / 6.468 / 7.216 ms。回调时间不代表实际屏幕呈现时间。

**边界扫描微基准**。中文与 Rust 混排，按递增位置预热 50 次、采样 500 次，逐次核对新建扫描器和复用扫描器的截断结果一致。边界判定与前瞻合计 P95 在 128 KiB 下从 288.6 µs 降至 2.1 µs，在 512 KiB 下从 1425.2 µs 降至 4.3 µs。该项仅测扫描逻辑。

### 4.2 M3.4 检索与快速切换验收（2026-12-21，Windows x64）

- `turnforge` 新增 `HistorySearchStore` 与 `Harness::search_history`。按工作区、用户和通道隔离，返回每个会话首个命中及轮次。使用临时 v9 数据库验证迁移、旧话题保留、中文短词、引号和运算符字面匹配、未确认请求排除、索引增删改与 FTS 完整性。
- `forge-desk` 侧栏与快速切换共享检索和摘要格式。原生 GPUI Command 组件提供选择、键盘导航和焦点管理。会话、文件、斜杠命令和快捷操作按顺序模糊匹配，正文按原文查找。交互测试覆盖快捷键与侧栏入口、Esc 清空、保留草稿且不发送、命中跳转和文件打开。在 1152 × 768 和 870 × 630 原生窗口用隔离示例库检查布局。
- 两仓格式及 Clippy 检查通过。TurnForge 启用 `native,chord,sqlite` 并运行本地模拟端，128 项单元与集成测试、11 项文档测试通过。ForgeDesk 的 `scripts/test-windows.ps1` 共 177 项通过，0 失败，0 忽略。

`tests/history_search.rs` 在本机 Debug 构建中使用 500 个会话、每个 10 轮短文本和已打开的临时数据库。每组查询 40 次，单位 ms。

| 字面查询 | 命中会话 | P50 | P95 |
| --- | ---: | ---: | ---: |
| 搜索词 | 50 | 0.64 | 0.88 |
| 检查文件 | 500 | 8.65 | 9.37 |
| 搜索（短词） | 50 | 7.53 | 8.20 |

三组查询均达到 20 ms 以内的存储层目标。测量不含首次建索引、连接打开、65 ms 输入防抖、摘录排版和窗口绘制。长回复和超大库的短词查询仍受扫描量影响。升级前请先备份，旧版无法打开 v10 库。

### 4.3 M4.1 历史时间线验收（2026-12-21，Windows x64）

- 三仓格式与 Clippy 检查通过。acp-client-rs 通过 199 项，另有 10 项依赖外部环境的用例按配置跳过。TurnForge 通过 131 项单元与集成测试（含 24 项桌面集成测试）和 11 项文档测试。ForgeDesk 的 Windows 测试通过 178 项，0 失败，0 忽略。使用本地模拟端和隔离数据库，未连接真实用户账号。
- 在临时库验证 v9 至 v11 迁移、完成事务失败回滚、重新打开数据库、分页与冷热缓存恢复。历史纯文本问答保留，缺失的轨迹不回填。首次启动前请先退出旧版并备份整个数据目录。M3.4 及更早版本无法打开 v11 库。
- 在 870 × 630 原生 GPUI 窗口用示例数据展开思考摘要、工具调用与文件变更，验证了文件跳转。工具列表收起时仍显示失败和未确认数量。文件列表依据本轮可识别的差异头或已完成的写入事件生成，跳转到工作区当前文件，已删除文件禁用跳转。
- 新增记录仅保存智能体提供的公开摘要、工具状态与路径变更信息，不保存原始审批参数、表单答案或补丁正文。每轮最多保留 64 KiB 摘要、256 个分段和 256 条路径。不同智能体可提供的信息量有差异。
- Windows x64 Release 免安装包共 29,828,271 字节。已核验压缩包完整性、程序字节一致性、FTS5 和 v11 迁移语句以及 16 个内嵌的 D3D 着色器。

### 4.4 M4.2 本机终端验收（2026-12-21，Windows x64）

- 原生 GPUI 窗口中，Vim 运行期间从 1152 × 768 缩到 870 × 630，终端网格从 145 列 33 行变为 108 列 26 行。退出 Vim 后使用 PowerShell 查询控制台宽高，返回 108 和 26，与状态栏一致。870 × 630 主窗口的 320 像素侧栏中实际显示 43 列 20 行。
- 在独立样例仓库运行 `git status --short`、`cargo test --offline --color always` 和 Git for Windows 自带的 Vim。用 GPUI 输入法接口模拟组合和提交「中文测试」，写盘后核对文本。已检查 ANSI 16 色、256 色、真彩色、宽字符、粗体、下划线和反显的原生截图。系统输入法候选窗未做人工验收。
- 终端尺寸与按键通过同一后台队列顺序处理。渲染复用 vt100 单元格，各终端独立刷新。选区按字符边界计算，回滚复制保留逻辑换行。多行、尾部换行和制表符粘贴需要确认，应用启用括号粘贴模式时使用对应序列。其他控制字符和超过 64 KiB 的粘贴被拒绝。
- ForgeDesk 格式和 Clippy 检查通过。Windows 全套 182 项通过，0 失败，0 忽略。专项测试覆盖颜色、跨历史回滚反向选区、中文宽字符、组合文字与确认粘贴，使用真实 Shell 检查取消后未执行命令。
- M4.2 沿用 v11 会话库。Windows x64 免安装包 29,852,684 字节，已核对程序与说明文件、ZIP 完整性、终端粘贴序列、数据库迁移和 16 个 D3D 着色器。

### 4.5 M4.3 主题与富内容验收（2026-12-21，Windows x64）

- 在「工作区偏好」的「应用偏好」选择外观。默认深色，另有浅色和跟随系统。主窗口、独立窗口、语法高亮和终端共用外观设置。已用隔离会话检查 GPUI 原生窗口深浅两种外观、870 × 630 窄窗、中文流程图及图片放大。测试覆盖主要前景色与三种背景的对比度、旧偏好读取和系统外观映射，未切换 Windows 全局主题实测系统通知。
- 工作区相对路径支持 PNG、JPEG、WebP 和 GIF 首帧。按真实路径限制访问范围，图片最大 8 MiB、1200 万像素、单边 8192 像素。远程图片不自动加载。HTTP 和 HTTPS 链接确认后才交给浏览器，测试使用 GPUI 测试环境核对取消与确认的行为。
- 支持完整 Mermaid 围栏中的基础流程图和时序图，本机绘制。超出限制或解析失败时保留源码。普通流式回复增量检测图片和图表标记，跳过不必要的媒体解析。
- 格式检查、Clippy 严格模式、Release 离线锁定构建通过。Windows 全套 189 项通过，0 失败，0 忽略。

**流式回放**。编译和测试结束后，在同机 120 Hz、1152 × 768 原生窗口使用 Release + `frame-profiler` 临时副本。绕过 CLI，按 65 ms 定时器追加 100 段中文、Rust 代码和表格，末尾等待 1.8 秒。每轮都显示全部 26,200 字节，窗口可见且活动，电源模式为 HighPower。对照使用同一程序，切回图片占位和禁用链接的文本视图，保留主题和增量标记检测。此项测普通长回复，未包含图片解码、图表布局或网络耗时。按实际运行顺序记录 P50 / P95 / P99，单位 ms。

| 模式 | 绘制帧数 | 绘制耗时 draw | 呈现间隔 present_interval |
| --- | ---: | ---: | ---: |
| 对照 1 | 493 | 2.24 / 3.01 / 3.34 | 19.48 / 20.76 / 21.02 |
| M4.3 第 1 次 | 493 | 2.28 / 3.08 / 3.49 | 19.42 / 20.82 / 21.43 |
| M4.3 第 2 次 | 494 | 2.29 / 3.08 / 3.61 | 19.48 / 20.68 / 21.32 |
| 对照 2 | 494 | 2.28 / 3.02 / 3.27 | 19.50 / 20.74 / 21.14 |

**性能门禁仍未通过**。本轮 M4.3 绘制 P95 比对照高 0.06–0.07 ms，呈现间隔 P95 与对照接近。两组呈现间隔均明显长于 4.1 节历史基线，也超过 120 Hz 的 8.33 ms 预算。当前数据无法确定原因。下一步应在相同环境重跑历史基线，分段测量帧请求、唤醒、绘制和呈现等待。

**本地预览包**。`target/release/ForgeDesk-M4.3-windows-x64.zip` 共 31,660,076 字节，SHA-256 为 `fe0e4943c10fe159aad71946f39e6d2e10e1a75272779bad82b87c553bf98673`。已校验 ZIP、程序与说明文件、x64 架构、数据库迁移和 16 个内嵌 D3D 着色器。未签名，无自动更新。沿用 M4.1 和 M4.2 的 v11 会话库。升级前备份数据目录及 `desktop.json`，旧版可能无法读取新外观字段。

### 4.6 Beta 2 帧调度复测（2026-12-21，Windows x64）

流式回复的正文渐显与淡入共用一个下一帧回调。正文推进优先，遇到暂时保留的 Markdown 边界仍可刷新淡入。收起窗口、切换会话或停止跟随后不再持续请求淡入重绘。帧分析新增首次失效到呈现的耗时、帧工作起点到提交的耗时和错过刷新次数。

沿用 4.5 节的原生窗口及 26,200 字节隔离回放。每次都完整显示，未计入真实模型、网络及多会话并发。表中每列为 P50 / P95 / P99，单位 ms。

| 本轮回放 | 帧数 | 下一帧渐显回调等待 | 绘制耗时 | 呈现间隔 |
| --- | ---: | ---: | ---: | ---: |
| 合并前 | 621 | 15.32 / 16.08 / 16.48 | 2.61 / 3.35 / 3.49 | 15.50 / 16.51 / 17.04 |
| 合并后 1 | 623 | 15.27 / 15.83 / 16.18 | 2.34 / 3.00 / 3.20 | 15.53 / 16.40 / 16.75 |
| 合并后 2 | 623 | 15.27 / 15.78 / 16.05 | 2.32 / 2.99 / 3.29 | 15.53 / 16.45 / 16.88 |

本轮合并后两次帧工作起点到提交的 P95 为 3.56 和 3.54 ms，首次失效到呈现为 16.24 和 16.23 ms。GPUI 报告刷新周期 8.33 ms。合并前提高定时精度时呈现间隔 P95 为 16.46 ms，关闭性能浮层时为 16.49 ms。独立测量 155 次 Windows DwmFlush 和 155 次 DCompositionWaitForCompositorClock，等待中位数分别为 15.40 和 15.41 ms。未在发布版强制提高定时精度。

**120 Hz 未达标**。合并前本轮呈现间隔已低于 4.5 节的约 21 ms，不将跨轮差异归因于代码优化。等待时间与系统信号节拍接近，尚未确定系统实际节拍偏慢的根因。下一步可在另一台 120 Hz 设备及当前设备的本机桌面会话复测。

### 4.7 流式气泡平滑跟随（2026-12-21，Windows x64）

流式回复换行时，列表先保留当前阅读位置，测量新高度后逐帧移向底部。连续换行会沿用已有速度。滚动和正文渐显共用帧回调，正文输出节奏不变。手动上滚或暂停跟随后保留阅读位置。系统开启减少动态效果、窗口不活跃或落后超过一屏时，自动跟随直接对齐底部。

在同一台机器上用 1152 × 768 原生窗口做 Release 隔离回放，启用 `frame-profiler`，不调用模型。每隔 65 ms 注入一批，共 100 批，结束后等待 1.8 秒。普通换行共 6,400 字节，混排含中文、Rust 代码块和表格，共 26,200 字节。位移是列表开始滚动后相邻回复帧回调之间的纵向偏移差，包含静止样本。两版均选用呈现间隔中位数约 8.3 ms 的回放，与 4.6 节的系统节拍不同。

| 内容与版本 | 位移样本数 | 位移 P95 / 最大值（px） | 绘制 P95（ms） | 呈现间隔 P95（ms） |
| --- | ---: | ---: | ---: | ---: |
| 普通换行，原版 | 814 | 22.50 / 22.50 | 3.87 | 10.25 |
| 普通换行，平滑跟随 | 988 | 3.55 / 4.08 | 2.73 | 9.95 |
| 混排，原版 | 955 | 143.50 / 143.50 | 4.71 | 10.80 |
| 混排，平滑跟随 | 1,128 | 46.51 / 88.09 | 3.89 | 10.22 |

两组正文均完整显示，末尾与原版对齐，未检测到超过 0.2 px 的反向位移。混排短时间增高时仍有较大移动。呈现间隔 P95 仍超过 120 Hz 的 8.33 ms 预算。

### 4.8 手动滚轮与历史 Markdown 复测（2026-12-22，Windows x64）

通过 Release + `frame-profiler` 的 `--measure-scroll` 在前台原生窗口回放。显示器报告 8.333 ms，单轮历史回复分为 150 行，包含中文、Rust 代码与表格。每 8 帧输入一次，先上后下共 30 次。普通档每次 3 行，快速档每次 20 行。下表为同机连续四轮，耗时按 P50 / P95 / P99 记录，单位 ms。

| 模式 | 位移帧 | 范围 px | 绘制耗时 | 呈现间隔 |
| --- | ---: | ---: | --- | --- |
| 普通直滚 | 30 | 1518 | 2.54 / 4.51 / 68.29 | 66.16 / 79.95 / 106.04 |
| 普通平滑 | 241 | 1518 | 2.38 / 3.21 / 3.82 | 8.29 / 9.74 / 10.71 |
| 快速平滑，关闭历史缓存 | 241 | 8213 | 2.47 / 4.27 / 5.50 | 8.25 / 10.79 / 11.95 |
| 快速平滑，开启历史缓存 | 241 | 8213 | 2.46 / 3.77 / 4.80 | 8.30 / 10.00 / 11.01 |

直滚只在输入时改变滚动位置，静止期间没有连续重绘，呈现间隔包含等待输入的时间。直滚仅有 40 个绘制样本，P99 包含启动开销，不能用于归因。快速平滑开启缓存后复用 834 次，新建 34 个解析状态。此计数包含连续可见的行，不能直接换算成避免的解析次数。各档 P95 呈现间隔仍超出 120 Hz 帧预算。该回放只覆盖 GPUI 事件分发后的长历史滚动，不测物理输入延迟或智能体输出。

### 2026-12-22 · Windows 标题栏与固定频率滚动回放

窗口控制区使用 46 个逻辑像素宽的连续热区，保留 Windows 原生命中处理。运行 `python scripts/test-window-lifecycle.py`，在隔离窗口中验证各按钮两侧和中心、最大化与还原、最小化、关闭及最后一个窗口退出。测试按每个屏幕的 DPI 取坐标，不移动系统指针。

Release 启用 `frame-profiler`，运行 `forge-desk --measure-scroll <新文件> --timed`。预热 20 帧后按每秒 15 次注入 30 次滚轮输入，普通 3 行，快速 20 行。下表均在前台窗口测得。平均帧率按 GPUI 呈现间隔均值换算，和物理屏幕实测有区别。

| 附加参数 | 会话轮数 | 系统间隔 16.3 ms 时平均 FPS | 系统间隔 8.33 ms 时平均 FPS | 高刷绘制 P95（ms） | 高刷呈现间隔 P95（ms） |
| --- | ---: | ---: | ---: | ---: | ---: |
| 无 | 1 | 60.8 | 120.2 | 2.85 | 9.67 |
| `--fast` | 1 | 60.3 | 120.0 | 3.63 | 10.17 |
| `--multi` | 50 | 60.3 | 120.1 | 3.71 | 9.58 |
| `--multi --fast` | 50 | 60.3 | 118.0 | 4.58 | 10.27 |
| `--jitter`（指针交替偏移 1 px） | 1 | 60.3 | 120.0 | 2.86 | 9.90 |

两轮都使用同一基准程序，Windows 均报告 120 Hz。第一轮独立测量 DwmFlush 与 DCompositionWaitForCompositorClock 的中位间隔均约 16.3 ms。DwmFlush 恢复到 8.33 ms 后重测，高刷 50 轮快速滚动共 245 个呈现间隔，1 个超过 12.5 ms。尚未确定系统切换节拍的原因。结果只覆盖对话窗口的滚轮回放，不能推断所有页面稳定达到 120 FPS。

## 5. 桌面发布与自动更新（Windows x64 本地验证，线上未启用）

- **构建和检查**。0.1.0-beta.2 通过 Release 构建、格式检查及包含 `ui-tests,dev-reload,frame-profiler` 的严格 Clippy。Windows 全套 195 项通过，0 失败，0 忽略。已检查 870 × 630 原生深色与浅色窗口的启动检查、签名失败和未配置状态。
- **分发测试**。用临时 Ed25519 密钥和回环 HTTPS 服务验证发布脚本与 Rust 客户端。使用 M4.3 旧版 EXE 作为增量基准，补丁 14,801,034 字节，完整 Zstandard 更新包 29,659,060 字节，减少约 50.1%。模拟旧版本号触发下载，两条路径还原的 EXE 均逐字节匹配 Beta 2。M4.3 本身没有检查更新的功能。
- **重启与恢复**。在隔离目录的测试程序中点击「重启并更新」，实际替换测试副本并拉起新进程。新进程返回同一工作区和 `index` 会话，`write=false`，旧 EXE 保留。测试另行覆盖忙碌窗口、备份写入、未保存草稿、错误签名、过期、降级、下载中断、文件损坏、启动调用失败后恢复旧文件。没有操作真实会话库。
- **本地免安装包**。`target/release/ForgeDesk-0.1.0-beta.2-windows-x64.zip` 共 33,693,645 字节，SHA-256 为 `3606cb80e67f081121daf91286eeb52294d237eeb38a09d22c571c78a0d12c32`。已核对 ZIP 完整性、说明、x64 EXE、数据库迁移与 16 个内嵌着色器。未签名，未绑定正式更新渠道。
- **发布前待办**。配置正式 HTTPS 更新源、签名身份与密钥托管，完成 Windows 代码签名、安装包和干净桌面验证。补充真实磁盘不足、跨进程并发、断电恢复和新进程启动后崩溃的验证。当前只接受同为 v11 的更新，跨库版本需要先完成一致性备份和迁移恢复验收。智能体 CLI 和登录状态仍由各自的安装方式管理。

构建与复测步骤见[Windows 更新与发布](windows-updates.md)。

### 2026-12-22 · 快速窗口点击与连续换行跟随

- Windows 标题栏保留原生命中区域，客户端收到点击时也能执行最小化、最大化、还原和关闭。关闭仍检查运行中的任务。两轮隔离窗口测试中，客户端点击到状态切换为 2–7 ms，最后一个窗口到隐藏约 2 ms。计时从测试注入消息开始，不含硬件输入和显示器扫描延迟。回归脚本为 `python -B scripts/test-window-lifecycle.py`。
- 跟随底部时根据内容增高的节奏调节弹簧，连续换行保留速度，停更时收敛。固定每秒 15 行、每行 24 px 的模拟回放中，120 Hz 稳定段的速度均方根偏差由约 85 降至 13 px/s。这里测的是速度波动，实际帧率需要在目标显示器上另测。
- 会话偏好由 GPUI 全局状态管理。跨重启自动单次审批仅对主动选择记住的会话和启动配置生效。Windows 全套测试 252 项通过。

### 2026-12-24 · `0.1.1` Patch 收尾（流式热路径、富 Markdown、Mermaid 与主题过渡）

- **流式热路径优化**：
  - 新增 `Desk::watch_reply` / `Desk::set_reply` 监听 `TextViewState` 的 `rendered_text().source().len()` 变更；稳态原地追加跳过 `push_str` 瞬间的抢跑 `remeasure_items` 与整列 `notify_timeline`，待后台解析提交后触发单次测高与绘制，并忽略纯淡入通知。
  - `segment_cache::Segments` 新增 `insert`，跨分页切出旧段时直接移交已解析的 `TextViewState` 复用 AST 与 Syntect 高亮结果。
  - `DRIP_FRAME_THRESHOLD` 放宽至 36 ms；底栏 `ShimmerText` 仅在等待首字或停顿 ≥ 800 ms 时脉冲。
- **富 Markdown 与工作区引用**：
  - 新增 `src/view/conversation/rich/blocks.rs` 与 `src/view/conversation/rich/math.rs`，支持 GitHub Alerts（单行/多行）、`diff`/`patch` 红绿高亮与统计块、可交互多块 `<details>` 折叠、安全内联 HTML、纯 Rust 原生 LaTeX 行内/块级公式排版（含 `$5/$10` 货币防误判），以及零磁盘 I/O 的工作区文件引用点击跳转。
  - `AnswerParts` 增量维护 `has_rich` / `has_media` 门控，纯文本回复零自定义插件开销。
- **原生 Mermaid 扩展**：
  - 解禁 `mermaid-rs-renderer 0.3.1` 全系列安全图种（含 `stateDiagram(-v2)`、`classDiagram`、`erDiagram`、`pie`、`gantt`、`mindmap`、`timeline`、`journey`、`gitGraph`、`quadrantChart`、`xychart`、`block`、`kanban`、`architecture`、`sankey`、`radar`、`treemap`、`C4*` 等），支持剥离 `%%{...}%%` 指令头与前置注释/Frontmatter，补齐暗色与浅色主题色板，并解除对打开工作区目录的硬依赖。
- **零中点跳变、低开销深浅主题过渡**：
  - 侧栏底部新增快捷深浅主题切换按钮；180 ms 线性光插值全部 `ThemeColor` 与 `ThemePalette`；过渡中间帧直接原地更新 `Theme.colors` 与 `gpui_base::Theme.tokens`，将 `Theme::change` / `syntax::install_palette` 与 `TextViewStyle` 切换收敛至亮度中点单次提交，消除逐帧 Markdown 重解析；遵循 `cx.reduce_motion()`。
- **验证**：`cargo fmt --package forge-desk --check`、`cargo tree --locked --invert acp-client`、`cargo clippy --all-targets --features ui-tests,dev-reload,frame-profiler --locked -- -D warnings`、`pwsh .\scripts\test-windows.ps1`（270 项通过，0 失败，0 忽略）与 `cargo build --locked --release` 全部通过；保留零 `unsafe` 编译器门禁（`unsafe_code = "forbid"`）。实机流式回放中 `draw` P50 / P95 / P99 为 `3.17 / 4.70 / 6.59 ms`（99.2% 准时帧），Windows DWM 60/120 Hz 节拍受系统环境影响仍需在目标 120 Hz 物理屏持续跟踪。


### Codex 重试提示与 Mermaid 阅读复测（2026-12-29）

- Linux 离线测试通过，ForgeDesk 317 项（含 GPUI 和本机模拟端），TurnForge 149 项，acp-client 203 项。桌面端通过 Clippy 的 `-D warnings` 检查。两份独立构建补丁在对应版本的干净依赖源码上应用成功，涉及本次透传的文件与工作副本一致。
- 仅在前台当前会话等待首条内容或收到原生重试时刷新用时。网络路由由 Codex 处理，测试没有向真实服务投递用户问题，也没有测得真实服务首字延迟改善。
- 同一张 17 节点、14 条边的流程图仅调整布局参数，保留分组和连线。宽图测试在 360 px 消息栏内展开，外层宽度保持 360 px。预览默认适应栏宽，展开可横向滚动。缩放复用已解码图片，导出走后台任务。

### Mermaid 自适应复测（2026-12-29）

- GPUI 测试窗口中，同一份横向流程图在 360 逻辑像素宽的消息栏内改用纵向排列，放宽至 1200 后恢复横向。切换「原图」再回到「自适应」可复现相同尺寸。模拟 100%、125%、150%、200%、300% 显示缩放时，窄栏图表的逻辑宽高差均小于 2 像素。未做多台物理显示器实测。
- 在 320 逻辑像素的栏内横向滚动时序图，外框位置和宽高不变。放宽至 1320 后居中显示。流式图表后紧邻的表格在 360、620、720 三种栏宽下保持在图表下方。
- 仅对已绘制完成、可用空间不足的流程图按需试算一个备选布局。缓存按源码、主题、布局及栅格密度区分，拖动分隔条不会按每个像素生成新缓存。原图方向可恢复，导出沿用查看器打开时的布局。
- Linux 本地离线全套测试 320 项通过，0 项失败，0 项忽略，用时 37.52 秒。格式检查和 Clippy 严格检查通过。

### Mermaid 分组间距复测（2026-12-29，Linux）

- 对齐同一张多分组流程图，深色主题下渲染器的自然画布从 1897 × 1610 缩至 672 × 1077，其中三节点分组从 1417 × 587 缩至 286 × 208。窄栏方案的自然画布为 444 × 1334。这些是缩放前的布局尺寸。
- 已完成的流程图若同组节点间有超过 120 个逻辑像素的空白带，后台尝试先排组内节点，再排组间连线。按消息栏宽度选择常规或窄栏方案。保留显式分组方向和「原图」，不改写历史消息。嵌套分组或候选布局校验失败时沿用原有布局策略。
- 匿名样例在明暗两种主题下检查 15 个可见节点和 14 条边的数量、端点、标签有无和箭头。GPUI 测试中消息栏宽度从 800 切到 360 再回到 800，图形自动适应可用宽度。Linux 离线全套 324 项测试通过，0 项失败，0 项忽略，用时 74.19 秒。格式和 Clippy 严格检查通过。

### Codex 重试和结束事件复测（2026-12-29，Linux）

- 模拟端先发送已完成的进度说明，再发送 75,000 字节的未完成正文。客户端按 1,024 字节上限分批读取，部分消费后模拟端发出重试，并复用旧稿 ID，发送新正文及两次相同的完成快照。实测仅提交 1 次，替换 1 次，重开后仅有 1 轮，实时文本、回执和历史逐字一致。
- GPUI 回放检查多行旧稿撤回、显示新稿和手动暂停跟随。独立后台任务在旧偏移越界或新旧正文等长时按版本重读，进度摘要保持原偏移。没有修改历史库或对真实模型重发请求。
- ForgeDesk 离线全套 326 项通过，0 失败、0 忽略，56.43 秒。TurnForge 149 项通过。acp-client 204 项通过，10 项按原配置忽略。ForgeDesk 格式和严格 Clippy 检查通过。两份运行时补丁从缓存的发布包还原后，涉及本次变更的 4 个源文件与本地实现逐字节一致。
- Release + frame-profiler 单轮 150 行分段长文滚轮回放，刷新周期 6.06 ms。首次与其他编译测试并行，绘制 P50/P95/P99 为 1.25/1.92/2.18 ms，呈现间隔为 6.03/6.75/86.11 ms，194 个间隔中 3 个超过刷新周期的 1.5 倍。最终代码复测绘制为 1.96/2.31/3.13 ms，呈现间隔为 6.07/6.58/7.11 ms，251 个间隔中无超限。该基准只测滚动，不用于推断真实服务延迟或网络重试耗时。

### M3.3 与 M4.1 跨协议复测（2026-12-29，Linux）

- Codex 模拟端复用了旧稿的消息 ID，发送 75,000 字节旧稿及重复的完成快照。客户端仅提交一次，单独保留公开进度，分批消费后的正文与新建连接读取的历史一致。完整终态快照无需回查，分片有歧义时只读本轮一次，回传其他轮次则保留待核对回执。
- 标准 ACP、OpenCode、Antigravity CLI、Cursor CLI、DeepSeek、Copilot 共 6 条模拟路由均保留两次相同分片。不同会话的分片被隔离。额外回放令牌上限、调用上限、拒绝、取消，共 10 个场景，每个只提交 1 次。未知方言仍按标准 ACP 处理，未验证各厂商线上服务。
- GPUI 回放检查正常渐显与终态立即显示尾文、四个历史标签和暂停跟随。后台等长替换、进度独立版本和较早时间戳的旧稿延迟写入均有测试覆盖。旧记录不做正文去重或迁移。
- ForgeDesk 329 项通过，0 失败、0 忽略，用时 54.75 秒。TurnForge 149 项通过。acp-client 204 项通过，10 项按原配置忽略。格式、严格 Clippy 与补丁还原检查通过，两份补丁涉及的 11 个源文件逐字节一致。
- Release 长文滚动回放共 150 行，刷新周期 6.06 ms。与测试并行时绘制 P50/P95/P99 为 1.38/2.04/2.52 ms，呈现间隔为 6.07/6.71/7.34 ms，1/251 超过刷新周期的 1.5 倍。独立复测绘制为 2.05/3.02/4.29 ms，呈现间隔为 6.10/7.23/10.20 ms，4/251 超限，平均 162.6 FPS。仍有少量长帧。此用例没有测量真实模型响应或网络耗时。Linux 帧率构建保留原有 zstd 未使用警告。

### M3.3 项目权限与模型控件复测（2026-12-29，Linux）

- 同一会话依次按工作区可写、完全访问、工作区可写并询问、只读发送 4 次，再由独立后台进程按完全访问发送 1 次。模拟 Codex 核对 5 次 `turn/start` 的 `xhigh` 与对应线程的沙箱、审批策略。适配器用三档沙箱的 9 种请求与回报组合验证不匹配时拒绝发送。
- GPUI 测试核对模型、推理强度和刷新控件锁定前后的位置，以及取消确认、同项目继承、跨项目隔离、配置变化、重开和旧弹窗撤销保护。未对真实项目执行 Git 写操作。
- Linux 离线测试通过 ForgeDesk 331 项（51.30 秒，含忽略项）、TurnForge 149 项、acp-client 205 项（另有 10 项忽略）。ForgeDesk 全目标 Clippy 在 `ui-tests,dev-reload` 下以 `-D warnings` 通过。
