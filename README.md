# Unilang

多游戏 mod 汉化工具（开发中，M1）。Rust 编写。

## 当前能做的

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

内置配置：`barotrauma`、`minecraft`、`app-json`（i18next 风格 `locales/en.json`）。

设计见 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)。
