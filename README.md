# Unilang

**Local-first, multi-game mod localization workbench & translation engine** written in Rust (Axum + SQLite + Svelte 5).
面向多游戏的本地优先 Mod 本地化工作台与翻译引擎（Rust + Axum + SQLite + Svelte 5）。

## Highlights / 核心特性

- **Bilingual Web UI (`中文` / `English`)**: Instant language toggle in the header & Settings (auto-detects browser language, persisted in `localStorage`), Kanban board with **per-game filter pills**, full translation editor, side-by-side baseline diff, terminology & TM management.
- **Multi-Engine & LLM Pipeline**: Supports OpenAI-compatible LLMs (DeepSeek, Gemini, OpenAI, OpenRouter, Ollama, LM Studio, vLLM, etc.) and traditional MT engines; static English system prompt for maximum **Prompt Caching**, per-batch matched glossary injection, truncated JSON salvage, and multi-language post-translation QA with targeted retry.
- **Local Ecosystem Integration (`units.translate.v1`)**: Game-agnostic HTTP capability API (`POST /api/v1/units/translate`, `POST /api/v1/terms/import`) with automatic app discovery (`%LOCALAPPDATA%\LurmouSuite\apps\unilang.json`) and `--idle-exit-min` headless mode — powers one-click 11-language mod translation in [BEEP Kenshi Mod Manager Plus](https://github.com/lurmou/BEEP-Kenshi-Mod-Manager-Plus).
- **Built-in Game Profiles**: `barotrauma`, `kenshi`, `minecraft`, `stellaris`, `app-json` (declarative TOML profiles).

## CLI Quick Start / 命令行用法

```powershell
cargo build --release
$u = ".\target\release\unilang.exe"

& $u profiles                               # 内置游戏配置
& $u scan   -g barotrauma <mod目录>          # 识别原文/译文文件
& $u check  -g barotrauma <mod目录> --strict # 检查 key、占位符；有错误退出码 1
& $u import -g barotrauma <mod目录>          # 导入库（可重复，增量）
& $u status                                  # 各 mod 进度
& $u export <mod_id> --out <目录>            # 写出译文文件（不加 --out 则原地写回）

# 翻译记忆
& $u tm rebuild                              # 把库里的译文全部收进 TM（导入时会自动收录）
& $u tm search "Select a recipe" -g barotrauma
& $u tm import 文件.tmx / tm export 文件.tmx
& $u pretranslate <mod_id>                   # 用 TM 精确匹配填草稿

# 术语库（作用域：global / game:<id> / mod:<id>）
& $u term add game:barotrauma "Storage Bus" "存储总线" --forbid "储存总线"
& $u term list game:barotrauma
& $u term import game:barotrauma 术语.csv     # 也支持 .tbx
& $u term extract <mod_id>                   # 提取候选，`term approve <id>` 确认
```

`check` 会自动使用库里该游戏的术语（`--no-terms` 关闭）。

## 机翻与大模型

```powershell
& $u engine init                  # 写出 engines.toml 模板（微软、腾讯、DeepL、Google、百度、DeepSeek、Gemini、Ollama）
& $u engine set-key microsoft     # 密钥存进系统钥匙串；也可以用环境变量
#   然后在 engines.toml 里把要用的引擎改成 enabled = true
& $u engine list                  # 密钥状态与本月用量
& $u engine test microsoft        # 一句话测试
& $u translate <mod_id> --dry-run # 统计条数和字符数
& $u translate <mod_id>           # 机翻链 + 大模型精修，结果为草稿
& $u translate <mod_id> --no-mt --llm deepseek   # 只用大模型
```

密钥不会写进配置文件。某个引擎本月额度用完会自动换下一个。

## 校对 mod 自带的汉化并交给原作者

```powershell
& $u import -g barotrauma <mod目录>                 # 自带的中文自动作为对照基线
& $u working <mod_id> D:\汉化\SimplifiedChinese.xml  # 设置工作副本（不存在就从自带译文复制）
& $u compare <mod_id>                              # 已修订 / 新增 / 缺失 / 告警 各多少
& $u deliver <mod_id>                              # 按英文结构导出，并记一次交稿
& $u changelog <mod_id> -o 改动说明.md              # 发给作者的改动说明；--since-delivery 对照上次交稿
& $u vanilla barotrauma                            # 本体官译进翻译记忆和术语库
```

界面里同样有：编辑页的「工作副本」「导出给作者」「改动说明」按钮，以及「已修订 / 新增 / 我这边缺 / 有告警」筛选。

## 桌面版

```powershell
cargo run -p unilang-desktop          # 打开窗口；关窗口会缩到托盘，后台维护继续
```

托盘菜单：打开、开机时启动（后台）、退出。

## 后台服务

```powershell
& $u serve --open             # 启动服务并打开网页界面（只接受本机访问）；Ctrl+C 结束
```

服务会按 `%APPDATA%\Unilang\settings.toml` 定时维护（默认 30 分钟一次），支持 `--idle-exit-min 15` 无头空闲自动退出（供本地生态应用静默拉起）。

内置配置：`barotrauma`、`kenshi`、`minecraft`、`stellaris`、`app-json`（i18next 风格 `locales/en.json`）。

## 自动维护

```powershell
& $u sync                     # 检查全部 mod：原文变了就增量导入 + TM 预翻译；创意工坊有新版本就标「有更新」
& $u sync --offline           # 不查 Steam Web API
& $u watch --every 30         # 前台循环，每 30 分钟一次；Ctrl+C 结束
```

## 个人模式（目前支持 Barotrauma）

只汉化当前启用的 mod，合成一个「Unilang 自动汉化」包并加到加载列表末尾。不改任何原 mod 文件。

```powershell
& $u play mods barotrauma             # 当前启用了哪些 mod、各有哪些语言
& $u play sync barotrauma --dry-run   # 每个 mod 还缺多少条中文
& $u play sync barotrauma             # 翻译并安装汉化包（要先退出游戏）
& $u play remove barotrauma           # 卸载，加载列表恢复原样
& $u watch --play barotrauma          # 持续维护，mod 更新后自动重打汉化包
```

已有中文的 key（游戏本体、mod 自带、别人的汉化包）一律跳过。修改加载列表前会备份到 `%APPDATA%\Unilang\backups`。

内置配置：`barotrauma`、`kenshi`、`minecraft`、`stellaris`、`app-json`（i18next 风格 `locales/en.json`）。

设计见 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)。
