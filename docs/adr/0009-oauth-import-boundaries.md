# ADR 0009 OAuth 与仓库迁入边界

## 背景

登录、迁入授权和 Git 数据抓取的风险不同。来源重定向、凭据进入 URL 或 Git 协议读取本地路径都会扩大 SSRF 和令牌泄露面。

## 选项

- 允许任意 Git URL，交给 Git 自己处理。
- 只允许 HTTPS 的 `github.com` 与 `gitee.com`，令牌通过临时凭据助手注入，克隆参数显式禁用本地和 ext 协议。
- 把第三方凭据长期存入数据库，便于持续同步。

## 结论

采用第二项。M11 v1 是一次性迁入，`jewel-core` 固化来源主机、仓库名和镜像克隆参数校验，`jewel-store` 预留可恢复的 ImportJob/ImportItem 表。真实 OAuth 授权和提供方 API 适配器另行实现，默认不开放注册。

## 代价

自建 GitHub Enterprise、跨主机重定向和持续同步不在 v1 范围。迁入任务需要额外的临时凭据生命周期管理。

## 待确认

GitHub OAuth App 与细粒度 PAT 的默认迁入方式，需要在真实提供方测试后最终确认。
