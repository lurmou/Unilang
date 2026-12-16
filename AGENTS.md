# Unilang — AI 与贡献者指南

开始任何设计或修改前：

1. **先读 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)**。它是架构契约：要改其中的决定，先在文档里写明理由，再改代码。
2. 内核 crate（`core`、`formats`、`profiles`、`qa`、`store`）不得依赖任何模式或客户端；模式差异只放在编排层 / `ops`。
3. 状态转换只能经 `unilang_core::state::apply`；存储层不得自行改状态。
4. 格式层写回必须无损：未改动字节逐字节不变。新增格式要带「恒等写回 == 原文」测试。
5. 不得修改用户 mod 目录里的原文文件；验证时用 `export --out` 写到临时目录。
6. 个人模式只写汉化包目录（带 `.unilang-pack` 标记）和加载列表；写加载列表前必须备份，游戏运行时必须拒绝。在真实游戏目录上验证之前，先在复制出来的目录上跑（`--game-dir`）。

## 结构

```
crates/core      领域模型、状态机、源文本哈希（无 I/O）
crates/formats   XML / JSON 无损解析与写回
crates/profiles  TOML 游戏配置与文件发现；内置配置在 profiles/*.toml
crates/qa        规则检查（含术语）
crates/tm        翻译记忆：归一化、匹配度、TMX
crates/termbase  术语：匹配、分层、候选提取、CSV/TBX
crates/mt        翻译引擎：遮罩、机翻与大模型实现、配置与密钥（不碰数据库）
crates/sync      维护信号：Steam 库/清单解析、创意工坊 Web API、文件指纹（只读）
crates/games     游戏适配：启用列表读取、汉化包安装/卸载、进程检查（个人模式）
crates/store     SQLite 存储、迁移、事件日志、TM、术语、配额账本、翻译缓存、mod 来源与版本
crates/ops       用例：scan / check / import / export / status / tm / terms
crates/cli       `unilang` 命令行
```

## 完成前必须通过

```powershell
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

有真实样本时再跑：

```powershell
unilang roundtrip -f xml-keyed <file>      # 期望：✓ 逐字节一致
unilang check -g <game> <mod_root>
```

## 加一个游戏

在 `profiles/` 下加一份 TOML（参考 `barotrauma.toml`），在 `crates/profiles/src/lib.rs` 的 `BUILTIN` 里登记，并补一条发现测试。

## 代码智能与提效工具

- **自有仓符号级检索（Serena / rust-analyzer）**：大文件先看符号目录再精准摘取
  目标函数，改名或改签名先查引用，改完立即看单文件诊断，不等全量
  `cargo test` 才暴露类型错误。注意盲区：trait 方法引用、宏展开代码、
  `cfg` 条件编译下其他 target 的代码，诊断覆盖不到，相关改动要靠测试与
  全量检查兜底；实测到的符号路径形态补记到本节，不凭印象写铁律。
- **文本 + 结构检索（`rg` + `ast-grep`）**：全文检索用 `rg`；跨行签名、
  属性修饰、泛型约束等结构化审计用 `ast-grep` 的 YAML `kind:` 规则，
  裸内联模式在这些形态下易漏检。大体积 JSON 输出先在脚本侧提取摘要，
  不原样灌入上下文。
- **轻门禁先行**：本仓没有 Stop hook，停下前按改动范围跑最小相关检查
  （目标 crate 的 `cargo test -p <crate>`、格式层往返样本），交付前再跑
  上面「完成前必须通过」的全量命令；跳过或失败的检查如实报告。
