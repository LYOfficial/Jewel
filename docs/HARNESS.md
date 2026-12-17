# Harness 档案与适配报告

Jewel 的 Agent 内部事件使用统一结构，Harness 只负责模型边界的提示、工具名称和编辑格式。档案位于 `agent/jewel_agent/harness/profiles/`，每个 TOML 文件包含一个 `[profile]` 表。

模型家族与候选顺序位于 `agent/jewel_agent/harness/harness-catalog.toml`。新增模型时先添加 `[[rule]]`，用 `pattern` 写模型名通配符，再按成本和可靠性填写 `profiles`。不需要改 Python 或 Rust 代码。没有命中专门规则时，通用规则会提供保守候选。

## 为一次运行固定角色档案

登录的超级管理员可在新建任务时单独指定编码、规划和审校档案。选择仓库或更换编码模型后需重新选择。预览显示实际生效的档案；创建时先核对原始模型绑定，再保存本次覆盖。改动不会写回模型，也不会让旧运行跟随新配置。接口示例见 [HTTP API](API.md)，结果见 `GET /api/v1/runs/{id}/models`。

- 群组中，规划和测试共用编码模型，各自有独立的调用令牌和对话。未指定档案时跟随本次编码档案。规划仅能读取、检索和分派，显式指定时要求工作机重新探测出 `planner_harness: 1` 且有两个空闲槽位。测试沿用 `tester_harness`。
- 审校不调用工具。`minimal@1` 要求精简结论，最多输出 2048 词元；`jewel-native@1` 和其他历史绑定最多 4096 词元。审校证据和判定规则一致。档案不会替代自动合并要求的独立审校模型。
- 群组检查点的 `manifest.json` 记录编码、规划、测试和已绑定的审校档案；`harness.metrics` 记录工作机上实际执行的角色。审校结果另查审校记录，不能由检查点中的档案名推断审校已通过。

## 工作机上下文

更新 `jewel-node` 后，每个角色独立维护对话。`result_limit_chars` 限制单次工具结果的 JSON 字符数，含 `untrusted_data` 外壳和转义；超限时标记 `truncated`，文本按字符取前缀，搜索与目录结果只保留完整条目。不要把截断结果当成完整文件或完整命中列表。

`max_context_chars` 限制工作机发送前序列化的消息数组，不含单独的原生工具定义及服务端追加的人类引导。它与提供方的词元窗口、网关的累计准入额度不同。默认档案为 64000 字符，文本工具档案为 32000 字符。超限时从最早的完整调用和结果对或已过期的纠偏提示开始压缩，保留系统指令、原始任务和待处理的纠偏提示。若仍无法容纳，停止并报告上下文超限，不截短原始任务。

摘要 `untrusted_data.history_summary` 只表示已移除的轮数及最近至多八次已移除操作的工具名、成功与否、短路径、委派角色或列表条数。路径仍按不可信数据处理。文件正文、补丁、检索表达式和委派说明不进入摘要。需要细节时重新读取当前文件。压缩不调用模型，不重放操作，也不改写规范事件、检查点或已累计的用量。

## 离线评测

每个候选会记录通过数、工具解析失败、编辑失败、提示注入抵抗、输入输出词元。报告汇总用量及估算费用。`selected_harness` 只表示它在这组夹具上的结果达到门槛，不代表模型的通用排名。以下示例在 `agent/` 目录用 Python 3.11 及以上版本运行，使用脚本回复和一次真实的临时文件编辑：

```python
from jewel_agent.harness import BenchCase, adapt_model, pinned_profile
from jewel_agent.loop import MockModel

case = BenchCase("patch", "Replace old with new in a.txt", {"a.txt": "old"}, {"a.txt": "new"})
report = adapt_model(
    "offline", [case],
    lambda _: MockModel([{"tool": "edit", "args": {"path": "a.txt", "old": "old", "new": "new"}}]),
    profiles=[pinned_profile("jewel-native@1")], repeats=1,
)
assert report.selected_harness == "jewel-native@1"
print(report.to_dict())
```

真实模型评测必须在确认费用后手动运行，结果只用于该模型和该评测套件的适配决策。
