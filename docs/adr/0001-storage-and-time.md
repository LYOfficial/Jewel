# ADR 0001: Choose SQLite WAL and UTC DateTime

- 状态：已决定
- 背景：Jewel 默认零外部依赖，并需要未来切换 PostgreSQL 的存储边界。
- 选项：SQLite WAL；PostgreSQL only；自定义文件存储。
- 结论：默认 SQLite WAL，经 `jewel-store` 暴露仓储边界；时间使用 UTC `DateTime<Utc>`，序列化采用 RFC3339。
- 代价：SQLite 多进程写入能力有限，复杂查询需要保持迁移兼容；PostgreSQL 适配后续实现。
