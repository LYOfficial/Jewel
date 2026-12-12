# Jewel 状态

## M0 工程脚手架（已完成）

### 已实现

- Cargo workspace 与主提示词要求的 12 个 Rust crate 骨架。
- `jewel-core` 的 UUIDv7 ID 新类型、UTC 时间别名、Run 状态迁移基础与日志脱敏函数。
- `jewel-store` 的 SQLite WAL 连接、只追加 AuditLog 写入和 XChaCha20-Poly1305 信封加解密基元。
- `jewel-server` 的 `serve`、`migrate`、`doctor`、`gen-master-key` 命令骨架。
- GPL 标识、基本工程约定、首批 ADR 与 CI 骨架文档。

### 未实现

- Forge、SSH 节点、Agent、Actions、编排、Web UI、打包和 E2E 均待后续里程碑实现。
- 数据库正式迁移文件、HTTP API、前端嵌入和 Docker Compose 待后续实现。

### 已知问题

- 当前 `serve` 仅初始化存储并输出启动信息，尚未监听 HTTP 端口。
- `doctor` 当前检查 Git、数据目录和 HTTP 端口；完整配置与端口检查待补齐。

### 测试结果

- 已通过：`cargo build --workspace`、`cargo test --workspace`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo fmt --all -- --check`。
- `cargo deny` 当前未安装，未执行该检查；CI 配置已预留依赖审计步骤。

### 演示命令

```sh
cargo run -p jewel-server -- gen-master-key
JEWEL_DATA_DIR=./data cargo run -p jewel-server -- migrate
JEWEL_DATA_DIR=./data cargo run -p jewel-server -- doctor
```
