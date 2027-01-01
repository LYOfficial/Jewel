<div align="center">

<img src="design/logo/jewel.svg" width="96" alt="Jewel">

# Jewel

**从一句话到上线,一个页面搞定。**
*From one sentence to production, in one browser tab.*

[![License: GPL v3](https://img.shields.io/badge/license-GPL--3.0--or--later-blue)](LICENSE)
[![Beta](https://img.shields.io/badge/status-beta-orange)](https://github.com/LYOfficial/Jewel/releases)
![Rust](https://img.shields.io/badge/core-Rust-dea584)

[中文](README.md) · [English](README.en.md) · [路线图](docs/ROADMAP.md)

</div>

Git 托管一套、Agent 工具一套、CI/CD 又一套?三套账号、三份配置、三处排错。
**Jewel 把它们合成一个**:一台服务器 + 一个浏览器。

> **公开测试版**适合在隔离的 Linux 环境试用。可先完成建仓、提交、审校和合并，再按需配置工作机和模型。
> [下载与安装命令](https://github.com/LYOfficial/Jewel/releases) · [功能进度与生产验收缺口](docs/PROGRESS.md)

前端使用 Next.js、React、TypeScript 和 Tailwind CSS 构建，并在 Docker 构建阶段静态导出后嵌入 Rust 单二进制。

## 它做什么

一句话下发任务 → Agent 在你的服务器上写代码 → 开 PR → 审校 Agent 检查,有问题打回返工
→ 合并 → 自动部署 → 健康检查失败自动回滚。全程在浏览器里看着它发生。

- **自托管、轻量**:Rust 单二进制,Docker Compose 一键部署
- **接口文档**：运行 `jewel-server openapi` 可离线导出仓库、议题、审校及任务等接口的 [OpenAPI 3.1 规范](docs/API.md#openapi)，也可登录后下载
- **[事件回调](docs/API.md#repository-webhooks)**：超级管理员可在仓库设置中订阅代码推送、拉取请求、审校、运行和部署事件，发送签名测试通知并查看投递与重试记录
- **Git 托管**：支持 Smart HTTP 和[可选的 Git SSH](docs/OPERATIONS.md#git-over-ssh)，在个人设置管理[单仓库 Git 令牌](docs/OPERATIONS.md#personal-git-tokens)和 Ed25519 公钥
- **[群组任务](docs/API.md#native-agent-dispatch)** 规划角色分配编码和测试工作，两个角色在独立工作树并行执行。若一方只读结束且同伴已交付，主线可让前者在原额度内单独重跑一次。双方改动合并成功后才发布
- **[检查点留存](docs/OPERATIONS.md#save-an-encrypted-checkpoint)** 可选择一次运行的某个检查点，在浏览器中加密保存五个回放文件，用离线工具核对版本和解出文件。口令由使用者保管
- **仓库访问**：登录后可浏览本人及获授权的组织仓库，搜索公开和内部仓库的代码。网页按 Git 权限提供只读视图或分支编辑
- **首次提交**：建仓时可指定默认分支，在空仓库[直接新建文件并提交](docs/OPERATIONS.md#first-commit-in-the-browser)，支持一次创建多个文件；首次提交后默认分支受保护
- **在线编辑**：可在一次提交中[改名、移动和删除文本文件](docs/OPERATIONS.md#moving-and-deleting-files-in-the-browser)。提交前可撤销；分支更新后，删除须重新核对最新内容
- **手机续写**：编辑一个已有文本文件时可[保存草稿](docs/OPERATIONS.md#saving-one-file-for-later)。同一标签页和登录会话内，24 小时内回到原分支和文件，复核权限与版本后恢复
- **分支与标签**：可按名称筛选分支、[查找、创建和删除轻量或附注标签](docs/OPERATIONS.md#branches-and-tags)，复制对象编号，按文件或目录分页查看固定版本的提交历史
- **议题**：可按标题和状态查找议题，评论、关联同仓库拉取请求和任务，或[从议题创建任务](docs/OPERATIONS.md#issues-and-linked-work)。任务指令由你单独填写
- **普通拉取请求**：个人仓库所有者和超级管理员可[编辑、关闭或重开](docs/OPERATIONS.md#ordinary-pull-request-changes)。修改后须重新审批，旧审校记录仍可查看
- **审校**：可单独发表评论，或从冲突列表跳转到对应文件差异；普通拉取请求存在合并冲突时会暂停网页批准并合并操作
- **返工与排查**：在运行的「变更」页展开审校历史，查看每轮问题、修改建议和对应日志。受管部署失败或回滚后，超级管理员可在部署详情展开「部署排查」，[创建或找回排查运行](docs/OPERATIONS.md#investigate-a-failed-managed-deployment)。创建后需另行派发智能体
- **行内意见**：可在新增或删除的代码行上[标注问题级别并填写修改建议](docs/API.md#review-and-conflict-handling)，建议只作评论，不会自动改动代码或阻止合并
- **合并方式**：人工合并普通拉取请求时，可保留两个分支的历史、压缩为一次提交，或[逐个变基](docs/API.md#merge-methods)并保留原作者和提交说明
- **组织成员**：超级管理员可在管理页创建组织，按组织授予、调整或移除代码权限。组织所有者还可迁入仓库
- **仓库成员**：在[仓库设置](docs/OPERATIONS.md#repository-members)中按用户名授予单仓库只读、读写或管理员权限，移除时可查看仍会保留的权限
- **仓库可见性**：个人所有者和超级管理员可[切换私有、内部或公开](docs/OPERATIONS.md#repository-visibility)。内部和公开均允许本站所有登录成员读取和克隆代码
- **外部智能体**：超级管理员可签发[限时 Git 令牌](docs/OPERATIONS.md#external-agent-git-tokens)，允许读取一个仓库，只能推送到指定分支前缀
- **编辑器问答**：通过 [ACP v1](docs/ACP.md) 发送代码片段并追问，使用指定运行的共享模型额度。仅发送提供的文字与引用显示名，不自动读取文件或改动仓库
- **SSH 纳管服务器**:分别注册工作机与部署目标，核验主机指纹后再执行任务
- **工作机准备**：可保留 root SSH 纳管。人类超级管理员在服务器详情确认[安装作业环境并复测](docs/OPERATIONS.md#prepare-a-worker)，由平台补装 Bubblewrap 等缺失依赖，使用低权限账号验证沙箱和环境管道。Ubuntu 22.04 官方 Bubblewrap 0.6.1 缺少 [工作机必需的 `--size` 选项](docs/OPERATIONS.md#bubblewrap-compatibility)，可将控制端装在该系统，另用 Debian 12 工作机
- **节点续传**：通过 SSH 首次安装或更新节点时，若传输中断，先检查能力和主机指纹。再次确认后，平台会核对本次程序并复用匹配的完整分块。服务器卡片会显示实际复用字节数。首次安装不会覆盖已有文件
- **[批量更新](docs/OPERATIONS.md#rolling-worker-updates)** 人类超级管理员可选最多 8 台工作机，核对指纹、架构和版本，确认后逐台更新空闲节点。每台复测并核对摘要后才继续。遇到异常或离开页面会停止后续更新
- **[混合架构](docs/OPERATIONS.md#mixed-architecture-worker-pools)** 在同一控制端管理 x86_64 和 ARM64 工作机。离线工具核实两份原生安装包的 SHA-256、完整提交和程序架构，生成可供核对的节点文件与清单
- **工作流并发**：管理员可[限制每批工作流同时运行的作业数](docs/OPERATIONS.md#parallel-jobs-per-workflow)，为其他批次留出工作机容量。默认关闭
- **产物容量**：管理员可[限制每批工作流上传的产物总量](docs/OPERATIONS.md#artifact-quota-per-workflow)。首个分块按文件总长度预留，同批同机的相同内容只计一次。默认关闭
- **大文件下载**：超过 32 MiB 至 4 GiB 的产物可分块保存。支持文件保存选择器的安全浏览器可选[加密暂存下载进度](docs/OPERATIONS.md#save-a-large-job-artifact)，在同一登录会话和标签页内刷新后继续，最长 24 小时。恢复时重新检查权限，完整摘要匹配才会提交文件
- **查看用量**：启用任一限制后，超级管理员登录运行详情，展开作业并刷新“产物”，即可核对本批的并发数、含预留的产物字节数和相应上限
- **模型密钥只留在平台端**:工作机上的 Agent 通过短期令牌访问,密钥不落盘
- **[网关用量与费用](docs/OPERATIONS.md#historical-gateway-costs)** 主线支持按自然月查看用量，按当时费率估算已结算和预留金额。没有费率记录的请求单独计数。
- **默认要人批准合并**:自动合并需管理员主动开启
- **运行现场**:查看 Agent 的工具调用、日志、差异和检查点，支持暂停与恢复；同一工作区接管编辑仍在开发
- **迁入已有项目**:用单独授权的 PAT 从 GitHub 或 Gitee 一次性迁入分支、标签与讨论历史。[迁入范围和限制](docs/OPERATIONS.md#one-time-repository-imports)

## 本机快速开始

1. **新装 Linux amd64** 推荐在 [Releases](https://github.com/LYOfficial/Jewel/releases) 选择一个版本，照该版命令下载并安装 Docker ZIP。安装器会校验提交、ZIP、内部镜像归档和镜像 ID，默认只监听 `127.0.0.1:3000`。需 Docker 经典镜像存储、Compose v2、Git、Bash 和 Python 3.10+，详见[安装条件](docs/OPERATIONS.md#install-from-a-verified-archive)。
2. **其他环境** 可选 [Linux x86_64 或 ARM64 原生包](docs/OPERATIONS.md#linux-packages)，或在下方从源码构建。已有数据的实例请先[离线备份](docs/OPERATIONS.md#backup-and-restore)，单独保管主密钥。主线可用 `jewel verify-backup --input ./pre-upgrade --check-key` 在临时副本上[演练恢复](docs/OPERATIONS.md#verify-a-backup-before-upgrading)。新装命令不能用于升级。
3. **首次使用** 在本机或通过 SSH 转发访问工作台，登录后立即修改初始密码。在「仓库」创建私有仓库，打开「新建文件」并[首次提交](docs/OPERATIONS.md#first-commit-in-the-browser) `README.md`。后续修改在新分支提交并创建拉取请求。这个流程无需模型或外部账号。
4. **首次运行（主线）** 回到工作台，选择仓库并点击「检查运行条件」。按提示补齐默认分支、编码模型和普通工作机，再填写任务。创建后需在运行页单独派发。[操作说明](docs/OPERATIONS.md#prepare-your-first-agent-run)

### 安装耗时参考

[v0.1.0-beta.1](https://github.com/LYOfficial/Jewel/releases/tag/v0.1.0-beta.1) 的[三系统验收](https://github.com/LYOfficial/Jewel/actions/runs/52718786681)使用发布页同一份原始 ZIP。三套新系统均通过首次启动、重复安装保护、私有推送、备份跨卷恢复、16 步演示和清理。就绪以首次核实 `/readyz` 为准。

| 系统 | 从准备虚拟机到就绪 | 从加载本地归档到就绪 | 含演示和清理总计 |
|---|---:|---:|---:|
| Ubuntu 22.04 | 60.40 秒 | 8.69 秒 | 642 秒 |
| Ubuntu 24.04 | 54.27 秒 | 8.92 秒 | 664 秒 |
| Debian 12 | 47.55 秒 | 9.03 秒 | 744 秒 |

计时前已取得源码和 ZIP。准备时间包含源码导出、系统镜像下载校验、启动、传输和 Docker 安装。[临时宿主上的命令行验收](https://github.com/LYOfficial/Jewel/actions/runs/52718786681/job/163167550447)还验证了已有配置与另一空目录的重复安装拒绝。`main` 包含测试版发布后的迭代，安装已发布版本时请使用对应标签和摘要。

### 从源码构建

在已安装 Docker 和 Compose 插件的 Linux 上，从新的检出目录执行

```sh
docker compose build jewel
docker compose run --rm --no-deps --pull never jewel gen-master-key
```

把生成的密钥保存到本机 `.env` 的 `JEWEL_MASTER_KEY`，单独备份，再启动：

```sh
docker compose up -d --no-build --pull never --wait jewel
curl -fsS http://127.0.0.1:3000/readyz
docker compose exec jewel cat /data/bootstrap-admin.txt
```

在 [本机工作台](http://127.0.0.1:3000) 使用初始管理员账号登录并改密。完整演示使用独立的临时数据卷，默认自动选择空闲回环端口：

```sh
sh scripts/e2e-demo.sh
```

演示需要 Git、Python 3、curl、Linux `netem` 和支持特权测试容器的 Docker。使用脚本模型、本地 GitHub/Gitee 夹具与 Pebble，无需真实模型或第三方账号。详见[运维手册](docs/OPERATIONS.md)。
