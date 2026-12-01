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

内置配置：`barotrauma`、`minecraft`、`app-json`（i18next 风格 `locales/en.json`）。

设计见 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)。
