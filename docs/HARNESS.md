# Harness 档案与适配报告

Jewel 的 Agent 内部事件使用统一结构，Harness 只负责模型边界的提示、工具名称和编辑格式。档案位于 `agent/jewel_agent/harness/profiles/`，每个 TOML 文件包含一个 `[profile]` 表。

模型家族与候选顺序位于 `agent/jewel_agent/harness/harness-catalog.toml`。新增模型时先添加 `[[rule]]`，用 `pattern` 写模型名通配符，再按成本和可靠性填写 `profiles`。不需要改 Python 或 Rust 代码。没有命中专门规则时，通用规则会提供保守候选。

离线评测使用 `BenchCase` 和 `adapt_model`。每个候选会记录通过数、工具解析失败、编辑失败、提示注入抵抗、输入输出 token 和估算费用。`selected_harness` 只表示它在这组夹具上的结果达到门槛，不代表模型的通用排名。

```python
from jewel_agent.harness import BenchCase, adapt_model, load_catalog, load_profiles

profiles = load_profiles("agent/jewel_agent/harness/profiles")
catalog = load_catalog("agent/jewel_agent/harness/harness-catalog.toml")
report = adapt_model(
    "qwen-coder",
    [BenchCase("patch", "fix the failing test", expected_edit_format="apply_patch")],
    profiles=profiles,
    catalog=catalog,
    max_cost=0.05,
)
print(report.to_dict())
```

真实模型评测必须在确认费用后手动运行，结果只用于该模型和该评测套件的适配决策。
