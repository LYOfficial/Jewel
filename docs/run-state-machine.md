# Run 状态机

由 `jewel-core::transition` 生成。更新命令：`cargo run -p jewel-core --example run-state-machine`。

## 业务流程

图中省略通用的暂停、取消和转人工入口，完整迁移见表。

```mermaid
stateDiagram-v2
    [*] --> Created
    Created --> Queued
    Queued --> Planning
    Planning --> Working
    Working --> PrCreated
    PrCreated --> Reviewing
    Reviewing --> Rework
    Reviewing --> Approved
    Reviewing --> MergeConflict
    Rework --> Working
    Approved --> Merging
    Merging --> Merged
    Merging --> MergeConflict
    Merged --> Deploying
    Deploying --> Verifying
    Deploying --> DeployFailed
    Verifying --> Succeeded
    Verifying --> VerifyFailed
    Succeeded --> [*]
    MergeConflict --> Rework
    DeployFailed --> RollingBack
    VerifyFailed --> RollingBack
    RollingBack --> RolledBack
    RolledBack --> [*]
    Paused --> Queued
    Paused --> Working
    Paused --> Reviewing
    Cancelled --> [*]
```

## 完整迁移表

| 当前状态 | 允许迁入的下一状态 |
|---|---|
| `Created` | `Queued`、`Paused`、`Cancelled`、`NeedsHuman` |
| `Queued` | `Planning`、`Paused`、`Cancelled`、`NeedsHuman` |
| `Planning` | `Working`、`Paused`、`Cancelled`、`NeedsHuman` |
| `Working` | `PrCreated`、`Paused`、`Cancelled`、`NeedsHuman` |
| `PrCreated` | `Reviewing`、`Paused`、`Cancelled`、`NeedsHuman` |
| `Reviewing` | `Rework`、`Approved`、`MergeConflict`、`Paused`、`Cancelled`、`NeedsHuman` |
| `Rework` | `Working`、`Paused`、`Cancelled`、`NeedsHuman` |
| `Approved` | `Merging`、`Paused`、`Cancelled`、`NeedsHuman` |
| `Merging` | `Merged`、`MergeConflict`、`Paused`、`Cancelled`、`NeedsHuman` |
| `Merged` | `Deploying`、`Paused`、`Cancelled`、`NeedsHuman` |
| `Deploying` | `Verifying`、`DeployFailed`、`Paused`、`Cancelled`、`NeedsHuman` |
| `Verifying` | `Succeeded`、`VerifyFailed`、`Paused`、`Cancelled`、`NeedsHuman` |
| `Succeeded` | 终态 |
| `MergeConflict` | `Rework`、`Paused`、`Cancelled`、`NeedsHuman` |
| `DeployFailed` | `RollingBack`、`Paused`、`Cancelled`、`NeedsHuman` |
| `VerifyFailed` | `RollingBack`、`Paused`、`Cancelled`、`NeedsHuman` |
| `RollingBack` | `RolledBack`、`Paused`、`Cancelled`、`NeedsHuman` |
| `RolledBack` | 终态 |
| `Paused` | `Queued`、`Working`、`Reviewing`、`Cancelled`、`NeedsHuman` |
| `Cancelled` | 终态 |
| `NeedsHuman` | `Paused`、`Cancelled` |

这是领域规则。存储层还会核对接管锁、派发阶段、返工预算和部署绑定。受管部署需由执行结果推进，手动请求不能替代合并或部署验证。
