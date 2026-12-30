# SPDX-License-Identifier: GPL-3.0-or-later
from dataclasses import dataclass
from enum import Enum
from typing import Any
import json
class EventKind(str, Enum):
    RUN_STARTED = "run.started"
    MESSAGE = "message"
    TOOL_REQUESTED = "tool.requested"
    TOOL_RESULT = "tool.result"
    RUN_FINISHED = "run.finished"
    HARNESS_METRICS = "harness.metrics"
    GROUP_PLAN = "group.plan"
    CHILD_STARTED = "child.started"
    CHILD_RETRY = "child.retry"
    CHILD_FINISHED = "child.finished"
    GROUP_CONFLICT = "group.conflict"
    ERROR = "error"
@dataclass(frozen=True)
class AgentEvent:
    kind: EventKind
    run_id: str
    data: dict[str, Any]
    def to_dict(self) -> dict[str, Any]: return {"kind": self.kind.value, "run_id": self.run_id, "data": self.data}
    def to_json(self) -> str: return json.dumps(self.to_dict(), sort_keys=True, separators=(",", ":"))
