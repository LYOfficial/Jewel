// SPDX-License-Identifier: GPL-3.0-or-later
//! Regenerate the reference from the same transition function used by the store.
use jewel_core::{transition, RunState};
use std::{fmt::Write, path::Path};

fn reference() -> String {
    let mut table = String::from("| 当前状态 | 允许迁入的下一状态 |\n|---|---|\n");
    let mut graph = String::from("```mermaid\nstateDiagram-v2\n    [*] --> Created\n");
    for &from in RunState::ALL {
        let mut targets = Vec::new();
        for &to in RunState::ALL {
            if transition(from, to).is_err() {
                continue;
            }
            targets.push(format!("`{to:?}`"));
            if !matches!(
                to,
                RunState::Paused | RunState::Cancelled | RunState::NeedsHuman
            ) {
                writeln!(graph, "    {from:?} --> {to:?}").unwrap();
            }
        }
        if targets.is_empty() {
            targets.push("终态".into());
            writeln!(graph, "    {from:?} --> [*]").unwrap();
        }
        writeln!(table, "| `{from:?}` | {} |", targets.join("、")).unwrap();
    }
    format!("# Run 状态机\n\n由 `jewel-core::transition` 生成。更新命令：`cargo run -p jewel-core --example run-state-machine`。\n\n\
        ## 业务流程\n\n图中省略通用的暂停、取消和转人工入口，完整迁移见表。\n\n{graph}```\n\n\
        ## 完整迁移表\n\n{table}\n\
        这是领域规则。存储层还会核对接管锁、派发阶段、返工预算和部署绑定。受管部署需由执行结果推进，手动请求不能替代合并或部署验证。\n")
}

fn main() -> std::io::Result<()> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/run-state-machine.md");
    let generated = reference();
    if std::env::args().nth(1).as_deref() == Some("--check") {
        if std::fs::read_to_string(path)?.replace("\r\n", "\n") != generated {
            return Err(std::io::Error::other(
                "regenerate docs/run-state-machine.md",
            ));
        }
        return Ok(());
    }
    std::fs::write(path, generated)
}
