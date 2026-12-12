# ADR 0006：M2 节点边界与可验证核心

- 状态：已接受
- 日期：2026-12-12

## 决策

`jewel-ssh` 只暴露结构化服务器、host-key 指纹确认、相对路径校验、argv 命令和 sandbox 选择。命令不经过 shell 拼接，路径不得绝对化或穿越父目录。

`jewel-node` 使用一行一个 JSON 值的 NDJSON 编解码。部署计划以 `revision` 作为重试幂等键；调度只选择健康且未达到容量上限的节点，并按负载和节点 ID 稳定排序。

## 后果

这些规则可以脱离网络和容器运行时进行真实单测，并为后续 russh、daemon 和 Compose 适配器提供窄边界。网络客户端、sandbox 启动和 Compose 集成不属于本 ADR 的实现范围。
