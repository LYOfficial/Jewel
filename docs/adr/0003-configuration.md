# ADR 0003: Use jewel.toml with Environment Overrides

- 状态：已决定
- 背景：单二进制部署需要可读配置和容器环境变量覆盖。
- 选项：TOML + figment；YAML；自定义解析器。
- 结论：使用 `jewel.toml`，环境变量采用 `JEWEL__SECTION__KEY`；配置解析由 `figment` 负责。
- 代价：环境变量命名需保持稳定，复杂密钥材料仍使用专用 secret 输入。
