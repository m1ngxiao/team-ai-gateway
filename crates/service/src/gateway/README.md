# gateway 目录说明

## 目标

`crates/service/src/gateway/` 是 CodexManager 最复杂的服务端域之一，负责本地网关、上游转发、协议适配、可观测性与选路逻辑。

本文档帮助协作者快速判断改动应该落在哪个子目录，避免把不同职责继续堆进单个大文件。

## 子目录职责

### `auth/`

负责：

- 上游鉴权补全
- token exchange
- OpenAI fallback 认证相关逻辑

### `core/`

负责：

- 网关运行时核心配置
- 与 gateway 自身行为直接相关的底层状态

### `local_validation/`

负责：

- 本地预校验
- 请求/鉴权/输入前置检查

### `observability/`

负责：

- HTTP bridge
- trace log
- request log
- metrics

高风险文件：

- `observability/http_bridge/delivery.rs`
- `observability/http_bridge/stream_readers/`

### `protocol_adapter/`

负责：

- 生成 gateway 内部统一请求结构
- 为当前保留链路标记透传响应模式
- 保留 Gemini stream 输出模式与 tool name map 占位

高风险文件：

- `protocol_adapter/mod.rs`
- `protocol_adapter/request_router.rs`

### `request/`

负责：

- 进入 gateway 前的请求规范化
- 本地能力请求（模型、计数等）
- chat / responses 请求改写

### `routing/`

负责：

- 按模型目录 V2 的显式 route 选路
- cooldown
- failover
- request gate
- route quality / hint

关键文件：

- `routing/selection.rs`
- `routing/route_hint.rs`
- `routing/route_quality.rs`

### `upstream/`

负责：

- 上游候选管理
- 超时、重试、退避
- 代理配置
- transport 发送
- 不同上游协议实现

## 核心链路

典型链路：

1. `request/` 处理传入请求
2. `routing/` 选择候选账号与策略
3. `auth/` / `upstream/` 组装并发送上游请求
4. `protocol_adapter/` 产出内部请求元数据
5. `observability/` 写入 trace、日志和指标

## 账号选路策略

设置入口：

- 前端 `appSettings.routeStrategy`
- 持久化键 `gateway.route_strategy`
- 环境变量 `CODEXMANAGER_ROUTE_STRATEGY`

后端接受的规范值只有两个：

- `ordered`
- `balanced`

兼容别名：

- `round_robin`
- `round-robin`
- `rr`

注意：

- 后端会把以上轮询别名统一归一化为 `balanced`
- 如果未配置 `CODEXMANAGER_ROUTE_STRATEGY`，默认策略是 `ordered`

候选池基础顺序：

- 候选账号先由 `Storage::list_gateway_candidates()` 选出
- 初始顺序按 `account.sort ASC, account.updated_at DESC, account.id ASC` 排列；`id` 是前两项相同时的稳定兜底
- 也就是说，`ordered` 的“顺序”首先来自账号排序值，而不是随机顺序

额外覆盖规则：

- 如果设置了手动指定账号（manual preferred account），会先把该账号旋转到队首
- 只要该账号仍在可用候选池内，就会覆盖普通 `ordered / balanced` 轮转逻辑
- 手动优先是显式用户选择，不会因为一次 failover、一次 4xx/5xx，或一次临时过滤就被自动清掉

### 请求模型跟随

模型处理原则：

- 默认完全跟随客户端请求体里的 `model`
- 客户端发 `gpt-5.5`，上游请求体继续使用 `gpt-5.5`
- 客户端发 `codex-auto-review`，上游请求体继续使用 `codex-auto-review`
- 只有显式模型转发规则、平台密钥强绑模型或聚合 API 自身 `modelOverride` 这类明确配置才会改写请求模型
- 账号模型映射、聚合 API 模型映射、free / 7 天单窗口账号类型不会隐式改写请求模型
- `gateway.free_account_max_model` / `appSettings.freeAccountMaxModel` / `CODEXMANAGER_FREE_ACCOUNT_MAX_MODEL` 只限制 Free 账号参与候选，不会改写请求模型
- 默认值 `auto` 表示不限制；选择具体模型后，模型目录中排序高于该模型的请求会从候选池中跳过 Free 账号
- 未知请求模型在配置具体上限时按超过上限处理；Plus / Pro 等非 Free 账号不受影响
- 混合账号优先模式下，过滤后的账号候选耗尽时仍沿用现有聚合 API fallback

### 请求体压缩

设置入口：

- 前端 `appSettings.requestCompressionEnabled`
- 持久化键 `gateway.request_compression_enabled`
- 环境变量 `CODEXMANAGER_ENABLE_REQUEST_COMPRESSION`

行为：

- 默认值是 `true`
- 对齐官方 Codex：仅在 `ChatGPT Codex backend + /v1/responses + 流式请求` 这条链路上启用
- 启用后，请求体会在真正发上游前做 `zstd` 压缩，并补 `Content-Encoding: zstd`
- `compact`、非流式请求、OpenAI API fallback、Azure/Anthropic 路径不会启用这层压缩

### 单账号并发上限

设置入口：

- 前端 `系统设置` -> `Worker 并发参数` -> `单账号并发上限`
- 持久化键 `gateway.account_max_inflight`
- 环境变量 `CODEXMANAGER_ACCOUNT_MAX_INFLIGHT`

行为：

- 源码默认值为 `0`（不设单账号硬上限；显式配置正数时，普通请求按 `limit - 1` 保底 `1` 预留 1 个槽位给控制类请求）
- 同时覆盖 HTTP/SSE 请求与 Responses WebSocket **活跃生成轮次**（`response.create` 到终态响应交付或断连；空闲保活 WebSocket 不占槽）
- 即使设置为 `0`，网关仍会持续统计 HTTP + WebSocket 实时在途数，供 `quota_aware` 路由、新会话线程分流以及 `/metrics`（`codexmanager_gateway_account_inflight`）观测
- 单 Key 并发上限通过 `CODEXMANAGER_KEY_MAX_CONCURRENCY` 控制（`1..=64` 并发排队，`0` 表示不限制），同样统一覆盖 HTTP 与 WebSocket 活跃生成轮次，并输出 `codexmanager_gateway_key_inflight` 指标

### 系统推导

设置入口：

- 前端 `系统设置` -> `Worker 并发参数` -> `系统推导`
- RPC `gateway/concurrencyRecommendation/get`

行为：

- 只返回推荐值，不会自动保存
- 会根据当前机器 CPU / 内存推导 `usageRefreshWorkers`、HTTP / 流式 worker 因子和最低保底、以及单账号并发上限
- 默认值不会被改写，只有用户点按钮后才会把推荐值填进草稿
- 入口侧仍然使用短队列等待，队列满后会快速退化，避免进程被拖死

### `ordered`

行为：

- 不做 round-robin 轮转，直接沿用候选池当前顺序
- 默认启用健康度 P2C 小窗口换头，窗口默认值为 `3`
- 也就是说，头部候选仍可能被“更健康”的前几个候选之一替换到第一位

适用理解：

- 更接近“按账号优先级优先尝试”
- 不是“永远固定命中第一个账号”

### `balanced`

行为：

- 以 `key_id + model` 作为维度维护独立轮询状态
- 每次请求会记录该维度本轮轮询起点的账号 ID，下一次从其后一个可用账号继续，实现严格 round-robin
- 候选账号临时移除或恢复时，游标仍跟随账号身份，不会把旧数字索引错误套到变化后的候选池
- 默认健康度窗口为 `1`，因此默认不会发生健康度换头
- 只有显式调大 `CODEXMANAGER_ROUTE_HEALTH_P2C_BALANCED_WINDOW` 时，才会在轮询头部附近引入健康度挑战者

适用理解：

- 更接近“同一平台密钥、同一模型下的均衡轮询”
- 不同 key、不同模型之间的轮询状态互相隔离

### 自适应恢复与 `quota_aware` 动态权重回升

当某个账号因上游 `server_is_overloaded` 触发临时退避与健康分扣减时，网关通过三层协同机制避免其长期被锁死在 0 流量：

- **健康分时间衰减与恢复加速（`routing/route_quality.rs`）**：低于默认健康分 `100` 的扣分缺口会按半衰期自动向 `100` 衰减（默认 `180` 秒，可通过 `CODEXMANAGER_ROUTE_HEALTH_HALF_LIFE_SECS` 配置，最小 `10` 秒）；高于 `100` 的健康分不会向下衰减。当有效健康分低于 `100` 时，`2xx` 响应加分由 `+4` 提升为 `+16`；当动态熔断器从过载后 `Recovering` 晋升为 `Healthy` 时，健康分会自动抬升至不低于 `92`。
- **AIMD 渐进并发爬坡与预算门控探活（`routing/dynamic_pool.rs`）**：仅对经历过真实过载（`backoff_level > 0`）的熔断器在 `Recovering` 阶段按连续成功次数渐进放开并发上限（`4 -> 8 -> CODEXMANAGER_DYNAMIC_RECOVERY_LIMIT -> 完整账号上限`）；冷启动（`backoff_level == 0`）仍沿用 `CODEXMANAGER_DYNAMIC_RECOVERY_LIMIT`。`Open` 退避到期后，仅在触发过载的同池剩余重试预算不低于 `2 * retry_cost` 时，才向 `quota_aware` 提供低惩罚的 `ProbeDue` 探活提示，防止持续过载期间耗尽重试令牌。
- **活跃会话大额差再平衡（`routing/quota_aware.rs` / `routing/conversation_binding.rs`）**：普通小幅额度差仍需会话空闲超过 `CODEXMANAGER_QUOTA_AWARE_REBALANCE_IDLE_SECS`（默认 `1800` 秒）；当剩余额度差达到 `CODEXMANAGER_QUOTA_AWARE_ACTIVE_REBALANCE_MIN_REMAINING_GAIN_PERCENT`（默认 `20.0`）且会话已在当前绑定账号稳定停留至少 `CODEXMANAGER_QUOTA_AWARE_ACTIVE_REBALANCE_MIN_DWELL_SECS`（默认 `300` 秒，由创建时间与内存内切号记录共同约束防抖）时，只要目标账号健康且未饱和，即可将活跃便携会话迁移至高余量账号；携带 `previous_response_id` 的 `*ExistingOnly` 会话不会触发该迁移。

### `/v1/responses` 额度切号预检

- 上游在 HTTP `200` 的 SSE 正文里返回明确额度错误时，网关只会在实际文本、工具调用等语义事件交付前透明切换账号
- 预检使用独立的 10 秒总上限；到期后提交已缓冲的原流，避免正常慢首字让下游响应头等待完整的上游流空闲超时
- 超过预检窗口才到达的额度错误不会透明切号；已交付语义事件后也不会重放请求，以免重复输出、计费或工具副作用

### 可观测性

- 候选池最终顺序会在错误 trace 中以 `CANDIDATE_POOL` 事件记录
- 记录字段包含 `strategy` 与 `ordered_candidates`
- 关键入口见 `upstream/proxy_pipeline/request_setup.rs` 和 `observability/trace_log.rs`

## 修改建议

### 改请求字段映射

优先查看：

- `protocol_adapter/request_router.rs`
- `request/request_rewrite.rs`
- `request/request_rewrite_chat_completions.rs`
- `request/request_rewrite_shared.rs`

### 改 tools / `tool_calls`

优先查看：

- `request/official_responses_http.rs`
- `http/responses_websocket.rs`
- `observability/http_bridge/stream_readers/`

### 改日志/错误头/trace

优先查看：

- `observability/http_bridge/delivery.rs`
- `observability/request_log.rs`
- `observability/trace_log.rs`
- `upstream/response.rs`

### 改代理/重试/超时

优先查看：

- `upstream/config.rs`
- `upstream/proxy.rs`
- `upstream/support/retry.rs`
- `upstream/support/deadline.rs`
- `upstream/attempt_flow/transport.rs`
- `upstream/proxy_pipeline/`

## 测试入口

- 单元/模块测试：各子目录 `tests/`
- service 兼容测试：`crates/service/tests/gateway/`
- 手工探针：`scripts/tests/gateway_regression_suite.ps1`

## 当前治理重点

- 持续拆小 `http_bridge.rs`
- 继续压缩 `protocol_adapter/` 的历史占位字段
- 把协议兼容回归固定到脚本与 Rust 测试双路径
- 持续保持 `/v1/models` 与平台模型目录、桌面端 `models_cache.json` 预期之间的行为对齐
