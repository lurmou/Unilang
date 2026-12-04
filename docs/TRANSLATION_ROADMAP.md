# Unilang 翻译与校对体验优化任务线（基于代码库实测盘点）

> 已核对 `crates/ops`、`crates/qa`、`crates/mt`、`crates/store`、`crates/server` 与 `Editor.svelte` 现状。
> 下列竞品常见功能 **Unilang 已有完整实现**，无需重复建设：
> - 批量查找替换（含正则/预览/整批撤销）`bulk.rs` + `undo.rs` + `Editor.svelte`
> - 同原文同步 `/api/units/{id}/sync-siblings`
> - 列表多选批量操作 `/api/mods/{id}/bulk`
> - 单条 QA 误报忽略 `/api/units/{id}/ignore`
> - 批次相邻上下文 `ContextOpts.neighbors` 与每批实时落库断点续跑
> - 术语频次提取 `JobKind::TermExtract` 与单元编辑事件历史 `unit_history`

## Phase 1：译后 QA 补全与一键自动修整（P0 · 抓出真正漏网的坏译文）

- [x] **1.1 新增 4 类高命中 QA 规则**（`crates/qa/src/lib.rs`）
  - `Repetition`：AI 退化复读检测（连续重复字符或词组循环，解决 GalTransl #151）
  - `ForeignResidual`：外文残留超标（排除占位符/专有缩写后仍残留大段未翻外文，解决 GalTransl #98）
  - `InvisibleChar`：零宽空格（ZWSP/BOM）及非法控制字符检测（对标 Weblate）
  - `EdgeWhitespace`：原文与译文首尾空白/换行错位检测（对标 Weblate）
- [x] **1.2 一键安全自动修整（Auto-fix）**（`crates/qa` + `crates/server` + `Editor.svelte`）
  - 一键清理零宽空格/控制符、修复误加真换行、对齐首尾空白
- [x] **1.3 按 QA 类型定向重翻 + 临时指定补刀模型**（`crates/server` + `Editor.svelte`）
  - 升级「重翻告警」支持按告警类型勾选，并允许临时切换更强模型补刀

## Phase 2：翻译管线错误分级与稳定性（P0 · 解决批量跑任务翻车）

- [x] **2.1 余额耗尽（Quota）与限流（429）精准区分**（`crates/mt/src/engine.rs`、`llm.rs`）
  - HTTP `429` 响应体含 `insufficient_quota` / `exceeded your current quota` / `balance` 时直接判为 `EngineError::Quota` 并熔断，不再无效重试（解决 GalTransl #66）
- [x] **2.2 安全拒答（Content Filter / Refusal）独立识别**（`crates/mt/src/llm.rs`、`translate.rs`）
  - 识别 `finish_reason == "content_filter"` 与常见拒答话术，单独报错/隔离问题句，不与 JSON 格式错混为一谈
- [x] **2.3 按引擎可配并发数 / 请求间隔（RPM）与重复原文去重开关**（`crates/mt`、`crates/ops/src/translate.rs`、`Engines.svelte`）
  - 解决 AiNiee #1123（单批条数与请求间隔控制）与 LinguaGacha #1160（重复原文预过滤可开关）
- [x] **2.4 翻译任务运行中安全取消**（`crates/server/src/jobs.rs`、`translate.rs`）

## Phase 3：校对深度交互与文本保护（P1 · 提升人工精校手感）

- [x] **3.1 语料库划词反查（Concordance Search）**（`crates/store`、`api.rs`、`Editor.svelte`）
  - 划词浮条并排新增「查例句」，同时检索当前项目已译条目与 TM 库
- [x] **3.2 自定义文本保护（禁翻表/正则掩码）与译前/译后正则替换**（`crates/ops/src/translate.rs`、`crates/server`、`Settings.svelte`）
- [x] **3.3 词条编辑历史展开与单条一键回滚**（已在 `Editor.svelte` 历史面板支持「用这版」一键恢复）
- [x] **3.4 单条校对 AI 微助手**（编辑器内一键「润色 / 换 3 种译法 / 解释原文」）

## Phase 4：术语与双语表互通增强（P2）

- [x] **4.1 术语表健壮导入（CSV/TSV 中英文表头兼容 + JSON 互通）与 CSV 导出**（解决 LinguaGacha #1159）
- [x] **4.2 AI 辅助术语预提取（LLM 语义抽词 + 勾选入库）**（升级现有词频提取，对标 LinguaGacha #1082）

## Phase 5：划词进阶体验与游戏本地化精校工具（P1–P2）

- [x] **5.1 划词多源并行对比 + 单词词典多义项**（`crates/mt/src/quick.rs`、`Editor.svelte`）
- [x] **5.2 防误触划词触发模式（默认 / 仅按住 Alt 触发）+ 双击查词**（`Editor.svelte`）
- [x] **5.3 游戏富文本实时预览（`<color>` / `[b]` / `\n`）+ 译文过长预警**（`Editor.svelte`）
- [x] **5.4 中英文混排自动排版（盘古之白 + 标点规范，跳过占位符与标签）**（`crates/qa/src/lib.rs`、`bulk.rs`、`Editor.svelte`）
- [x] **5.5 本次校对速度与剩余时间估算条**（`Editor.svelte`）
- [x] **5.6 条目级校对备注（Review Note）**（`crates/store`、`api.rs`、`Editor.svelte`）
- [x] **5.7 跨 Mod 全局搜索与批量替换**（`crates/ops/src/bulk.rs`、`api.rs`、`Editor.svelte`）
