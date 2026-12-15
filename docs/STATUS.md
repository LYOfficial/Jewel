# Jewel 状态

## 2026-12-15 M10 · 域名流量和代理链路

- **已实现**：按已加载的域名独立统计请求、5xx 和最近 256 次响应头延迟的 P95，展示上游最近成功探测的时间与往返延迟。管理界面三语显示，公开指标仅含全局总量。未改动的域名在热更新时保留统计。代理入站和复用的 SSH 链路开启 `TCP_NODELAY`。
- **测试结果与演示命令**：工作区构建、115 项 Rust 测试、Clippy、fmt、Ruff、22 项 Python 测试、Web 构建、类型检查、Prettier 和 1099 条三语词条通过。`python scripts/test-web-feedback.py` 覆盖 375px 三语域名统计；`scripts/test-agent-gateway.py` 验证未启用代理时的指标及存储故障恢复。`JEWEL_E2E_BENCH_PROXY=1 sh scripts/e2e-demo.sh` 增加热更新计数、部署机重启、502、自动恢复与统计重置断言。
- **未实现与已知问题**：统计仅在内存中，域名卸载、换代、上游变更或进程重启后重置。响应头延迟不包含后续下载。域名访问策略和部署后域名校验待实现。

## 2026-12-15 M7 / M10 · 应用代理端到端性能基线

- **已实现与演示命令**：`JEWEL_E2E_BENCH_PROXY=1 sh scripts/e2e-demo.sh` 可选直连、nginx、Jewel HTTP 和 HTTPS 对照。同一部署机内串行交错请求，每条路径先预热一次，检查状态及全量字节。直连与 nginx 走回环，Jewel 多走容器网络和 SSH。流量整形已撤销。
- **测试结果**：208 隔离 Compose，`ee5fedf` 服务端，nginx 1.30.9，16 步通过。每路 100 次 30 字节请求，中位数分别为 1.157 / 0.909 / 50.587 / 60.266 毫秒，吞吐 847 / 870 / 15 / 14 次每秒；每路 20 次 8 MiB 下载，中位数 6.928 / 29.526 / 29.517 / 39.855 毫秒，吞吐 1145 / 273 / 239 / 158 MiB/s。
- **持续集成**：`351c228` 的 GitHub CI `49532636997` 和 Compose `49532636897` 均通过。
- **未实现与已知问题**：本次小响应经代理中位延迟增加约 50–60 毫秒。结果为单轮串行读取，不代表并发上限；跨区多种交付策略的横向对照待实现。

## 2026-12-15 M2 / M6 · 服务器定时探测和状态历史

- **上线验证**：`ee5fedf` GitHub CI `49530812283`、Compose `49530812492` 和 208 独立验收均通过。双节点定时检查、故障恢复、57 个响应、13 条日志及 7 个检查点的明文检查通过。公网备份升级后自检七项通过，原登录可用；服务器详情三语实测间隔 300 秒，两次自动及一次手动探测均就绪，往返依次为 0.88、0.64、0.39 毫秒。
- **已实现**：首次探测成功、已核验指纹且有专用密钥的服务器默认每 300 秒探测。支持关闭或调整间隔，单机探测与安装互斥，后台最多四台并发。状态、最近成功快照、最近 96 次结果和审计同事务写入。管理者和操作员可在服务器详情查看延迟、可用磁盘及失败原因，三语独立翻译。
- **测试结果与演示命令**：工作区构建、114 项 Rust 测试、Clippy、fmt、Ruff、22 项 Python 测试、Web 构建、类型检查、Prettier、1095 条三语词条通过。存储测试覆盖到期筛选、过期结果拒绝、失败保留快照、审计回滚和历史上限。`python scripts/test-server-access.py` 在 375px Chrome 验证历史展开、三语失败反馈及授权边界。`scripts/test-web-feedback.py`、备份恢复和模型网关回归通过。`sh scripts/e2e-demo.sh` 加入双节点自动探测、节点不可执行及恢复检查。
- **未实现与已知问题**：旧文件密钥注册和从未成功探测的机器需手动探测；定时探测不安装或升级节点。历史按次数保留，长期指标归档与外部告警待实现。

## 2026-12-15 M0 / M7 · 服务端配置与可核验的备份配置快照

- **上线验证**：`1464f30` GitHub CI `49528230711`、Compose `49528230230`、双架构静态包 `49528230153` 均通过。208 隔离 Compose 16 步通过，含 18 次路由更新期间的 200 个 HTTPS 请求。公网停机备份并升级后，`jewel doctor` 七项通过，HTTPS `/readyz` 200、首页 200。
- **已实现**：服务、诊断、迁移和备份恢复共用同一份启动配置。支持 `jewel.toml`、显式 `JEWEL_CONFIG`、旧环境变量和高优先级 `JEWEL__SECTION__KEY`。v3 备份将有效的非密钥配置写入 SHA-256 清单；恢复时核验并单独保存，避免沿用原主机的监听和路径。Linux 包加入配置示例。
- **测试结果与演示命令**：工作区构建、113 项 Rust 测试、Clippy、fmt、Ruff、22 项 Python 测试通过。`uv run --no-project --python 3.12 scripts/test-backup.py` 验证优先级、错误配置、无主密钥和令牌残留、配置损坏拒绝、v1/v2/v3 恢复、Git 引用及运行回放。Git 双协议、OAuth、迁入和双协议模型网关的隔离脚本通过。
- **未实现与已知问题**：不热加载。快照为备份进程的有效配置，须使用和服务一致的环境与工作目录；恢复后需复核并启用，密钥文件和环境需另行保管。Windows 默认 Python 3.10 缺少 `tomllib`，请使用 3.11+；已显式指定子进程 UTF-8 解码。

## 2026-12-15 M7 · 登录限流与会话注销

- **上线验证**：`6f372ad` GitHub CI `49526041660`、Compose `49526041617` 与 208 隔离 Compose 16 步通过。公网停机备份后升级，容器健康，`jewel doctor` 七项通过，HTTPS 首页 200、`/readyz` 返回 `ready`。
- **已实现**：密码登录使用 60 秒滑动窗口，单账号 5 次、全局 60 次，失败与在途请求占用额度。Argon2 在独立线程限并发运行。签发时核对密码版本，改密撤销其他会话；浏览器退出时注销当前会话，网络中断时提示未能确认。浏览器跨源写入检查和安全响应头覆盖认证失败，三语提示同步更新。
- **测试结果与演示命令**：工作区构建、111 项 Rust 测试、Clippy、fmt、Ruff、109 个源码头、Web 导出、类型检查、Prettier（120 列）和 1079 个三语词条通过。`python scripts/test-oauth.py` 验证限流响应、首次登录注销、跨源拒绝；`python scripts/test-web-feedback.py`、`python scripts/test-server-access.py` 验证移动端退出只撤销当前会话、改密及多账号授权。
- **未实现与已知问题**：限流状态随服务重启清空，尚无通用接口限流。浏览器使用显式令牌，不签发会话 Cookie；注销请求未送达时仅能清除本地登录信息。

## 2026-12-15 M2 · 为不同架构选择节点程序

- **验收补记**：`5efef36` GitHub CI `49524256766`、Compose `49524257042` 成功。独立 Linux Compose 16 步通过，工作机与部署机均核实架构、摘要和禁止覆盖，18 次路由更新中 200 个 HTTPS 请求成功。
- **已实现**：在同一条已核验身份的 SSH 连接上读取 Linux 架构并安装。仅从程序目录的固定文件选择 x86_64 或 aarch64，检查 ELF 字长、字节序、机器类型和大小，记录目标架构与摘要。仅本机架构可回退到未带后缀的 `jewel-node`。
- **测试结果与演示命令**：工作区构建、110 项测试、Clippy、fmt、Ruff 通过，覆盖未知平台、额外输出、错误 ELF 及缺失目标程序。`sh scripts/e2e-demo.sh` 增加客户端不能指定架构及安装后架构核对。
- **未实现与已知问题**：第二种架构须由管理员提供同版本节点文件。尚未在混合架构服务器池上验证；自动升级和回滚待完成。

## 2026-12-15 M7 · Linux 原生静态打包与解包验收

- **已实现**：新增 x86_64、aarch64 原生构建工作流，重新构建 Web 后打包服务端、节点、部署示例、许可证、完整提交号及两份锁文件的 SPDX 清单，附 SHA-256。解包后检查架构、动态解释器、共享库、节点健康、智能体环境与离线恢复，全部通过才上传 Actions 产物。
- **测试结果与演示命令**：`81068f1` 在 Linux x86_64 用 Rust 1.100.1 显式启用 `+crt-static`，Syft 1.57.2 生成 SPDX 2.3 共 492 条包记录。`bash scripts/package-linux.sh x86_64-unknown-linux-musl` 对 15,795,948 字节压缩包及清单校验通过；两程序均为 static PIE，节点、运行库、主密钥、WAL、恢复、Git 引用和运行回放均通过。工作区构建、108 项测试、Clippy、fmt、Ruff、actionlint 通过。
- **验收补记**：`25f946d` CI `49523929552` 和 [双架构打包](https://github.com/LYOfficial/Jewel/actions/runs/49523929528) 通过。两台原生运行器均完成解包验收并上传制品，x86_64 为 17,017,539 字节，aarch64 为 16,549,804 字节。该提交的 Compose 被下一个提交取代。
- **未实现与已知问题**：初次直接指定 musl-gcc 为链接器产生了依赖动态解释器的文件，自检未通过。改为只给原生 C 依赖指定 musl-gcc，保留 Rust 默认链接器并强制静态运行库。工作流不自动发布 GitHub Release。

## 2026-12-15 M7 · 构建镜像与节点依赖更新

- **上线验证**：GitHub 已将四项更新标记为合入 `81068f1`，公开待合并请求为零。该提交的独立 Linux Compose 16 步通过，完成停机备份并升级公网服务；`jewel doctor` 七项均为 `ok`，HTTPS 首页 200、`/readyz` 为 `ready`。
- **已实现**：合入 Dependabot #19–22，Docker 构建使用 Node 26 和 Rust 1.100，网页 CI 对齐 Node 26。节点升级 nix 0.32，锁定 async-compression 0.4.54 和 compression-codecs 0.4.49。
- **测试结果与演示命令**：四项更新合并后的 `cargo build --workspace --locked`、108 项测试、Clippy、fmt、Compose 配置、actionlint 通过。Node 26.15.0 在新目录 `npm ci`、静态导出、类型及三语检查通过。Linux 上由暂存树 `a98cf9f` 执行 `docker build` 成功，镜像内 `jewel --version` 输出 `jewel 0.1.0`。
- **未实现与已知问题**：SSH 传递依赖仍使用 nix 0.31.4，锁文件保留两版。镜像构建成功不代表已完成部署验收。

## 2026-12-15 M0/M7 · 源码与依赖检查

- **验收补记**：`623f82b` 的 GitHub CI `49520672409`、Compose `49520672575`、四个 Dependabot 更新任务均成功。另在 Linux 上隔离运行 `sh scripts/e2e-demo.sh` 通过 16 步；两次自检各 7 项通过，18 次路由更新间 200 个 HTTPS 请求通过，55 个接口响应、13 条日志、7 个检查点及持久化文件均通过测试凭据检查。
- **已实现**：CI 增加 Python Ruff、源码许可证头和显式 TypeScript 类型检查；Rust 测试与 Clippy 强制使用锁文件。Dependabot 增加每周 Dockerfile 更新。补充贡献指南，明确自动生成文件范围和复验命令。
- **测试结果与演示命令**：`python scripts/check-headers.py` 检查 107 个源码文件；`ruff check agent scripts`、22 项 Python 测试、108 项 Rust 测试、Clippy、fmt、类型检查及 1075 条三语词条通过。Windows 首次构建因迁入回归占用可执行文件失败，待回归通过后重新构建成功。双协议网关及检查点回归通过，`npm outdated` 为空、`npm audit` 报告 0 项。公开依赖更新请求为空。
- **未实现与已知问题**：未认证接口无法读取仓库私有 Dependabot 告警；镜像检查及双架构静态发行待验收。

## 2026-12-15 M0/M7 · 安装和恢复自检

- **已实现**：`jewel doctor` 识别真实合并操作所需的 Git 2.38+，检查中断恢复标记、配置的监听地址、主密钥和 SQLite。新目录使用隔离临时库试迁移；已有库以只读事务检查运行表，并按每类首条密文核对主密钥。无效 HTTP 端口不再悄悄回落到 3000。
- **未实现与已知问题**：没有密文只能验证密钥格式；抽样不能替代完整备份校验。自检要求有效主密钥，直接 `serve` 仍允许在未启用密钥相关功能时启动。
- **测试结果与演示命令**：工作区构建、108 项 Rust 测试、Clippy、fmt 通过。`python scripts/test-backup.py` 已验证空目录无残留、错误端口、恢复标记、损坏库、缺失及错误格式密钥、在线和恢复后正确格式但内容错误的密钥、WAL、仓库与运行回放。`sh scripts/e2e-demo.sh` 在证书签发与服务重启后追加一次自检。

## 2026-12-15 M7 · Linux 服务与外部 HTTPS 入口

- **已实现**：提供非特权 `deploy/jewel.service`、Caddy 与 Nginx 示例，补充首次生成和单独保管主密钥、回环监听、HTTPS 和运维说明。外部入口不转发指标，允许 Git 大请求与事件流。
- **测试结果与演示命令**：Compose 合并配置校验通过。在 Linux 上用 Caddy 2.11.9、Nginx 1.30.9 校验配置；`JEWEL_IMAGE=jewel:web-5681c7b python3 scripts/test-front-proxies.py` 分别通过证书校验、就绪、指标隔离、3 MiB Git 分块推送、克隆和实时运行事件。systemd 257 对替换为临时可执行文件路径的单元执行 `systemd-analyze verify` 通过，该二进制的 `doctor` 四项通过。
- **未实现与已知问题**：未在宿主机启用 systemd 服务或替换现有公网反代。示例测试使用临时证书，未校验公网签发。启用内建应用入口时须避免与工作台外部反代争用监听地址。

## 2026-12-15 M5/M6 · 合并后重现审校差异

- **上线验证**：`2a92c9c` 的 GitHub CI `49517342468`、Compose `49517342525` 和独立 Linux Compose 16/16 通过。备份升级后已登录会话仍可查看原始双文件差异、有效批准及合并提交 `328a281f`，点击检查点定位到 `d7562c58`。公网工作台五次热刷新到显示测试仓库的测量上界分别为 337、302、385、319、311 毫秒，各一次汇总请求（138–181 毫秒）。工作机重新探测成功；请求日志显示路由模板与请求编号。
- **已实现**：合并事务保存源、目标和合并提交。已有记录按合并审计和同版本批准回填。合并后仍可重看原差异和有效批准，即使源分支已删除。按派发绑定和相邻的检查点、发布事件生成运行与检查点入口，使用登录会话读取指定快照。补齐三语合并事件、手机底部固定审校操作栏。
- **未实现与已知问题**：缺少审计或可核实版本的旧记录不能重建差异，网页明确提示。尚无行内评论或路径审批。Git 更新与数据库提交间的中断仍需对账。
- **测试结果与演示命令**：Rust 工作区构建、107 项测试、Clippy、fmt、Web 构建、类型检查及 1075 条三语词条通过。`python scripts/test-web-feedback.py` 在临时 SQLite、真实 bare Git 和 375px Chrome 验证三语操作栏、拒绝把手写正文当成派发记录、两次追加后按原检查点回放、刷新、批准合并及删除源分支后重看差异。`sh scripts/e2e-demo.sh` 新增返工后发布绑定和自动合并后版本断言。

## 2026-12-15 M7 · 结构化服务日志

- **已实现**：按字段白名单输出 JSON 日志。HTTP 响应含服务端生成的 `X-Request-ID`，认证失败也可通过该编号检索路由模板、状态码和响应头耗时。忽略成功的常规探活、指标与静态块请求。内建代理记录状态和耗时。
- **未实现与已知问题**：响应头耗时不包括流式传输，日志轮转由宿主机或容器运行时管理。外部反代需单独配置查询参数脱敏。
- **测试结果与演示命令**：`cargo build --workspace --locked`、107 项 Rust 测试、Clippy、fmt 和 `python scripts/test-oauth.py` 通过。实际请求验证回调、登录和 401 日志可关联，路径值、查询参数、认证头与测试密钥未写入。首次测试暴露 Windows 节点输出测试的固定 100 ms 等待不可靠，`f6f3a57` 改为在明确时限内验证实际首段输出和取消，重跑通过。

## 2026-12-15 M3 · 恢复旧版遗留作业

- **已实现**：调度器取消没有保存命令的历史排队作业；超过 120 秒且没有心跳的执行记录转失败，保留历史并在同一事务写入审计。正常心跳超时仍按重试额度处理。创建、领取和重试均拒绝空命令，网页显示三语原因。
- **未实现与已知问题**：没有执行记录时不能推断外部副作用，需人工核对；缺失命令的作业只能从工作流重建。
- **测试结果与演示命令**：Rust 构建、107 项测试、Clippy、fmt、Web 构建、类型检查、Prettier 和 1065 条三语词条通过。`cargo test -p jewel-store legacy_jobs_are_retired` 覆盖重启、受阻依赖、最近启动、过期重试、检出权限回收、指标及审计幂等性。
- **上线验证**：`5681c7b` 在独立 Compose 环境通过 16/16，备份升级后原登录仍有效。调度器取消两个空命令排队作业、将一个过期执行记录标为失败，新增三条恢复审计，`jewel_jobs_queued` 和 `jewel_jobs_running` 均为 0，已就绪服务器 1 台。

## 2026-12-15 M4/M6 · 真实工作机只读 Git 调用

- **已实现**：模型工具声明明确列出五种只读 Git 视图和单参数限制。兼容模型返回的完整固定写法（如 `status --short`），始终执行节点预定义参数。运行现场补齐工具名、检出、结束、等待审校、撤权和中断事件的三语显示。
- **已知问题与未实现**：真实私有仓库首次派发在检出后因 `status --short` 被拒绝而转人工，未生成提交。升级工作机后已解决。未开放任意 Git 参数或命令执行。
- **真实工作机复验**：通过网页重新派发单智能体任务，32 秒进入人工审校。只新增求和函数和测试两个文件；核对 bare Git 分支、五文件检查点及拉取请求。网关 8 次请求，输入 4734、输出 429 词元，与检查点用量一致。从精确提交导出两个文件，在独立断网只读容器执行 `python -B -m unittest -v test_arithmetic`，正数、负数、零 3 项通过。专用私有测试仓库通过网页人工审批流程合并，运行依次进入已批准、合并中和已合并。核对审计及 Git：合并提交 `328a281f` 的双亲是 `8bad0a3c` 和 `7de9d94c`，文件树与已测源提交均为 `d9996450`。此次未绑定部署目标，测试为独立验收，未使用自动合并池。
- **测试结果与演示命令**：`python -m pytest agent -q` 22 项通过，含临时 Git 仓库短状态、后续写入及越界参数拒绝。Rust 构建、106 项测试、Clippy、fmt、Web 构建、类型检查、Prettier 和 1061 条三语词条通过。

## 2026-12-15 M2/M3/M6 · 逐台服务器授权

- **已实现**：管理员创建真人账号、首次改密和个人命名空间保护。按账号独立设置管理、操作、工作机使用和本人仓库部署权限；只有超级管理员能指定管理者。成员首页、详情、模型、作业日志与产物按权限过滤。授权变更和审计同事务。派发、选机和发布前复核授权，撤权取消在途作业、停止智能体提交、撤销尚未合并的部署绑定。
- **测试结果**：本地 Rust 构建、106 项测试、Clippy、fmt、Web 构建、类型检查、Prettier、1044 条三语词条通过。真实 Chrome 375px、临时 SQLite 和 bare Git 覆盖首次改密、跨账号隔离、授权、撤权、部署绑定。存储回归覆盖重启、快速撤权后重授权、旧尝试失效及审计失败回滚。OAuth、迁入、Git 双协议、备份恢复、网页反馈及网关回归通过。
- **未实现与已知问题**：成员执行限个人仓库，暂无按团队和组织授权；权限不隔离 SSH 账号下的进程和网络。已经执行的部署继续对账，撤权不撤销已产生的外部影响。工作机与部署机仍为不同角色。
- **演示命令**：`cargo build --workspace --locked`、`python scripts/test-server-access.py`（需 Chrome、Playwright、OpenSSL 和 Git），或「管理 → 添加成员」「服务器 → 服务器权限」。
- **上线验证**：`742b124` 常规 CI 和独立远端 Compose 16/16 通过，GitHub 上对应 Compose 运行被后续提交取消。升级后 HTTPS 就绪检查正常，原登录有效，服务器权限页和成员列表接口均可用。

## 2026-12-15 M2/M8 · 节点自带智能体运行代码

- **已实现**：`jewel-node` 编译时打包智能体源码和 Harness 档案，每个 SSH 通道使用独立临时目录，由 `python3 -I -S -B` 启动。`node.info.agent_runtime` 实测导入，网页显示结果。评测开始前核查节点，失败时报告连接、运行环境、转发、启动、超时或用量核对阶段，历史零请求报告给出排查提示。
- **测试结果**：本地 Rust 构建、工作区测试、Clippy、fmt、Web 构建、类型检查、Prettier、1015 条三语词条通过。移除演示机预装包，新增系统未安装智能体及内置运行环境就绪断言。
- **上线验证**：`bb55148` 常规 CI、Compose 和独立远端 16/16 通过。升级实际工作机后 `node.info.agent_runtime=true`。真实模型使用 `jewel-native@1` 单轮 8/8、97 分，22 次请求，输入 9602、输出 486 词元，耗时 56.7 秒，1 次编辑失败后恢复，0 次解析失败。仅代表此次固定样本。
- **未实现与已知问题**：工作机仍需 Python 3.11+，执行仓库任务还需 Git；老节点须手工升级。能力探测不检查真实模型或 SSH 转发，临时目录正常退出时清理。
- **演示命令**：`sh scripts/e2e-demo.sh`；网页「服务器 → 探测能力 → 智能体运行环境」。

## 2026-12-15 M2/M6 · SSH 个人密钥库

- **已实现**：选择私钥登录后立即显示选框，可导入带口令的私钥或生成 Ed25519 密钥对，保存后自动选中。个人设置提供公钥复制、指纹和移除入口；明确区分 Git SSH 与服务器登录。私钥按用户和密钥编号加密，访问与移除仅限本人，写入、使用和删除均审计。服务器后续连接使用独立专用密钥。
- **测试结果**：Rust 构建、104 项原测试和新增密钥隔离及密文调换测试、Clippy、fmt、Web 构建、类型检查和 1005 条三语词条通过。本机 Chrome 实测指纹读取前出现选框、生成后选中、个人设置移除。`49f581c` 常规 CI 和 Compose 验收均成功。
- **上线验证**：`fadb09a` 的 GitHub CI 与 Compose 均通过，另一次远端隔离演示 16/16 通过；HTTPS 页面实测切换私钥登录立即显示选择框、导入和生成入口。
- **未实现与已知问题**：新生成的公钥需要先由用户安装到目标账号；移除库中私钥不撤销远端公钥。服务器授权与专用密钥轮换待完善。
- **演示命令**：`python scripts/test-web-feedback.py`；`sh scripts/e2e-demo.sh`。网页进入「服务器 → 添加服务器 → 私钥登录」。

## 2026-12-15 M6 · 操作反馈随界面切换语言

- **已实现**：登录与 OAuth 回调、表单、仓库与运行详情、SSH、模型、评测、迁入、容器和域名管理保存错误对象或消息键，显示时使用当前语言。操作完成提示也随语言变化。
- **测试结果**：本机 Chrome 使用临时实例验证英文 OAuth 取消回调、切换繁体、等待请求时改语言、冲突与成功提示三语切换。域名操作使用接口夹具，两个操作只发出两次写请求；另通过 16 条页面路径、375/987/1507px、SSH 两种表单及挂起首屏请求的导航回归。Web 构建、类型检查、987 条词条检查通过。
- **未实现与已知问题**：未知服务端诊断和原始日志保留原文；浏览器用例不覆盖真实第三方授权。
- **演示命令**：安装 Chrome、Python Playwright、Git、OpenSSL 后执行 `cargo build --workspace --locked`、`python scripts/test-web-feedback.py`。

## 2026-12-15 M2 · 保留节点探测结果

- **已实现**：探测可用并行度、系统内存、节点目录可用空间，执行最小 Bubblewrap、用户命名空间与 systemd 用户会话检查。最近成功的能力、链路、时间与就绪状态、审计同事务写入，服务器卡片刷新或离线后仍可查看，未知值显示为横线。
- **测试结果**：本机 Rust 构建、104 项测试、Clippy、fmt、备份恢复、Web 构建、类型检查、987 条三语词条通过。测试覆盖旧节点字段缺省、存储重开、审计失败回滚；Chrome 375px 使用临时 SQLite 夹具验证离线刷新、三语资源显示与排版。
- **端到端验证**：`43ced10` 远端隔离 Compose 16/16 通过。两台 Linux 节点均返回资源值与隔离能力检查结果，安装返回的探测快照与随后读取的首页数据一致。
- **未实现与已知问题**：尚无定时探测和历史趋势；系统内存并非容器配额。隔离能力探测不代表作业已在沙箱中执行。
- **演示命令**：`sh scripts/e2e-demo.sh`；网页进入「服务器 → 探测能力」，刷新后展开详情。

## 2026-12-15 M2 · 安装节点程序

- **已实现**：超级管理员可在已核对身份的服务器卡片确认安装。经 SSH 上传随附的 Linux 程序，校验 SHA-256 和健康响应，以当前用户发布到 `~/.jewel/bin/jewel-node`，拒绝覆盖，记录安装审计并自动探测。三语卡片展示版本、工具与链路测量。
- **测试结果**：本机 Rust 构建、102 项测试、Clippy、fmt，Web 构建、类型检查及三语 982 条词条检查通过。375px Chrome 在接口夹具下验证取消、确认、冲突提示切换语言和探测结果排版。
- **部署结果**：`ea0f9ee` 隔离 Compose 16/16 通过。工作机密码、部署机加密私钥、错误凭据拒绝、专用密钥重连、非 root 安装、摘要与拒绝覆盖均通过。演示指标记录两台就绪节点、两次部署一次成功、28 次网关请求。33100 备份升级后 `/readyz` 返回 200，`jewel_up 1`。
- **未实现与已知问题**：当前仅随附与服务端同架构的程序，不自动升级已有程序，不安装 Git 或 Python 运行环境。中断后可先探测再决定是否重试。
- **演示命令**：`sh scripts/e2e-demo.sh` 第 3 步；或在「服务器」中添加兼容的 Linux 主机，点击「安装 jewel-node 并探测」。

## 2026-12-15 M7 · 网关、队列与可用性指标

- **已实现**：Prometheus 输出运行与作业队列、执行中作业数、已结束部署成功率、服务器就绪占比、网关请求量与对账用量、供应商响应头耗时直方图。`/readyz` 在两秒内读取运行表，失败返回 503；`/healthz` 单独报告存活。
- **测试结果**：本机临时 SQLite、Rust 服务和真实 Python 智能体配合两种协议的 HTTP 夹具，验证队列、直方图、输入输出用量、空分母和存储故障恢复。临时改名运行表时就绪和指标都返回 503，存活仍正常。已在 Compose 增加成功与回滚各一次、两台就绪节点的断言。
- **未实现与已知问题**：就绪占比基于最近记录，直方图不跨进程保存；未做长时间大实例采集开销测试。网关用量含尚待对账的预留值。
- **演示命令**：`uv run --no-project --python 3.12 scripts/test-agent-gateway.py`、`curl http://127.0.0.1:3000/metrics`。

## 2026-12-15 M6 · 首页条件刷新

- **已实现**：仅无查询参数的 `/` 按内嵌 HTML 的 SHA-256 生成弱 ETag，浏览器每次校验，命中时只返回 304。带查询参数、OAuth 回调和账号数据不落入首页缓存。浏览器默认图标请求直接返回 Logo。
- **测试结果**：`scripts/test-oauth.py` 验证 gzip、304、旧标签升级、回调与账号数据不缓存；本机 Chrome 仓库页热刷新 63 ms，仅一次 bootstrap，静态资源传输 0 字节，挂起请求期间导航及会话过期通过。Rust 构建、102 项测试、Clippy、fmt 通过。
- **公网复测**：`735e9f9` 隔离 Compose 16/16 通过后备份升级。已登录仓库页连续五次观察到列表的时间上界为 368/602/240/240/240 ms，均仅一次 bootstrap，静态资源传输 0 字节；首次换版 HTML 传输 4846 字节，后四次各 300 字节。
- **未实现与已知问题**：仍需一次 HTML 网络校验；首次访问、强制刷新和版本变更需下载页面。公网延迟受网络影响。
- **演示命令**：`cargo build --workspace --locked` 后运行 `python scripts/test-oauth.py`，或在浏览器网络面板保留缓存刷新 `/#/repos`。

## 2026-12-15 M1 · Smart HTTP 大包与压缩

- **已实现**：Git RPC 独立于普通 API 的 2 MiB 限额，推送上限 1 GiB、协商请求上限 64 MiB。按块解压 gzip，校验完整请求后从匿名临时文件交给系统 Git，输出使用有界队列和背压。限制并发，断开与超时终止子进程。工作机只读检出共用实现。
- **未实现与已知问题**：大推送需要数据卷暂存空间；未做按用户的磁盘配额。引用发现仍缓冲引用列表。未做 1 GiB 边界实测。
- **测试结果**：真实 Git 客户端分块 HTTP 推送 3 MiB 随机文件并逐字节核对 fetch；gzip 协议 v2、错误编码、截断压缩包、解压超限和损坏尾部不删引用验证通过。SSH 克隆、分支保护、公钥撤销及内部引用隐藏通过。
- **演示命令**：`cargo build --workspace --locked` 后运行 `python scripts/test-git-ssh.py`。

## 2026-12-15 M6/M7 · 公网三语升级与实测

- **已实现与测试结果**：`0eb88e0` 隔离 Linux Compose `E2E demo passed (16/16)`，明文检查覆盖 55 个响应、13 条日志、7 个检查点。33100 停机备份、升级后健康；浏览器确认登录、3 个仓库、模型、SSH 登录方式、个人公钥、第三方登录和迁入页。三语往返未增加接口请求。
- **性能**：Linux 4 CPU/2 GiB 回环单轮，代理开/关启动 121.7/127.8 ms，空闲 RSS 20.06/18.89 MB；克隆 100/100，p95 1708.5 ms；排队 20/20，p95 120.3 ms；一万条事件 JSON 65.3 ms、SSE 225 ms，顺序与内容一致。
- **未实现与已知问题**：公网仓库页三次热刷新观测到列表的时间上界为 243/390/5846 ms，均只有一次 bootstrap，哈希资源传输 0 字节；慢样本 HTML 在 5791 ms 收完，bootstrap 在 1501 ms 已结束。公网仍为 HTTP，SSH 登录凭据需经 HTTPS 或本地安全上下文提交。
- **演示命令**：`sh scripts/e2e-demo.sh`、`python3 scripts/bench-forge.py`；浏览器打开 `/#/repos`，刷新检查导航和资源计时。

## 2026-12-15 M6 · 简体中文、繁體中文和 English

- **已实现**：登录、首次改密与应用顶栏均可切换语言。三个独立词库覆盖导航、表单、运行状态、迁入进度、常见错误和各管理面板。浏览器记忆选择并同步其他标签页。业务标识、用户内容、仓库路径和原始日志保持原值。
- **测试结果**：三语 968 个词条的键与占位符检查通过，已加入 CI。Chrome 隔离实例检查 16 条路径、375/987/1507px、语言保存、仓库可见性、运行检查点选项卡、SSH 两种登录与敏感输入清除；本机仓库列表热刷新 62 ms，一次 bootstrap。Web 构建、类型检查、Rust 构建、102 项测试、Clippy、fmt 通过。
- **未实现与已知问题**：语言偏好尚未同步至其他设备。未知后端诊断及第三方错误保留原文；静态导出默认简体中文，浏览器启动后恢复语言。
- **演示命令**：`npm --prefix web run check:locales`；`cargo run -p jewel-server -- serve`，登录后在右上角切换语言，刷新 `/#/repos` 验证选择保留。

## 2026-12-15 M6 · 刷新首屏

- **已实现**：静态 HTML 直接输出导航和加载骨架，解析 HTML 时并行请求已认证的 `GET /api/v1/bootstrap`，复用中间件身份、并发读取列表。静态内容 gzip 压缩，带哈希的 JS/CSS 长期缓存，账号数据不缓存。
- **测试结果**：本机 Chrome 隔离实例仓库列表热刷新单次 47 ms，一次数据请求，全部哈希资源传输 0 字节；挂起请求后仍可切换导航，401 回到登录。通过 Web 构建、类型检查、Rust 构建、Clippy、格式检查。
- **未实现与已知问题**：未做大实例分区分页；列表仍在一次请求内汇总，公网耗时取决于链路和数据量。
- **演示命令**：`cargo run -p jewel-server -- serve`，登录后刷新 `/#/repos`，在网络面板检查 `bootstrap` 和静态资源缓存。

## 2026-12-15 M7 · SQLite 回环压测

- **已实现**：空数据目录启动、空闲 RSS、100 个并发 Git HTTP 克隆与内容核对、20 个并发创建及排队、一万条真实事件 JSON 和 SSE 回放逐项比对。
- **测试结果**：`82fa715` Linux 容器（4 CPU 限额、2 GiB、临时内存盘、断网、单轮）代理开/关启动 143.3/127.8 ms，空闲 RSS 18.38/17.91 MB。256 KiB 克隆 100/100，p95 1660.6 ms；排队 20/20，p95 78.6 ms；回放 JSON 154.4 ms、SSE 228.7 ms，内容与顺序一致。
- **未实现与已知问题**：不含模型执行、外部网络和物理磁盘延迟；尚未比较 PostgreSQL，单轮数据仅为基线。
- **演示命令**：Linux 上 `cargo build --release --locked -p jewel-server` 后 `python3 scripts/bench-forge.py`。

## 2026-12-15 M7 · 全流程回归与明文检查

- **已实现**：独立 Compose 验收工作流、临时演示环境已知密钥检查，覆盖服务日志、SQLite/WAL、工作机与部署机临时状态及 Docker 登录残留。
- **测试结果**：`956c343` 的 Web、Agent、Rust CI 均通过；该版本加扫描脚本在 Linux 单轮输出 `No plaintext demo keys: 54 API responses, 13 log rows, 7 checkpoints`、`E2E demo passed (16/16)`。
- **未实现与已知问题**：只覆盖已知夹具值及部分私钥格式；新工作流仍待 GitHub 托管环境验证。尚未测试真实镜像仓库凭据。
- **演示命令**：`JEWEL_HTTP_BIND=127.0.0.1:33134 JEWEL_E2E_URL=http://127.0.0.1:33134 sh scripts/e2e-demo.sh`。

## 2026-12-15 M1 · Git SSH 与分支保护

- **已实现**：可选 Git SSH 监听，个人 Ed25519 公钥登记、移除与审计，仓库克隆窗口显示地址及主机指纹。SSH 和 Smart HTTP 对人类账号按仓库归属、组织角色、可见性授权；允许首次推送初始化，之后保护默认分支和 `main`，隐藏内部引用。网页编辑也检查自定义默认分支。
- **未实现**：个人访问令牌、全 API 逐仓权限与 webhook。**已知问题**：SSH 仅接受 Ed25519，每个连接一个 Git 命令；移除公钥不打断已启动的传输。HTTP 仍有限制请求体大小的全局中间件。
- **测试结果**：工作区 build、102 项测试、Clippy、fmt 通过。原生 OpenSSH 与 Git 客户端实测未知、重复和撤销公钥、重启、3 MiB 随机内容 SSH 推送、两种协议克隆与主题分支推送、隐藏引用、强推拒绝与 `trunk` 在线编辑保护。Chromium 在 375/987/1507px 验证地址、指纹、输入检查、公钥登记、重载和移除。Web 构建、类型检查、Prettier 和 npm 审计通过。
- **演示命令**：`cargo build --workspace --locked` 后执行 `python scripts/test-git-ssh.py`，配置见[运维手册](OPERATIONS.md#git-over-ssh)。

## 2026-12-15 M7 · 首次完整 16 项验收

- **已实现与测试结果**：`82fa715` 在隔离 Linux Compose 单轮输出 `E2E demo passed (16/16)`。第 15 项对两家离线供应商保留签名和 SHA，验证迁入恢复及无调度副作用；第 16 项在 18 次路由变更中通过 200 次 HTTPS 请求。33100 已备份升级至该版本，`/readyz` 返回 `ready`，原登录、3 个仓库、模型、管理和六步迁入页经浏览器确认。`82fa715` 与 `91b309e` 的 GitHub Actions 均成功。
- **未实现与已知问题**：演示使用脚本模型、供应商夹具与 Pebble；尚未验证真实第三方应用回调和真实模型全程派发。公网测试实例仍使用 HTTP。
- **演示命令**：`JEWEL_HTTP_BIND=127.0.0.1:33134 JEWEL_E2E_URL=http://127.0.0.1:33134 sh scripts/e2e-demo.sh`。

## 2026-12-15 M7 · 停机备份、恢复与升级预检

- **已实现**：服务、迁移、备份和恢复共用数据目录互斥锁。备份以 SQLite `VACUUM INTO` 纳入已提交 WAL，保留 bare Git、内部引用与空仓库。v2 清单记录 SHA-256，恢复到空目录并校验数据库、外键和 Git 连通性，激活中断时阻止启动。`migrate` 先在临时副本执行升级。
- **未实现**：跨节点产物和部署日志备份、在线快照。**已知问题**：v1 清单无摘要，外部写入者需另行停止；主密钥、SSH 密钥与环境配置需分别保管。
- **测试结果**：工作区 build、101 项测试、Clippy、fmt、OAuth 与双协议 Gateway 通过。临时实例强制结束后完整备份、删除测试数据、拒绝损坏的 SQLite 与 Git 文件、恢复后重启与 Run 历史逐条核对通过。验证活动实例拒绝备份、非空目录拒绝恢复，备份不含初始密码文件、主密钥或自动化令牌。
- **演示命令**：`cargo build --workspace --locked` 后执行 `python scripts/test-backup.py`，见[备份和升级](OPERATIONS.md#backup-and-restore)。

## 2026-12-15 M11 · 一次性迁入和历史归属

- **已实现**：GitHub/Gitee PAT 发现、组织诊断、只读复制确认、目标与重名预览、私有迁入、队列与取消、分页恢复、Git 分支和标签校验、历史 PR/Issue 与讨论归档、动态归属及未迁移项报告。第 15 项已接入 Compose 演示；用同一镜像的二进制在断网容器内执行破坏性重启测试。
- **未实现**：OAuth 仓库升级授权、Gitee 令牌刷新、头像缓存、标签与里程碑、失败项单独重试及多仓并行。**已知问题**：真实组织策略未实测，Gitee 不含独立审阅状态；仅统计迁入时默认分支，LFS 对象不迁移。私有是目标可见性设置，实例内尚缺完整的逐仓权限隔离。
- **测试结果**：Rust 工作区构建、101 项测试、Clippy、fmt、双协议 Gateway、OAuth、Web 类型、Prettier 和构建通过，npm 审计 0。离线 TLS 和 Smart HTTP 测试核对四个仓库的分支、注解标签、签名、合并历史、原编号、OAuth 绑定前后归属、403/429、强停恢复、幂等、无调度副作用及明文检查。Chromium 验证六步向导、取消、SSE、重载、归档与 375/987/1507px。
- **演示命令**：`cargo build --workspace --locked` 后执行 `python scripts/test-import.py`。网页 **仓库 → 迁入仓库**，见[运维说明](OPERATIONS.md#one-time-repository-imports)。

## 2026-12-15 M11 · 已关联账号的 GitHub/Gitee 登录

- **已实现**：管理员配置与凭据加密、登录与绑定分离、原标签页和会话绑定、单次 state、S256、稳定 ID、已验证邮箱与 GitHub noreply 别名、解绑和审计。旧的自报身份接口已移除，旧数据不授予登录权限。
- **未实现**：开放注册、头像缓存、迁入授权、仓库发现与历史迁入。**已知问题**：待完成授权仅在单进程内保存，重启需重新发起；Gitee 未明确验证的邮箱不归属。尚未使用真实 OAuth 应用实测。
- **测试结果**：构建、Rust 101 项测试、Clippy、fmt、Gateway、Web 类型和构建通过，npm 审计 0。离线 TLS 夹具验证两家提供方的 PKCE、会话、同名异 ID、轮换、解绑、SQLite/WAL 和日志明文检查。Chromium 实测配置、关联、登录、解绑、停用及 375/987/1507px 布局。
- **演示命令**：`cargo build --workspace --locked` 后执行 `python scripts/test-oauth.py`（需 OpenSSL）。网页 `#/admin`、`#/settings`、`#/login`，见[运维说明](OPERATIONS.md#github-and-gitee-sign-in)。

## 2026-12-15 受管域名、SSH 上游和 HTTPS

- **复验**：200 次 HTTPS 长连接请求跨 18 次路由更新通过。Chromium 实测审批、证书字段、签发与到期、启停、刷新、重复拒绝、删除及三种宽度。`69265c9` CI 成功；33100 备份升级后 `/readyz` 正常，原登录、模型与域名关闭引导可用。

- **已实现**：独立的可选 HTTP/HTTPS 监听、域名后缀与地址核对、部署声明和管理员审批、SSH 回环上游、热更新、Web 域名管理、自定义 PEM、ACME HTTP-01、加密持久化与续期退避。同仓同配置成功发布继承审批；跨仓或配置变更须先删除审批。
- **未实现**：DNS-01、细分权限、路径与访问策略、域名验证触发回滚、请求速率和指标、整机性能验收。第 15 步 OAuth 迁入尚缺。**已知问题**：每台部署机仅最后一次成功发布可供审批，DNS 仅在审批时检查，端口占用依赖部署机可信。模拟 CA 不代表公网签发。
- **测试结果**：Rust 工作区构建、101 项测试、Clippy、格式检查、Web 类型与构建、双协议 Gateway 通过；数据库验证续期边界、失败保留旧证书、停用丢弃过期结果、连续发布和跨仓隔离。隔离 Compose 已实测第 1–14、16 步，包括 Pebble 签发、HTTP/1.1、HTTP/2、WebSocket、SSE、转发头、请求体限制、部署机监听核对及重启恢复。
- **演示命令**：`sh scripts/e2e-demo.sh`、`cargo test -p jewel-store release_requires_publication`。配置见[运维文档](OPERATIONS.md#application-domains)，管理界面 `#/servers/proxy`。

## 2026-12-15 Compose 部署前回环检查

- **已实现**：受管与手动生成的 Compose 计划均要求目标节点声明 `compose_preflight=1`。节点在首个步骤前展开配置及全部 profile，拒绝隐式或非回环发布、主机网络与无效配置。检查通过后从内存向 CLI 传递同一份配置。预检失败记录 `preflight`，不执行部署或回滚脚本。
- **未实现**：自动生成 override、部署后主机监听审计、域名转发与签发。**已知问题**：部署机的项目目录及脚本必须可信；预检仅覆盖直接生成的 Compose 动作，展开配置合计上限 2 MiB。
- **测试结果**：工作区构建、101 项 Rust 测试、Clippy 和格式检查通过。隔离 Compose 第 1–14 步全量通过（含群组失败路径）。经真实 SSH 和 Compose 5.8.1 验证省略地址、变量展开、可选 profile、主机网络、合并 override 五种拒绝场景，均无步骤执行；预检后删除原配置，仍以已检查快照启动预期容器。`1c1d414`、`a69fcdc`、`4eff9d3` 的公开 CI 均通过。
- **演示命令**：`cargo test -p jewel-node compose::tests`、`sh scripts/e2e-demo.sh`。部署要求见 [运维文档](OPERATIONS.md#compose-deployment-preflight)。

## 2026-12-15 代理引擎对比实验

- **已实现**：对照进程内 Rust、Caddy 和 nginx 的回环 HTTP 转发；选型及可复核的测试条件见 [ADR 0009](adr/0009-proxy-engine.md)。
- **未实现**：产品监听、SSH 上游、证书签发与域名页面。**已知问题**：并发客户端与共享机器带来波动，未测完整 Jewel 的 TLS 和 SSH 增量。
- **测试结果**：每种路径 3 × 4000 次，无错误。Rust 实验空闲 492 KiB，p50 比直连增加 0.355 ms，nginx 增加 0.597 ms，Caddy 增加 2.113 ms。
- **演示命令**：`cargo info instant-acme`、`cargo info rustls-acme` 核对选型；临时性能实验未作为产品端到端验收。

## 2026-12-15 群组失败路径端到端验收

- **已实现**：第 11 步追加两个独立 Run。两个 worktree 同时新增内容不同的 `contract.py`，以及 tester 只报告不提交修改；两种情况均核对父子状态、事件、Git 引用和工作区清理。
- **未实现**：冲突后仅重试一个子任务。**已知问题**：当前需人工处理整个群组。
- **测试结果**：隔离 Compose 经真实 SSH 与 Git 跑通成功、冲突、空补丁三条路径。后两者均进入 `NeedsHuman`，无业务分支或 checkpoint，只有冲突场景报告 `contract.py`。本机群组测试 2 项通过。公网已升级到 `1c1d414`，健康检查、模型和服务器页面通过。
- **演示命令**：`python -m pytest agent/tests/test_group.py -q`、`sh scripts/e2e-demo.sh`。

## 2026-12-15 部署机容器与镜像管理

- **已实现**：SSH 节点通过本地 Engine API 读取容器、镜像、卷和网络；按仓库分组容器。日志遮盖、指标轮询、诊断复制、环境变量名、受管容器启停与重启、镜像清理预览和二次确认已接通。保护使用中、显式钉住、在途和最近成功部署版本。服务器纳管、探测和手动部署写入也要求已改密超级管理员会话。
- **未实现**：镜像仓库凭据和 digest 拉取、Compose 管理、细分成员授权、受限终端、指标历史、跨资源聚合及主机监听审计。总纲 15、16 项待完成。
- **已知问题**：本阶段仅支持可信管理员和部署机；标签由该主机的 Docker 管理员控制。演示以已发布 Git 版本在独立 Engine 创建测试容器，生产发布尚未自动生成带标签的镜像。公网 33100 无就绪节点，节点操作在隔离环境验证。
- **测试结果**：Rust 工作区 build、test（98 项）、Clippy、fmt，Python 21 项、双协议 Gateway、Web typecheck/build 与 npm audit（0 项）通过。隔离 Compose 使用真实 Docker Engine 和独立 socket，记录到内存 17,793,024 字节，重启后 `/healthz` 正常。拒绝非受管删除、过期清单与错误确认，回收 1 个旧镜像并保留回滚版本。弱网从 524288 字节续传、503 回滚、96 次适配试验和断线对账通过。
- **浏览器实测**：隔离 Chromium 在 375、987、1507px 验证六个页签、非受管只读、日志与环境遮盖、指标、确认重启、预览及回收、钉住镜像保留，无页面异常。
- **演示命令**：`cargo test -p jewel-node engine::tests`；Linux Docker 环境运行 `sh scripts/e2e-demo.sh`。网页「服务器」→ 就绪部署机 →「容器与镜像」。升级要求见 [运维文档](OPERATIONS.md#deployment-node-containers)。

## 2026-12-15 模型预适配与运行健康度

- **已实现**：新增模型后可选择适配方案；管理员确认单价和预算后，工作机按候选档案运行 8 个文件夹具。按题核对用量、校验评分，保留进度与取消结果，只有达标档案用于新 Run。模型页提供手动切换、历史报告、健康度与复测提示。原配置检查保留为历史记录。
- **未实现**：视觉、推理、流式和并行调用等专项能力探测；规划和审校的独立档案覆盖。总纲第 14–16 项仍待完成。
- **已知问题**：评测需升级工作机和 Python 包并占用一个槽。费用按填写单价估算，已发出的请求可能计费；600 秒内未跑完不选型。公网 33100 目前没有就绪工作机。真实模型仅验证了单次连接及指定工具调用。
- **测试结果**：工作区 build、test（97 项）、Clippy、fmt，Python 21 项，双协议 Gateway、Web typecheck/build、npm audit（0 告警）通过。隔离 Compose 脚本化供应商完成 96 次试验、120 次请求（输入 2760 / 输出 1680 token），`jewel-native@1` 得 97 分。新 Run 记录 1 次、3 步，旧 Run 仍用 `minimal@1`；弱网续传、503 回滚、断线与租约回归通过。`6f0b4f9` 的公开 CI 通过，未见开放的依赖 PR。
- **浏览器实测**：隔离 Chromium 通过新增模型第二步、健康度、费用门禁、取消、刷新后恢复报告、手动切换；375、987、1507px 无横向溢出或页面异常。
- **演示命令**：`python -m pytest agent/tests/test_harness.py -q`、`python scripts/test-agent-gateway.py`、`sh scripts/e2e-demo.sh`。网页「模型与 Harness」→「适配与切换 Harness」；费用与评分见 [ADR 0007](adr/0007-harness-adaptation.md)。

## 2026-12-15 群组并行执行与联合发布

- **已实现**：只读规划器分派 coder 和 tester，独立上下文、预算、固定档案和 Git worktree。共占同一工作机两个名额，按角色核验修改清单、版本和基线。两个补丁都成功才发布同一业务提交、PR 与 Checkpoint；冲突记录路径并转人工。网页增加执行模式、测试档案、并发容量、群组计划和角色结果。
- **未实现**：跨工作机分派、任意子角色及单独重试；模型页预适配仍需实际评测。总纲 14–16 项尚未跑通。
- **已知问题**：两个角色都必须修改文件，合计不超过 16 个路径。子提交 SHA 仅标识临时工作区中的补丁，持久证据为联合提交、事件和 Checkpoint。容量不足时排队；需更新工作机 Python 包。
- **测试结果**：Rust build、test（95 项）、Clippy、fmt，Python 20 项，双协议 Gateway、Web typecheck/build、npm audit（0 告警）通过。隔离 Compose 脚本化模型在两端请求会合后才返回，验证两个不同的补丁、独立 Harness、聚合输入 138 token、联合 Git 内容和工作区清理；本机冲突测试确认还原基线。另验证 SSH 续传、503 自动回滚、租约失效、基线前进后重审重测。`b350dba` 的公开 CI 通过。
- **演示命令**：`python -m pytest agent/tests/test_group.py -q`、`cargo test -p jewel-store group_reserves_two_slots`、`sh scripts/e2e-demo.sh`。网页绑定工作模型并配置容量至少为 2 的工作机，创建「群组 · 编码与测试并行」任务，派发后查看「群组计划」。

## 2026-12-15 工作机执行 Run 固定的 Harness

- **已实现**：SSH 派发传递固定档案版本，工作机按 TOML 选择原生工具或 JSON 文本，支持精确替换、单块 apply_patch 和统一 diff；限制上下文、纠正畸形调用和失败编辑、识别重复操作。发布时核对版本，回放记录规范事件与档案。公网 33100 已升级到 `23eb680` 并复核原会话、仓库和策略选择。
- **未实现**：模型页离线预适配仍只有配置检查，缺少候选实测、金额控制和运行时失败率报告。
- **已知问题**：必须同步升级工作机 Python 包，未知版本或旧工作机缺少档案声明会停止发布；补丁需提供唯一完整行上下文。
- **测试结果**：Rust build、test（93 项）、Clippy、fmt 通过；Python 18 项、双协议 Gateway 集成与 wheel 打包通过。`23eb680` 隔离浏览器实测 SSH 返工、两个 Checkpoint、挂起与解除时保留草稿、自动合并和必需测试日志，三档布局无溢出。
- **演示命令**：`python -m pytest agent -q`、`python scripts/test-agent-gateway.py`、`sh scripts/e2e-demo.sh`。扩展方法见 `docs/adr/0007-harness-adaptation.md`。

## 2026-12-15 合并池网页与 Run 刷新

- **已实现**：任务默认人工批准，可选择自动合并；Run 页锁定必需测试，二次确认后再派发。PR 页展示挂起、队列、测试和审校状态，可挂起、解除、重测。后台刷新失败保留上次列表和详情，工具结果按名称与调用 ID 匹配。公网升级到 `3b2f6d2` 后原会话实测 `JianyueLabAI` 正确返回指定工具调用（2590 ms，输入 92 / 输出 19 token）。
- **未实现**：路径审批、群组 worktree 并行执行、完整模型适配评测。
- **已知问题**：自动合并需要两个不同的模型档案；单个模型可以用于工作 Agent 与人工审批。
- **测试结果**：Rust 四项检查（93 项测试）、Web typecheck、build（3/3）通过。临时实例 Chrome 手工审批、Git 目标内容、Issue、模型绑定、Run 控制及三档宽度回归通过。
- **演示命令**：`cargo run -p jewel-server -- serve`，仓库设置绑定工作和审校模型 → 新建 Task → 自动合并 → 输入程序和逐行参数 → 确认 → 派发 → 查看关联 PR。

## 2026-12-15 模型连接与工具调用检查

- **已实现**：管理员可以在模型卡片发出一次固定请求，查看连接、结构化工具调用、耗时及供应商报告的用量。复用运行时请求格式，限制频率、响应大小及等待时间，记录摘要审计。
- **未实现**：完整能力评测与运行时 Harness 切换。
- **已知问题**：检查可能计费；仅返回文本或输出截断不能证明工具调用可用。检查不执行模型返回的操作。
- **测试结果**：Rust 四项检查、Web typecheck、build、npm audit（0 告警）通过；本机双协议集成测试验证管理权限、工具参数、用量、响应脱敏及 429 冷却，并通过原有 Agent 写入、取消与 Checkpoint 检查。
- **演示命令**：`uv run --no-project --python 3.12 scripts/test-agent-gateway.py`；登录 `#/models` 后选择「测试连接与工具调用」。

## 2026-12-15 自动合并池与精确树验证

- **已实现**：管理员在派发前确认独立双模型和必需命令；同仓库目标分支串行选取候选，支持 `/hold`、`/unhold`、`/retest`。在 SSH 工作机核对真实合并树、运行必需测试，发布前重新检查审批、队列、Job、Git 双引用和树。公网已升级到 `1bd80f6` 并复测仓库和新建 PR 界面。
- **未实现**：路径负责人审批、合并池网页操作、独立 worktree 群组执行和总纲 16 项完整验收。
- **已知问题**：自动模式限制为单 Agent、非敏感的小型文本变更；冲突转人工。Git 引用与 SQLite 跨存储中断仍需对账。
- **测试结果**：工作区 build、test、Clippy `-D warnings`、fmt 和合并池并发专项测试通过。隔离 Compose 实测打回和返工后自动合并 `5911fd98`，暂停的第二个 PR 在基线更新后重审、重测并合并 `7e6c2106`；弱网断线从 524288 字节续传，503 回滚至 `5c040776` 并生成后续 Task。脚本结果为 `E2E demo passed (implemented scenarios only)`。
- **演示命令**：`JEWEL_HTTP_BIND=127.0.0.1:33130 JEWEL_E2E_URL=http://127.0.0.1:33130 sh scripts/e2e-demo.sh`。

## 2026-12-15 网页提交到 PR 合并

- **已实现**：代码页编辑提交后可直接发起 PR；拉取请求列表可选择源、目标分支。创建后跳转到真实差异页，保留描述并同步列表。公网 33100 已备份数据并升级到 `83661c2`，原会话仍可读取仓库、Issue、绑定设置和两条历史 Job。
- **未实现**：PR 行内讨论与自动合并队列界面。
- **已知问题**：新建 PR 需要两个非 Agent 分支；手工审批与合并是两个请求，若基线变化须刷新差异。
- **测试结果**：Web typecheck、build 通过；Chrome 在临时实例执行开分支、编辑、提交、创建 PR、差异检查、签名批准、合并，以 `git show main:hello.txt` 核对目标内容。重复检查三档宽度和上一阶段表单均通过。Rust 与上一阶段相同。
- **演示命令**：`cargo run -p jewel-server -- serve`，登录后在 `#/repos` 选择已有提交的仓库，打开文件 → 编辑 → 创建分支并提交 → 新建拉取请求。

## 2026-12-15 修复仓库子页与运行现场

- **已实现**：修复仓库子路由、仓库范围列表、默认分支、在线编辑提交后的文件丢失、Issue 草稿与评论切换、表单错误提示及窄屏导航。会话身份、模型绑定、服务器探测结果、Run 时间线、工具、日志、PR 差异与检查点均读取服务端记录；支持键盘搜索与显式派发。
- **未实现**：从编辑分支创建 PR、接管同一工作区、远程容器管理和 OAuth 迁入界面。
- **已知问题**：离线预适配不能验证模型连通性；暂无节点 CPU、内存和磁盘实时指标。线上升级复测待完成。
- **测试结果**：工作区 build、fmt、Clippy `-D warnings`、90 项 Rust 测试通过。Web typecheck、build（3/3）、npm audit（0 告警）通过。临时数据库 + Chrome 实测首次改密、创建仓库、Git 推送、分支编辑与内容校验、Issue 评论和关闭/重开、搜索、添加与绑定仓库模型、派发及暂停/恢复、节点详情。375、987、1507 px 下检查首页、仓库子页、设置和管理等页面，未发现整页横向溢出或未捕获异常。
- **演示命令**：在 `web/` 执行 `npm run typecheck`、`npm run build`，回到根目录执行 `cargo run -p jewel-server -- serve`，登录后访问 `#/repos`、`#/runs`，按 Ctrl+K 搜索。

## 2026-12-15 独立只读审校与结构化返工

- **已实现**：绑定 reviewer 后，原生 Agent 每次发布自动排队审校。独立上下文通过 Gateway 接收任务、差异、目标分支约定、检查点摘要和 Run 作业状态；禁用工具，严格校验 OpenAI/Anthropic 输出。结论和发现写入 PR，绑定两个 SHA。打回使用同一返工预算；暂停、取消和过期使旧审校尝试失效。合并时目标前进会要求重新审校。
- **未实现**：自动合并池、平台强制测试、按路径审批和多模型并行审校。
- **已知问题**：审校暂以 192 KiB 差异、320 KiB 总证据为限；审校中引用变化、超限、疑似敏感内容或模型错误均转人工。此阶段合并仍须人工批准。
- **测试结果**：工作区 build、fmt、Clippy `-D warnings`、90 项 Rust 测试及 `scripts/test-agent-gateway.py` 通过。覆盖双协议响应、工具调用拒绝、旧租约、重复领取、过期 SHA、原分支返工和预算耗尽。隔离 Compose 验证两个脚本化模型分别驱动编辑和审校：`93d8262c` 被打回，`e91d49a0` 补测试后获批，检查点 `76a98449`；并行 PR 旧批准失效并重新审校。弱网丢 9 包，HTTP 503 回滚至 `6ac7d97e`。
- **演示命令**：`sh scripts/e2e-demo.sh`；定向验证 `cargo test --workspace --locked reviewer`。

## 2026-12-15 服务端派发原生 Agent 与 PR 返工

- **已实现**：已改密超级管理员可派发绑定 coder 的单人 Run。SQLite 调度共享 Job 容量、同仓库串行、按尝试续租。通过 SSH 回环隧道检出仓库并调用模型，工作机通过 stdin 接收任务。服务端核对实时事件和五文件检查点，一次 Git 事务发布两个引用，创建 PR；人工打回后在原分支和 PR 返工。接管归还后按原阶段重新排队或回到审校。
- **未实现**：独立审校 Agent、自动合并池、群组并行和冲突自动变基。派发 Run 遇到合并冲突转人工。
- **已知问题**：工作机须安装新版 `jewel-node`、Python Agent 并允许 SSH 回环转发。暂停后未提交文件随工作区清理；Git 发布和 SQLite 提交之间异常中断仍需人工核对。每轮 stdout 最多 1 MiB，最多回收 16 个文件。
- **测试结果**：工作区 build、fmt、Clippy `-D warnings` 通过，Rust 88 项通过。隔离 Compose 的脚本化 OpenAI 服务经 Gateway 驱动真实 Agent，首次提交 `9c4cfe1e`、人工打回后返工 `129e9d6b`、检查点 `f6ee89fe`。另两次派发产生真实冲突和失败部署；冲突保留双方引用并转人工。弱网下丢失两次回执后恢复，HTTP 503 触发回滚到 `4c18dedb` 并创建后续 Task。
- **演示命令**：Linux Docker 环境执行 `sh scripts/e2e-demo.sh`。仅验证脚本覆盖的场景，不代表总纲 16 项全部通过。

## 2026-12-15 原生 Agent 工作区工具

- **已实现**：读写、精确编辑、搜索和枚举共用路径检查，拒绝链接文件和常见凭据路径；禁止改写 CI、部署配置与 Git 元数据。Git 工具仅执行固定只读参数。CLI 可从标准输入读取任务。
- **未实现**：操作系统级沙箱、可配置路径审批与隔离测试执行器。
- **已知问题**：应用层路径检查依赖独占工作目录；文件上限 128 KiB，搜索最多返回 256 条。
- **测试结果**：11 项 Python 测试通过，覆盖受保护路径、硬链接、枚举过滤和编辑上限检查。符号链接用例仅在系统允许创建时执行。
- **演示命令**：`python -m pytest agent -q`。

## 2026-12-15 Agent 检查点与回放

- **已实现**：增量解析原生 NDJSON，校验 Run、事件顺序、工具配对与用量。五文件检查点在服务端再次脱敏、重建工具记录，绑定业务 SHA。Git 同时校验业务分支与私有链头；支持按 Run 读取历史和回放。事件与审计同事务写入。
- **未实现**：服务端自动派发后回传、保留策略和历史包迁移；本次联调由测试端提交 Agent 工作区并上传文件。
- **已知问题**：Git 引用与 SQLite 无跨库事务，写入间中断仍需对账。高熵和关键字检测可能误遮盖普通文本。
- **测试结果**：工作区 build、86 项 Rust 测试、Clippy、fmt 通过。Python 3.12 联调在 OpenAI 兼容和 Anthropic 两条路径均输出 `Git checkpoint replay + redaction + dual CAS + Run isolation OK`，覆盖旧头拒绝、跨 Run 拒绝和旧版回放。
- **演示命令**：`cargo build --workspace --locked` 后执行 `uv run --no-project --python 3.12 scripts/test-agent-gateway.py`。

## 2026-12-15 Web 构建链升级

- **已实现**：升级 Next.js 16.5.1、React/DOM 19.3.1、TypeScript 7、Tailwind CSS 4.3.5 及配套类型。迁移 PostCSS 插件和基础样式层，更新嵌入式静态导出，CI 增加 Node 22 构建与依赖审计。
- **未实现**：全路由视觉、交互与移动端回归。
- **已知问题**：默认 npm 镜像不提供审计接口，CI 指定 npm 官方源执行审计。
- **测试结果**：`npm ci`、静态构建、`tsc --noEmit`、Rust 工作区四项检查通过；npm 官方源审计为 0 项。浏览器打开本地 Rust 服务可加载登录表单，检查到 480 px 卡片样式与未登录重定向。
- **演示命令**：在 `web/` 执行 `npm ci`、`npm run build`、`npm run typecheck` 和 `npm audit --registry=https://registry.npmjs.org`。

## 2026-12-15 持久化活动指标

- **已实现**：`/metrics` 从同一 SQLite 快照获取 Run、Job 与部署记录总数，存储不可用时返回 503。重试不重复计数。
- **未实现**：队列等待时间、耗时分布和告警规则。
- **已知问题**：统计口径为库内记录；恢复较旧备份会使计数回退。
- **测试结果**：build、Clippy、fmt 和双协议联调通过。空库与新建 Run、Job 后的 HTTP 读数分别为 `0/0/0` 和 `1/1/0`；远端隔离 Compose 实测 `4/2/2`，同时验证弱网续传和 HTTP 503 回滚。
- **演示命令**：`uv run --no-project --python 3.12 scripts/test-agent-gateway.py`；`curl http://127.0.0.1:3000/metrics`。

## 2026-12-15 SSH 弱网交付与部署恢复

- **已实现**：SSH 通道探测往返延迟与有效吞吐；按编码后大小估时、限速和设置整次 RPC 超时，校验响应 ID。部署机 B 的独立网络命名空间可注入 netem。
- **未实现**：同区亲和、自动策略选择、registry、隧道 git-build 和节点进程崩溃恢复测试。
- **已知问题**：32 KiB 的短采样对抖动敏感；限速按每条传输流计。netem 影响部署机出口，入站归档另由 Jewel 限速。持续离线仍需人工检查。
- **测试结果**：build、85 项 Rust 测试、Clippy、fmt、9 项 Python 测试及双协议网关联调通过。远端隔离 Compose 在 200 ms、2% 丢包、2 Mbit/s 下实测 RTT 203 ms，丢 4 包；两次丢失回执后从 524288 续传并复用完整归档。另一次传输 351474 字节预估 3445 ms、实测 3125 ms，486 字节预估 207 ms、实测 218 ms；HTTP 503 回滚成功。移除 netem 后另测命令失败、断线过期、主动取消、并发续租、回滚复验失败与 journal 重放，均符合预期。
- **演示命令**：`sh scripts/e2e-demo.sh`（Linux Docker，内核支持 netem）。

## 2026-12-15 受管发布归档校验、续传与去重

- **已实现**：`artifact.prepare` 核对完整内容或临时文件的连续分块摘要，截断损坏尾部。服务端只发缺失部分，逐块选择 zstd 或原始字节。节点按 digest 加锁，限制解压大小，流式校验 SHA-256 后原子发布。
- **未实现**：registry 拉取、隧道 git-build、自动策略选择及弱网估时。
- **已知问题**：需同步更新部署节点；每次重连仍会在服务端重新生成最多 64 MiB 的 Git 归档。
- **测试结果**：工作区 build、84 项 Rust 测试、Clippy、fmt、9 项 Python 测试通过。覆盖损坏的同长度归档、中间块错误、尾块截断和最终重命名前中断。六项 Rust 依赖升级后，存量加密格式独立向量、双协议网关联调和 `cargo deny check` 通过（有重复版本和许可列表警告）。
- **远端验证**：隔离 Compose 在部署节点写完首块和完整文件后分别丢弃回执，Run 事件确认偏移从 0 到 524288 再到归档全长；输出 `SSH relay resumed at 524288 and reused the complete archive after two lost replies OK`。另一次发布核对 zstd 传输，并在 HTTP 503 后回滚到 `64b246362fae1efd9a7602a77b58ac3b4a4d4db0`。
- **演示命令**：`cargo test -p jewel-node relay_rechecks`；`sh scripts/e2e-demo.sh`。

## 2026-12-15 仓库角色模型与 Run 快照

- **已实现**：已改密超级管理员可为仓库原子绑定工作和审校模型。校验实例、组织和仓库作用域；创建 Run 时固定模型、协议和 Harness，记录事件和审计。签发网关令牌时校验 Run 的模型范围。
- **未实现**：个人作用域、自动解析优先级、按角色自动启动 Agent 和运行时应用 Harness。
- **已知问题**：未绑定的 Run 只允许实例级模型；旧的非标准 scope 不参与选择。模型列表仍是实例级视图。
- **测试结果**：工作区 build、82 项 Rust 测试、Clippy、fmt 通过。Python 3.12 联调输出 `Repository model scopes, atomic replacement, Run snapshots and gateway selection OK`，覆盖越界绑定回滚、切换模型后旧 Run 保持原选择，以及双协议实际网关调用。远端隔离 Compose 输出 `Repository binding and per-Run Harness snapshots OK`，核对适配前后两个 Run 的选择；部署故障与 SSH 断线回滚场景也通过。
- **演示命令**：`cargo build --workspace --locked` 后执行 `python scripts/test-agent-gateway.py` 或 `sh scripts/e2e-demo.sh`。

## 2026-12-15 部署租约、失败回滚与断线对账

- **已实现**：节点以跨进程文件锁保护执行权与 journal，运行中检查取消及租约，命令失败或租约过期后按计划回滚并复验，Unix 下终止被中断命令的进程组。按失败阶段写 `DeployFailed` 或 `VerifyFailed`。服务端重连核对计划身份，缺失 journal 时阻止迟到的计划执行，失败回流到人工核查。
- **未实现**：跨地域延迟、丢包和限速联测；目标持续离线时的恢复时限及告警。
- **已知问题**：需同步更新节点以支持 `deploy.reconcile`。执行进程崩溃与 SSH 断线处理不同，无法确认现场时转人工；回滚命令需能处理部分完成的部署。
- **测试结果**：工作区 build、82 项 Rust 测试、Clippy、fmt、双协议网关联调通过，`2b53a26` CI 成功。远端隔离 Compose 中，故障版本切换后分别注入退出码 7 和 SSH 断线，输出 `command verified rollback and journal replay OK`、`disconnect verified rollback and journal replay OK`，核对旧版 SHA、HTTP 版本、单次回滚记录与重复请求结果。未覆盖全部 16 项。
- **演示命令**：`sh scripts/e2e-demo.sh`；`cargo test -p jewel-node deployment_reconciliation`。

## 2026-12-15 Job 原子调度与重试隔离

- **已实现**：排队查询先过滤依赖和可用机器再分页，领取事务内校验标签、容量与指纹并选机。每次尝试独占 SSH 通道和工作目录，旧尝试不能续心跳、写日志、领取检出令牌或覆盖结果。检出完成或离开运行态即撤销只读令牌，日志按输出流跨分片脱敏。
- **未实现**：进程与网络沙箱、按信任级别隔离机器、受保护分支的凭据分发。
- **已知问题**：工作机需同步升级以支持 `workspace.open`；节点异常退出时目录可能遗留。工作流 `env` 是普通配置。
- **测试结果**：工作区 build、81 项 Rust 测试、Clippy、fmt、双协议 Agent 与 SSE 联调通过。远端隔离 Compose 输出 `Postsubmit private checkout, clean retry, split log masking and workspace cleanup OK`，并完成真实冲突与 HTTP 503 回滚。`96bc60a` CI 成功。
- **演示命令**：`sh scripts/e2e-demo.sh`；`cargo test --locked -p jewel-store job`。

## 2026-12-15 真实 PR 冲突与返工上限

- **已实现**：匹配同仓库默认目标和 `agent/<run_id>` 的 PR 在人工打回后直接触发返工。Git 合并冲突按退出码判断，校验两端 SHA，保留开放 PR，记录冲突文件和两端版本。审校打回与冲突共享返工预算，超限进入 `NeedsHuman`。
- **未实现**：自动修改冲突文件、重新派发 Agent 和合并池最新基线重测。
- **已知问题**：冲突摘要限 64 条路径，每条 512 字符；Git 引用与 SQLite 间的异常中断恢复待完成。
- **测试结果**：工作区 build、78 项 Rust 测试、Clippy、fmt 通过。远端隔离 Compose：`Git conflict on health.py: PR open, both refs unchanged, Run in Rework`，HTTP 503 回滚至 `80a5b90cc21301d9c0c93f574e88f8954b46239c`，`E2E demo passed`。`ae75301`、`a38610c` CI 均成功。
- **演示命令**：`sh scripts/e2e-demo.sh`；`cargo test -p jewel-store review_and_conflict`。

## 2026-12-15 Run 事件和 Job 日志续传

- **已实现**：两条 SSE 流从序号 0 开始，共用 `Last-Event-ID` / `after` 排他游标，按 16 条分页读取；客户端断开后退出空闲轮询。Web 增量追加事件、订阅所选 Job 日志，遇断线按最后完整事件重连。
- **未实现**：Agent 自动派发产生的结构化事件和检查点回放仍待接入。
- **已知问题**：浏览器仍保留当前页已接收的日志，长任务需要后续增加渲染窗口。
- **测试结果**：Rust 工作区 build、77 项测试、Clippy、fmt 和 Web 构建通过。Python 3.12 对真实 HTTP 服务输出 `Run and Job SSE first event + pagination + reconnect OK`，覆盖跨页、游标优先级、非法游标及 JSON 对照。Job 分段由离线测试写入 SQLite，实际工作机执行另由 Compose 演示验证。
- **演示命令**：`cargo build --workspace --locked` 后执行 `uv run --no-project --python 3.12 scripts/test-agent-gateway.py`。

## 2026-12-15 合并后受管部署与健康失败回流

- **已实现**：管理员为 Run 绑定已验钥部署机，固定默认分支 `.jewel/jewel.yml` 摘要。人工审批与双引用 CAS 合并后，服务端按目标串行派发合并提交的 Git 归档，SSH 分块传输并核验 SHA-256，按节点 journal 推进 Run。健康失败后执行回滚和二次健康检查；失败上下文与后续 Task 在同一事务写入。重复对账只生成一份 Task。
- **未实现**：演示仍由脚本写代码、提交审校意见和请求合并；尚无合并池、真实并行子任务、跨地域故障注入和域名验证。这里实测的是 script 策略，非 Compose 应用部署。
- **已知问题**：归档上限 64 MiB。节点无响应时优先查 journal，不重复下发切换；若下发前服务端崩溃导致 journal 缺失，仍需人工核查。租约过期与部署命令失败的自动回滚待补齐。
- **测试结果**：工作区 build、77 项 Rust 测试、Clippy `-D warnings`、fmt 通过。远端隔离 Compose 实测 `HTTP 503 triggered rollback to 7a372e519edb0a6da52a56fd4209c7193dd21aba; follow-up task 01a27746-5a50-70b1-9e0f-9cfe788c2aff`、`E2E demo passed`。脚本核对回滚后的运行版本、HTTP 响应和后续 Task 原因。`0a65f06`、`4b96ec3` CI 成功。
- **演示命令**：`JEWEL_HTTP_BIND=127.0.0.1:33127 JEWEL_E2E_URL=http://127.0.0.1:33127 sh scripts/e2e-demo.sh`。

## 2026-12-15 前端依赖维护

- **已实现**：按 Dependabot #8 升级 Autoprefixer 至 10.7.1，同步锁文件与静态导出。
- **未实现**：其余跨主版本升级仍需兼容性验证。
- **已知问题**：Next.js 重建会更新静态资源清单的构建 ID。
- **测试结果**：`npm run build` 编译、类型检查、4 个静态页面生成和导出成功；`b90dd53` CI 成功。
- **演示命令**：`npm --prefix web run build`。

## 2026-12-15 双 SSH 节点与 PR 实测

- **已实现**：默认要求 API 和 Git 认证；Job 令牌仅允许读取对应仓库，Smart HTTP 隐藏内部引用。`doctor` 检查真实写入、Git 退出码、HTTP 和嵌入资源。服务器登记后保持 pending，经固定指纹的 SSH `node.info` 探测后才标为 ready 并写入能力审计。演示推送含 Dockerfile 的示例服务，通过两个独立 sshd 容器验证工作机和部署机，在工作机检出 PR 分支、匹配提交 SHA 并执行 `test_health.py`。
- **未实现**：脚本仍通过编辑 API 写入改动，测试结果由脚本检查，尚未接入自动审校和合并门禁；部署和回滚步骤仍手动推进。
- **已知问题**：演示需要 Linux Docker Compose（支持 `!reset`）、Git、Python 3 和 curl。演示 SSH 节点只在隔离网络内可见。
- **测试结果**：Rust build、76 项测试、Clippy、fmt、Python 3.12 双协议联调通过。远端隔离 Compose 输出四条 `doctor` 检查 ok、`Verify the exact PR commit on the SSH worker` 和 `E2E demo passed`；脚本同时断言持久化日志包含 `health version OK`。`0415a1f` CI 成功。
- **演示命令**：`JEWEL_HTTP_BIND=127.0.0.1:33127 JEWEL_E2E_URL=http://127.0.0.1:33127 sh scripts/e2e-demo.sh`。

## 2026-12-15 并发事件与状态审计

- **已实现**：Run 事件和 Job 日志在单条 SQL 中分配序号并追加；状态迁移同时写入审计、事件与状态，接管和调度的读改写事务提前取得写锁。演示使用独立 `jewel:e2e` 镜像标签，并报告失败的工作流动作及 Git 双亲差异。
- **未实现**：工作流动作仍由演示脚本调用，未完成自动部署及返工验收。
- **已知问题**：旧脚本在第 6 步偶发无诊断退出，尚无证据确定是写锁竞争。
- **测试结果**：Rust build、76 项测试、Clippy、fmt、脚本语法及远端 Compose 配置通过。并发测试中 32 个事件写入者与状态迁移并行，回放序号 0..34 连续、两条迁移审计入库。`612dfb4` CI 成功。
- **演示命令**：`cargo test -p jewel-store repository_task_run_records_are_replayable`；`sh scripts/e2e-demo.sh`。

## 2026-12-15 Agent 与双协议网关联调

- **已实现**：节点 Python 子进程在执行中逐条输出 NDJSON；网关按 Run 和模型校验请求头令牌，传递工具定义，转换 Anthropic 系统消息、调用与结果。按请求预扣并依据 JSON/SSE usage 对账；模型用量与撤销按模型过滤。暂停、接管、转人工和终止时撤销令牌。CI 引入真实子进程联调，升级 checkout、setup-python 至 v7。
- **未实现**：这些联调使用本地 HTTP 固定响应服务与真实节点 stdio；尚待服务端自动派发、SSH 工作区与检查点回传。金额预算、ACP 和群组并行仍未完成。
- **已知问题**：供应商不返回 usage 或连接异常且无法确定供应商是否执行时保留预扣，输入按序列化大小估算。远端 `612dfb4` 隔离 Compose 脚本曾完整输出 `E2E demo passed`，核对合并提交 `c3e696e` 双亲 `799ee25 ddc3572`，另有第 6 步间歇失败；脚本仍有手动状态推进，不计为总纲全量验收。
- **测试结果**：Rust build、76 项测试、Clippy `-D warnings`、fmt 检查通过；Python 9 项通过。Python 3.12 联调输出 `openai_compatible write + usage + checkpoint OK`、`anthropic write + usage + checkpoint OK`、`openai_compatible cancelled OK`。两种协议分别校验两次 HTTP 请求合计输入 22、输出 14，五文件中未发现测试令牌或供应商密钥。
- **演示命令**：`cargo build --workspace --locked` 后执行 `python scripts/test-agent-gateway.py`（Python 3.11+）；`cargo test -p jewel-store gateway_tokens_persist_scope_budget_usage_and_revocation`。

## 2026-12-15 PR 人工批准与 Git 合并顺序

- **已实现**：审校人取自完成改密的登录会话，diff 和审批绑定源、目标 SHA。按每人最后一次有效决定检查批准与打回；缺分支、无批准、版本过期或冲突时拒绝合并。Git 单次引用事务同时校验源和更新目标，保存合并审计。Web 可查看历史审校、刷新差异、打回及批准合并。
- **未实现**：路径审批、基于最新基线的 presubmit 重测和合并队列。演示脚本第 6 步使用编辑 API 写入实际提交，尚非自动 Agent 返工。
- **已知问题**：Git 和 SQLite 无跨存储事务，Git 成功而数据库提交前进程崩溃仍需对账。旧审批可查看但需重新批准。Compose 完整验收待执行。
- **测试结果**：工作区 Rust build/test（75 项通过）、Clippy `-D warnings`、fmt 检查、Next.js 生产构建、Compose 配置检查和脚本语法检查通过。GitHub Actions `28e2a06`、`ec55cd3` 成功。
- **演示命令**：`cargo test -p jewel-store pull_request_merge_requires_an_approval`；`cargo test -p jewel-git branch_diff_is_bounded_and_contains_real_changes`；隔离环境 `sh scripts/e2e-demo.sh`。

## 2026-12-15 持久化网关令牌与节点 Agent 启动

### 已实现

- Gateway token 现在持久化到 SQLite，按 Run、ModelProfile 绑定，支持过期、撤销、输入/输出 token 预算、每分钟请求限制和用量汇总；新增签发、撤销、聊天用量 API。
- 模型聊天必须使用短期 gateway token；服务端在转发前原子记账并执行作用域、预算和速率门禁，响应流可按 SSE/字节流透传。
- `jewel-node` 增加受路径约束的 `agent.start` RPC，使用真实 Python `jewel_agent` 进程和已有增量 exec 会话回传 stdout/stderr，可被 `exec.cancel` 取消并受墙钟超时约束。
- Python Agent HTTP 客户端支持 Jewel gateway token，并保留 MockModel 离线测试路径。

### 未实现

- Server 的 Run 调度器尚未自动准备 worktree、签发令牌、写入 task file 并调用 `agent.start`；当前 `agent.start` 已可由节点会话直接使用。
- Agent NDJSON 尚未被服务端解析为结构化 Run 事件、Checkpoint bundle 尚未自动 append 到 `refs/jewel/runs/<run_id>`；审校模型、合并池和真实群组 worktree 仍未接入。

### 已知问题

- 网关目前采用请求前按预算记账，供应商返回失败时不会自动冲销；模型协议的 Anthropic 请求仍沿用现有专用 endpoint，流式响应按原始字节转发。
- 本机 Docker daemon 不可用，因此 Compose 全量演示尚未在本机执行；公网实例尚未切换本次提交。

### 测试结果

- `cargo check --workspace --locked`、`cargo test --workspace --locked`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo fmt --all -- --check`、`git diff --check` 和 `python -m pytest agent`（9 passed）通过。
- GitHub Actions CI（commit `e89b925`）已完成并成功；Dependabot alerts API 在当前环境仍返回 HTTP 401，无法读取告警明细。

### 演示命令

```sh
TOKEN=$(curl -sS -X POST -H 'content-type: application/json' \
  -d '{"run_id":"<run-id>","ttl_seconds":900,"input_budget":10000,"output_budget":2000}' \
  http://127.0.0.1:3000/api/v1/models/<model-id>/tokens | python3 -c 'import json,sys; print(json.load(sys.stdin)["token"])')
curl -N -X POST -H 'content-type: application/json' \
  -d '{"run_id":"<run-id>","gateway_token":"'"$TOKEN"'","stream":true,"messages":[{"role":"user","content":"hello"}]}' \
  http://127.0.0.1:3000/api/v1/models/<model-id>/chat
```

## 2026-12-15 LLM 网关转发与模型密钥封装

### 已实现

- ModelProfile 的 API key 在 `JEWEL_MASTER_KEY` 存在时使用 XChaCha20-Poly1305 加密后落库，API 仅返回末四位；无主密钥时拒绝保存非空 key。
- 新增 `POST /api/v1/models/{id}/chat`，校验 Run 绑定、消息/输出预算和 120 秒超时，将 OpenAI-compatible 请求转发到 `/v1/chat/completions`，并支持 Anthropic profile 的兼容请求体。
- 网关转发只读取服务端密文并在内存中解封，响应原样返回状态码和 JSON；请求正文不写入日志或数据库。
- 增加 reqwest rustls HTTP 客户端依赖，锁文件已更新。
- `deny.toml` 已允许 `CDLA-Permissive-2.0`，解决 `webpki-roots` 导致的 CI 许可证检查失败；本地 `cargo deny check` 已通过（仅保留重复依赖 warning）。
- Python `jewel-agent` 增加无第三方依赖的 `HttpModel`、受工作区路径约束的 `read/write/edit/glob/search/git` 工具和取消/墙钟预算检查；MockModel 仍用于离线确定性测试。
- `jewel-agent run --task-file` 现在输出 NDJSON 事件并可写入脱敏的 `transcript.ndjson`、`tools.ndjson`、`plan.md`、`usage.json`、`manifest.json` checkpoint bundle。
- Agent loop 会把允许工具的 JSON schema 传给兼容模型，并在工具调用后保留 assistant tool-call 与 tool result 的上下文关联。
- Checkpoint 已使用 bare Git 的 `refs/jewel/runs/<run_id>` append-only ref：提交链通过 parent 关联，ref 更新使用 CAS；新增 checkpoint 写入与历史读取 API。

### 未实现

- 尚未将网关令牌持久化绑定到 Run，也未完成流式 SSE 透传、用量账单、速率限制和模型能力探测接口。
- Agent 尚未由 `jewel-node` 启动并接收 NDJSON 事件，群组 worktree、真实 checkpoint ref、审校隔离和外部 ACP 适配仍未实现。
- Checkpoint API 当前由服务端直接写入仓库，尚未由 Agent 提交生命周期自动触发，也未上传 Python bundle 的完整文件集。
- CLI 当前采用同步 HTTP；服务端取消信号尚未通过节点会话注入 Python 进程。

### 已知问题

- Anthropic provider 的真实 header/endpoint 适配仍需专用协议实现；当前 endpoint 是受限的兼容请求转发。

### 测试结果

- 本次变更通过 `cargo check --workspace --locked`、`cargo test --workspace --locked`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo fmt --all -- --check`、`git diff --check` 和 `python -m pytest agent`（9 passed）；`cargo deny check` 通过（重复依赖仅 warning）。
- GitHub Actions 旧提交 `e85f831` 因上述许可证白名单失败；修复提交 `ba5a4f4` 的新 CI 正在运行。Dependabot alerts API 返回 HTTP 401，无法读取告警明细。

### 演示命令

```sh
export JEWEL_MASTER_KEY="$(cargo run -q -p jewel-server -- gen-master-key)"
curl -X POST -H 'content-type: application/json' \
  -d '{"name":"local","base_url":"http://127.0.0.1:8080","model":"mock","api_key":"dev-key"}' \
  http://127.0.0.1:3000/api/v1/models
curl -X POST -H 'content-type: application/json' \
  -d '{"run_id":"<run-id>","messages":[{"role":"user","content":"hello"}],"max_tokens":32}' \
  http://127.0.0.1:3000/api/v1/models/<model-id>/chat
```

## 2026-12-15 Job 标签与容量调度

### 已实现

- Worker 服务器持久化 `labels` 与并发 `capacity`，旧数据库启动时自动补齐字段。
- Workflow 的 `runs-on` 会转为 Job 所需标签；Job API 也支持显式 `labels` 覆盖，保留显式 `runner_server_id` 兼容路径。
- 后台调度器为未绑定 worker 的 queued Job 在同一 SQLite 事务中选择 ready/online、host key 已确认、满足全部标签且未超容量的最低负载 worker；无匹配 worker 时保持 queued。
- 选择与容量约束有持久化测试，覆盖标签匹配、自动绑定和既有显式 worker 串行化。

### 未实现

- 当前容量是每个 Job 一个并发槽；CPU、内存、GPU 等细粒度资源与跨地域亲和策略尚未实现。

### 已知问题

- `runs-on` 当前按单个标签处理；矩阵/复杂表达式和 region 偏好尚未进入 workflow 语法。

### 测试结果

- 本次变更通过 `cargo check --workspace --locked`、`cargo test --workspace --locked`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo fmt --all -- --check` 和 `git diff --check`。

### 演示命令

```sh
curl -X POST -H 'content-type: application/json' \
  -d '{"name":"worker-a","host":"127.0.0.1","user":"jewel","role":"worker","region":"jp","host_key_confirmed":true,"host_key_fingerprint":"SHA256:test","labels":["linux","arm64"],"capacity":2}' \
  http://127.0.0.1:3000/api/v1/servers
curl -X POST -H 'content-type: application/json' \
  -d '{"workflow":"name: CI\non: workflow_dispatch\njobs:\n  build:\n    runs-on: linux\n    steps:\n      - run: echo ok"}' \
  http://127.0.0.1:3000/api/v1/runs/<id>/jobs
```

## 2026-12-15 后台 Job 调度与空仓库浏览修复

### 已实现

- Job 持久化执行命令、尝试次数、最大重试次数和调度心跳；服务启动后运行进程内后台调度循环。
- 调度器按队列顺序原子领取 Job，校验所有矩阵依赖完成后再执行；无 worker 的 Job 保持 `queued`，不伪造执行结果。
- 提供 Job 取消、重试接口；重试受最大尝试次数限制；心跳超时的孤儿 Job 自动重新排队，耗尽预算后标记失败。
- 调度执行复用已确认 worker 的 SSH 节点执行与日志脱敏链路；显式执行接口改为 CAS 领取，避免重复执行。
- 空 bare repository 的代码树 API 返回真实的空状态而不是错误；Git Smart HTTP 仍使用 `/git/{owner}/{repo}.git` canonical URL。
- Job 现在持久化 workflow/job/step 环境变量，按 step 顺序在同一执行任务中运行全部 `run` 命令；失败尝试在预算内重新排队，取消状态不会被晚到的执行结果覆盖；同一 worker 同时只领取一个 Job。
- Job 产物现在有 SQLite 元数据和 Job 绑定，提供分块上传、下载、保留期校验，并通过 worker 节点的 `artifact.put_chunk` / `artifact.get_chunk` RPC 传输；节点支持断点读取。
- Run 详情的 Workflow Job 面板现在读取真实产物元数据，并明确显示摘要、类型、大小和保留截止时间；没有产物时显示空状态。
- 节点执行支持持久的 `exec.start` / `exec.poll` / `exec.cancel` 会话；Job 按轮询间隔把 stdout/stderr 增量写入日志，并在取消时终止节点进程。
- 产物过期回收已接入后台调度器：到期元数据会先在所有已确认 worker 上删除完整文件和未完成分块，远端全部成功后才删除 SQLite 元数据和 Job 绑定。

### 未实现

- 调度器已使用 SQLite `scheduler_leases` 实现多实例 leader lease，并会为未指定 worker 的 Job 按标签、ready 状态和容量选择当前负载最低的 worker；跨地域亲和与更细粒度资源容量仍未实现。

### 已知问题

- 节点 stdout/stderr 以增量轮询方式回传；SSE 已持久化并可增量读取，尚未实现 SSH 通道上的服务端主动推送。
- `actions/checkout` 已在 workflow 计划中保留为受约束的内部步骤，并由 worker 在 `/tmp/jewel-jobs/<job-id>` 创建临时 clone、切换后续命令工作目录；checkout 使用绑定 Job、仓库范围、600 秒过期的短期只读 Git token，不注入服务 bearer token。

### 测试结果

- 本次变更已通过 `cargo check --workspace --locked`、`cargo build --workspace --locked`、`cargo test --workspace --locked`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo fmt --all -- --check`、`git diff --check`、`web` 下 `npm run typecheck`、`npm run build` 和 `python -m pytest agent`；新增 scheduler lease 独占/续租测试通过。
- 远端 `33100` 已切换到提交 `dba547a` 构建的镜像并复用原 SQLite/仓库卷；`/healthz`、`/readyz`、首页、仓库列表、非空仓库 tree/blob/commits/branches 和 Git Smart HTTP 均返回成功。

### 演示命令

```sh
curl -X POST -H 'content-type: application/json' \
  -d '{"workflow":"name: CI\non: workflow_dispatch\njobs:\n  build:\n    runs-on: linux\n    steps:\n      - run: echo ok"}' \
  http://127.0.0.1:3000/api/v1/runs/<id>/jobs
curl -X POST http://127.0.0.1:3000/api/v1/jobs/<id>/cancel
curl -X POST -H 'content-type: application/json' -d '{}' \
  http://127.0.0.1:3000/api/v1/jobs/<id>/retry
git clone http://127.0.0.1:3000/git/<owner>/<repository>.git
```

## 2026-12-14 Job 日志持久化与实时查看

### 已实现

- Job 增加 SQLite `job_logs` 分段表，按 Job、序列号和 stdout/stderr/system 流保存日志片段。
- `GET /api/v1/jobs/{id}/logs?after=N` 支持增量读取；`GET /api/v1/jobs/{id}/logs/stream` 通过 SSE 持续推送新增片段。
- Job 执行完成后将节点 stdout/stderr 写入日志表，并按请求环境变量进行脱敏；单段日志限制为 1 MiB。
- Run 详情页可展开 Workflow Job 查看已持久化日志，缺少真实日志时明确显示空状态。

### 未实现

 - Job 已由服务内后台调度循环接管，并支持重试、取消和孤儿心跳恢复；产物 API 已接入，自动过期回收由调度器执行。

### 已知问题

- 节点执行会话通过 `exec.start` / `exec.poll` / `exec.cancel` 增量回传 stdout/stderr；SSE 会在片段写入后实时可见。

### 测试结果

- `cargo fmt --all -- --check`、`cargo check --workspace --locked`、`cargo build --workspace --locked`、`cargo test --workspace --locked`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`npm run typecheck`、`npm run build` 和 `python -m pytest agent` 均通过。

### 演示命令

```sh
curl http://127.0.0.1:3000/api/v1/jobs/<id>/logs
curl -N http://127.0.0.1:3000/api/v1/jobs/<id>/logs/stream
```

## 2026-12-14 Run 人工接管锁

### 已实现

- Run 接管锁持久化到 SQLite，获取时原子检查活动锁、暂停 Agent 并记录事件；租约到期后可重新获取。
- 归还接口校验锁持有者，持久化备注、提交 ID 和变更摘要，并将 Run 恢复到 `Working`、记录 Agent 继续执行事件。
- Run 详情页读取接管状态并提供接管/归还入口，展示锁持有者和到期时间；接管期间暂停/取消操作被禁用。
- 公网实例已持续通过 `33100` 提供服务；最新镜像切换记录见顶部状态和部署验证记录。

### 未实现

- 接管锁目前保护 Run 状态和 API 级工作区语义，尚未与真实 Agent worker、终端进程或文件系统 worktree 互斥绑定。

### 已知问题

- 当前网页作者仍使用 `web-user`，归还变更摘要由网页提交；认证身份和在线编辑提交关联仍需统一。

### 测试结果

- `cargo fmt --check`、`cargo test --workspace`、`cargo clippy --workspace --all-targets -- -D warnings`、`npm run typecheck` 和 `npm run build` 通过。
- GitHub Actions CI #77（commit `01b0a78`）通过；Dependabot alerts API 仍返回 HTTP 401，无法读取告警明细。

### 演示命令

```sh
curl -X POST -H 'content-type: application/json' \
  -d '{"holder":"web-user","lease_seconds":1800}' \
  http://127.0.0.1:3000/api/v1/runs/<id>/takeover
curl -X POST -H 'content-type: application/json' \
  -d '{"holder":"web-user","note":"reviewed","commit_id":"abc123","diff_summary":"README updated"}' \
  http://127.0.0.1:3000/api/v1/runs/<id>/takeover/return
```

## 2026-12-14 Issue 生命周期与公网部署

### 已实现

- Issue 支持持久化编辑标题、描述和 `open`/`closed` 状态，仓库页面提供选中详情、编辑、关闭/重新打开和刷新后的真实反馈。
- Issue 支持评论列表与创建接口，仓库页面可以读取并提交持久化评论。
- `jewel:271a34e` 已在远端完成隔离容器健康检查，并替换公网 Compose 实例；`33100` 映射到新容器，`/healthz`、`/readyz` 和首页返回成功。

### 未实现

- Issue 标签、指派、里程碑和通知仍未接入。
- Run 接管锁和后台 Job 调度队列已在后续里程碑接入；实时节点日志分块和产物上传仍未接入。

## 2026-12-14 轻量在线编辑器

### 已实现

- 仓库代码页支持从真实 bare Git 读取文件并进入编辑模式；在默认分支编辑时自动从当前 HEAD 创建 `web-user/<timestamp>` 编辑分支。
- `POST /api/v1/repositories/{owner}/{repo}/branches` 支持从现有分支创建分支；`POST /api/v1/repositories/{owner}/{repo}/commit` 支持一次提交多个文件的创建、修改、删除和重命名。
- 提交使用临时 index、`commit-tree` 和 compare-and-swap 更新 ref，不创建工作目录；基准 HEAD 过期返回 `409`，并携带当前 HEAD 及受影响文件的最新内容。
- 在线编辑器保留真实分支选择、提交信息和失败反馈；受保护默认分支不会被网页直接更新。

### 未实现

- 当前编辑器仍是轻量 textarea，尚未接入 Monaco/CodeMirror 语法高亮、三方冲突选择器、查找替换和多标签页。
- 当前作者仍使用 `web-user` 默认值；需要后续从认证会话注入真实用户和提交邮箱。
- Run 接管期间复用同一 worktree 的锁、终端和归还摘要仍未接入。

### 已知问题

- 编辑分支命名使用时间戳，尚未提供分支命名输入和编辑提交后自动创建 PR 的按钮。
- 文件内容提交上限为单文件 4 MiB；二进制文件暂不支持网页编辑。

### 测试结果

- `cargo fmt --check`、`cargo check --workspace`、`cargo test --workspace`、`cargo clippy --workspace --all-targets -- -D warnings` 通过。
- `npm run typecheck`、`npm run build`、`git diff --check` 通过；`web/dist` 已同步 Rust 内嵌静态资源。
- GitHub Actions CI #75（commit `c694785`）通过；Dependabot alerts API 当前返回 HTTP 401，无法读取告警明细。

### 演示命令

```sh
curl -X POST -H 'content-type: application/json' \
  -d '{"name":"web-user/editor","from_branch":"main"}' \
  http://127.0.0.1:3000/api/v1/repositories/acme/api/branches
curl -X POST -H 'content-type: application/json' \
  -d '{"branch":"web-user/editor","expected_head":"<head>","message":"Update README","author":"web-user","author_email":"web-user@localhost","changes":[{"path":"README.md","content":"updated\n"}]}' \
  http://127.0.0.1:3000/api/v1/repositories/acme/api/commit
```

### 已知问题

- Issue 创建和评论作者仍使用 `web-user` 默认值；后续应从认证会话注入当前用户。
- 公网实例当前通过 `JEWEL_HTTP_BIND=0.0.0.0:33100` 启动，远端部署目录保留用于回滚和后续运维。
- Dependabot alerts API 对当前环境返回 HTTP 401，暂时无法读取 GitHub 安全告警明细；依赖更新仍由锁文件、CI `cargo audit`/`cargo deny` 和 npm lockfile 检查覆盖。

### 测试结果

- `cargo fmt --check`、`cargo check --workspace`、`cargo test --workspace`、`npm run typecheck`、`npm run build`、`git diff --check` 通过。
- GitHub Actions CI #73（commit `271a34e`）通过；公网 `33100` 的 `/healthz`、`/readyz`、首页均返回 HTTP 200。

### 演示命令

```sh
curl http://127.0.0.1:3000/api/v1/repositories/acme/api/issues
curl -X PATCH -H 'content-type: application/json' \
  -d '{"title":"Updated title","body":"Details","state":"closed"}' \
  http://127.0.0.1:3000/api/v1/issues/<id>
curl -X POST -H 'content-type: application/json' \
  -d '{"body":"Confirmed fixed."}' \
  http://127.0.0.1:3000/api/v1/issues/<id>/comments
```

## 2026-12-14 Issue 持久化与仓库交互

### 已实现

- Store 增加 Issue 持久化表、仓库范围查询、单条读取和字段校验；Issue 与 Repository 外键关联并保留状态、作者和更新时间。
- Server 提供 `GET/POST /api/v1/repositories/{owner}/{repo}/issues` 与 `GET /api/v1/issues/{id}`，错误会返回明确 HTTP 状态。
- 仓库 Issue 页面改为读取真实接口，支持创建 Issue、刷新列表、错误提示和空状态，不再使用原型模拟数据。

### 未实现

- Issue 标签和指派尚未接入。
- 在线编辑器和 Run 接管仍未接入持久化后端。

### 已知问题

- 当前创建 Issue 的作者默认使用 `web-user`；后续需将当前认证用户身份注入写入接口。
- Dependabot alerts API 对当前环境返回 HTTP 401，无法读取具体安全告警。

### 测试结果

- `cargo build --workspace`、`cargo test --workspace`、`cargo clippy --workspace -- -D warnings`、`cargo fmt --check` 通过。
- `npm run typecheck`、`npm run build`、`git diff --check` 通过。

### 演示命令

```sh
curl -H "authorization: Bearer $JEWEL_API_TOKEN" \
  http://127.0.0.1:3000/api/v1/repositories/acme/api/issues
curl -X POST -H "authorization: Bearer $JEWEL_API_TOKEN" \
  -H 'content-type: application/json' \
  -d '{"title":"Handle empty payload","body":"Add a regression test."}' \
  http://127.0.0.1:3000/api/v1/repositories/acme/api/issues
```

## 2026-12-14 Run 事件实时刷新

### 已实现

- Run 事件流接口在发送已有事件后保持连接，持续检查新增事件并以 SSE 推送；Run 不存在时返回 404。
- Run 详情页在加载历史事件后建立带当前 Bearer 会话令牌的流式请求，收到事件即刷新 Run、事件和 Job 数据，离线断开时保留已有内容。

### 未实现

- Run 接管锁、人工编辑回交和实时日志/产物分段上传仍未接入。

### 已知问题

- 当前 SSE 以固定 2 秒间隔读取 SQLite 事件表；后台调度器接入后应改为数据库通知或内部广播，减少轮询。

### 测试结果

- `cargo fmt --check`、`cargo check --workspace`、`npm run typecheck` 通过；静态构建产物随后同步更新。

### 演示命令

```sh
curl -N -H "authorization: Bearer $JEWEL_API_TOKEN" \
  http://127.0.0.1:3000/api/v1/runs/<id>/events/stream
```

## 2026-12-14 Web 交互补齐与构建验证

### 已实现

- 顶部通知按钮接入可操作的通知中心弹层，展示待人工处理 Run、Run 总数和部署记录，并提供对应导航入口。
- 移动端增加浮动新建 Task 按钮，沿用原型的底部导航和响应式布局。
- 仓库页的克隆按钮展示当前仓库真实 Smart HTTP 地址；关注按钮提供可见的关注/已关注状态切换。
- 统一扩展弹层类型边界，避免把非表单操作误传给资源创建 API；仓库页继续读取真实 Git tree/blob/commit/branch 数据。

### 未实现

- 在线编辑器和 Run 接管仍未接入持久化后端；SSE 自动刷新已接入 Run 详情页。

### 已知问题

- Dependabot alerts API 对当前环境返回 HTTP 401，无法读取具体安全告警；Actions 页面可确认最新 CI #69（commit `e54b4ed`）成功。

### 测试结果

- `npm run typecheck` 通过。
- `npm run build` 通过，已更新 `web/dist` 静态产物。
- `cargo build --workspace`、`cargo test --workspace`、`cargo clippy --workspace -- -D warnings`、`cargo fmt --check` 通过。
- `git diff --check` 通过。

### 演示命令

```sh
cd web
npm run typecheck
npm run build
```

## 2026-12-14 部署配置生成、并发门禁与自动回滚

### 已实现

- 部署 API 现在可通过已纳管且角色为 `deploy` 的服务器，经已验证 host key 的 SSH NDJSON 通道调用节点 `deploy.plan`。
- `execute` 要求计划 revision 与持久化 Deployment revision 完全一致，并把节点 journal 状态映射回 Deployment 状态。
- 增加 `status`、`cancel` 和 `renew` 控制入口，复用节点幂等 journal、取消和租约机制；未配置 SSH 私钥、目标角色错误或 host key 未确认时明确拒绝。
- `jewel-node` 部署计划增加 TCP、HTTP 和 argv command 三类健康检查；健康检查连续重试失败后执行预校验的 rollback steps，并将结果写入 journal（`rolled_back` 或 `rollback_failed`）。
- `jewel-actions` 解析 `.jewel/jewel.yml` 的 `deploy` 段，生成 compose/systemd/script 的受限 argv 计划；Server 提供 `/deployments/{id}/plan` 转换接口。
- Deployment 执行前以事务原子 claim 同一目标，已有 `deploying/verifying` 部署时返回冲突，避免步骤交错；回滚可配置独立健康检查。
- Job 提供真实 `exec.spawn` 执行入口：仅连接已确认的 `worker` 节点，并拒绝 presubmit/periodic Job 请求 secrets。

### 未实现

- `/deployments/{id}/plan` 可从请求配置或 Deployment revision 对应的 bare Git `.jewel/jewel.yml` 生成计划，但尚未绑定受保护分支 postsubmit 门禁。
- 尚未实现后台调度队列、自动回滚后的后续 Task 自动创建和真实部署回流。
- Job 已由后台队列调度，支持实时日志分段、取消和产物上传；仍未实现自动回滚后的后续 Task 自动创建和真实部署回流。

### 已知问题

- 当前节点 `deploy.plan` 仍执行受限 argv 步骤，部署计划的来源和权限策略需要接入 Run 的受保护分支 postsubmit 门禁。
- 远端节点必须预装 `~/.jewel/bin/jewel-node`，API 不会隐式上传或替换节点二进制。

### 测试结果

- `cargo build --workspace`、`cargo test --workspace`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo fmt --all -- --check` 通过。
- 节点集成测试覆盖健康检查失败、rollback step 成功和 `rolled_back` journal 结果。
- Actions 单元测试覆盖 compose plan 生成与 shell-like 配置拒绝；Store 保留部署 claim 的原子并发门禁。
- 远端 Docker 构建已通过（Next.js 静态导出与 Rust release 编译均成功）；旧线上端口 `33100` 占用导致隔离 Compose 实例尚未启动，需使用独立宿主端口重试。

### 演示命令

```sh
curl -X POST -H 'content-type: application/json' \
  -d '{"plan":{"plan_id":"plan-1","revision":"<sha>","steps":[]},"lease_seconds":300}' \
  http://127.0.0.1:3000/api/v1/deployments/<id>/execute
curl -X POST http://127.0.0.1:3000/api/v1/deployments/<id>/status
```

## 2026-12-14 Pull Request 真实 Git diff

### 已实现

- `jewel-git` 增加受限的 source/target 分支 unified diff 读取，禁止 shell 拼接并限制返回体为 2 MiB。
- Rust API 提供 `GET /api/v1/pull-requests/{id}/diff`，按 PR 绑定仓库和分支读取真实 bare Git 对象库；仓库不存在、分支不存在或 diff 超限时返回明确错误。
- Pull Request 页面改为展示真实 Git diff，不再渲染原型模拟变更；审校决策使用持久化 `approve`/`request_changes` 值。

### 未实现

- diff 行级评论、在线编辑、Patch 应用和 blame 仍未接入。

### 已知问题

- diff 接口仅支持已存在的本地 bare 分支；尚未接入远程 CI 检查状态和多审校结果聚合。

### 测试结果

- `cargo build --workspace`、`cargo test --workspace`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo fmt --all -- --check` 通过；Git 集成测试实际验证分支 diff 和大小门禁。
- `npm run typecheck`、`npm run build`、`python -m pytest agent`、`docker compose config`、`git diff --check` 通过。
- Docker daemon 当前不可连接，无法在本机运行 Compose 镜像和完整 E2E；GitHub Actions CI #62 已针对上一提交启动。

### 演示命令

```sh
curl 'http://127.0.0.1:3000/api/v1/pull-requests/<id>/diff'
```

## 2026-12-14 Git 浏览 API 与真实仓库页面

### 已实现

- `jewel-git` 增加只读 bare 仓库浏览能力：提交树、UTF-8 文件内容、提交历史和分支头；所有 ref/path 均经过边界校验，文件读取限制为 1 MiB。
- Rust API 提供 repository tree/blob/commits/branches 入口，数据直接来自 Git 对象库，不使用前端模拟文件列表。
- 仓库页面的代码、提交和分支标签已连接这些 API；文件树可打开真实 blob，空仓库显示明确状态。

### 未实现

- diff/blame、在线编辑与提交仍未接入。

### 已知问题

- 当前 Git 浏览 API 返回 UTF-8 文本；二进制 blob 会显示为不可浏览，超大文本需使用 Git 客户端。

### 测试结果

- 本地 `cargo build --workspace`、`cargo test --workspace`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo fmt --all -- --check` 通过；`jewel-git` 集成测试实际创建 bare 仓库、提交文件并验证树/blob/历史/分支读取。
- 前端 `npm run typecheck`、`npm run build` 通过。

### 演示命令

```sh
curl 'http://127.0.0.1:3000/api/v1/repositories/acme/api/tree?ref_name=main&path=src'
curl 'http://127.0.0.1:3000/api/v1/repositories/acme/api/commits?ref_name=main&limit=20'
```

## 2026-12-13 Next.js 前端迁移

### 已实现

- 前端改为 Next.js + React + TypeScript + Tailwind CSS，并使用静态导出嵌入 Rust 单二进制。
- 按 UI 原型落地工作台、Runs、Run 三栏详情、仓库内页、Pull Request 审校、服务器池、模型、部署、管理、个人设置、登录/安装和状态页。
- 统一实现原型中的窄侧栏、状态语义色、渐变主按钮、深浅色主题、令牌连接弹层和移动端底部导航。
- 页面数据通过现有 REST API 读取或写入，令牌保存在当前浏览器 localStorage；未接入的编辑器区域显示明确空状态，不使用原型模拟数据。
- Dockerfile 增加 Node 构建阶段，生成的 Next 静态资源由 Rust 的 `/_next/*` 嵌入路由提供。

### 未实现

- 在线编辑器和浏览器截图回归仍未接入；Issue 生命周期、SSE 自动刷新和网页文件树/文本查看已接入真实 API。

### 已知问题

- Next 静态导出使用 hash 深链接，服务端未提供独立的服务端渲染页面；直接访问任意 hash 仍从工作台加载后由浏览器切换。
- 当前服务使用实例级 Bearer token，首次访问远程实例需要在令牌弹层粘贴管理员令牌。

### 测试结果

- `npm run typecheck` 通过。
- `npm run build` 通过，Next 静态导出生成 `web/dist`。
- `cargo fmt --check`、`cargo build --locked`、`cargo test --locked`、`cargo clippy --all-targets --locked -- -D warnings` 通过。
- 本机 Rust 服务实际返回 Next HTML、`/_next` JavaScript/CSS、`/manifest.webmanifest` 和 `/sw.js`。

### 演示命令

```sh
cd web
npm ci
npm run typecheck
npm run build
cd ..
cargo run -p jewel-server -- serve
```

## 当前集成进度（持续更新）

### 已实现

- HTTP 服务现在将 Repository、Task、Run 和 RunEvent 持久化到 SQLite；Run 状态迁移复用 `jewel-core` 的唯一迁移表，并以事务方式追加事件。
- 提供 Repository/Task/Run REST 入口、Run 事件回放入口和 SSE 事件流入口；非法迁移返回冲突错误而不是修改数据库。
- 嵌入式 dashboard 已从模拟 Run 数据改为读取真实 API，支持创建仓库、创建 Task、启动 Run、查看 Run 列表和事件时间线，并保留移动端布局。
- Git Smart HTTP 的基础 discovery、`git-upload-pack` 和 `git-receive-pack` 路由已接入，使用受限的系统 Git 子进程、bare 仓库路径校验和请求体上限。
- Run API 已增加持久化 workflow gate：按状态推进 Agent/PR/审校/合并/部署/验证/回滚路径，并对 `human_required` 与 `agent_plus_human` 保留人工批准门禁。
- 已增加最小可验证 Pull Request/Review 持久化闭环：创建 PR、提交 `approve`/`request_changes`/`comment` 审查、列出审查记录，并要求批准审查后才能合并。

### 未实现

- 当前 API 可通过 `JEWEL_API_TOKEN` 启用 Bearer 认证；Git Smart HTTP 尚未接入账号、受保护分支和并发合并策略；Git SSH、账号权限、PR、真实 Agent/Runner/部署适配仍未接入。

### 已知问题

- 当前 Task/Run API 是开发阶段的持久化垂直切片；未设置令牌时只应绑定可信回环/私有网络，状态推进入口尚未绑定用户身份、审计操作者或后台调度器。
- workflow gate 当前是单进程 API 驱动的确定性适配器，尚未连接真实 Agent、Runner、SSH 节点、部署目标或 PR 数据模型。
- PR/Review 当前尚未绑定用户身份、分支保护检查、Git 三方合并或冲突检测；合并接口只改变持久化状态。

### 测试结果

- 本次增量已通过：`cargo fmt --all -- --check`、`cargo build --workspace --offline`、`cargo test --workspace --offline`、`cargo clippy --workspace --all-targets --offline -- -D warnings`、`python -m pytest agent`、`docker compose config` 和 `git diff --check`。
- HTTP 实际验收已通过：Bearer token 无凭证返回 401；带凭证可创建 Repository、Task、Run，迁移并回放 RunEvent，且 Smart HTTP discovery 返回 200。`cargo deny check` 当前仅因无法连接 RustSec advisory-db 网络失败，未发现本地依赖诊断结果。

### 演示命令

```sh
docker compose up -d --build jewel
curl -X POST http://127.0.0.1:3000/api/v1/repositories \
  -H 'content-type: application/json' \
  -d '{"owner":"acme","name":"api"}'
curl http://127.0.0.1:3000/api/v1/repositories
```

## M1 Forge 核心（已完成可验证核心）

### 已实现

- `jewel-core` 身份、组织成员与角色权限模型，以及 Repository、Issue、Pull Request、Review 领域类型。
- M11 外部身份/对象与检查、标签等扩展字段预留。
- `jewel-git` 安全路径约束、bare 仓库初始化和无 shell 的 upload-pack/receive-pack 接口。
- 相关单元测试与实现边界说明见 `docs/REFERENCES.md`。

### 未实现

- Git SSH 全功能协议服务、Forge 持久化 CRUD 与外部平台同步。

## M0 工程脚手架（已完成）

### 已实现

- Cargo workspace 与主提示词要求的 12 个 Rust crate 骨架。
- `jewel-core` 的 UUIDv7 ID 新类型、UTC `jiff::Timestamp` 时间别名、Run 状态迁移基础与日志脱敏函数。
- `jewel-store` 的 SQLite WAL 连接、只追加 AuditLog 写入和 XChaCha20-Poly1305 信封加解密基元。
- `jewel-server` 的 `serve`、`migrate`、`doctor`、`gen-master-key` 命令骨架。
- GPL 标识、基本工程约定、首批 ADR 与 CI 骨架文档。

### 未实现

- Forge、SSH 节点、Agent、Actions、编排、Web UI、打包和 E2E 均待后续里程碑实现。
- 数据库正式迁移文件、HTTP API、前端嵌入和 Docker Compose 待后续实现。

### 已知问题

- 当前 `serve` 仅初始化存储并输出启动信息，尚未监听 HTTP 端口。
- `doctor` 当前检查 Git、数据目录和 HTTP 端口；完整配置与端口检查待补齐。

### 测试结果

- 已通过：`cargo build --workspace`、`cargo test --workspace`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo fmt --all -- --check`。
- `cargo deny check` 已通过；当前仅保留重复依赖与未使用许可证白名单提示。

## M4 Agent 运行时与网关（离线核心已完成）

- `jewel-gateway` 提供 `ModelProfile` 与上下文、输出、短期令牌预算校验。
- `agent/` 提供规范事件、工具 allow-list、提示数据边界、mock loop 与脱敏 checkpoint。
- 外部 CLI/ACP 适配未实现；当前实现不宣称具备外部连接能力。

## M2 SSH 服务器池与节点 RPC（核心边界已实现）

### 已实现

- `jewel-ssh`：服务器模型、必需的 OpenSSH host-key 指纹确认、相对路径安全校验、argv 命令模型、sandbox 后端选择与确定性单测。
- `jewel-node`：NDJSON JSON-RPC 请求/响应编解码、部署步骤与 revision 幂等计划模型、健康/容量感知且稳定的节点调度选择与单测。

### 明确未实现

- 尚未实现 `russh` 网络客户端、连接池、远程执行或真实 host-key 读取；当前 crate 只提供其适配器必须遵守的可验证策略边界。
- 尚未实现 Docker Compose 集成、sandbox 进程启动、节点 daemon 生命周期和持久化部署状态。

### ADR

- M2 采用 argv 而不是 shell 字符串，并把 host-key 指纹确认置于连接适配器之前；NDJSON 每行一个 JSON 值，部署 revision 是重试幂等键。详见 `docs/adr/0006-m2-node-boundaries.md`。

### 演示命令

```sh
cargo run -p jewel-server -- gen-master-key
JEWEL_DATA_DIR=./data cargo run -p jewel-server -- migrate
JEWEL_DATA_DIR=./data cargo run -p jewel-server -- doctor
```

## M3 Actions 与部署策略（离线核心已完成）

### 已实现

- `jewel-actions` 支持三种 workflow 搜索目录、基础 job/step/env/needs 解析。
- 对未知 action 明确报错，仅接受 `actions/checkout`，避免静默忽略不支持语法。
- 提供部署策略与健康检查类型边界，供后续 M5 编排接入。

### 未实现

- Forgejo runner ConnectRPC、沙箱执行、日志持久化、密钥下发和真实远程部署。
- 跨地域传输、租约回滚与 Docker Compose 部署。

### 已知问题

- 当前解析器是离线策略校验器，不是完整 GitHub Actions 解释器。

### 测试结果

- `cargo fmt --all -- --check`、`cargo build --workspace`、`cargo test --workspace`、`cargo clippy --workspace --all-targets -- -D warnings` 通过。

### 演示命令

```sh
cargo test -p jewel-actions
```

## M1 Git 合并边界（可验证核心增强）

### 已实现

- 新建 bare 仓库时设置请求的默认分支，避免 HEAD 仍指向 `master`。
- 增加分支名校验、受保护分支拒绝和 Agent 只能推送 `agent/*` 的策略函数。
- 增加 `git update-ref` compare-and-swap 更新和无工作目录的 `merge-tree`/`commit-tree` 原子合并路径。
- PR 合并入口在源 ref 存在时执行真实 Git 合并，冲突返回 409，不再只修改数据库状态。

### 未实现

- Git SSH 服务、公钥账号映射、HTTP 接收包的真实用户权限和 pre-receive 钩子仍未接入。

### 已知问题

- 公开 API 当前仍使用实例级 Bearer token，尚未绑定本地用户或 Agent 账号。
- 空仓库或缺少目标 ref 时，PR 仍由持久化审查门禁处理，真实合并会等待初始化提交。

### 测试结果

- `cargo test -p jewel-git -p jewel-server`、Clippy 和格式检查通过。

### 演示命令

```sh
cargo test -p jewel-git -p jewel-server
```

## M4 网关契约（短期令牌核心已实现）

### 已实现

- `ModelProfile` 增加服务端 base URL、加密密钥引用、作用域、harness 引用和适配状态字段。
- `GatewayToken` 绑定 `run_id`、模型、过期时间和输入/输出累计预算，过期、串 Run、串模型和超预算请求会被拒绝。
- 令牌随机值只作为短期凭据返回，模型档案不保存明文 API key。

### 未实现

- 尚未提供 OpenAI/Anthropic HTTP 代理、流式透传、真实用量记账或 Rust-Python 进程桥接。

### 已知问题

- 令牌吊销目前依赖 Run 生命周期外部删除，尚未接入持久化令牌黑名单。

### 测试结果

- `cargo test -p jewel-gateway`、Clippy 和格式检查通过。

### 演示命令

```sh
cargo test -p jewel-gateway
```

## M6 Web UI（真实 API 工作台壳增强）

### 已实现

- dashboard 继续读取真实 Repository、Task、Run 和 RunEvent API，不再使用原型模拟数据。
- 增加 Run 详情的时间线、状态操作按钮、筛选、仓库深链接、服务器/模型/部署/管理/个人设置入口。
- 增加移动端底部导航、状态语义色、深链接页面和 PWA manifest/service worker 壳。
- 增加 `/manifest.webmanifest` 与 `/sw.js` 静态入口，并保留无 Node 运行时启动方式。

### 未实现

- 尚未接入完整 React/Vite 源码、文件编辑器、PR 审阅、服务器向导、真实 SSE 自动补事件和浏览器截图回归。

### 已知问题

- 未连接的页面会显示明确的未接入提示，不显示伪造的服务器、模型或部署记录。

### 测试结果

- `cargo test -p jewel-server`、Clippy、格式检查和静态资源 diff 检查通过。

### 演示命令

```sh
cargo run -p jewel-server -- serve
```

## 2026-12-13 集成验证记录

### 已验证

- 全仓 `cargo fmt --all -- --check`、`cargo build --workspace --locked`、`cargo test --workspace --locked`、`cargo clippy --workspace --all-targets --locked -- -D warnings` 和 `python -m pytest agent` 通过。
- `docker compose config` 通过，Compose 保持 Jewel 服务不挂载 `docker.sock`。
- 本地 Rust 服务实际通过 `/healthz`、`/manifest.webmanifest`、Repository/Task/Run API 和 Git Smart HTTP discovery。
- 在临时 bare 仓库上真实推送 `main` 与 `agent/run-1`，创建 PR、提交批准审校，并由 API 完成 `merge-tree`/`commit-tree` 合并；目标分支 HEAD 已前进。
- 使用用户提供的 SSH 私钥连接 `ly@208.68.182.185`，通过远端 Rust Docker 构建出 Linux 二进制，在服务器回环 `127.0.0.1:33100` 启动并实际通过 healthz、PWA manifest、状态 API 和 Git discovery，随后已清理测试进程与临时文件。
- GitHub Actions 最近 8 次运行均为 `completed / success`，最新提交 `e494af2` 的 CI 已通过。
- `cargo deny check` 通过，只有未使用许可证白名单和重复依赖提示；本机未安装 `cargo-audit`，CI 会安装后执行。

### 当前阻塞

- 本机 Docker daemon 不可用，`scripts/e2e-demo.sh`、镜像构建、Compose 运行时和 16 步演示尚未在本机完成。
- GitHub Dependabot alerts 匿名 API 返回 401，公开接口未提供告警详情；当前没有公开的 Dependabot 更新 PR，依赖锁文件已由 CI 的 `cargo deny` 检查。
- M2/M3/M4/M8/M9/M10/M11 的真实 SSH、节点、模型 HTTP、OAuth、Docker Engine、ACME 和跨地域执行仍是未接入适配器，状态文档中的各节已分别列明。

### 可复现命令

```sh
cargo fmt --all -- --check
cargo build --workspace --locked
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
python -m pytest agent
docker compose config
sh scripts/e2e-demo.sh
```

## M5 Run 编排（离线闭环已完成）

### 已实现

- `jewel-orchestrator` 提供 Task/Run、事件序号、审校结果、确定性门禁、返工上限和合并策略。
- 默认 `human_required` 需要人工批准；健康检查失败会进入回滚终态。
- 状态机图与 Rust 迁移事实源见 `docs/run-state-machine.md`。

### 未实现

- 数据库事务、真实 Agent/SSH/CI/部署适配、合并池和接管锁。

### 已知问题

- 当前闭环是可注入 transport 的领域编排核心，尚未连接网络服务与持久化仓储。

### 测试结果

- 已覆盖打回返工后批准、人工批准门禁、健康检查失败回滚和确定性门禁拒绝；workspace Rust 检查通过。

### 演示命令

```sh
cargo test -p jewel-orchestrator
```

## M6 Web UI（首版可嵌入壳已完成）

### 已实现

- Rust 服务提供 `/healthz`、`/readyz`、`/api/v1/status`、审计写入入口和嵌入式静态 UI。
- `web/dist` 提供无 Node 运行时依赖的工作台壳，含响应式布局、状态卡片、Run 列表和移动端底部导航。

### 未实现

- React/Vite 开发源、完整原型页面、编辑器与 Playwright 验收；当前 dashboard 已连接 REST，Run 事件已有回放和 SSE 接口。

### 已知问题

- 当前 `web/dist` 是可运行的无 Node 运行时壳，完整 SPA 构建链和编辑器仍待补齐。

### 测试结果

- Rust workspace 的 build、test、clippy 和 fmt 检查通过。

### 演示命令

```sh
JEWEL_DATA_DIR=./data cargo run -p jewel-server -- serve
curl http://127.0.0.1:3000/healthz
```

## M7 打包、备份与加固（基础能力已实现）

### 已实现

- `jewel-server backup --output <目录>` 将 WAL checkpoint 后的 SQLite 数据库、bare repositories 和 manifest 一起保存。
- `jewel-server restore --input <目录>` 校验备份结构后以临时文件切换数据库，并恢复仓库文件。
- HTTP `/metrics` 提供 Prometheus 文本格式的基础进程指标；`serve`/`migrate` 会自动创建数据目录。
- CI 同时运行 Rust 质量门禁和 `agent/` Python 测试；供应链检查仍由 CI 执行。
- 提供非 root、多阶段 `Dockerfile`、Compose 服务、`.env.example` 和 `scripts/e2e-demo.sh` 基础 smoke E2E。
- 新增 `docs/ARCHITECTURE.md`、`docs/API.md`、`docs/OPERATIONS.md`、`docs/SECURITY.md`。

### 未实现

- musl 发布物/SBOM、完整 11 步产品 E2E、速率限制/CSRF、安全响应头和系统性密钥扫描。
- 真实 M1–M6 API/SSH/Agent/Actions/部署连接和前端完整页面。

### 已知问题

- 当前 backup/restore 不包含主密钥，符合密钥单独保管原则；恢复前应停止 Jewel 服务，避免运行中的写入覆盖恢复结果。
- `/metrics` 目前是基础占位指标，真实 Run、队列、网关、部署和服务器指标需在持久化服务接入后补齐。

### 测试结果

- `cargo fmt --all -- --check`、`cargo build --workspace`、`cargo test --workspace`、`cargo clippy --workspace --all-targets -- -D warnings` 通过。
- Python `pytest agent` 通过（2 tests）。备份/恢复 smoke test 通过。
- `docker compose config` 已通过；容器镜像构建与 Linux Docker E2E 需在本机 Docker daemon 可用时继续执行。
- GitHub Actions 最近运行的 Rust 编译、测试、Clippy 已通过；此前失败原因为 `cargo deny` 检出 `libsqlite3-sys`/`chrono` advisories，已升级 SQLx/SQLite 并改用 jiff。

### 演示命令

```sh
cargo run -p jewel-server -- migrate
cargo run -p jewel-server -- backup --output ./backup
cargo run -p jewel-server -- restore --input ./backup
docker compose up -d --build
sh scripts/e2e-demo.sh
```

## M8 Harness 预适配（离线核心已实现）

### 已实现

- `agent/jewel_agent/harness.py` 定义版本化 HarnessProfile、规范事件、候选筛选、离线评测和 AdaptationReport。
- 内置 `jewel-native` 等保守档案，支持 `apply_patch`、精确替换和文本工具编辑格式，档案可由 TOML 扩展。
- 评测记录工具调用解析失败、编辑失败、提示注入抵抗、步数、token 和费用估算，并支持费用上限阻止自动选型。
- 假夹具测试覆盖正确档案选型、TOML 加载、规范事件排序和提示注入数据边界。

### 未实现

- 尚未连接真实模型、Rust 网关 HTTP 端点或外部 ACP CLI。
- 真实模型评测仍需管理员在确认费用后手动运行。

### 已知问题

- 本地 Python 3.10 只用于开发测试，正式包仍要求 Python 3.11 或更新版本。
- 离线夹具只用于验证适配逻辑，不代表模型的通用能力排名。

### 测试结果

- `python -m pytest agent`：5 项通过。
- `git diff --check`：通过。

### 演示命令

```sh
python -m pytest agent
```

## M9/M10 安全边界（类型化核心已实现）

### 已实现

- `jewel-node` 增加枚举化 Docker 方法、受管资源判断、破坏性动作确认、日志密钥打码和回环端口校验。
- `jewel-proxy` 增加 ASCII DNS 校验、允许后缀校验、已纳管服务器上游模型和 `X-Forwarded-*` 重写策略。
- 新增 ADR 0008，明确不把 `docker.sock` 暴露给 Jewel，不接受任意 Docker 命令或任意代理 URL。

### 未实现

- 尚未连接真实 Docker Engine、Compose、russh direct-tcpip、ACME 或动态 TLS 服务。

### 已知问题

- 当前实现只提供可测试策略边界，不能单独完成容器管理或 HTTPS 代理。

### 测试结果

- `cargo test -p jewel-node -p jewel-proxy` 通过。

### 演示命令

```sh
cargo test -p jewel-node -p jewel-proxy
```

## M9 节点 Docker 参数适配（本次增量）

### 已实现

- `jewel-node` 将 Docker 查询、日志、统计、启停、镜像、卷、网络和磁盘操作映射为固定的参数数组，不经过 shell 拼接。
- Compose 操作要求项目目录位于纳管根目录内，项目名使用受限字符集，并为启动/停止添加固定安全参数。
- 资源分隔符、受管资源和精确确认仍由统一策略校验，命令生成单测覆盖资源逃逸与非受管破坏操作。
- 节点可用 Tokio 子进程执行已生成的参数数组，统一处理超时、启动失败、退出码和 UTF-8 输出错误。

### 未实现

- 尚未连接 Docker Engine API、远程 SSH stdio RPC、实时 stats 流、镜像保留回收和权限中间件。

### 已知问题

- `DockerCommand` 仍需接入 SSH stdio RPC 和调用方的密钥打码审计，当前执行器本身不保存 Docker 凭据。

### 测试结果

- `cargo fmt --check`、`cargo test -p jewel-node` 和 `cargo clippy -p jewel-node --all-targets -- -D warnings` 通过，9 项节点测试全部通过。

### 演示命令

```sh
cargo test -p jewel-node
```

## M8 Harness 目录适配（本次增量）

### 已实现

- 增加 `harness-catalog.toml` 和四个内置档案，模型家族可以通过 TOML 改变候选顺序，不需要改代码。
- Python 3.10 无 `tomllib` 时也能读取该目录格式，适配报告继续记录候选、门槛和费用结果。
- 新增 `docs/HARNESS.md`，说明档案、目录和报告的使用边界。

### 未实现

- 真实模型 HTTP 评测、费用确认 UI、报告持久化和 Run 遥测尚未接入。

### 已知问题

- 当前目录只影响离线候选排序，模型能力仍由假模型夹具决定。

### 测试结果

- `python -m pytest agent`：6 项通过。

### 演示命令

```sh
python -m pytest agent
```

## M10 代理路由安全核心（本次增量）

### 已实现

- `jewel-proxy` 增加经过校验的路由表快照，替换时整体验证并原子切换，查找不会看到半套配置。
- 增加部署声明端口校验和回环绑定校验，拒绝将应用端口绑定到 `0.0.0.0` 等公网地址。
- 转发头清理覆盖 `X-Forwarded-*` 和 hop-by-hop 头，代理根据真实请求重新写入转发信息。

### 未实现

- 尚未接入 hyper/rustls 转发循环、SSH direct-tcpip、ACME 证书、访问控制和运行时指标。

### 已知问题

- 路由表是可复用的内存安全核心，服务端仍需把它连接到真实监听器和纳管服务器通道。

### 测试结果

- `cargo fmt --check`、`cargo test -p jewel-proxy` 和 `cargo clippy -p jewel-proxy --all-targets -- -D warnings` 通过。

### 演示命令

```sh
cargo test -p jewel-proxy
```

## M11 OAuth 协议安全核心（本次增量）

### 已实现

- `jewel-core` 固定 GitHub 与 Gitee 的授权和令牌端点，区分登录最小权限与迁入升级权限。
- 授权 URL 统一加入 PKCE S256、会话 state 和严格的 HTTPS/回环重定向校验，避免适配器自行拼接参数。
- 增加 state 匹配校验和 URL 编码单测，登录流程不会默认申请仓库写权限。

### 未实现

- 尚未接入 OAuth 回调 HTTP 客户端、加密配置、令牌刷新、会话绑定和真实提供方 API。

### 已知问题

- 当前核心只生成和校验协议数据，调用方必须把 state 绑定到短期本地会话后再交换授权码。

### 测试结果

- `cargo fmt --check`、`cargo test -p jewel-core` 和 `cargo clippy -p jewel-core --all-targets -- -D warnings` 通过。

### 演示命令

```sh
cargo test -p jewel-core
```

## M11 镜像迁入执行器（本次增量）

### 已实现

- ImportItem 新增受限执行入口，按任务和目标命名空间创建目录后运行 `git clone --mirror`。
- 固定 `protocol.file.allow=never`、`protocol.ext.allow=never`、`transfer.fsckObjects=true`，禁用终端凭据提示并设置 10 分钟超时。
- 成功、失败和超时都会回写 ImportItem 与 ImportJob 状态，错误只返回固定摘要，任务游标可用于恢复。

### 未实现

- 当前执行器只处理无需交互凭据的 HTTPS 公共源，PAT/GIT_ASKPASS、OAuth 令牌交换和外部仓库发现尚未接入。

### 已知问题

- 迁入结果尚未自动创建 Jewel Repository，也尚未导入 PR、Issue、评论、贡献者别名或生成完整迁入报告。

### 测试结果

- `cargo fmt --check`、`cargo build`、`cargo test`、`cargo clippy -- -D warnings` 和 `python -m pytest agent` 通过。

### 演示命令

```sh
curl -X POST http://127.0.0.1:3000/api/v1/import-jobs/<job-id>/items/<item-id>/run
```

## M3 Actions 计划器（解析边界已增强）

### 已实现

- 工作流支持标准 `runs-on`（兼容旧的 `runs_on` 输入）、`needs` 拓扑排序和依赖循环检测。
- 识别 `push`、`pull_request`、`workflow_dispatch`、`schedule`、`jewel.merged`、`jewel.run`，未知触发器和未知 action 明确报错。
- 提供基础变更路径匹配和 registry/git-build/relay 传输策略选择函数。

### 未实现

- 尚未执行完整 Actions 语法、Forgejo ConnectRPC runner、Secrets 分级下发、真实节点部署或跨地域断点续传。

### 已知问题

- 路径匹配是离线 glob 子集，不宣称兼容全部 GitHub Actions 表达式。

### 测试结果

- `cargo test -p jewel-actions`、Clippy 和格式检查通过。

### 演示命令

```sh
cargo test -p jewel-actions
```

## M11 OAuth 与迁入边界（数据模型与校验已实现）

### 已实现

- `jewel-core` 增加外部身份、导入任务/条目状态和提供方固定主机校验。
- 镜像克隆参数固定启用 `protocol.file.allow=never`、`protocol.ext.allow=never` 与 `transfer.fsckObjects=true`，令牌不进入命令参数。
- `jewel-store` 预留 `external_identities`、`import_jobs`、`import_items` 表，可保存游标和失败计数以便恢复。
- 增加仓库名校验和导入日志令牌打码测试。

### 未实现

- GitHub/Gitee OAuth 授权回调、仓库发现、API 分页、真实镜像克隆和 PR/Issue 迁入尚未接入。

### 已知问题

- 当前导入状态表还没有 REST 管理入口，也没有后台恢复 worker。

### 测试结果

- `cargo test -p jewel-core -p jewel-store` 通过。

### 演示命令

```sh
cargo test -p jewel-core -p jewel-store
```

## M2/M4/M5/M3 集成垂直切片（真实持久化入口已实现）

### 已实现

- 服务器池条目、模型档案、部署记录和部署状态均写入 SQLite，并通过 REST 读取或创建。
- 模型 API 只返回 API key 末四位，输入的完整密钥不会进入数据库字段。
- `group` Task 创建 Run 时自动建立 planner/coder 两个子 Run，可通过 children API 回放。
- Run workflow 支持 `request-changes`、`conflict`、`resolve-conflict`、返工上限和回滚后自动生成后续 Task。

### 未实现

- 服务器记录尚未由 russh 连接器探测，部署记录尚未驱动真实 jewel-node、Docker Compose 或健康检查。
- 子 Run 目前是持久化编排对象，尚未启动真实并行 Python Agent。

### 已知问题

- 新增 REST 仍使用实例级 Bearer token，账号角色和审计操作者待身份模块接入。

### 测试结果

- `cargo test -p jewel-store -p jewel-server`、Clippy 和格式检查通过。

### 演示命令

```sh
cargo test -p jewel-store -p jewel-server
```

## M11 迁入持久化入口（本次增量）

### 已实现

- 外部身份、ImportJob 与 ImportItem 已从 SQLite 预留表接成可读写 REST 入口。
- ImportItem 创建前固定校验 GitHub/Gitee HTTPS 来源主机、仓库名和目标路径，拒绝凭据、跨提供方和不安全名称。
- ImportJob 支持状态与游标更新，进程重启后可继续读取任务和条目，重复来源在同一任务内由唯一约束拒绝。

### 未实现

- GitHub/Gitee OAuth 授权回调、令牌刷新、仓库发现、真实镜像克隆以及 PR/Issue 迁入仍未接入。

### 已知问题

- 当前入口供受信任的管理员适配器使用，尚未绑定本地登录会话和角色权限。

### 测试结果

- `cargo fmt --check`、`cargo test -p jewel-store -p jewel-server` 和 `cargo clippy -p jewel-store -p jewel-server --all-targets -- -D warnings` 通过。

### 演示命令

```sh
curl -X POST http://127.0.0.1:3000/api/v1/import-jobs \
  -H 'content-type: application/json' \
  -d '{"user_id":"user-1","provider":"github"}'
curl -X POST http://127.0.0.1:3000/api/v1/import-jobs/<job-id>/items \
  -H 'content-type: application/json' \
  -d '{"source_url":"https://github.com/acme/api","target_owner":"acme","target_name":"api"}'
```

## M1 身份前置对象（持久化入口已实现）

### 已实现

- `users`、`organizations` 和组织成员关系表已加入 SQLite 初始化流程。
- 提供本地 User 与 Organization 的创建/列表 API，支持 E2E 在真实数据库中建立管理员和组织前置对象。

### 未实现

- 尚未接入密码哈希、会话、个人访问令牌、公钥认证和角色授权中间件。

### 已知问题

- 当前创建入口仍依赖实例级 Bearer token，不能代表完整登录系统。

### 测试结果

- `cargo test -p jewel-store -p jewel-server`、Clippy 和格式检查通过。

### 演示命令

```sh
cargo test -p jewel-store -p jewel-server
```

## M6 Web UI 图标与 Logo 修复

### 已实现

- 将原型中的线性 SVG 图标接入 Next.js、React、TypeScript 和 Tailwind CSS 前端，导航、搜索、指标卡、Run、仓库、PR、服务器与模型页面使用统一图标组件。
- 使用 `design/logo/jewel.svg` 作为正式 Jewel 标志，并通过 Rust 服务的 `/logo.svg` 路由提供容器内静态资源。
- Docker 构建阶段复制 `web/public`，避免生产镜像遗漏 Logo。

### 未实现

- 原型中尚未接入后端数据的编辑器、Issue 操作和部分向导仍保留明确的未接入状态。

### 已知问题

- GitHub Dependabot 告警接口需要认证，当前只能通过 CI 和本地依赖检查确认构建状态。

### 测试结果

- `npm run typecheck`、`npm run build` 通过。
- `cargo fmt --check`、`cargo build --locked`、`cargo test --locked`、`cargo clippy --locked -- -D warnings` 通过。
- 提交 `a93e8d4` 已部署到 `http://208.68.182.185:33100/`，容器健康检查通过；根页面、`/logo.svg`、Next.js CSS 与脚本资源均返回 HTTP 200。
- 208 服务器 `http://208.68.182.185:33100/` 实际渲染截图确认 Logo、导航图标和指标卡图标可见。
- GitHub Actions 提交 `5dfbb32` 的 CI 已通过。

### 演示命令

```sh
docker compose up -d --build
curl -I http://127.0.0.1:3000/logo.svg

## M3 Workflow Job 持久化与矩阵展开

### 已实现

- 工作流解析结果现在按依赖顺序展开为可持久化的 Job 实例。
- 支持 strategy.matrix 与兼容的顶层 matrix，包含笛卡尔积、include、exclude，单个 Job 最多 256 个组合。
- 新增 Run Job API，可创建、查询和推进 Job，记录信任级别、矩阵参数、运行节点、错误及起止时间。
- Job 状态迁移限制为 queued → running → succeeded/failed/cancelled，非法迁移返回冲突。

### 未实现

- Job 目前完成计划、持久化和依赖门禁，尚未由调度器自动分配到 SSH 节点执行。
- needs 依赖已保存到每个 Job 记录中，Job 启动时会检查所有前置实例已成功。

### 已知问题

- 工作流文件仍由 API 请求体提供，仓库内 .github/workflows 自动发现和提交触发器接入留待后续。
- include 的合并规则采用确定性子集展开，复杂表达式和动态矩阵暂不支持。

### 测试结果

- cargo fmt --all
- cargo test -p jewel-actions -p jewel-store --offline，7 + 9 项通过
- cargo check -p jewel-server --offline 通过

### 演示命令

- POST /api/v1/runs/<run-id>/jobs，提交包含 strategy.matrix 的 workflow YAML。
- GET /api/v1/runs/<run-id>/jobs，查看按依赖顺序生成的 Job 实例。
```

## M3 跨地域部署节点 journal 与租约 RPC

### 已实现

- `jewel-node` 新增 `deploy.plan`、`deploy.status`、`deploy.cancel` 和 `deploy.renew` 四个 NDJSON RPC 方法。
- 部署计划使用固定参数数组执行，按步骤写入原子替换的 JSON journal，记录 revision、下一步骤、已完成步骤、失败原因和租约过期时间。
- 重复提交相同 `deployment_id`、`plan_id` 和 revision 会返回已有 journal；同一 deployment ID 复用其他 revision 会被拒绝。
- 部署 ID 和步骤 ID 仅允许安全字符，租约限制为 1 秒至 24 小时；运行中的租约过期会转为 `lease_expired`，已完成步骤不会重复执行。
- journal 默认保存在 `JEWEL_NODE_STATE_DIR/deploys`，未配置时使用 `~/.jewel/deploys`，便于节点重启后查询状态。

### 未实现

- Jewel 服务端尚未把部署计划持久化到自身数据库，也未把 SSH 节点 journal 与网页部署中心串联成完整的实时编排流程。
- 当前取消操作在正在执行的外部进程完成后生效，尚未提供远程进程信号和 SSE 进度流。

### 已知问题

- journal 文件依赖节点本地文件系统，跨节点复制和多副本一致性仍需后续存储设计。
- 部署步骤输出只保留失败摘要，成功步骤的完整日志仍需接入受控日志存储。

### 测试结果

- `cargo fmt --check`、`cargo build --workspace --locked`、`cargo test -p jewel-node --locked`、`cargo check --workspace --locked` 和 `cargo clippy --workspace --all-targets --locked -- -D warnings` 通过。
- 新增重复计划幂等、revision 冲突、非法 ID、失败步骤、取消、租约过期和续租单元测试，共 13 项 jewel-node 测试通过。

### 演示命令

```sh
printf '%s\n' '{"id":1,"method":"deploy.plan","params":{"deployment_id":"demo-1","plan":{"plan_id":"plan-1","revision":"rev-1","steps":[]},"lease_seconds":300}}' | ~/.jewel/bin/jewel-node
printf '%s\n' '{"id":2,"method":"deploy.status","params":{"deployment_id":"demo-1"}}' | ~/.jewel/bin/jewel-node
```

## M2 节点链路探测 RPC

### 已实现

- `jewel-node` 新增 `node.link_probe`，在部署节点本地对指定主机和端口执行带超时的 TCP 连接探测。
- 返回可达性、毫秒级连接延迟和失败原因，不把链路失败误报为 RPC 崩溃；主机、端口和超时均经过边界校验。

### 未实现

- Jewel 服务端尚未把探测结果持久化到服务器链路指标，也未在部署策略选择和网页服务器详情中展示历史趋势。

### 已知问题

- 探测只测 TCP 建连，不代表 HTTP/TLS 应用层健康；应用层检查仍由部署流水线的健康检查负责。

### 测试结果

- `jewel-node` 单元测试覆盖可达端点、延迟返回和非法端口输入。

### 演示命令

```sh
printf '%s\n' '{"id":1,"method":"node.link_probe","params":{"host":"127.0.0.1","port":3000,"timeout_ms":1000}}' | ~/.jewel/bin/jewel-node
```

## M3 relay 产物分块传输

### 已实现

- `jewel-node` 新增 `artifact.have` 和 `artifact.put_chunk`，使用 SHA-256 内容寻址目录保存产物。
- 分块写入支持 offset、断点续传、最多 4 MiB 解码块、`identity`/`zstd` 编码和完成时摘要校验；校验通过后原子改名为最终产物。
- 产物目录位于节点状态目录的 `artifacts/` 下，控制通道断开后已写入的分块可以继续使用。

### 未实现

- Jewel 服务端已把 relay 传输接入 Job 产物上传/下载和过期回收；部署计划、预计耗时、跨地域策略选择和产物权限审计仍待补齐。

### 已知问题

- 当前分块元数据只通过文件长度推断已接收范围，未保存稀疏块 bitmap；调用方应按顺序上传分块，或在完成前重新发送缺失范围。

### 测试结果

- `jewel-node` 单元测试覆盖两段分块续传、最终 SHA-256 校验和 `artifact.have` 命中，共 15 项测试通过。

### 演示命令

```sh
printf '%s\n' '{"id":1,"method":"artifact.have","params":{"digests":["<sha256>"]}}' | ~/.jewel/bin/jewel-node
```

## 主页缓存修复与线上 E2E 验证

### 已实现

- 首页 HTML 响应增加 `Cache-Control: no-store`，前端图标和 Logo 更新不会被旧首页缓存覆盖。
- 208 服务器已部署提交 `ab5f7fa`，继续使用 `33100` 端口和原有数据卷。

### 未实现

- 浏览器通知铃铛仍只有视觉入口，通知列表接口尚未接入。

### 已知问题

- 开启 `JEWEL_API_TOKEN` 时，E2E 脚本需要通过环境变量提供同一令牌。

### 测试结果

- 线上容器状态为 healthy，首页、`/logo.svg` 和 `/healthz` 均返回 200。
- 线上首页返回 `Cache-Control: no-store`，渲染 HTML 含 26 个 SVG 图标。
- 208 服务器隔离端口 `3301` 上执行 `scripts/e2e-demo.sh` 的 11 步演示全部通过。
- 线上 `33100` 使用临时真实 Git 客户端创建并推送提交 `4eacd8c`，网页 API 读取 tree/blob/commits/branches，随后 clone 校验了 `README.md` 与 `src/main.rs`。

### 演示命令

```sh
JEWEL_API_TOKEN=<instance-token> \
JEWEL_HTTP_BIND=127.0.0.1:3301 \
JEWEL_E2E_URL=http://127.0.0.1:3301 \
COMPOSE_PROJECT_NAME=jewel-e2e-verify \
sh scripts/e2e-demo.sh
```

## M8 离线 Harness 预适配闭环

### 已实现

- 模型配置支持离线预适配入口，服务端对 Base URL、模型标识和协议执行确定性检查。
- 预适配结果持久化到 SQLite，记录检查项、得分、选中 Harness、适配状态和时间。
- 模型页面可以运行预适配并展开查看最近报告，后续 Run 读取更新后的 Harness 配置。
- E2E 演示新增第 12 步，验证报告保存和 `jewel-native@1` 选择。

### 未实现

- 尚未向真实模型端点发送评测请求，外部 CLI/ACP Harness 适配器仍未接入。

### 已知问题

- 离线预适配只验证配置边界，不能证明供应商端点实际支持工具调用或指定编辑格式。

### 测试结果

- 新增 SQLite 持久化测试通过，HTTP 实测成功创建模型、运行预适配并读取报告。
- `cargo fmt --check`、`cargo build --locked`、`cargo test --locked`、`cargo clippy --locked --all-targets -- -D warnings` 通过。
- `npm run typecheck`、`npm run build` 通过。

### 演示命令

```sh
curl -X POST http://127.0.0.1:3000/api/v1/models/<model-id>/adapt
curl http://127.0.0.1:3000/api/v1/models/<model-id>/adaptation-reports
```

## M2 jewel-node stdio RPC 垂直切片

### 已实现

- `jewel-node` 已提供可执行的 NDJSON JSON-RPC 进程，支持 `node.health`、`node.info` 和 `exec.spawn`。
- `exec.spawn` 仅接收参数数组，校验工作目录、环境变量、超时和 NUL 字符，不经过 shell 拼接，并在超时后终止子进程。
- `node.info` 探测 Git、bubblewrap、Docker 和 Podman 能力；Dockerfile 会同时构建并带出 `jewel-node` 二进制。

### 未实现

- Jewel 主服务尚未通过 russh 自动连接纳管服务器并启动远端 `jewel-node`，节点能力仍需由上层 SSH 连接器消费。
- worktree、文件监视、反向隧道和节点本地部署 journal 尚未接入。

### 已知问题

- 节点进程本身假设调用方已经建立受信任的 SSH stdio 通道，认证和审计仍由 Jewel SSH 连接器负责。

### 测试结果

- `cargo fmt --check`、`cargo build --locked`、`cargo test --locked` 和 `cargo clippy --locked --all-targets -- -D warnings` 通过。
- 本地 NDJSON 进程测试返回健康状态、Git 能力探测和参数数组执行结果，shell 元字符不会被解释。
- 隔离 Docker Compose 环境中的 `scripts/e2e-demo.sh` 11 步演示全部通过。

### 演示命令

```sh
printf '%s\n' '{"id":1,"method":"node.health","params":{}}' | cargo run -q -p jewel-node
COMPOSE_PROJECT_NAME=jewel-e2e sh scripts/e2e-demo.sh
```

## M2 russh 纳管与节点探测垂直切片

### 已实现

- `jewel-ssh` 已接入 russh，使用固定 host-key SHA-256 指纹和私钥认证建立 SSH 会话。
- 连接器通过固定的 `~/.jewel/bin/jewel-node` 命令交换 NDJSON，不接受远程 shell 命令字符串。
- 新增服务器 host-key 指纹持久化、兼容旧数据库的列升级，以及 `POST /api/v1/servers/{id}/probe` 探测入口。探测成功或失败会更新服务器状态。

### 未实现

- 服务器添加向导尚未自动读取指纹并写入专用密钥，连接池、断线重连和远程 node 部署仍需接入。
- 节点的 worktree、沙箱、反向隧道和部署 journal 尚未通过 SSH RPC 暴露。

### 已知问题

- 探测入口读取 `JEWEL_SSH_PRIVATE_KEY`，部署容器默认未配置该路径，未配置时会明确返回 503。
- 旧服务器记录没有历史指纹，必须重新确认指纹后才能探测。

### 测试结果

- russh ring 后端通过 `cargo check --locked`、Clippy 和相关 crate 测试，避免 Windows 构建依赖 NASM。
- 使用 208 服务器真实 OpenSSH host key、私钥和已部署的 `jewel-node` 完成 SSH 连接、指纹校验和 `node.health` 请求，返回 `status: ok`。

### 演示命令

```sh
curl -X POST http://127.0.0.1:3000/api/v1/servers/<server-id>/probe
```

## 认证与首次安装登录

### 已实现

- 首次启动在空数据库创建超级管理员 `admin`，随机生成一次性初始密码并写入数据目录的 `bootstrap-admin.txt`，不写入日志或响应。
- 新增 Argon2 密码哈希、30 天会话令牌、登录和凭据修改 API；会话令牌只保存 SHA-256 摘要。
- 首次登录返回强制改密状态，网页登录页引导管理员立即设置新的用户名和至少 12 位密码。
- 兼容原有 `JEWEL_API_TOKEN`，自动化脚本和维护调用继续可用；登录会话也可作为 Bearer 令牌访问受保护 API。

### 未实现

- 尚未提供登出、密码找回、登录失败限速和多因素认证。
- 普通用户的角色管理和细粒度会话撤销仍待后续权限里程碑。

### 已知问题

- 初始凭据文件由部署管理员通过服务器文件权限保护，完成首次登录后应手动删除该文件。
- 当前静态部署令牌和用户会话并存，生产环境仍建议只开放 HTTPS 或内网访问。

### 测试结果

- 存储层测试覆盖首次创建、Argon2 登录、会话验证和强制改密。
- 本地 HTTP 实测首次登录返回 `must_change_password=true`，改密后新用户名登录返回 `false`。
- `npm run typecheck`、`npm run build` 通过。

### 演示命令

```sh
cat /data/bootstrap-admin.txt
curl -X POST http://127.0.0.1:3000/api/v1/auth/login \\
  -H 'content-type: application/json' \\
  -d '{"username":"admin","password":"<initial-password>"}'
```

## M9 Docker 节点 RPC 第一阶段

### 已实现

- `jewel-node` 暴露类型化 `docker.*` NDJSON 方法，覆盖信息、容器、镜像、卷、网络和磁盘查询，以及受策略约束的启停、删除和清理动作。
- 节点端继续使用固定 Docker 子命令和参数数组，不接受任意命令字符串；破坏性动作要求受管资源与精确确认。
- Jewel 新增 `POST /api/v1/servers/{id}/docker`，经已确认的 SSH 主机和 `jewel-node` 转发 Docker 操作结果。
- API 只接受白名单动作名，未确认主机指纹、未配置 SSH 私钥或未知动作会明确返回错误。

### 未实现

- Docker Engine API、Compose 管理项目、实时 stats 流、资源归属标签和卷备份尚未接入。
- 服务器详情页的容器、镜像、卷和网络专用视图尚未接入，当前仍使用服务器池基础卡片。

### 已知问题

- 节点执行 Docker CLI 需要目标服务器用户拥有对应权限；该权限接近 root，添加服务器时仍需管理员自行审计。
- 当前 RPC 返回有限大小的命令输出，日志打码和实时流式传输留给下一阶段。

### 测试结果

- `cargo fmt --check`、`cargo build --locked`、`cargo test --locked`、`cargo clippy --locked --all-targets -- -D warnings` 通过。
- 新增 Docker RPC 方法映射、默认安全参数和现有资源策略单元测试。

### 演示命令

```sh
printf '%s\n' '{"id":1,"method":"docker.ps","params":{}}' | ~/.jewel/bin/jewel-node
curl -X POST http://127.0.0.1:3000/api/v1/servers/<server-id>/docker \\
  -H 'content-type: application/json' -d '{"method":"ps"}'
```

## M6 主页原型图标补齐

### 已实现

- 主页指标卡恢复 Run、Pull Request、部署、费用四类线性 SVG 图标，并改为使用真实 API 统计值。
- “待我处理”“运行中”“最近部署”卡片标题恢复原型图标，顶部恢复通知铃铛入口，侧栏继续使用 `design/logo/jewel.svg`。
- 服务器表单补充主机指纹输入，服务器卡片的重新探测按钮调用探测 API。

### 未实现

- 通知铃铛当前只提供视觉入口，通知列表接口尚未接入。

### 已知问题

- 计费数据接口尚未接入，主页“今日花费”显示为未接入状态。

### 测试结果

- `npm run typecheck`、`npm run build` 通过，生成产物含主页 SVG 图标和 `/logo.svg` 引用。
- `cargo fmt --check`、`cargo build --locked`、`cargo test --locked`、`cargo clippy --locked -- -D warnings` 通过。

### 演示命令

```sh
docker compose up -d --build
curl -I http://127.0.0.1:3000/logo.svg
```

## M6 Run 详情工作流任务展示

### 已实现

- Run 详情页读取 `GET /api/v1/runs/{id}/jobs`，展示工作流任务、矩阵实例、前置依赖、信任级别和任务状态。
- 任务状态沿用原型的成功、进行中、告警和失败颜色语义，queued/running 状态显示动态提示。
- 没有工作流任务时展示明确空状态，不使用前端模拟任务数据。

### 未实现

- Job 详情、实时状态推送、日志和任务手动重试尚未接入页面。

### 已知问题

- 当前页面使用一次性加载，Job 状态变化需要重新进入 Run 详情或刷新页面。

### 测试结果

- `npm run typecheck` 通过。
- `npm run build` 通过，已重新生成 `web/dist` 静态资源。

### 演示命令

```sh
cd web
npm run typecheck
npm run build
```

## SSH 首次登录与按节点纳管

- 已实现：超级管理员在网页选择密码或私钥，仅读取地址和端口核对主机身份；确认后安装独立 Ed25519 公钥，验证专用密钥重连，事务保存节点、密文和审计。之后自动探测。旧节点仍可使用文件密钥。
- 未实现：自动安装 `jewel-node`、专用密钥轮换及网页撤销。加密私钥口令字段已接入，当前演示覆盖密码和未加密私钥。
- 已知问题：网页提交登录凭据需要安全上下文。中断写入后可能要在主机上核对遗留公钥。首次身份应与可信控制台核对。
- 测试结果：工作区构建、102 项 Rust 测试、Clippy、fmt、Web 构建和类型检查通过。Chromium 375/987px 验证身份请求、地址变更、两种登录表单和失败后清除凭据。隔离 Compose 未配置全局 SSH 私钥，核验身份变化拒绝、重复登记撤销、重启后重连；`E2E demo passed (16/16)`，55 个接口响应、13 行日志、7 个检查点和持久化文件未检出已知明文标记。
- 演示命令：`sh scripts/e2e-demo.sh`；网页“服务器 → 添加服务器 → 读取服务器身份”。
