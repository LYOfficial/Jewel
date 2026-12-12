# Jewel 工程约定

## 共同规则

- Rust stable、Edition 2021，源文件使用 `SPDX-License-Identifier: GPL-3.0-or-later`。
- 库 crate 使用 `thiserror`；只有 `jewel-server` 与测试代码使用 `anyhow`。
- 实体 ID 使用 UUIDv7 新类型；时间统一使用 UTC `DateTime<Utc>`，序列化为 RFC3339。
- 日志使用 `tracing`。敏感字段（`key`、`token`、`secret`、`password`）必须经过脱敏后记录。
- 配置约定为 `jewel.toml`，环境变量覆盖使用 `JEWEL__SECTION__KEY`。
- API 错误统一为 `{code, message, details}`；分页使用明确的 cursor/limit 字段。
- 数据库默认 SQLite WAL，所有审计记录只追加；大对象使用文件系统。

## 安全边界

- shell、SSH、Git 与节点命令均使用参数数组，不拼接 shell 字符串。
- 密钥只通过主密钥信封加密存储，日志与 API 不返回明文。
- Agent、导入、部署等后续模块必须沿用 `jewel-core` 的策略边界与 `jewel-store` 的审计接口。
