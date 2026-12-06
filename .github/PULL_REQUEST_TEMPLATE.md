## 改动说明 / Summary

<!-- 请简述本次 PR 解决的问题或新增的功能，以及修改范围。 -->

- 关联 Issue（如有）：`#`

## 本地验证 / Checklist

- [ ] 已运行 `cargo test --workspace` 并全部通过
- [ ] 已运行 `cargo clippy --workspace --all-targets -- -D warnings` 且无告警/报错
- [ ] 如修改了前端（`crates/server/web`），已运行 `npm run check` 与 `npm run build`
- [ ] 如调整了内核边界或架构决策，已先更新 `docs/ARCHITECTURE.md`
- [ ] 已确认未提交任何 API 密钥、`*.db` 数据库或未经脱敏的私有文件
