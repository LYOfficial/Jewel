// SPDX-License-Identifier: GPL-3.0-or-later
//! Resolve static expressions before any instance is visible to a worker.
use super::{
    execution_order, expand_matrix, identifier, scalar_value, JobInstance, Needs, Workflow,
    WorkflowError,
};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

type Fields = BTreeMap<String, String>;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct WorkflowJobPlan {
    pub job_name: String,
    pub timeout_minutes: i64,
    pub instance: JobInstance,
    pub needs: Vec<String>,
    pub required_labels: Vec<String>,
    pub env: Fields,
    pub command_env: Vec<Fields>,
    pub commands: Vec<Vec<String>>,
    pub skipped: bool,
}

struct Context<'a> {
    job: &'a str,
    matrix: &'a Fields,
    remaining: &'a mut usize,
}

impl Context<'_> {
    fn invalid(&self, reason: &str) -> WorkflowError {
        WorkflowError::Unsupported {
            job: self.job.into(),
            reason: reason.into(),
        }
    }

    fn axis(&self, expression: &str) -> Result<&str, WorkflowError> {
        let key = expression
            .trim()
            .strip_prefix("matrix.")
            .filter(|key| identifier(key))
            .ok_or_else(|| self.invalid("expected matrix.<axis>"))?;
        self.matrix
            .get(key)
            .map(String::as_str)
            .ok_or_else(|| self.invalid(&format!("unknown matrix axis `{key}`")))
    }

    fn condition(&self, raw: Option<&str>) -> Result<bool, WorkflowError> {
        let Some(raw) = raw else { return Ok(true) };
        let raw = raw.trim();
        let expr = raw
            .strip_prefix("${{")
            .and_then(|s| s.strip_suffix("}}"))
            .unwrap_or(raw)
            .trim();
        match expr {
            "true" | "success()" => return Ok(true),
            "false" => return Ok(false),
            _ => {}
        }
        let invalid =
            || self.invalid("if expects true, false, success(), or matrix.<axis> ==/!= a literal");
        let split = expr.find(['=', '!']).ok_or_else(invalid)?;
        let (key, comparison) = expr.split_at(split);
        let equal = comparison.starts_with("==");
        if !equal && !comparison.starts_with("!=") {
            return Err(invalid());
        }
        let value = comparison[2..].trim();
        let value = if let Some(quote @ ('\'' | '"')) = value.chars().next() {
            value[1..]
                .strip_suffix(quote)
                .filter(|s| !s.contains(quote))
                .ok_or_else(invalid)?
        } else if matches!(value, "true" | "false") || value.parse::<i64>().is_ok() {
            value
        } else {
            return Err(invalid());
        };
        Ok((self.axis(key)? == value) == equal)
    }

    fn consume(&mut self, bytes: usize) -> Result<(), WorkflowError> {
        *self.remaining = self
            .remaining
            .checked_sub(bytes)
            .ok_or(WorkflowError::PlanTooLarge)?;
        Ok(())
    }

    fn expand(&mut self, mut input: &str, shell: bool) -> Result<String, WorkflowError> {
        if input.contains('\0') {
            return Err(self.invalid("NUL in workflow field"));
        }
        let mut output = String::new();
        while let Some((literal, tail)) = input.split_once("${{") {
            let (expr, rest) = tail
                .split_once("}}")
                .ok_or_else(|| self.invalid("unterminated expression"))?;
            let value = self.axis(expr)?.to_owned();
            // Never splice whitespace, quoting or shell control characters into a script.
            // Arbitrary values can be passed as data through an env field instead.
            if shell
                && (value.is_empty()
                    || !value
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"_./:+-".contains(&c)))
            {
                return Err(self.invalid("pass complex matrix values through env instead of run"));
            }
            self.consume(literal.len() + value.len())?;
            output.push_str(literal);
            output.push_str(&value);
            input = rest;
        }
        self.consume(input.len() + 1)?;
        output.push_str(input);
        Ok(output)
    }

    fn environment(
        &mut self,
        base: &Fields,
        overrides: Option<&Fields>,
    ) -> Result<Fields, WorkflowError> {
        let mut result = Fields::new();
        for (key, value) in base.iter().chain(overrides.into_iter().flatten()) {
            if !identifier(key)
                || key.starts_with(|c: char| c.is_ascii_digit())
                || key.contains(['.', '-'])
            {
                return Err(self.invalid("invalid environment variable name"));
            }
            self.consume(key.len() + 1)?;
            result.insert(key.clone(), self.expand(value, false)?);
        }
        Ok(result)
    }
}

/// Produce one independent plan per matrix row, in dependency order. Static
/// skips propagate to dependents; skipped steps never reach the SSH executor.
pub fn build_job_plan(workflow: &Workflow) -> Result<Vec<WorkflowJobPlan>, WorkflowError> {
    let mut result = Vec::new();
    let mut skipped_dependencies = BTreeSet::new();
    let mut budget = 8 * 1024 * 1024;
    for name in execution_order(workflow)? {
        let job = &workflow.jobs[&name];
        let instances = expand_matrix(
            &name,
            job.strategy
                .as_ref()
                .and_then(|s| s.matrix.as_ref())
                .or(job.matrix.as_ref()),
        )?;
        if result.len() + instances.len() > 256 {
            return Err(WorkflowError::TooManyJobs);
        }
        let needs = match &job.needs {
            Some(Needs::One(key)) => vec![key.clone()],
            Some(Needs::Many(keys)) => keys.clone(),
            None => vec![],
        };
        let blocked = needs.iter().any(|n| skipped_dependencies.contains(n));
        if job.steps.iter().filter(|s| s.uses.is_some()).count() > 1 {
            return Err(WorkflowError::MultipleCheckout(name));
        }
        let mut raw_env = workflow.env.clone();
        if let Some(fields) = &job.env {
            raw_env.extend(fields.clone())
        }
        for instance in instances {
            let mut ctx = Context {
                job: &name,
                matrix: &instance.matrix,
                remaining: &mut budget,
            };
            ctx.consume(instance.key.len() + needs.iter().map(|s| s.len() + 1).sum::<usize>())?;
            let enabled = ctx.condition(job.condition.as_deref())? && !blocked;
            let mut required_labels = Vec::new();
            if let Some(label) = &job.runs_on {
                let label = ctx.expand(label, false)?;
                if label.trim().is_empty() {
                    return Err(ctx.invalid("empty runs-on label"));
                }
                required_labels.push(label);
            }
            let env = ctx.environment(&raw_env, None)?;
            let mut commands = Vec::new();
            let mut command_env = Vec::new();
            for step in &job.steps {
                let run_step = ctx.condition(step.condition.as_deref())? && enabled;
                let fields = ctx.environment(&raw_env, step.env.as_ref())?;
                let argv = if let Some(script) = &step.run {
                    vec!["sh".into(), "-c".into(), ctx.expand(script, true)?]
                } else {
                    if run_step && !commands.is_empty() {
                        return Err(ctx.invalid("checkout must be the first active step"));
                    }
                    let mut input = |key: &str| {
                        let raw = step
                            .with
                            .as_ref()
                            .and_then(|map| map.get(key))
                            .and_then(scalar_value)
                            .unwrap_or_default();
                        ctx.expand(&raw, false)
                    };
                    let reference = input("ref")?;
                    let path = input("path")?;
                    if !path.is_empty()
                        && (path.contains(['\\', ':'])
                            || path.split('/').any(|p| matches!(p, "" | "." | "..")))
                    {
                        return Err(ctx.invalid("checkout path must stay inside the workspace"));
                    }
                    vec!["__jewel_checkout__".into(), reference, path]
                };
                if run_step {
                    commands.push(argv);
                    command_env.push(fields);
                }
            }
            let skipped = commands.is_empty();
            if skipped {
                skipped_dependencies.insert(name.clone());
            }
            result.push(WorkflowJobPlan {
                job_name: name.clone(),
                timeout_minutes: job.timeout_minutes,
                instance,
                needs: needs.clone(),
                required_labels,
                env,
                command_env,
                commands,
                skipped,
            });
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_workflow;

    fn plan(yaml: &str) -> Result<Vec<WorkflowJobPlan>, WorkflowError> {
        build_job_plan(&parse_workflow(yaml)?)
    }

    #[test]
    fn vault_references_never_expand_into_ordinary_plans() {
        let yaml = "on: [pull_request, jewel.merged]\njobs:\n  report:\n    secrets:\n      KEY: ${{ secrets.TOKEN }}\n      FLAG: ${{vars.RELEASE}}\n    steps: [{run: echo done}]";
        let workflow = parse_workflow(yaml).unwrap();
        assert_eq!(
            workflow.jobs["report"]
                .bindings("report", &workflow)
                .unwrap(),
            [("FLAG", "variable", "RELEASE"), ("KEY", "secret", "TOKEN")]
        );
        let jobs = plan(yaml).unwrap();
        assert!(jobs[0].env.is_empty() && jobs[0].command_env[0].is_empty());
        for invalid in [
            "plain",
            "${{ secrets.lower }}",
            "${{ secrets.JEWEL_BAD }}",
            "${{ matrix.key }}",
            "${{ secrets.TOKEN }}tail",
        ] {
            assert!(plan(&yaml.replace("${{ secrets.TOKEN }}", invalid)).is_err());
        }
        assert!(plan(&yaml.replace(", jewel.merged", "")).is_err());
        assert!(
            plan(&yaml.replace("run: echo done", "env: {KEY: shadow}, run: echo done")).is_err()
        );
    }

    #[test]
    fn job_and_workflow_timeouts_are_bounded_before_expansion() {
        let yaml = "timeout-minutes: 60\njobs:\n  build: {timeout-minutes: 2, matrix: {n: [1, 2]}, steps: [{run: echo ok}]}\n  report: {needs: build, steps: [{run: echo done}]}";
        let workflow = parse_workflow(yaml).unwrap();
        assert_eq!(workflow.timeout_minutes, 60);
        let jobs = build_job_plan(&workflow).unwrap();
        assert_eq!(
            jobs.iter().map(|j| j.timeout_minutes).collect::<Vec<_>>(),
            [2, 2, 30]
        );
        for bad in ["0", "-1", "361", "1.5", "true", "null", "'5'"] {
            for value in ["60", "2"] {
                assert!(parse_workflow(&yaml.replace(
                    &format!("timeout-minutes: {value}"),
                    &format!("timeout-minutes: {bad}")
                ))
                .is_err());
            }
        }
    }

    #[test]
    fn each_row_gets_its_own_checkout_label_and_step_environment() {
        let jobs = plan(
            r#"
env: {BUILD: global}
jobs:
  test:
    runs-on: ${{ matrix.os }}
    strategy:
      matrix: {os: [linux, macos], version: [1, 2]}
    env: {BUILD: 'job-${{ matrix.version }}'}
    steps:
      - uses: actions/checkout@v4
        with: {ref: 'release-${{ matrix.version }}', path: 'src/${{ matrix.os }}'}
      - if: matrix.version != 2
        run: echo ${{ matrix.os }}
        env: {BUILD: 'step-${{ matrix.os }}'}
      - run: echo "$BUILD"
"#,
        )
        .unwrap();
        assert_eq!(jobs.len(), 4);
        assert_eq!(jobs[0].required_labels, ["linux"]);
        assert_eq!(
            jobs[0].commands[0],
            ["__jewel_checkout__", "release-1", "src/linux"]
        );
        assert_eq!(jobs[0].commands[1][2], "echo linux");
        assert_eq!(jobs[0].command_env[1]["BUILD"], "step-linux");
        assert_eq!(jobs[0].command_env[2]["BUILD"], "job-1");
        assert_eq!(jobs[3].commands.len(), 2);
        assert_eq!(jobs[3].command_env.len(), 2);
        assert_eq!(jobs[3].command_env[1]["BUILD"], "job-2");
        assert_eq!(
            jobs[3].commands[0],
            ["__jewel_checkout__", "release-2", "src/macos"]
        );
    }

    #[test]
    fn false_conditions_skip_dependents_but_not_siblings() {
        let jobs = plan(
            r#"jobs:
  a:
    matrix: {n: [0, 1]}
    if: ${{ matrix.n == 1 }}
    steps: [{run: echo yes}]
  b: {needs: a, steps: [{run: echo no}]}
  c: {needs: b, steps: [{run: echo no}]}
  d: {steps: [{if: false, run: echo no}]}
  e: {steps: [{if: success(), run: echo yes}]}
"#,
        )
        .unwrap();
        assert_eq!(
            jobs.iter().map(|j| j.skipped).collect::<Vec<_>>(),
            [true, false, true, true, true, false]
        );
        assert!(jobs
            .iter()
            .filter(|j| j.skipped)
            .all(|j| j.commands.is_empty() && j.command_env.is_empty()));
    }

    #[test]
    fn checkout_never_runs_after_a_script_in_any_active_row() {
        let yaml = "jobs:\n  a:\n    matrix: {n: [1, 2]}\n    steps:\n      - if: matrix.n == 2\n        run: echo setup\n      - uses: actions/checkout\n";
        assert!(plan(yaml)
            .unwrap_err()
            .to_string()
            .contains("first active step"));
        assert!(plan(&yaml.replace("== 2", "== 3")).is_ok());
    }

    #[test]
    fn rejects_unresolved_expressions_and_unimplemented_step_fields() {
        for step in [
            "run: echo ${{ matrix.unknown }}",
            "run: echo ${{ matrix.variant }}",
            "run: echo ${{ secrets.KEY }}",
            "run: echo ok, if: always()",
            "if: false, run: echo ${{ matrix.foo }}",
            "run: echo ok, shell: bash",
            "uses: actions/checkout, with: {path: ../outside}",
            "uses: actions/checkout, with: {token: value}",
            "uses: actions/checkout, run: echo ok",
        ] {
            let yaml = format!(
                "jobs:\n  build:\n    matrix: {{variant: ['two words']}}\n    steps:\n      - {}\n",
                step.replace(", ", "\n        ")
            );
            assert!(plan(&yaml).is_err(), "{step}");
        }
        let graph=plan("jobs:\n  build:\n    matrix: {include: [{a: 'x,b=y'}, {a: x, b: y}]}\n    steps:\n      - run: echo \"$DATA\"\n        env: {DATA: '${{ matrix.a }}'}").unwrap();
        assert_eq!(graph.len(), 2);
        assert_eq!(graph[0].command_env[0]["DATA"], "x,b=y");
        assert_ne!(graph[0].instance.key, graph[1].instance.key);
    }
}
