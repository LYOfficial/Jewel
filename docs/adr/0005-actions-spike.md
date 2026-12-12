# ADR 0005: Keep the Actions Runner Spike Explicit

- 状态：待确认
- 背景：需在 Forgejo runner 协议、节点调用 act、自研最小执行器之间选择。
- 选项：兼容 runner 协议；节点执行 act；自研最小执行器。
- 结论：M0 只保留 `jewel-actions` 接口位，不假装已经选定或实现 runner 方案。M3 完成离线 spike 后更新本 ADR。
- 代价：M1/M2 可先实现不依赖具体 runner 的仓储和节点边界。
