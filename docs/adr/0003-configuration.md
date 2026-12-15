# ADR 0003: Use jewel.toml with Environment Overrides

- 状态：已决定
- 背景：单二进制部署需要可读配置和容器环境变量覆盖。
- 选项：TOML + figment；YAML；自定义解析器。
- 结论：使用 `jewel.toml`，环境变量采用 `JEWEL__SECTION__KEY`；配置解析由 `figment` 负责。
- 实现：使用工作区的 `toml` 解析文件，Figment 合并显式允许的配置字段并反序列化。嵌套环境变量优先于旧版扁平变量，随后为文件与默认值。启动时固定配置，避免运行中修改进程环境。主密钥、实例令牌、旧 SSH 私钥路径及离线夹具选项独立传入。
- 恢复：v3 备份保存备份进程的有效配置，恢复后单独写为 `jewel.restored.toml`，由运维人员确认主机路径和监听地址后启用。
- 代价：环境变量命名需保持稳定，复杂密钥材料仍使用专用 secret 输入。
