<div align="center">

<img src="design/logo/jewel.svg" width="96" alt="Jewel">

# Jewel

**从一句话到上线,一个页面搞定。**
*From one sentence to production, in one browser tab.*

[![License: GPL v3](https://img.shields.io/badge/license-GPL--3.0--or--later-blue)](LICENSE)
![Status](https://img.shields.io/badge/status-early%20development-orange)
![Rust](https://img.shields.io/badge/core-Rust-dea584)

[中文](README.md) · [English](README.en.md) · [路线图](docs/ROADMAP.md)

</div>

Git 托管一套、Agent 工具一套、CI/CD 又一套?三套账号、三份配置、三处排错。
**Jewel 把它们合成一个**:一台服务器 + 一个浏览器。

> 🚧 **早期开发中**:产品设计与 UI 原型已完成,核心功能正按里程碑实现,
> 当前进度见 [docs/STATUS.md](docs/STATUS.md)。目前还不适合生产使用。

前端使用 Next.js、React、TypeScript 和 Tailwind CSS 构建，并在 Docker 构建阶段静态导出后嵌入 Rust 单二进制。首次访问启用 `JEWEL_API_TOKEN` 的实例时，在页面令牌弹层中输入访问令牌即可连接工作台。

## 它做什么

一句话下发任务 → Agent 在你的服务器上写代码 → 开 PR → 审校 Agent 检查,有问题打回返工
→ 合并 → 自动部署 → 健康检查失败自动回滚。全程在浏览器里看着它发生。

- **自托管、轻量**:Rust 单二进制,Docker Compose 一键部署
- **SSH 纳管服务器**:同一台机器既能当 Agent 工作机,也能当部署目标
- **模型密钥只留在平台端**:工作机上的 Agent 通过短期令牌访问,密钥不落盘
- **默认要人批准合并**:自动合并需管理员主动开启
- **能围观也能接管**:实时看 Agent 改了什么,随时暂停、手动改、再交还
