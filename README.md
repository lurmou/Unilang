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
```

内置配置：`barotrauma`、`minecraft`、`app-json`（i18next 风格 `locales/en.json`）。

设计见 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)。
