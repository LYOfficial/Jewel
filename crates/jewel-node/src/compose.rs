// SPDX-License-Identifier: GPL-3.0-or-later
//! Validate Compose's merged, interpolated model on the deployment host. Keep
//! the model in memory: it can contain credentials and must never enter RPCs.
use super::{engine, run_argv, CommandGroup, DeployStep, DeploymentPlan};
use serde_json::Value;
use std::{collections::BTreeMap, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

mod digest;

const INVALID: &str = "Compose preflight requires a valid docker compose config --format json";
const UNSUPPORTED: &str =
    "unsupported Compose arguments; use the generated Compose deployment plan";
const LIMIT: usize = 2 * 1024 * 1024;

pub(super) fn is_compose(step: &DeployStep) -> bool {
    matches!(step.command.as_slice(), [docker, compose, ..] if docker == "docker" && compose == "compose")
}

fn split(step: &DeployStep) -> Result<(&[String], &[String]), String> {
    let args = &step.command;
    if !matches!(args.as_slice(), [_, _, d, dir, p, name, ..]
        if d == "--project-directory" && dir.starts_with('/') && p == "--project-name" && !name.starts_with('-'))
    {
        return Err(UNSUPPORTED.into());
    }
    let index = match &args[6..] {
        [flag, file, ..] if flag == "-f" && file.starts_with('/') => 8,
        _ => 6,
    };
    let (prefix, action) = args.split_at(index);
    match action {
        [pull] if pull == "pull" => {}
        [up, detached, service]
            if up == "up"
                && detached == "-d"
                && (service == "--remove-orphans" || !service.starts_with('-')) => {}
        _ => return Err(UNSUPPORTED.into()),
    }
    Ok((prefix, action))
}

fn check(bytes: &[u8]) -> Result<(), String> {
    let model: Value = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    let services = model["services"]
        .as_object()
        .filter(|s| !s.is_empty())
        .ok_or(INVALID)?;
    for service in services.values() {
        let obj = service.as_object().ok_or(INVALID)?;
        if let Some(mode) = obj.get("network_mode") {
            if !matches!(mode.as_str(), Some("bridge" | "none")) {
                return Err("Compose network_mode must not use host or shared networking".into());
            }
        }
        let Some(ports) = obj.get("ports") else {
            continue;
        };
        for port in ports.as_array().ok_or(INVALID)? {
            let target = port["target"]
                .as_u64()
                .and_then(|v| u16::try_from(v).ok())
                .filter(|&v| v != 0)
                .ok_or(INVALID)?;
            let published = port["published"]
                .as_str()
                .and_then(|v| v.parse::<u16>().ok())
                .filter(|&v| v != 0);
            if published.is_none() || !matches!(port["host_ip"].as_str(), Some("127.0.0.1" | "::1"))
            {
                return Err(format!(
                    "Compose ports require explicit loopback bindings; use 127.0.0.1:{}:{target}",
                    published.unwrap_or(target)
                ));
            }
        }
    }
    Ok(())
}

// Scope the CLI to the same node-local socket as the Engine adapter. Do not
// let the working directory decide which Compose project or override to load.
fn command(prefix: &[String], env: &BTreeMap<String, String>) -> Result<Command, String> {
    let socket = engine::socket_path().map_err(|_| INVALID)?;
    let mut cmd = Command::new("docker");
    cmd.arg(format!("--host=unix://{}", socket.to_str().ok_or(INVALID)?))
        .args(&prefix[1..])
        .current_dir(&prefix[3])
        .envs(env)
        .env_remove("DOCKER_CONTEXT")
        .env_remove("DOCKER_HOST")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    Ok(cmd)
}

type ProjectKey<'a> = (&'a [String], &'a BTreeMap<String, String>);

#[derive(Default)]
pub(super) struct Projects<'a> {
    models: BTreeMap<ProjectKey<'a>, Vec<u8>>,
    digest: Option<digest::Switch<'a>>,
}

impl<'a> Projects<'a> {
    pub(super) async fn prepare(&mut self, plan: &'a DeploymentPlan) -> Result<(), String> {
        if plan.uses_digest() {
            self.digest = Some(digest::Switch::prepare(plan).await?);
            return Ok(());
        }
        let mut remaining = LIMIT;
        for step in plan
            .steps
            .iter()
            .chain(&plan.rollback_steps)
            .filter(|s| is_compose(s))
        {
            let (prefix, _) = split(step)?;
            let key = (prefix, &step.environment);
            if self.models.contains_key(&key) {
                continue;
            }
            let mut cmd = command(prefix, &step.environment)?;
            cmd.args(["--profile", "*", "config", "--format", "json"])
                .stdout(Stdio::piped());
            let (mut child, _group) = CommandGroup::spawn(&mut cmd).map_err(|_| INVALID)?;
            let mut bytes = Vec::new();
            child
                .stdout
                .take()
                .ok_or(INVALID)?
                .take(remaining as u64 + 1)
                .read_to_end(&mut bytes)
                .await
                .map_err(|_| INVALID)?;
            if bytes.len() > remaining || !child.wait().await.map_err(|_| INVALID)?.success() {
                return Err(INVALID.into());
            }
            check(&bytes)?;
            remaining -= bytes.len();
            self.models.insert(key, bytes);
        }
        Ok(())
    }

    pub(super) fn rollback_needed(&self) -> bool {
        self.digest.as_ref().is_none_or(digest::Switch::started)
    }

    pub(super) async fn verify(&self, rollback: bool) -> Result<(), String> {
        if let Some(switch) = &self.digest {
            switch.verify(rollback).await?;
        }
        Ok(())
    }

    pub(super) async fn run(&self, step: &DeployStep, timeout: Duration) -> Result<(), String> {
        if let Some(switch) = &self.digest {
            return tokio::time::timeout(timeout, switch.run(step))
                .await
                .map_err(|_| "Compose digest step timed out")?;
        }
        let status = if is_compose(step) {
            let (prefix, action) = split(step)?;
            let model = self
                .models
                .get(&(prefix, &step.environment))
                .ok_or(INVALID)?;
            // Pass the checked model over stdin rather than re-reading mutable
            // project files between pull and up. Do not activate extra profiles.
            let mut cmd = command(&prefix[..6], &step.environment)?;
            cmd.args(["-f", "-"]).args(action).stdin(Stdio::piped());
            let (mut child, _group) = CommandGroup::spawn(&mut cmd).map_err(|_| INVALID)?;
            tokio::time::timeout(timeout, async {
                child
                    .stdin
                    .take()
                    .ok_or(INVALID)?
                    .write_all(model)
                    .await
                    .map_err(|_| INVALID)?;
                child.wait().await.map_err(|_| INVALID)
            })
            .await
            .map_err(|_| "Compose step timed out")??
            .code()
            .unwrap_or(-1)
        } else {
            run_argv(&step.command, None, &step.environment, timeout)
                .await
                .map_err(|e| format!("step {}: {e}", step.id))?
                .status
        };
        if status != 0 {
            return Err(format!("step {} exited with status {status}", step.id));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_service_and_every_published_binding_must_be_local() {
        let model = |ip| {
            json!({"services": {"db": {"expose":[5432]}, "web": {"ports": [
            {"host_ip":"127.0.0.1", "target":80, "published":"8080"},
            {"host_ip":ip,"target":80,"published":"9000","protocol":"udp"}]}}})
            .to_string()
        };
        assert!(check(model("::1").as_bytes()).is_ok());
        for ip in ["", "::", "0.0.0.0", "192.0.2.1", "localhost", "${IP}"] {
            assert!(check(model(ip).as_bytes())
                .unwrap_err()
                .contains("127.0.0.1:9000:80"));
        }
    }

    #[test]
    fn reject_unknown_models_and_host_networks_without_echoing_the_config() {
        for service in [
            json!({"ports": ["8080:80"]}),
            json!({"ports": [{}]}),
            json!({"ports":[{"target":80}]}),
            json!({"network_mode":"host"}),
            json!({"network_mode":"service:secret"}),
            json!({"ports":true}),
        ] {
            let input = json!({"services":{"secret": service}}).to_string();
            assert!(!check(input.as_bytes()).unwrap_err().contains("secret"));
        }
        assert!(check(b"{}").is_err());
    }
}
