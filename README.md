# Pylon

Rust 实现的个人 Telegram 网关。核心提供多机器人连接、本人鉴权、可靠投递、任务调度、进程管理和受限管理接口。业务代码、文案、规则、模型调用与特权 helper 在独立的普通目录维护，不属于这个仓库。

## v0.5.36 就地编辑消息

- **就地编辑**：`text` 消息可以改掉已发出的一条，不再每次另发。按钮回复返回 `edit: true` 时改被点击的那条；后台进展在 payload 带 `edit_event_id` 时改原事件送达的那条，加 `edit_only` 则改不了也不新发。规则与限制见 `docs/extensions.md`「就地编辑消息」。
- **先后与重试**：同一条消息已有更新的编辑时，旧的作废；编辑遇到连接失败、超时或 5xx 会重试，不进入待核对。
- **回复已删除的消息**：带 `reply_to_message_id` 的消息在原消息已删除时照常发出，此前会永久失败。
- 支持回退至 v0.5.35（数据库结构未变）；回退前 `downgrade-check --target-version 0.5.35` 须通过。v0.5.35 不认得编辑字段，会把待发的编辑（含 `edit_only`）当成新消息发出，所以先回退会发编辑的模块，再确认下面两条只读查询都没有结果：

  ```bash
  sudo -n sqlite3 -readonly /srv/pylon/gateway/state.sqlite3 "SELECT id,module,status FROM events WHERE status IN ('pending','sending','uncertain') AND instr(payload,'\"edit_')>0"
  sudo -n sqlite3 -readonly /srv/pylon/data/outbox.sqlite3 "SELECT e.id,t.module,e.status FROM events e JOIN transfers t ON t.event_id=e.id WHERE e.status IN ('pending','sending','uncertain') AND instr(e.payload,'\"edit_')>0"
  ```

## v0.5.35 修复保留清理后的空转

- **CPU**：网关的维护循环按每天保留清理的时间计算等待，恢复每分钟检查一次。此前按每小时锁清理的时间计算，而网关只在每天清理后更新它，清理完一小时后等待变成 0，循环空转到次日，约占一个核心的 35%。
- 每天的行保留、每小时的锁清理和检查点行为不变。
- **依赖安全**：`serde_json` 更新到 1.0.157（RUSTSEC-2026-0649、RUSTSEC-2026-0650、RUSTSEC-2026-0659）。
- 支持回退至 v0.5.34（数据库结构未变）；回退前 `downgrade-check --target-version 0.5.34` 须通过。

## v0.5.34 依赖安全更新

- **依赖**：`url` 升至 2.5.9（修复 RUSTSEC-2026-0592，嵌套 `blob:` URL 的 `Url::origin()` 栈溢出），`pin-project-lite` 换下已撤回的 0.2.18，并合入锁文件内其他兼容更新；契约测试的 Python 依赖同步更新。
- **CI**：只改文档（`*.md`、`docs/`）的提交不再触发网关 CI。
- 支持回退至 v0.5.33（数据库结构未变）；回退前 `downgrade-check --target-version 0.5.33` 须通过。

## v0.5.33 升级后迁走仍占用旧二进制的模块服务

- **模块服务**：`deploy-gateway.sh` 在核心服务健康并解冻后，扫描仍占用旧网关发布目录的进程，只重启对应的 `pylon-module@*.service`；不重启 `pylon-task@` / `pylon-manual@` 一次性任务。重启失败或仍被占用的目录予以保留，不推翻已成功的核心切换。部署结果 JSON 的 `migration` 列出已重启单元和仍占用的目录。
- **清理保护**：`gateway-prune.py` 除符号链接和 systemd 引用外，还保留进程 exe（及 cwd）仍指向的网关发布目录。
- 支持回退至 v0.5.32（数据库结构未变）；回退前 `downgrade-check --target-version 0.5.32` 须通过。

## v0.5.32 依赖与 SQLite 安全更新

- **SQLite**：`rusqlite` 升至 0.41（内置 SQLite 3.54，修复 RUSTSEC-2026-0459）；数据库结构和 `user_version` 不变，旧数据库原样打开。
- **依赖**：锁文件内的兼容更新一并更新。
- 支持回退至 v0.5.31（数据库结构未变）；回退前 `downgrade-check --target-version 0.5.31` 须通过。

## v0.5.31 待核对投递自动重发一次

- **自动重发一次**：投递结果未确认（`uncertain`，如“Telegram 回执未确认”）后，网关每分钟检查一次：目标机器人在未确认之后已有成功轮询、当前不处于失败延后或计划暂停、且距未确认已满 60 秒时，自动把它退回待发送一次（等同 `pylon deliveries resend --accept-duplicate-risk`，`resolved_by` 记为 `gateway`）。可能产生一条重复消息。
- **不再循环**：自动或手动重发过一次的投递若再次未确认，直接按已送达处理（`resolution: assume_delivered`，状态 `delivered`），不会再次重发，也不需要人工核对。每次自动处理写一条日志 `{"event":"delivery-auto-resolved","id":…,"bot":…,"resolution":…}`，不含正文或会话 ID。
- **待核对提醒下线**：不再发送每日“投递结果待核对”汇总；`diagnostics.metrics.new_uncertain` 保留并随自动处理归零。`pylon deliveries confirm|discard|resend` 仍可在自动处理前手动使用。
- 支持回退至 v0.5.30（数据库结构未变）；回退前 `downgrade-check --target-version 0.5.30` 须通过。

## v0.5.30 请求锁入库、状态版本与完成缓冲下线

- **请求锁改存 SQLite**：每个请求的 `run/request-<哈希>.lock`／`run/dispatch-<哈希>.lock` 改为任务库 `supervisor/task-state.sqlite3` 中 `locks` 表的一行（`request:<请求>`），持有者记为 `<boot_id>:<pid>:<进程启动时刻>`；持有进程退出即视为释放，不按时间猜测。调度器取锁后把所有权移交给 `resume` 子进程。旧的锁回收器（`lock_reaper`）移除，改为每小时（及解冻后）清理已失效的行和未被持有的空旧锁文件；`diagnostics.locks` 改为 `{held, released, legacy_files_removed, directory_entries, …}`。job、配额、准入、摘要、守护进程、运维、模块租约与部署锁仍是文件锁。`pylon drain-status` 同时检查新表与旧锁文件。
- **状态版本**：网关库使用 `PRAGMA user_version` 记录格式版本（本版为 1，只前进不后退）；启动时在同一写事务内补齐 `runs.result` 列并写入版本，遇到更高版本拒绝启动。`downgrade-check` 改为按目标版本可读的最高状态版本判断：支持目标 0.5.11–0.5.29（不含已撤回的 0.5.18），状态版本高于目标可读上限时返回 `state_requires_newer_gateway`；0.5.10 及更早目标不再支持。旧完成缓冲仍须为空。
- **完成缓冲下线**：投递回执与命令结果直接写入数据库（数据库忙时最多重试 75 秒，覆盖 60 秒的写锁，并响应停止信号），不再写 `gateway/completions/`。未写入的结果保持 `sending`／`running`，由工作线程退出或重启恢复标为待核对，不会重发或重复执行。启动时若发现旧版本遗留的完成记录则拒绝启动，需先用旧版本处理完毕。`completions_pending` 仍报告旧缓冲文件数（应为 0）；诊断移除 `completion_scans`。
- **运行结果并入 runs**：`run.finish` 把结果写入 `runs.result`，不再写 `run-result:` 键；每日孤儿清理把旧键并入对应 run 后删除，删除 run 时同时删除旧键。
- 支持回退至 v0.5.29：新增的表、列和 `user_version` 对旧版本无影响，旧版本不读取 `runs.result`；回退前 `downgrade-check --target-version 0.5.29` 须通过。

## v0.5.29 模块级授权、默认路由与单模块拒绝

- **模块级能力授权**（`config/capabilities.json`，须 root 所有）：授权条目写 `"modules": ["<模块>"]` 且不写 `origins`（或 `origins` 含 `"module:*"`），或在 `origins` 中写 `"module:<模块>"`，即对该模块的所有执行来源生效（`command`、`callback`、`service:<id>`、`job:<id>`、文档等），模块新增任务无需再改授权文件。仍然要求：模块 `module.json` 的 `capabilities` 声明了该能力、helper 的 `trusted()` 参数与 `trusted_paths` 校验通过、授权文件由 root 所有。原有写法不变：`origins` 列出具体来源时只对这些来源生效，`job:<id>` 绑定的授权可省略 `modules`；`"origins": []` 或空条目 `{}` 一律拒绝。注意：v0.5.28 及更早版本不认识模块级写法，回退前需改回具体来源。
- **默认路由**：未在 `routes` 中配置的话题（任务、服务、命令、通知）改由默认路由发送。默认路由用 `pylon routes set '*' <bot>` 显式配置（`routes["*"]`）；未配置时使用名为 `default` 且已启用的机器人；两者都没有时该话题仍视为未配置，只拒绝使用它的模块。临时覆盖（`route_overrides`）只作用于显式配置的话题。`delivery.submit` 未指定话题时仍用当前上下文的机器人。使用默认路由的话题在加载时写一条警告日志（`{"event":"warning","kind":"route-fallback","bot":…,"topics":[…]}`），`diagnostics` 新增 `route_fallback: {bot, topics}`；`pylon routes list` 输出 `fallback`。
- **单模块拒绝**：清单错误、命令／回调／任务冲突（按模块 ID 顺序，后者被拒）、依赖缺失或循环、工作区或话题未配置只拒绝出错的模块，其余模块照常加载，不再整体拒绝配置（`configuration_rejected` 只用于设置或凭据本身无效）。被拒模块写警告日志（`kind: module-rejected`，含模块 ID 与原因），`diagnostics.modules_rejected` 列出 `{模块: 原因}`，被拒模块不计入目录哈希。`pylon check` 与 `pylon modules check` 仍在有被拒模块时失败；安装、回滚和 `pylon ops` 变更只要新增被拒模块（或目标模块被拒）就失败。
- **工作区自动注册**：安装模块时，清单引用但 `bots.json` 中不存在的工作区会像运行身份一样自动注册（`root: profiles/<id>`、`env: profiles/<id>/.env`，目录 `2770 root:<profiles 属组>`），并写警告日志 `workspace-registered`。
- **数据版本变更**不再要求全局 `run/freeze`：只等待该模块的任务全部结束（`systemctl is-active`）并依赖该模块自己的 drain 标记。
- **停止准备**：遗留的 `run/drain/<模块>` 标记会被接管（警告 `stale-drain-marker`），等待任务结束最多 10 分钟，超时报错“module stop preparation timed out after 10 minutes; tasks still active”；排队任务因 drain 被跳过时写警告 `job-skipped-drain`。
- `admission` 与 `retention` 中的未知字段不再导致配置被拒：忽略并保留原值，每个进程每个字段警告一次（`unknown-config-key`）。
- SQLite 改为 `PRAGMA synchronous=NORMAL`（WAL 模式下仍保证一致性，提交更快）；每次运行只在结束时刷新一次任务摘要；移除无效的 `Command.shared` 字段（旧清单中的该字段被忽略）。
- 支持回退至 v0.5.28（数据库结构未变）；回退前需确认没有依赖默认路由的话题和模块级授权条目。

## v0.5.28 机器人、路由与投递的运维命令

所有写操作仅限 root（`--offline` 测试环境或家目录属主除外），持 `run/ops.lock` 串行执行，部署冻结（`run/freeze`）期间拒绝。每个写命令都支持 `--dry-run`：只输出预览（配置差异、凭据写入／移出数量、数据库计划、受影响的投递 ID），不写任何文件、不建备份（`"backup": null`）。预览和结果里的 `owner`、`credential`、`chat`、`chat_id`、`token` 一律显示为 `***`，不输出令牌、会话 ID 或消息正文。

执行顺序：校验新配置（含凭据格式与唯一性、模块目录检查，数据库计划先在回滚事务里完整演练）→ 备份 → 写凭据与 `config/bots.json`（保留原权限与属主）→ 通知网关立即加载（`admin.reload`，核对 `diagnostics.settings_digest` 一致且 `configuration_rejected` 为空；非 root 时回落为 5 秒内自动加载）→ 执行数据库计划 → 按需等待机器人连接正常（60 秒）与菜单同步确认（75 秒）。中途失败时输出结果 JSON 和 `pylon ops restore <备份目录>`，并以“operator change failed; run the printed restore command”退出。

命令一览：

- `pylon bots list`：机器人、路由、连接与菜单状态、暂停投递截止时间（不显示 owner）。
- `pylon bots add <id> --owner <数字> [--username <名>] [--token-file <文件>] [--skip-getme --reason <原因>] [--dry-run]`：令牌从标准输入或文件读取；默认先用 `getMe` 核对令牌，`--skip-getme` 必须附 `--reason`。重复令牌、格式错误拒绝。
- `pylon bots rotate <id> [--token-file <文件>] [--skip-getme --reason <原因>] [--wait-healthy] [--dry-run]`：同一机器人换令牌（数字前缀必须一致），旧令牌留在备份里。
- `pylon bots enable <id>`；`pylon bots disable <id> [--reroute-to <bot>] [--pending keep|retarget|discard] [--to <bot>]`：有路由指向该机器人时必须 `--reroute-to`，否则拒绝并列出相关话题；默认待发投递保留（`keep`）。
- `pylon bots remove <id> [--reroute-to <bot>] [--pending retarget|discard] [--to <bot>] [--purge-state]`：有待发投递时必须指定 `--pending`；改投目标必须投递到同一会话。凭据文件移入备份，`--purge-state` 同时清理该机器人的运行状态行。
- `pylon bots prune-state [--dry-run]`：删除已不在配置中的机器人的运行状态（`connection:`、`menu:`、`menu-state:`、`offset:`、`bot_started:`、`worker:<bot>:*`、`delivery-timing:<bot>:*` 等 kv 行，以及已结束的 `updates` 行）。只删除上述按机器人命名的状态键；投递历史、消息映射、`delivery-resolution:*` 与共享的 `uncertain:summary:<日期>` 不会删除；进行中的 `updates` 保留并在 `updates_kept` 中计数。
- `pylon bots menu-resync <id>... | --all`：重新推送命令菜单并等待确认。`pylon bots check [--online]`、`pylon bots reload`（现在会等待网关确认加载）。
- `pylon routes list`：每个话题的基础路由、临时覆盖与当前实际发送的机器人。`pylon routes set <topic> <bot>`（旧写法 `pylon routes <topic> <bot>` 仍可用）、`pylon routes unset <topic>`。
- `pylon routes override <topic> --to <bot> (--for 30m|--until <RFC 3339>|--revert-when-healthy 10m) [--reason <原因>]`：临时改由另一个同会话的机器人发送，时长 60 秒到 7 天；`--revert-when-healthy` 在基础机器人连续正常达到该时长后自动回到基础路由。`pylon routes clear <topic> | --expired` 移除覆盖。
- `pylon deliveries retarget <id>... | --from-bot <bot> --to <bot>`（v0.5.27，来源机器人已移除或已停用）、`pylon deliveries purge-bot <bot> --discard`（把该机器人全部待发投递标记为不发送）、`pylon deliveries defer <bot> --for <时长>` / `undefer <bot>`（计划内停机期间暂停发送尝试，投递保持待发）。`confirm`／`discard`／`resend` 新增 `--dry-run`。
- `pylon ops restore <备份目录> [--dry-run]`：恢复 `bots.json` 与凭据；数据库变更不会回滚（结果中 `database_not_reverted: true`）。

配置新增字段（`config/bots.json`）：

- `route_overrides`：`{"<topic>": {"bot": "<bot>", "until": <unix 秒>, "revert_when_healthy": {"bot": "<基础机器人>", "healthy_seconds": <秒>}, "reason": "<原因>"}}`，覆盖机器人必须存在、启用且 owner 与基础路由相同。
- `delivery.paused`：`{"<bot>": {"until": <unix 秒>}}`。

模块的任务、服务与 CLI 执行上下文现在按话题的当前路由（含覆盖）重新绑定机器人，移除或改路由机器人后无需重启模块；Telegram 来源的上下文仍使用原机器人。管理加载后菜单在 1 秒内重新同步。

备份目录为 `backups/gateway-ops-<UTC 时间>-<操作>`（0700，内含 `bots.json`、`secrets/<凭据>`、`db-plan.json`，文件 0600），发布清理脚本按名称中的时间识别；审计记录写入 `logs/ops.jsonl`（root 时同时写入 `pylon-ops` 系统日志），只含元数据。`diagnostics` 新增 `settings_digest`。支持回退至 v0.5.27：旧版本忽略 `route_overrides` 与 `delivery.paused`。

## v0.5.27 已移除机器人的待发投递改投

- `pylon deliveries retarget <id>... --to <bot>` 或 `pylon deliveries retarget --from-bot <已移除的机器人> --to <bot>`（仅 root）：把配置中已不存在的机器人名下的待发（`pending`）文本／文件投递改由另一个已配置且启用的机器人发送。目标机器人的接收会话必须与原机器人历史送达回执中的会话完全一致（原会话未知或不一致时拒绝，输出不含会话 ID），已有回执（部分已发送）的记录、仍在配置中的来源机器人、非待发记录一律拒绝。所选记录在同一事务内全部改投或全部不变，不重置尝试次数，不会重复发送已送达的内容；`uncertain`、`sending` 等其他状态不会改投。正文中的 `reply_to_message_id` 指向原机器人会话的消息，改投时移除并在结果中标记 `reply_reference_removed`，按钮（`reply_markup`）保留。
- 结果写入 `delivery-resolution:<id>`，保留原有字段并新增 `retargeted_from`、`retargeted_to`、`retargeted_at`、`retargeted_by`（及可选的 `reply_reference_removed`）；模块经 `delivery.get` 看到 `profile` 为新机器人、状态照常从待发变为已送达。输出只含元数据，不含正文与回执。
- 仅新增状态字段，不改表结构；支持回退至 v0.5.26。

## v0.5.26 Telegram 连接状态、轮询退避与待核对处理

- 错误分类：Telegram 请求失败带固定取值的 `class`（`timeout`、`dns`、`tls`、`connect`、`http_status`、`unauthorized`、`conflict`、`rate_limited`、`invalid_response`）以及 `http_status`、`telegram_error_code`。传输错误先去掉请求 URL（含 token）再分类，不记录原始错误文本或 Telegram 描述。
- 连接状态：`connection:<bot>` 与诊断 `bots[].connection` 字段为 `status`、`at`、`since`、`last_ok_at`、`consecutive_failures`、`error_class`、`http_status`、`telegram_error_code`、`elapsed_ms`、`retry_after`、`next_attempt_at`，诊断另含 `delivery_deferred`。仅在状态变化时（正常→失败、失败类别或 HTTP 状态改变、恢复）向 journal 写一行 `telegram-connection`，恢复时附 `outage_seconds`。
- 轮询退避：连续失败按 `min(60, 2·2^(n-1))` 秒乘以 0.5–1 的随机系数退避，成功即复位；429 遵守 `retry_after`；401/404、409 固定等待 300 秒并在状态中标出类别。
- 投递暂缓：某机器人的轮询在 120 秒内因 5xx、超时、连接或 DNS 失败时，该机器人的 Telegram 投递保持待发不再发送（避免变成待核对），轮询恢复后立即继续；超过 120 秒未更新的失败状态视为过期，不再暂缓。暂缓期间超过 `expires_at` 的事件按原规则不再发送。
- 待核对处理（仅 root）：`pylon deliveries list --status uncertain [--limit 50]` 只列元数据（不含正文与回执）；`pylon deliveries confirm <id>` 标为已送达；`pylon deliveries discard <id>` 标为不再发送；`pylon deliveries resend <id> --accept-duplicate-risk` 退回待发，每条仅允许一次，可能产生重复消息。只作用于 `uncertain` 记录，单事务完成，结果写入 `delivery-resolution:<id>`，模块经 `delivery.get` 看到新状态及 `resolution`（`resolution`、`resolved_at`、`resolved_by`、`previous_status`、`previous_error`、`resend_count`）。
- `pylon bots check --online` 逐个机器人各输出一行 JSON（`id`、`verified`、`error_class`、`http_status`、`telegram_error_code`、`elapsed_ms`），任一失败时退出码为 1。
- 仅新增状态键与 JSON 字段，不改表结构；支持回退至 v0.5.25。

## v0.5.25 权限与锁回收审计

- 锁回收：`run/` 下 `dispatch-*.lock`／`request-*.lock` 的过期阈值由 24 小时改为 1 小时（`STALE_AFTER`，诊断 `locks.stale_after_seconds`）。仍只删除未被持有（非阻塞 flock 探测）、空、单链接、所属请求已完成或已不存在的锁文件，并在删除前复核 inode 与请求状态；任务、进程、配额锁不受影响。稳态由约一天的锁文件降为约两小时。
- 失败原因：网关、执行器与特权代理的失败响应保留原有 `error`／`error_code`／`retryable`，新增固定取值的 `reason`（如 `permission_denied`、`database_readonly`、`database_busy`、`capability_undeclared`、`helper_failed`），特权 helper 非零退出时附带 `exit_code`。远端返回的 `reason` 只接受白名单值，日志 `causes` 相应细化；不输出任意错误文本、路径、令牌或消息内容。
- 服务日志：模块常驻服务（如 poller）非零退出时向 journal 写一行 `service-exit`，含退出码、信号、输出行数与字节数、已知异常类名和指纹，不含输出正文。被信号终止的子进程退出码按 128+信号 记录。
- 自愈：`run/drain` 由 root 创建或复用时补足组可列目录权限（只加不减，组与 `run/` 一致），模块可可靠看到部署排空标记；root 进程（代理、CLI）打开网关状态库时，若库文件或 WAL 旁文件属 root，交还目录所有者，权限仍为 0600。支持回退至 v0.5.24。

## v0.5.24 统一命令菜单

所有已启用的机器人（含今后新增的）显示同一份 Telegram 命令菜单：全部模块中标记 `menu: true` 的命令，按 `order`、名称排序，不再按主题路由拆分；`/start` 列出的也是这份菜单。任何机器人都可执行任何模块命令（包括不在菜单中的隐藏命令），不再回复“此功能已迁至 @…”；模块清单中的 `shared` 仍可写但不再起作用。`routes` 只决定定时任务、通知和异步结果发往哪个机器人，因此在某个机器人里发起的命令，即时回复留在该机器人，后续通知仍按主题路由投递。命令名与按钮前缀仍须全局唯一，冲突时新目录被拒绝、继续使用上一份配置。新增机器人无需配置命令列表。

## v0.5.23 网关清理

- 发布目录：`scripts/deploy-gateway.sh` 在新版本健康检查通过后调用同目录的 `scripts/gateway-prune.py`，`releases/` 下只保留当前版本与上一版本（`--previous-version` 回滚目标）的网关目录（`v<版本>-<提交>`、`stability-*`、`hardening-*`）。`external-*`、`privileged-*` 等非网关目录、符号链接，以及 `/srv/pylon` 顶层或 `bin/` 链接、systemd 单元或仍在运行的进程 exe／cwd 仍引用的目录一律保留；无法确认上一版本所在目录时跳过发布目录清理。健康切换并解冻后，仍占用旧网关二进制的 `pylon-module@` 服务会被重启，一次性 `pylon-task@`／`pylon-manual@` 任务不会被结束。部署结果 JSON 的 `migration` 与 `prune` 字段分别列出迁移和删除项，清理或迁移失败不影响已成功的核心切换。部署时须把该脚本与 `deploy-gateway.sh` 一并复制到发布目录；`--dry-run` 只列出将删除的内容。
- 备份：同一步骤清理 `backups/gateway-*`，按目录名时间戳（无则按修改时间）保留 14 天，且至少保留最新一份；其他备份子目录不动。
- 数据库：`requests_days` 默认改为 30 天（`runs_days` 已为 30 天）；行保留清理改为启动 10 分钟后首轮、此后每天一轮，每轮按 500 行事务分批完成整表扫描，结束后强制 WAL checkpoint。仅删除终态记录（runs 含历史 `no_change`），运行中、未完成或不确定的 run／request 保留，不导出。锁回收仍每小时一轮。

## v0.5.22 下线 /help

Telegram 命令菜单不再追加 `help`，菜单变化后由既有同步自动重新推送。网关只保留 `/start`（打开对话时 Telegram 自动发送）：先执行模块 start 钩子，无返回时显示 `/start <命令>` 详情或当前菜单列表。`/help` 按未知命令处理；停用按钮、未知入口和普通文本提示改为引导用户从命令菜单选择。`help` 与 `start` 仍为保留命令名，模块不可占用。

## v0.5.21 模块本机部署

模块不再使用 GitHub CI：删除模块工作流及其打包脚本，`pylon modules ci` 子命令随之移除，任何工作流都不接收模块源码或构建模块运行时。`pylon modules deploy` 改为用当前网关二进制在本机打包后安装，不再需要 CI 成品目录。离线运行时只在 Python 版本或依赖锁变化时用 `scripts/module-runtime.py` 在本机重建，其余情况复用缓存。支持回退至 v0.5.20。

## v0.5.20 任务授权

仅绑定 `job:<任务 ID>` 来源的 root 授权可省略 `modules`，任务在模块间迁移无需修改授权；含其他来源的授权仍须列出模块。现有授权行为不变，支持回退至 v0.5.19。

## v0.5.19 部署基线修复

更新特权辅助程序的已批准基线，与 v0.5.17 已部署源码匹配；未知源码变化仍拒绝升级。包含 v0.5.18 的归档、并发保存和资源优化，保留匹配的 v0.5.17 回退资料。

## v0.5.18 归档与执行优化

API v2 的任务摘要新增按任务及模块分组的全量积压信息，诊断不再受 200 条明细窗口限制。Bark 仅在收到明确成功码后确认送达，格式异常的成功 HTTP 响应保留为待核对。

外部模块按采集批次复用 Store，跳过无需更新的交易分类，iTunes 汇总逐行读取；本地 Unix socket RPC 不加载 HTTPS 根证书。移除退役 Linux.do 实现，保留现行 Helper。测试清单未匹配到文件时明确报错。

归档运行绑定已送达文件及不可变清理快照，只删除内容和状态仍匹配的候选；旧批次缺少快照时保留数据。附件入队不再清空旧反馈。Gmail 归档识别已应用规则，延迟采集保存与审批、归档共用写入锁并合并变更。支持回退至匹配的 v0.5.17 网关、模块和运行时。

## v0.5.17 部署修复

运行时准备允许服务器已安装 CI 产物中的目标 Node 版本；升级和回退均选择与实际记录版本匹配的包。未知版本仍拒绝切换。保留 v0.5.16 的效率与可靠性改动、现有依赖版本及匹配的 v0.5.15 回退资料。

## v0.5.16 效率与可靠性

通知转交通过索引分别筛选尚未提交和仍需核对的记录，保留顺序、重试和幂等行为；常驻转交服务复用 HTTP 连接，每次请求仍读取当前凭据与超时。格式错误的 RPC 响应进入不可自动重试的核对状态。

状态页显示完整排队数量，任务列表仍保留 200 条窗口。Gmail 批次面板复用单次渲染的候选快照。业务 SQLite 调用显式关闭连接，附件在同一次流式复制中计算摘要，限制仍为 50 MiB，完成后原子落盘再入队。

移除不可达的交易编辑实现、重复 Chiphell 控制代码和退役日报实时钩子，保留停用提示、旧按钮鉴权、独立 root helper、归档初始化及首次发现时间。Broker 在启动时初始化 Store，阻塞检查进入既有执行层，每次调用继续实时核验凭据、授权及文件归属。浏览器采集与 KDocs 保持现有实现。

API v2 和业务记录保持兼容，仅新增通知查询索引；SDK 调用与转交可选传入复用客户端。升级沿用现有冻结、排空、切换与健康核验，保留匹配的 v0.5.15 运行时、模块和网关回退资料。

## 运行环境

本机开发使用当前稳定版 Python、Node 和 Rust，依赖沿用锁文件。离线模块运行时继续记录实际 Python 版本与依赖校验信息，供缓存和部署校验使用；本仓库不再指定旧版解释器作为默认或回退版本。

离线运行时在 Linux x86_64 主机上构建（macOS 不支持）：`scripts/module-runtime.py` 在固定校验的 Ubuntu 24.04 基础镜像中（与服务器相同的 glibc，经 `sudo chroot`）调用外置目录的 `deployment/build_runtime.py`，从校验后的官方源码编译 Python，加上锁定的依赖和无头浏览器，并在构建根里离线安装验证一次，产出 `pylon-runtime.tar.gz` 和 `runtime.json`。成品不含 SDK 与特权 helper，两者各自发布。缓存键覆盖 Python 版本、基础镜像、两份锁文件（`requirements.lock`、`deployment/bootstrap.lock`）与构建脚本；键不变时直接复用，复用前核对哈希、元数据和归档安全性。业务源码不进入构建根，也不上传任何位置。服务器仅离线安装，不编译 Python 或依赖。

```sh
scripts/module-runtime.py build --source ../pylon-tasks --python 3.14.10   # 键未变时输出 "reused": true
scripts/module-runtime.py key --source ../pylon-tasks --python 3.14.10
```

缓存位于 `$PYLON_RUNTIME_CACHE`，默认 `~/.cache/pylon/runtime/<键>/`，含 `pylon-runtime.tar.gz`、`runtime.json`（`source_sha256` 即缓存键，`gateway_revision` 为构建时的网关提交）和 `build.json`。只支持 Linux x86_64，需要免密 sudo 和访问 python.org、Ubuntu 软件源、PyPI 及 Playwright 下载源。可用的 Python 版本以 `deployment/build_runtime.py` 里登记了源码哈希的为准。

## v0.5.14 运行与升级

本版退役网页代理、网页登录与旧架构导入工具，保留 Telegram 鉴权和按钮、Linux.do 专用导入、HTML 归档、附件、Bark、调度及诊断。

- 网关仅提供 Unix socket API。旧网页路径由 HTTPS 服务直接返回已下线；不再转发到网关。升级事务移除旧网页令牌和会话表，保留业务、任务、回执、幂等占位与执行上下文。
- 摘要查询使用未完成与近期完成的两个部分索引，展示窗口仍为 200 条，完整队列统计独立计算；相同创建时间沿用原表扫描顺序。输出使用有界环形缓冲，任务与命令仍保留各 8 MiB，常驻服务只保留各 64 KiB 诊断尾部。
- 附件最多 50 MiB，打开后先检查大小，读取期间继续限制；摘要与上传使用同一份字节。符号链接、越界、多硬链接和内容校验失败均拒绝发送。
- 业务进程启动后的输入、读取、等待与响应错误均视为结果待核对，不自动重试。模块健康检查保留 60 秒／1 MiB、停止准备保留 30 秒／64 KiB 上限；失败回收检查进程组并保留原服务。
- 服务新凭据先写入已有私有缓存，再撤销经缓存与进程引用核对的旧哈希；撤销失败保留待办，下次安全启动续办。无法确认无人使用时保留。
- 请求共享不可变配置快照；热加载整体替换，旧请求继续原快照，无效配置仍保留上次有效版本。

- 升级脚本先校验 CI 产物，再冻结新准入，并等待所有在途任务、启动中的请求、命令、投递和完成缓冲排空，默认 300 秒。排空使用完整状态，不以任务摘要的 200 条展示窗口代替。
- 新版三个核心服务 active、网关诊断版本一致、executor／broker socket 可连接后才解冻，健康等待默认 60 秒。失败返回非零；开始停服务后的失败自动恢复上一版二进制与 REVISION，保持冻结，不恢复旧数据库、不自动重试切换。回退兼容检查受阻时保留冻结并报告 blocked。
- `scripts/deploy-gateway.sh` 支持 `--drain-timeout`、`--health-timeout`；独立升级成功后解冻，协调升级使用 `--keep-frozen` 留给外置部署入口核验受影响服务并解冻。`pylon drain-status` 是 root 只读检查，输出冻结状态及 tasks／starting／commands／deliveries／completions 全量计数；仅冻结且全部为零时退出 0。
- 锁回收仅处理 request／dispatch 锁。job、daemon、quota 及其它锁均保留；已有外部持有者不一定会复核文件身份。保留 completed 请求按锁龄回收和不安全文件软跳过行为。
- execute、resume 和后台派发共用恢复准入，启动登记前也受保护。恢复模式与完成时间保存在任务库的单行 recovery 表；新增表兼容旧版本，不改变请求字段。诊断任务 metrics 保留 recovery_active，并增加 recovery_completed_at；排空后恢复原主题配额。
- 两个既有维护任务每分钟检查冻结、恢复完成和 WAL 阈值，普通保留清理仍在启动 10 分钟后开始、每小时一轮。checkpoint 在维护路径执行；冻结时跳过，busy 后下轮重试，retention.enabled=false 不停止 WAL 维护。解冻后的锁回收在下次分钟检查执行。
- 冻结提醒从实际发送入队时间计算重复间隔，复用 freeze-alert:last；兼容旧记录，停止新增逐时间桶的 KV 键。原冻结提醒白名单保持不变。

`downgrade-check --target-version 0.5.13` 及目标 0.5.11、0.5.12 均接受其已支持的有效事件占位记录，仍拒绝损坏状态和未处理完成缓冲。API v2、数据库格式和执行幂等规则保持兼容。生产发布继续使用 main 提交对应的成功 CI 成品，标签不另行构建。

## 本机开发

本机与 CI 共用 `rust-toolchain.toml` 的固定工具链版本，最低支持版本在 `Cargo.toml` 中维护，edition 为 2024；依赖沿用 `Cargo.lock`，日常工作不依赖云端开发环境。

```sh
cargo build --locked
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
.venv/bin/python -m pytest -q tests/rust_contract
```

Python 3.12 和测试依赖仅用于黑盒契约测试。正式网关是单一 Rust 可执行文件，不需要 Python 网关包。外置 Python 业务使用自己的锁文件及 `pylon_sdk`。

首次准备契约测试环境时运行 `.venv/bin/python -m pip install --require-hashes -r tests/rust_contract/requirements.txt`；使用 uv 管理的环境可运行 `uv pip install --python .venv/bin/python --require-hashes -r tests/rust_contract/requirements.txt`。CI 使用相同哈希锁文件，并用固定版本的 cargo-audit 检查 Cargo.lock。

GitHub Actions 执行完整网关检查与 Linux root 权限测试，产出 `pylon-linux-x86_64`、`SHA256SUMS` 和 `REVISION`。生产使用对应提交的 CI 成品。

## 依赖维护

Dependabot 每周一 09:00（Asia/Taipei）检查 Cargo、Python 契约测试和 GitHub Actions，普通更新冷却 7 天，只接受 minor／patch，每类最多一个分组 PR；安全更新独立分组，不受普通更新类型和冷却限制。Cargo 同时覆盖直接、开发和间接依赖，采用 `lockfile-only`，合并前核对锁文件仍满足清单约束。所有 PR 均由人工合并；合并后删除分支。CI 在 main push 和 PR 上运行，机器人分支 push 不重复执行。

Rust 工具链每月由 Dependabot 检查；更新后同时核对最低支持版本。每月人工检查 Python、Node、cargo-audit，以及外置模块检查工作流中的独立工具版本。Actions 继续固定提交 SHA，同一 Action 使用同一引用。外置业务模块及其依赖由各自目录维护，不进入核心依赖更新范围。

依赖更新须通过哈希安装、Cargo 审计及既有 CI。`serde_json/float_roundtrip` 必须保留，以维持持久化完成记录的校验一致性。reqwest、rusqlite、sha2／hmac 跨兼容线升级单独评估，有安全必要时优先处理。

## 扩展边界

`module.json` v2 注册命令、回调、生命周期钩子、任务、服务、通知主题与权限申请。注册表冲突、依赖循环或配置不兼容时保留上次有效版本。协议见 [扩展协议](docs/extensions.md)。

业务通过 Unix socket 上的 JSON API 调用投递、回执、任务与本人鉴权能力，不能连接网关数据库。业务结果及本地待投递记录在同一业务事务中提交，再按事件 ID 幂等转交；结果不确定时只核对，不自动重放。

```sh
target/debug/pylon modules check example --directory ../pylon-tasks
target/debug/pylon modules deploy example --directory ../pylon-tasks --host production-alias
```

模块改动只需本机 `modules check` 后 `modules deploy`：用当前网关二进制 `modules pack` 打包，经 SSH 上传后由服务器 `pylon modules install --activate` 安装，不经过 GitHub CI。依赖锁或 Python 版本变化时先用 `scripts/module-runtime.py` 重建运行时，安装与切换见 `pylon-tasks` 的 `AGENTS.md`。

服务器上 `pylon modules rollback example --activate` 回到上一模块版本。普通部署只重启该模块的服务；网关进程和其他模块保持运行。在途任务固定启动时的源码版本。停止准备钩子会等待本模块在途工作；数据版本变化还要求冻结新触发。

## 机器人与路由

`config/bots.json` 保存机器人标识、本人 ID、凭据引用、数据工作区、主题路由和资源配额。真实 token 单独保存为 `gateway/secrets/` 下的 0600 文件，仅网关运行用户可读。

```sh
pylon bots add example --owner 123456 --username example_bot
pylon bots check --online   # 每个机器人一行，任一失败退出码 1
pylon routes topic_example example
pylon bots reload
pylon bots disable example
```

`bots add` 从隐藏的终端输入读取 token，也支持受控标准输入；不要把 token 放入命令参数。重复凭据拒绝注册。配置约五秒内生效，无需编译或重启。新增机器人等待本人先发起私聊后才投递，待发事件保持在队列。

机器人各自保留 Telegram 游标、退避及队列；命令菜单对所有机器人相同（见 v0.5.24）。主题路由变更只影响新事件，旧消息和待发记录仍属于原机器人。机器人归属与业务数据工作区相互独立。

## 运行与升级

`pylon modules render <目录>` 生成通用 systemd 模板。网关使用专用普通用户；Rust executor 以受控监督进程运行，所有扩展子进程切换到模块各自的普通 UID。root broker 只执行管理员明确授权、root 持有的固定 helper，不接收任意 root 命令。

旧 `/pylon/` 入口直接返回已下线。升级前冻结并排空，失败保留数据库与冻结状态；回退同步恢复匹配的 SDK 与模块版本，不自动重试切换。数据库内部初始化随网关启动完成，不再提供旧架构导入命令。

只读诊断使用 `pylon diagnose`。普通扩展通过 `diagnostics:read` 能力查看运行摘要；任务拥塞、结果续交、停止准备与兼容契约见扩展协议。


## 故障隔离与诊断

轮询、命令、Telegram 投递、Bark 投递和菜单同步分别运行；Bark 等待不阻塞 Telegram。
SQLite 操作在有界阻塞执行层处理，已确认的远端回执只重试本地保存，不重复发送。
请求已发出但结果无法确认时保留 `uncertain`，包括返回 HTML 的 HTTP 5xx。

`config/bots.json` 可选 `telegram_ip_family`（`ipv4`、`ipv6` 或 `auto`，默认 `ipv4`）。无效重载保留整个旧配置。
诊断提供队列等待时间、worker 故障次数、投递耗时及配置拒绝摘要，不包含消息或凭据。

网关系统恢复提醒按机器人合并，系统提醒有效期为 10 分钟；业务消息仅遵循其显式有效期。
新增投递不确定记录每天最多向个人运维主题汇总一次；已存在旧水位的历史记录不补发。
进程超时保留最多 64 KiB 输出尾部的字节数、指纹及已知异常类型；不可信正文全部脱敏，
诊断文件仅保存在 supervisor 私有目录。任务输入和输出收尾均受原有限时约束；无限模型等待不受此限制。


## v0.5.5 运行边界

Telegram 轮询、命令、投递和 Bark 使用独立异步循环；慢 RPC 使用独立的 64 个许可，等待准入超过 1 秒返回可重试的 unavailable。健康检查不占用慢请求许可。配置快照不会跨网络等待持锁，RPC 请求正文读取上限为 30 秒。

SQLite 单次写冲突最多等待 5 秒；已执行命令的结果、回复和上下文撤销一起提交。投递回执及命令完成结果先原子写入 `gateway/completions/` 私有缓冲（目录 0700、文件 0600，写入及目录变更均 fsync），前台补存数据库最多等待 60 秒，并响应停止信号。后台和重启恢复只补交结果，不再次发送或执行命令；记录核对原事件、机器人、内容和尝试编号，提交后才移除。完整有效回执可恢复为 delivered，部分投递或未知结果保持 uncertain。Telegram 成功投递必须有有效消息编号和正确的目标会话；无效回执、HTML 5xx 和发送后中断继续保持 uncertain，不自动重发。业务消息沿用自行声明的有效期，不新增统一过期或重试次数上限。

executor 每 2 秒独立刷新任务摘要，转交结果的网络等待不会阻塞刷新。诊断包含完整排队计数、等待时间、当前进程的 SQLite 占用次数和 executor 错误计数。现有 `diagnostics` RPC 的 `metrics.telegram_proxy_invalid` 统计 HTTP 502/503/504 的无效 Telegram 写响应，`metrics.telegram_response_invalid` 统计其他无效写响应；这两个计数随网关进程重启清零，不改变投递分类，也不写入 executor 的任务摘要。机器人恢复后结束重试状态；累计次数保留到进程退出。

新增 uncertain 采用版本化 KV 计数和事务内触发器维护，不改变 events/updates 列或事件 ID。初始化幂等保留现有计数；缺失计数时按旧水位计算未汇总记录，没有旧水位则统计现存非摘要 uncertain。触发器可重建意外缺失的计数；已明确退役的计数除外。每天最多一条摘要，当天后续新增项留到次日首次汇总；已有当日摘要不会导致待汇总数被清零。摘要自身不递归统计。无效配置继续使用上一有效版本，并向原 personal 路由发送按配置指纹去重、10 分钟有效的提示。

计划升级仍须等待在途任务及投递结束。网关 SIGTERM 使用全局退出预算（异步 worker 最多 5 秒、运行时收尾最多 2 秒），空闲轮询可立即停止；无法及时补存的结果保留在私有缓冲，启动时先核对缓冲再处理未知的中断状态。取消网关等待不停止独立 executor 或模型任务。回退保持当前数据库；退回不认识完成缓冲的旧版前，必须先由新版处理完缓冲，不直接删除记录。若退回旧计数实现，在冻结且网关已停止的状态下，用同一事务将旧 uncertain 水位对齐当前记录，并把 `uncertain:counter:v2` 移到 `uncertain:counter:v2:retired` 保留键，再启动旧版。触发器保留，但旧版运行期间不累积新计数；重新升级从旧水位重新建立计数，不还原数据快照或重复汇总已报告记录。任务、派发和模块租约使用 Rust 标准库文件锁，保留继承描述符的 dev/ino 校验和 CLOEXEC 保护。

## v0.5.6 变更

`diagnostics` 增加 `completions_pending`：私有完成缓冲中的文件数，包含临时文件和无法解析的记录。目录缺失返回零；异常文件类型、链接、归属或权限返回检查错误，不伪装为空。检查不读取结果正文、不创建目录、不补交结果。无扩展上下文的 `pylon diagnose` 仍需 root 权限。

## v0.5.7 性能与占用

自动热加载约每 5 秒检查配置、registry、模块完整源码清单、凭据元数据及路径边界。未变化时跳过模块内容哈希和凭据读取；直接修改 live 源码仍会触发完整验证。无效或持续变化的候选配置保留上一完整快照。`admin.reload` 始终强制完整加载，成功仍返回 `{"ok":true}`；Telegram 菜单沿用独立同步周期。

完成缓冲仅在确认空目录时按 1、2、5、10 秒退避；进程内持久写入和写入方释放所有权会唤醒协调任务，外部写入最多 10 秒兜底发现。Telegram／Bark 空 claim 按 0.5、1、2 秒退避，数据库提交后按机器人和车道通知；未来到期事件提前结束空闲等待，通知不绕过限流、重试或 require_start。冻结实时检查、五车道隔离、完成缓冲 fsync 和 SQLite FULL 保持不变。

`diagnostics.metrics.optimization` 提供 `reload_full`、`reload_skipped`、`completion_scans`、`delivery_empty_claims` 四项进程内累计计数，重启清零，不写数据库，不含凭据或路径。完整加载计数包含加载尝试；扫描计数包含启动恢复、退役协调和后台扫描。评估空闲频率时应在同一进程中、配置和流量稳定后比较增量。

移除 reqwest SOCKS 和 chrono-tz，Tokio 使用明确的必要 features；UTC+8 日键仍为 `%Y-%m-%d`，保留历史水位和每日摘要去重。release 仍使用 thin LTO 和 `strip = "debuginfo"`。

替换为旧版之前，用当前新版二进制执行只读检查（v0.5.8 的目标为 0.5.7）：

```sh
sudo pylon --home /srv/pylon downgrade-check --target-version 0.5.7
```

标准输出为 JSON，包含 `ok`、`target_version`、`completions_pending` 和固定短码 `reason`；通过退出 0，阻断或无法确认退出 1。命令直接检查本地状态，无需网关或联网；不初始化数据库、不转换 counter、不处理完成缓冲，也不创建缺失的数据库辅助文件。已有 WAL 必须正常读取；只有取得排他数据库锁且确认没有未归并日志时，才按静态文件读取。检查遇到竞争或需恢复的数据库时拒绝通过。

| 目标 | 必要条件 |
| --- | --- |
| 0.5.7 | 完成缓冲为空、状态有效；无有效事件占位记录 |
| 0.5.6 | 完成缓冲为空、状态有效；保留正常 v2 counter |
| 0.5.5 | 完成缓冲为空、状态有效；保留正常 v2 counter |
| 0.5.4 | 完成缓冲为空、状态有效；该版本已支持 v2 counter，不执行退役转换 |
| 0.5.3 | 缓冲为空，无活动 v2 counter，合法旧水位已覆盖现有 uncertain 事件；存在 v3 触发器时还须保留有效 retired counter，转换另行执行 |
| 其他版本 | 尚未核实，拒绝通过 |

所有旧目标还必须没有有效的事件占位记录；存在时返回 `retained_events_require_newer_gateway`。占位状态损坏或有效期不明同样拒绝，命中计数为零不能绕过。空缓冲但 counter 损坏、权限异常或无法读取时仍拒绝通过。先冻结新触发并等在途任务、命令和投递结束，再检查；停止核心服务后、替换旧二进制前再检查一次。此命令是部署前置门槛，不能阻止 root 绕过检查替换文件。缓冲无法清空或已有有效占位时保留新版和冻结状态，优先前向修复；不删除记录或恢复旧数据库快照。

版本以运行进程的二进制哈希、版本目录 `REVISION` 和诊断版本交叉核对；切换后同步根目录 `REVISION`。仅分支提交触发网关 CI，版本 tag 不重复构建。发布成品须来自对应提交的成功 CI，并核对 `REVISION` 和 `SHA256SUMS`；校验和中的路径带 `dist/` 前缀，下载至临时根下的 `dist/` 后，从临时根运行 `sha256sum -c dist/SHA256SUMS`。网关 CI artifact 保留 14 天；正式 Release 资产长期保留，tag 本身不保存二进制。



## v0.5.11 锁回收：软跳过与 completed 按锁龄回收

个别 candidate 锁文件未通过安全检查（非空、模式不符等）时改为软跳过并计入 `skipped`，不再把整轮标记为 `lock_safety_check_failed`；`daemon.lock`／`quota-*` 仍永不删除。对已 `completed`（或请求已不存在）的 `request-`／`dispatch-` 锁，在 flock 成功且文件安全的前提下，若锁文件自身 mtime／ctime 均满 24 小时即可回收，即使 reconcile 把 `updated_at` 刷成较新值。未完成或仍持锁的请求保持保护。

替换为旧版之前，用当前新版二进制执行只读检查（v0.5.11 的目标为 0.5.10）：

```sh
sudo pylon --home /srv/pylon downgrade-check --target-version 0.5.10
```

| 目标 | 必要条件 |
| --- | --- |
| 0.5.10 | 完成缓冲为空、状态有效；无有效事件占位记录 |
| 0.5.9 | 同 v0.5.10 |

## v0.5.10 WAL 压缩与锁回收收紧

恢复排空结束后，以及 `admission.wal_checkpoint_bytes`（默认 32 MiB）阈值触发时，网关与 executor 各自对 `gateway/state.sqlite3`、`supervisor/task-state.sqlite3` 做一次 fail-fast WAL checkpoint（先 PASSIVE 再 TRUNCATE）。冻结期跳过；SQLite busy 时放弃本轮，不阻塞调度车道。`diagnostics.metrics.storage.wal_checkpoint`（executor 侧在 `tasks.metrics.storage`）记录最近一次结果与压缩前 WAL 字节数。

锁回收在原有 `request-`／`dispatch-` 规则之外，纳入 `run/` 下闲置超过 24 小时的 **job 锁**（`{job_id|job.lock}.lock`）。**故意不删**：`daemon.lock`（进程单例）、`quota-*`（主题配额槽位文件）。误删二者会打乱并发准入。

`config/bots.json` 可选：

```json
{"admission":{"freeze_alert_after_seconds":900,"freeze_alert_repeat_seconds":1800,"recovery_concurrency":4,"wal_checkpoint_bytes":33554432}}
```

黑盒合约中，会预置 Telegram 命令更新的 fixture 须先起 executor 再起 gateway（`RuntimeCase.start_for_commands`），避免 command 车道在 `executor.sock` 未就绪时把更新标成 uncertain。

替换为旧版之前，用当前新版二进制执行只读检查（v0.5.10 的目标为 0.5.9）：

```sh
sudo pylon --home /srv/pylon downgrade-check --target-version 0.5.9
```

| 目标 | 必要条件 |
| --- | --- |
| 0.5.9 | 完成缓冲为空、状态有效；无有效事件占位记录 |
| 0.5.8 | 同 v0.5.9 |

## v0.5.9 冻结告警与恢复限流

部署必须使用仓库内 `scripts/deploy-gateway.sh`（或等价地调用 `pylon freeze` / `pylon thaw`）：成功结束时删除 `run/freeze`；任意失败保留冻结并由网关在冻结超过可配置阈值后告警。网关在 `run/freeze` 存在超过 `admission.freeze_alert_after_seconds`（默认 900 秒）时，向 `personal` 路由投递一次系统告警，并按 `freeze_alert_repeat_seconds`（默认 1800 秒）去重重复提醒；冻结期间仍放行 `module=gateway` 且 `job_id=freeze-alert` 的运维告警。`diagnostics.freeze` 给出 `present`、`age_seconds`、阈值与最近告警摘要。

同一 job 在已有 `queued` 请求时只合并触发（过期轮次记入 `skipped_duplicate_triggers`，仍只补跑这一次，含 daily）。解冻或重启后若积压超过 `admission.recovery_concurrency`（默认 4），调度按该全局上限放行，排空后回到主题配额。锁回收在解冻后及未完成扫描时改为约每分钟继续，并允许 root 回收同组空锁。`config/bots.json` 可选：

```json
{"admission":{"freeze_alert_after_seconds":900,"freeze_alert_repeat_seconds":1800,"recovery_concurrency":4}}
```

非法值拒绝加载。保留策略默认未变；`no_change` 运行记录是否纳入 runs 清理需另行确认。

替换为旧版之前，用当前新版二进制执行只读检查（v0.5.9 的目标为 0.5.8）：

```sh
sudo pylon --home /srv/pylon downgrade-check --target-version 0.5.8
```

| 目标 | 必要条件 |
| --- | --- |
| 0.5.8 | 完成缓冲为空、状态有效；无有效事件占位记录 |
| 0.5.7 | 同 v0.5.8 文档对 0.5.7 的要求 |

## v0.5.8 容量治理

网关与 executor 各有一个串行维护任务：启动 10 分钟后首轮，此后每小时运行。`config/bots.json` 的可选 `retention` 配置默认如下，`enabled: false` 同时停止保留清理和请求锁回收；非法或零保留值拒绝加载。冻结或退出后不开始新批次，当前事务提交或回滚；数据库忙则结束本轮。

```json
{"retention":{"enabled":true,"updates_per_bot":5000,"runs_days":30,"events_days":7,"requests_days":30,"placeholders_days":90,"expired_days":1}}
```

| 对象 | 默认清理条件及保护边界 |
| --- | --- |
| updates | 每机器人最新 5,000 条窗口之外的已知终态；保留 pending、running、uncertain、未知状态和去重水位 |
| runs | 启动和可信完成时间均满 30 天的 ok／failed；保留每 job 最新启动时间的所有并列记录，关联 run_events、run-result 同事务删除 |
| 孤儿 run-result | 每天按键分批扫描，确认 run 不存在才删除 |
| events | 创建和更新时间均满 7 天的 delivered／failed／suppressed；保留 uncertain-summary、run_events 引用、部分回执、异常或未知结果 |
| requests／triggers | 创建和完成更新均满 30 天（v0.5.23 前为 14 天），结果已补交且没有恢复输入；有不确定或缺少可信最终结果证据的记录保留，triggers 随请求同事务删除 |
| contexts | 有明确到期时间且到期超过 1 天；`expires_at=0` 的长期上下文保留 |

每批扫描至多 500 个主记录，每轮每类至多删除 20,000 个、扫描 50,000 个候选；提交后让出 50 ms。游标跨轮保留，已保护的前缀不会阻塞后面的记录。单批关联记录上限为 5,000，过大的关联组保留并报短码。完成缓冲非空时，events／updates 清理暂缓，保留后台补交仍需核对的正文。进程重启从头扫描，不改变资格或重复执行任务。

符合条件的 event 正文实际删除时，在同一事务写入 KV 占位记录，并从这时起再保护 90 天，通常总保护期至少约 97 天。占位记录只留模块与机器人归属、终态、必要时间、最小回执以及完整 SHA-256 摘要，不留正文、按钮文字、附件路径或任意错误字符串。后续修改配置不会缩短已写到期时间。

`delivery.submit/get/cancel/clear_buttons` 识别有效占位：重复提交仍返回原终态，不再次投递；返回字段结构不变，但 receipt 为最小回执，非空 error 为 `retained_terminal`。取消墓碑仍阻止迟到提交。`delivery.lookup` 只查真实 events，需要正文的受保护历史记录仍可能返回。占位到期立即失效，不等待物理清理；原 event 也不存在时同一 ID 才能成为新事件。损坏占位拒绝操作。

过期或失去归属依据的按钮只收到不带文字的 Telegram 空应答，以停止客户端转圈；不调用模块、不发送提示或回复。有效按钮仍须通过原有模块签名及业务校验，90 天占位不保证业务记录一直有效。

请求／派发锁回收 `dispatch-<64位小写十六进制>.lock` 和 `request-<64位小写十六进制>.lock`：已知请求为 `completed` 且（`updated_at` 满 24 小时，或锁文件 mtime／ctime 均满 24 小时）才具备资格；请求已不存在的孤儿锁须 mtime、ctime 都满 24 小时。**不回收** job 锁、`daemon.lock` 与 `quota-*`。未通过安全检查的 candidate 软跳过，不将整轮标为扫描失败。每批最多检查 1,000 个目录项、让出 500 ms，每轮先收集最多 50,000 个目录项，再流式读取任务库，仅保留候选锁对应的记录，跨轮继续扫描。普通文件、属主、权限、长度、链接数、flock 及取得锁后的路径身份均须通过；被持有或不安全的文件保留。socket、`run/invocations/` 不参与回收。

`diagnostics.metrics.storage` 中 database／wal／run_dir 各自给出 bytes 和错误短码，并附最近一次 `wal_checkpoint` 结果；目录字节数是目录自身 stat 大小，目录项数来自低频回收扫描，附扫描起止时间，扣除本次实际删除项，扫描期间的外部变化不构成原子快照。未采样或读取失败为 null／短码。`metrics.retention` 提供清理状态、各对象删除数、占位写入数、批次数、最慢批次耗时、安全短码及占位命中数。executor 的对应结果在 `tasks.metrics.storage`，文件大小至多每分钟采样；诊断和两秒摘要不遍历目录。进程内计数重启清零。

Command 空 claim 同样采用 0.5、1、2 秒退避。进程内 pending update 提交按 bot／lane 唤醒，纯 offset 或重复记录不唤醒；外部写入由最多 2 秒兜底发现，另计数据库等待与执行时间。`metrics.optimization` 增加 `command_empty_claims`、`command_wakeups`，后者仅计通知实际结束空闲等待。

原有查询索引包括：executor 的 `requests_state_created`、`requests_created`、`triggers_request`，网关的 `updates_pending`、`events_receipt_last`、`events_receipt_one`。查找表达式与索引一致，保留归属限制和 latest runs 并列结果；损坏 JSON 等错误不会通过删除数据来规避。

删行形成可复用页，回收锁文件降低 inode 占用，两者都不保证文件或目录立即缩小。维护窗口中的 VACUUM 须在排空、停核心服务、私有一致性备份及索引创建后，由各数据库属主执行；每库至多一次、120 秒超时，锁竞争或空间不足则跳过，失败后核查完整性和 sidecar 权限，禁止手删 WAL／SHM。首次自动清理仍在新版启动 10 分钟后，因此此前 VACUUM 不会回收尚未删除的数据。锁数量、清理用时及容量预测只作估计；不自动 VACUUM 或重建运行目录。
