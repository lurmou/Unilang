# Unilang 架构

> 状态：v2（2026-12-01 确认）。M1 进行中，见文末「实施进度」。
> 本文是项目的架构契约。改动其中的决定，要先在这里写明理由，再改代码。

## 0. 定位

一个本地优先的多游戏 mod 汉化工具：Rust 内核 + 常驻守护进程 + 多种客户端（CLI、Tauri 界面、MCP、本地 Web、浏览器扩展）。

- 批量翻译、状态管理、mod 更新自动跟踪、独立的游戏术语库。
- 同一套内核按不同组合提供多种模式：**工作室模式**（汉化组/作者）、**个人模式**（一键汉化当前已加载的 mod）。
- 非目标（首版）：在线协作平台；游戏运行时注入翻译。

### 已核实的事实（设计依据）

| 事实 | 来源 |
|---|---|
| `steamapps/workshop/appworkshop_<appid>.acf` 记录每个已订阅 mod 的 `timeupdated`、`manifest` | 本机文件 |
| `ISteamRemoteStorage/GetPublishedFileDetails/v1` 无需 API key，返回 `time_updated` | 2026-12-01 实测 |
| Kenshi 启用列表 `data/mods.cfg`（每行一个，按加载顺序）；RimWorld `ModsConfig.xml <activeMods>`；Barotrauma `config_player.xml <regularpackages>` | 本机文件 |
| 免费机翻额度：微软 F0 200 万字符/月，Google 与 DeepL Free 各 50 万，腾讯 500 万/月 | 各官方文档与汇总，运行时以实际报错为准 |
| CometKiwi 是一流的免参考质量评估模型；22 版为非商用许可，约 2 GB | Unbabel/COMET |

## 1. 分层总图

```
客户端：Tauri 2 界面 │ CLI │ MCP │ 本地 Web │ 浏览器扩展（网页 AI 中继）
          │ JSON-RPC（命名管道）/ HTTP+SSE（仅 127.0.0.1）
unilangd（常驻守护进程，唯一数据库写入者）
  模式层：工作室 │ 个人 │ …（每个模式 = Scope × Pipeline × Policy × Sink）
  编排层：Scope 范围 · Pipeline 流水线 · Policy 质量门槛 · Sink 输出
  内核：维护引擎 · 翻译引擎 · 质量引擎 · 术语/TM · 格式层 · 发布层
        持久工作流运行时 · 配额/限速/熔断 · 插件宿主 · 增量计算
  存储：SQLite（事实源）· 事件日志 · tantivy · 向量索引 · 内容寻址快照库
```

守护进程的理由：自动维护要在界面关闭后继续；数据库只能有一个写入者。平时以托盘常驻，可注册为 Windows 服务。

## 2. 存储

| 部分 | 选型 | 理由 |
|---|---|---|
| 事实源 | SQLite（WAL、STRICT 表，`rusqlite`） | 嵌入式最稳；关系查询多 |
| 事件日志 | 同库追加表 `event` | 撤销、审计、日后协作同步 |
| 界面全文搜索 | tantivy + `jieba-rs` | FTS5 中文分词弱（M4 界面用） |
| TM 字面召回 | SQLite FTS5 `trigram`（已实现） | 原文多为拉丁文字，trigram 足够；同库同事务，无额外索引进程 |
| 语义检索 | `usearch`（HNSW）+ `fastembed-rs` | 模糊 TM 按意思匹配 |
| 原文快照 | 内容寻址存储（blake3） | 多版本去重 |

否决：libSQL/Turso（Rust 版仍 beta）、redb（纯 KV）、Postgres（桌面太重）。派生索引都可从 SQLite 重建。

## 3. 格式层

- 公开接口：`parse(kind, text) -> Parsed`、`write(kind, text, updates) -> WriteOutcome`（已有 key 改值，没有的新增）。
- **无损要求**：写回后未改动的字节必须逐字节不变（空白、注释、属性顺序、换行风格、BOM）。
- **M1 实现**：解析时记录每条值的字节区间，写回只替换变化的区间；新增条目插在父节点末尾，缩进和换行从文件推断。
- **何时引入 rowan 无损语法树**：需要结构性编辑（删除、移动、重排节点）时。接口不变，只换实现。
- 占位符/标签由游戏配置的正则定义；送翻前遮罩成 `⟦n⟧`，回来后校验还原（M2）。

## 4. 状态机

单条译文（`unilang_core::state`，纯函数）：

```
未翻译 → 机翻草稿 → 已翻译 → 已校对 → 定稿
任意 ──原文变化──→ 需复核（保留旧译文）      任意 ──原文删除──→ 已废弃
已废弃 ──原文恢复──→ 需复核 / 未翻译          有疑问：正交标记
人工编辑 → 加锁：机器流程不能覆盖；原文变化也不解锁
```

mod 级状态由计数和维护信号推导：新收录、翻译中、待校对、已完成、有更新、已发布、停更。

## 5. 维护引擎

| 级 | 信号 | 网络 |
|---|---|---|
| L0 | 监听 `appworkshop_*.acf`、`appmanifest_*.acf`（`notify`） | 无 |
| L1 | `GetPublishedFileDetails` 批量查询，自适应轮询 | 免 key |
| L2 | `steamworks-rs` 调 `ISteamUGC`（需 Steam 运行） | 有 |
| L3 | `steamcmd workshop_download_item` | 有 |
| 其他 | Modrinth、CurseForge（key）、GitHub Releases、Nexus（key）、本地目录 | — |

持久工作流：检测 → 拉取 → 快照 → 提取 → diff（key + 原文哈希）→ 状态转换 → 预翻译 → QA → 人工队列 → 通知 → 发布。每步幂等、写检查点，嵌入式运行时，存储用 SQLite。

## 6. 翻译引擎

```
T0 TM 完全匹配 → 直接接受
T1 免费机翻池（微软/Google/DeepL/腾讯/百度/火山 + 本地 Bergamot/Opus-MT via ort）
T2 LLM 译后编辑（Gemini 免费层、OpenRouter :free、硅基流动、本地 Ollama/llama.cpp）
T3 网页 AI 精修（人工中继）
T4 人工
每层之后打质量分决定去向
```

- 配额账本：每引擎按月重置，以运行时报错为准，用尽自动切换。
- LLM：JSON schema 输出；RAG 注入模糊 TM、术语、相邻文本、mod 简介；多候选融合。
- 质量信号：规则 QA、多引擎一致度、跨语言嵌入相似度、回译、LLM 评审（GEMBA-MQM）、可选 CometKiwi 插件。
- 缓存键：`(source_hash, 术语库版本, 模型, 提示词版本)`。

### 网页 AI 精修 = 人工中继

不做无头浏览器自动化（违反多数服务条款，易封号、易失效）。浏览器扩展把批次提示词填进用户自己打开的对话框，**用户点发送**，再点「取回」；结果照常过 QA。无扩展时用剪贴板模式。

## 7. 术语库

四层覆盖：全局 → 游戏 → mod → 文件。词条含原文、译文、词性、备注、禁用译法、大小写、状态、来源。注入提示词 + 事后检查 + 安全时自动修正。候选提取需人工确认。导入导出 TBX、CSV、ParaTranz。

## 8. QA

M1 已有：key 缺失/多余、重复 key、占位符不一致、空译文、与原文相同。后续：术语违规、同源不同译、长度、字体缺字。CLI 退出码：0 通过、1 有错误、2 用法或运行错误。

## 9. 界面

Tauri 2 + SolidJS 或 Svelte 5，虚拟列表；`tauri-specta` 生成 TS 类型。CAT 式键盘优先编辑器，复核队列按质量分排序。

## 10. 插件

TOML 游戏配置（不写代码）+ WASM 组件模型（wasmtime、WIT、WASI 0.2）：格式、来源、引擎、检查、导出器、加载列表读写。按能力授权。

## 11. 对外接口

JSON-RPC（CLI、界面）；HTTP + SSE（`axum`，`utoipa` 生成 OpenAPI）；MCP 服务（让 AI 查术语、取任务、提交译文，提交照常过 QA）。

## 12. 模式（编排层）

| 组合件 | 工作室模式 | 个人模式 |
|---|---|---|
| Scope | 手动收录的 mod | 当前游戏已启用的 mod |
| Pipeline | 机翻 → 精修 → 人工复核 → 定稿 | 机翻 → LLM 精修 → QA，人工可选 |
| Policy | 低分必须人工 | 过 QA 即接受，标「机翻」 |
| Sink | 每个 mod 单独出包，可发布 | 合成一个汉化 mod，自动加入加载列表 |
| 触发 | 人工 + mod 更新 | 加载列表变化、mod 更新、启动前包装 |

个人模式新增内核接口：`LoadOrderReader`、`LoadOrderWriter`、`PackBuilder`、`GameGuard`。

个人模式规则：不改原 mod 文件；改加载列表前备份；游戏运行时不写；一键卸载；默认只本地使用。已有完整中文的 mod 跳过，不全的只补缺；别人的人工汉化优先。两个模式共用 TM 与术语库：个人模式机翻进 TM 时标「机翻·未审」。

| 游戏 | 启用列表 | 汉化包形态 |
|---|---|---|
| Kenshi | `data/mods.cfg` | `.mod` 覆盖记录（格式待确认） |
| Barotrauma | `config_player.xml <regularpackages>` | 内容包 + `<Text>`（同 key 优先级待核实） |
| RimWorld | `ModsConfig.xml <activeMods>` | `Languages/ChineseSimplified`，`loadAfter` |
| Minecraft | 实例 `mods/` | 资源包 `assets/<modid>/lang/zh_cn.json` |
| Project Zomboid | 待查 | 带 `Translate/CN` 的 mod |

## 13. 安全

API key 存系统钥匙串（`keyring`）；服务只绑 127.0.0.1；插件沙箱 + 网络白名单；发布前检查 mod 授权状态字段。

## 14. 扩展点

协作（事件日志 → Loro CRDT / ParaTranz / git）；截图 OCR 上下文；运行时汉化导出器；定稿语料微调本地模型。

## 15. 风险

Kenshi `.mod` 二进制格式；CometKiwi 非商用；免费额度变化；网页中继依赖人；整体复杂度（salsa、WASM、持久工作流可后上，接口先按其形状设计）。

## 实施进度

| 期 | 内容 | 状态 |
|---|---|---|
| M1 | core、store、XML/JSON 无损读写、Barotrauma/MC/应用 JSON 配置、状态机、QA 基础、CLI 导入导出 | **基础完成**（见下） |
| M2 | TM、术语库、引擎池、LLM、QA 扩展 | **完成**（未接真实服务实测，见下）；本地离线引擎、质量打分待做 |
| M3 | 维护引擎、mod 级自动状态、个人模式 | **完成**（Barotrauma）；启动前包装、其他游戏的个人模式待做 |
| M4 | 守护进程 + Tauri 界面 | **完成**：后台服务、网页界面（看板 + 三栏编辑器）、Tauri 外壳（托盘、开机自启） |
| M5 | WASM 插件、协作、PZ/Kenshi/RimWorld | 未开始 |

M1 验收（2026-12-01）：XenoEnergistics（496 条）与 BEEP（403 条）原文、译文逐字节往返一致；导入后导出与原译文文件 hash 相同；重复导入零变化。

M1 待补：rowan 语法树（按需）；`import` 对超大 mod 的性能基准；Minecraft 实机样本验证。

M2 第一部分（2026-12-01）：

- TM：`crates/tm`（归一化、CAT 式匹配度 0–101、TMX 1.4b 读写）+ store 迁移 v2（`tm_entry` + FTS5 trigram）。导入时自动收录现成译文；`pretranslate` 只用 ≥100 分匹配，结果为草稿，不覆盖人工锁定。
- 术语库：`crates/termbase`（Aho-Corasick 最长整词匹配含英文复数、四层覆盖、禁用译法、候选提取、CSV/TBX）；QA 新增 `term-missing`（警告）、`term-forbidden`（错误）。
- 语言标签统一用 `unilang_core::lang::canonical`（`zh_cn`、`zh`、`Simplified Chinese` → `zh-Hans`），TM 与术语库因此能跨游戏共享。
- 实测：XenoEnergistics 导入后 TM 收录 489 条（去重）；把它的英文复制成新 mod，`pretranslate` 填充 496/496；近似句模糊匹配 88 分；TMX 导出 489 条。
- 已知不足：候选术语会提到单个大写 UI 词（Copy、Empty），需人工确认，这是设计上的；长度差异大的句子匹配度低，与 CAT 工具行为一致。

M2 第二部分（2026-12-01）：

- `crates/mt`：占位符遮罩（`⟦n⟧` 给腾讯/百度/大模型，`<x id="n"/>` 给支持标签处理的 DeepL/微软/Google，还原时校验每个占位符恰好用回一次）；引擎接口与错误分类（额度 / 限流 / 鉴权 / 服务端 / 客户端 / 网络）；带退避的重试。
- 引擎：DeepL、微软、Google v2、腾讯 TMT（TC3-HMAC-SHA256 签名，已用独立 Python 实现交叉验证）、百度；OpenAI 兼容大模型（DeepSeek、Gemini、OpenRouter、硅基流动、Ollama 等共用一份实现）。请求格式与错误映射都有 wiremock 测试。
- 配置：`engines.toml`，密钥只从环境变量或系统钥匙串读取，配置里写明文会被拒绝。`unilang engine init/list/set-key/test`。
- store 迁移 v3：`engine_usage`（按 UTC 自然月累计字符；收到额度错误本月标记用尽）、`mt_cache`。
- `ops::translate` 流水线：机翻链按顺序尝试，额度用完或出错的引擎在本次运行中停用并换下一个；大模型拿到机翻候选、命中术语、TM 近似译文和机翻的术语问题做精修；占位符丢失或术语违规时带原因重试一次；挑选顺序为「合规大模型 > 合规机翻 > 大模型 > 机翻」，不合规但写入的标「有疑问」。每批立即写库，中断可续。
- 实测范围：全部逻辑在 mock 服务上验证；**还没有对任何真实翻译服务跑过**（本机没有密钥，Ollama 未运行）。Xeno 全量 496 条共 15260 字符。
- 待做：本地离线引擎（Bergamot/Opus-MT via ort）、质量打分分流（嵌入相似度、回译、LLM 评审）、网页 AI 人工中继。

M3（2026-12-01）：

- `crates/sync`：Valve KeyValues 解析；Steam 根目录（`UNILANG_STEAM_ROOT` → 注册表只读查询 → 常见路径）、库目录、`appmanifest`、`appworkshop` 清单；`GetPublishedFileDetails` 批量查询（每次最多 100 个，免 key）；文件内容指纹（blake3）。
- store 迁移 v4：`mod_source`（创意工坊 id、本地/远程更新时间、原文指纹）、`mod_version`（每次原文变化一条，带增删改计数）、`mod_publish`（最近一次导出或打包对应的指纹）。
- mod 级状态改为由信号推导：新增「已发布」（打包对应当前原文且无未翻译）、「已删除」（创意工坊找不到）；远程有新版本或有需复核条目时为「有更新」。
- `ops::maintain`（`unilang sync` / `unilang watch`）：本地指纹变化 → 增量导入 → 记版本 → TM 预翻译；远程较新 → 标记有更新（等 Steam 下载）；Web API 失败不影响本地检查。`watch` 在前台按间隔循环，进程结束即停止；常驻守护进程留到 M4。
- `crates/games` + `ops::personal`（`unilang play sync/remove/mods`）：Barotrauma 适配。读 `config_player.xml` 的启用列表和各包 `filelist.xml`，按 `<infotexts language>` 判断语言。Barotrauma 的文本 key 在所有包之间是全局的，所以**任一启用的包（含本体和别人的汉化包）已有中文的 key 都跳过**，这些现成译文同时收进 TM。汉化包放在 `LocalMods/UnilangAutoCN/`，带标记文件，只删除带标记的目录；内容不变时不重写；加入加载列表前备份到数据目录（保留 10 份）；游戏运行时拒绝写入；卸载后加载列表逐字节恢复。
- 格式层：`<Override>` 视为透明容器（Baroverhaul 的英文文本整体包在里面）。
- 实测（游戏目录副本，真实目录未改动）：识别出 Vanilla、XenoEnergistics、Baroverhaul（创意工坊 3279470465）、Baroverhaul 汉化包；Baroverhaul 1939 条全部由汉化包覆盖而跳过；去掉 Xeno 的中文后，514 条由 TM 填充并打包，加载列表只新增 3 行，卸载后逐字节恢复。
- 未做：Steam 启动项包装（`%command%` 在 Windows 上的行为未验证）；Kenshi / RimWorld / Minecraft / Zomboid 的个人模式适配。

M4 第一部分：后台服务（2026-12-01）：

- `crates/server`（`unilang serve`）：axum，只监听 127.0.0.1。安全边界：校验 Host（防 DNS 重绑定）、拒绝跨站 Origin、除 `/api/health` 外全部要令牌；令牌每次启动随机生成，写进数据目录 `server.json` 供本机工具读取，网页通过同源 `/api/session` 取得（要求 `Sec-Fetch-Site: same-origin`）；页面带 CSP 与 `X-Frame-Options: DENY`。同一数据目录只允许一个实例。
- 读接口共用一个连接；导入、维护、TM、机翻、导出、个人汉化包作为任务在一条工作线程上串行执行（单写者），结果和状态经 SSE（`/api/events`）推送。SQLite 设了 5 秒忙等，CLI 与服务同时写库不会立即失败。
- 定时维护：`settings.toml` 的 `maintain_every_min`（默认 30，0 关闭）、`remote`、`auto_play`（每轮后自动更新个人汉化包的游戏；游戏运行时该任务失败并在任务列表里说明）。
- 新增用例：`ops::edit`（人工改译文 / 校对 / 定稿 / 疑问，改译文时返回占位符与术语问题）、`store::browse`（按状态 / 疑问 / 关键词分页浏览）。
- **与原设计的差异（待确认）**：界面由后台服务直接提供（同源 HTTP + SSE），Tauri 只做窗口和托盘外壳，打开 `http://127.0.0.1:<端口>/`。因此不再使用 `tauri-specta` 生成 IPC 类型。理由：同一套界面同时用于浏览器、Tauri 窗口和以后的浏览器扩展；数据库只有服务一个写入者；Tauri 外壳很薄，升级不牵动业务。代价：前后端类型靠 JSON 约定而不是编译期生成，需要接口测试兜住（`crates/server/src/tests.rs`）。
- 开发构建瘦身：`[profile.dev]` 只保留行号调试信息、关闭增量编译，构建目录从约 9 GB 降到约 1 GB（这次 D 盘被写满后改的）。

M4 第二、三部分（2026-12-02）：

- 网页界面：Svelte 5 + Vite（`crates/server/web`），构建产物 `web/dist` 随仓库提交并用 rust-embed 编译进程序。布局按方案 A+B：首页看板，进入 mod 后为三栏编辑器（虚拟滚动、键盘操作、边输入边检查）。
- 桌面外壳 `crates/desktop`（Tauri 2）：进程内启动后台服务（已有服务在跑就直接连接），窗口打开 `http://127.0.0.1:<端口>/`；关窗口隐藏到托盘，服务和定时维护继续；托盘菜单可切换开机自启（以 `--hidden` 启动，不弹窗口）；单实例。窗口加载本机网页，不授予任何 Tauri IPC 权限。
- 打包：`cargo tauri build`（需另装 `tauri-cli`）出 NSIS 安装包；尚未执行。

三路对照与交稿（2026-12-02）：

- 场景：mod 自带一份（往往是旧的）中文；我在别处有一份工作副本，校对后交给原作者合入。
- 模型：英文原文是主索引；**基线** = mod 目录里自带的译文（每次导入刷新，只读，存 `baseline_text`，英文里已没有的 key 存 `baseline_orphan`）；**工作副本** = `resource.working_path`（可在任何位置，设置后译文从它读、导出写它；切换来源时先清掉未经人工处理的导入译文）。和基线的差异（一致 / 已修订 / 新增 / 我这边缺）在查询时算出，不进状态机；可选「忽略标点与空白」（`unilang_core::loose`）。英文变化仍走原有的「需复核」，界面按词标出新旧英文。
- 文件识别：Barotrauma 配置新增 `target_lang_attr`，文件名推不出译文文件时按根元素 `language` 属性找（Baroverhaul 的 `SimplifiedChinese.xml`）。
- 交稿：`deliver::export_mirror` 以英文文件为底稿逐条替换（注释、`<Override>`、顺序与英文一致，废弃 key 自然消失，未译保留英文，真换行写成 `\n`，根元素属性按配置 `mirror_root_attrs` 改写），可记交稿快照（`delivery` / `delivery_unit`）。`deliver::changelog` 生成 Markdown 改动说明，对照基线或上次交稿，按 key 前缀分组。
- 参考：`reference::import_vanilla` 把本体中英文按 key 配对进翻译记忆（`origin = vanilla`，定稿级），名称类 key（物品、天赋、病症、职业、技能）进游戏术语库（只补不改）。
- QA 新增「真换行」警告。编辑器新增「英文相同的其他条目」一键同步。
- 实测（Baroverhaul 3279470465 + 本地汉化包副本，输出在临时目录）：基线 1924 条；一致 555、已修订 1368、新增 15、缺 1；英文 8 处重复 key；按英文结构导出 2042 行，与 `English.xml` 行数一致，读回逐字节一致；改动说明：新增 15、修订 1368、移除 6；本体对照 11543 条，翻译记忆 +10713，术语 +1944。
- 未核实：Barotrauma 文本 key 是否大小写不敏感、同一 key 重复时哪个生效；目前重复 key 报错、取第一次出现。
