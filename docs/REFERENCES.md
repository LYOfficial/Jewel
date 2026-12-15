# 参考与实现边界

M1 的领域模型依据仓库内里程碑设计文档整理：身份、组织成员关系、仓库、Issue、Pull Request 和 Review 均为 `jewel-core` 的纯 Rust 类型；权限策略集中在 `allows`，供后续 API、SSH 与 Actions 层复用。

Git 侧仅实现可验证的安全基础：仓库路径约束、bare repository 初始化，以及不经过 shell 的 `git upload-pack` / `git receive-pack` 子进程接口。Smart HTTP、SSH 协议适配、持久化领域表和完整 Forge API 留给后续里程碑。

M11 扩展点以 `external_id` 和相关注释字段保留在模型中，当前不连接任何外部服务。

## M8 · Harness（2026-12-15 核对）

- [Open Interpreter README](https://github.com/openinterpreter/openinterpreter) 将 Harness 与模型选择分开，列出 `/harness` 菜单和供应商目录生成脚本，项目采用 Apache-2.0。另见[发布说明](https://www.openinterpreter.com/zh/blog/open-interpreter)。
- [OpenAgents 的分析](https://github.com/OpenAgentsInc/openagents/blob/8f84d05896ef14edee491621bf977ee5315cc8ed/docs/teardowns/2026-07-18-open-interpreter-teardown.md) 是源码阅读。按其固定的 `a4da0fc3` 核对了 [Harness 枚举](https://github.com/openinterpreter/openinterpreter/blob/a4da0fc3cecef98f95264a9c66896ddb064dc377/codex-rs/tools/src/harness.rs)、[协议路由](https://github.com/openinterpreter/openinterpreter/blob/a4da0fc3cecef98f95264a9c66896ddb064dc377/codex-rs/core/src/harness/routing.rs)和[请求构建边界](https://github.com/openinterpreter/openinterpreter/blob/a4da0fc3cecef98f95264a9c66896ddb064dc377/codex-rs/core/src/harness/request.rs)。未运行该项目或验证其性能主张。
- Jewel 仅参考分层思路，独立编写 TOML、工具协议、提示、夹具和计分逻辑。设计取舍见 [ADR 0007](adr/0007-harness-adaptation.md)。

## M9 · 容器管理（2026-12-15 核对）

- [Dokploy](https://github.com/Dokploy/dokploy) 的容器、镜像、卷与监控功能用于对照交互范围；不推断其远端连接方式。
- [JewelDocker](https://github.com/LYOfficial/JewelDocker) 已归档，GitHub 标记 GPL-3.0。参考项目聚合、日志遮盖、复制诊断与 Docker 权限说明；不复用代码。实现边界见 [ADR 0008](adr/0008-container-and-proxy-boundaries.md)。
- [Docker Engine API v1.44](https://docs.docker.com/reference/api/engine/version/v1.44/) 对照容器日志分帧、状态、指标和镜像删除参数。演示使用官方 `docker:29-dind` 内置的 `dind` 初始化嵌套 cgroup v2。

## M10 · 代理与域名（2026-12-15 核对）

- [Nginx Proxy Manager](https://github.com/NginxProxyManager/nginx-proxy-manager) README 列出域名转发、重定向、404、证书、访问列表和审计。仅参考功能划分；不提供原始 nginx 配置或 Streams。
- `cargo info` 核对 [instant-acme 0.8.6](https://docs.rs/instant-acme/0.8.6/) 和 [rustls-acme 0.15.4](https://docs.rs/rustls-acme/0.15.4/) 的许可证及加密特性。引擎对比见 [ADR 0009](adr/0009-proxy-engine.md)。
- [Pebble](https://github.com/letsencrypt/pebble) 默认 HTTP-01 验证端口 5002，ACME 目录 `/dir`，测试签发根证书从管理接口 `/roots/0` 获取，每次重启会变化。测试 CA 不能加入生产信任库。
