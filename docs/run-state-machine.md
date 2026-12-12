# Run 状态机

`jewel-core::transition` 是状态迁移的唯一事实源；`jewel-orchestrator` 只在迁移成功后追加可回放事件。

```mermaid
stateDiagram-v2
    Created --> Queued
    Queued --> Planning
    Planning --> Working
    Working --> PRCreated
    PRCreated --> Reviewing
    Reviewing --> Rework
    Rework --> Working
    Reviewing --> Approved
    Approved --> Merging
    Merging --> Merged
    Merged --> Deploying
    Deploying --> Verifying
    Verifying --> Succeeded
    Deploying --> DeployFailed
    Verifying --> VerifyFailed
    DeployFailed --> RollingBack
    VerifyFailed --> RollingBack
    RollingBack --> RolledBack
    Reviewing --> MergeConflict
    MergeConflict --> Rework
    Created --> Paused
    Queued --> Paused
    Planning --> Paused
    Working --> Paused
    Reviewing --> Paused
    Paused --> Queued
    Paused --> Working
    Paused --> Cancelled
    Created --> Cancelled
    Queued --> Cancelled
    Planning --> Cancelled
    Working --> Cancelled
    Reviewing --> Cancelled
    Merging --> NeedsHuman
    Deploying --> NeedsHuman
    Verifying --> NeedsHuman
```

`NeedsHuman` 是预算、审校升级、回滚和人工介入的终点；详细原因保存在 Run 事件中。
