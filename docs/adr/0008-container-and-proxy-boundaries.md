# ADR 0008 容器动作与代理路由边界

## 背景

部署服务器上的 Docker 权限接近 root，代理上游又可能成为 SSRF 入口。字符串命令和任意上游地址都不适合进入节点协议。

## 选项

- 允许 API 传入任意 Docker 命令和 URL，开发最快但权限边界不可审计。
- 在节点端提供类型化方法，并要求受管资源和显式确认。
- 把 Docker socket 挂给 Jewel 服务端，由服务端直接控制目标主机。

## 结论

采用第二项。`jewel-node` 只接受枚举化 Docker 方法，破坏性动作要求受管资源和精确确认。`jewel-proxy` 只接受已纳管服务器加端口的上游，域名默认受允许后缀限制，转发头由平台重写。Jewel 服务端不挂载 `docker.sock`。

## 代价

类型化接口覆盖速度慢于任意命令，但可以为每个动作写权限、审计和回归测试。Docker Engine、Compose 和 SSH 传输仍需后续适配器实现。

## 待确认

是否在 v1 选择 Docker Engine API 还是兼容 socket，等 M2/M3 真实节点 spike 后确认。
