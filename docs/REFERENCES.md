# 参考与实现边界

M1 的领域模型依据仓库内里程碑设计文档整理：身份、组织成员关系、仓库、Issue、Pull Request 和 Review 均为 `jewel-core` 的纯 Rust 类型；权限策略集中在 `allows`，供后续 API、SSH 与 Actions 层复用。

Git 侧仅实现可验证的安全基础：仓库路径约束、bare repository 初始化，以及不经过 shell 的 `git upload-pack` / `git receive-pack` 子进程接口。Smart HTTP、SSH 协议适配、持久化领域表和完整 Forge API 留给后续里程碑。

M11 扩展点以 `external_id` 和相关注释字段保留在模型中，当前不连接任何外部服务。
