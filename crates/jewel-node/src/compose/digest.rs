// SPDX-License-Identifier: GPL-3.0-or-later
//! Only a checked, in-memory service definition may reach `compose up`.
use super::{check, command, engine, CommandGroup, DeployStep, DeploymentPlan};
use crate::{execution_lock, node_state_root, validate_digest_plan};
use serde_json::{json, Value};
use std::{
    fs::File,
    process::Stdio,
    sync::{
        atomic::{AtomicBool, Ordering},
        OnceLock,
    },
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TEMPLATE: &str = "expected a single offline Compose service template";
const CACHE: &str = "Compose digest not present in the local Engine cache";
const IDENTITY: &str = "Compose service identity changed or unavailable";
const UP: &[&str] = &[
    "up",
    "-d",
    "--no-build",
    "--pull",
    "never",
    "--no-deps",
    "--force-recreate",
];
const LIMIT: usize = 128 * 1024;

struct Image<'a> {
    step: &'a DeployStep,
    id: String,
    model: Vec<u8>,
    container: OnceLock<String>,
}

impl Image<'_> {
    fn reference(&self) -> &str {
        &self.step.command[10]
    }

    async fn cached(&self) -> Result<(), String> {
        if engine::cached_image(self.reference())
            .await
            .map_err(|_| CACHE)?
            != self.id
        {
            return Err(CACHE.into());
        }
        Ok(())
    }
}

pub(super) struct Switch<'a> {
    _owner: File,
    original: String,
    new: Image<'a>,
    old: Image<'a>,
    started: AtomicBool,
}

// Reject includes, build contexts, env files, image mounts, lifecycle hooks,
// profiles and interpolation *before* Compose can resolve any external input.
fn template(raw: &[u8], service: &str, reference: &str) -> Result<Value, String> {
    let yaml: serde_yaml::Value = serde_yaml::from_slice(raw).map_err(|_| TEMPLATE)?;
    let mut model = serde_json::to_value(yaml).map_err(|_| TEMPLATE)?;
    if model.as_object().is_none_or(|o| o.len() != 1)
        || model["services"].as_object().is_none_or(|o| o.len() != 1)
        || model.to_string().contains('$')
    {
        return Err(TEMPLATE.into());
    }
    let spec = model["services"][service].as_object_mut().ok_or(TEMPLATE)?;
    if spec.keys().any(|k| {
        !matches!(
            k.as_str(),
            "image"
                | "pull_policy"
                | "ports"
                | "network_mode"
                | "command"
                | "environment"
                | "read_only"
                | "user"
                | "restart"
        )
    }) || spec.get("image").and_then(Value::as_str) != Some(reference)
        || spec.get("pull_policy").is_some_and(|v| v != "never")
        || spec
            .get("network_mode")
            .is_some_and(|v| !matches!(v.as_str(), Some("none" | "bridge")))
        || spec
            .get("command")
            .is_some_and(|v| v.as_array().is_none_or(|a| !a.iter().all(Value::is_string)))
        || spec.get("environment").is_some_and(|v| {
            v.as_object()
                .is_none_or(|o| !o.values().all(Value::is_string))
        })
    {
        return Err(TEMPLATE.into());
    }
    spec.insert("pull_policy".into(), json!("never"));
    Ok(model)
}

fn cli(step: &DeployStep) -> Result<tokio::process::Command, String> {
    let mut cmd = command(&step.command[..6], &step.environment)?;
    cmd.args(["--env-file", "/dev/null", "-f", "-"])
        .env_remove("COMPOSE_FILE")
        .env_remove("COMPOSE_PROFILES")
        .env_remove("COMPOSE_ENV_FILES")
        .env("COMPOSE_REMOVE_ORPHANS", "0")
        .stdin(Stdio::piped());
    Ok(cmd)
}

async fn image(step: &DeployStep, mut model: Value) -> Result<Image<'_>, String> {
    let service = &step.command[9];
    let reference = &step.command[10];
    let id = engine::cached_image(reference).await.map_err(|_| CACHE)?;
    model["services"][service]["image"] = json!(reference);
    let data = serde_json::to_vec(&model).map_err(|_| TEMPLATE)?;
    let mut cmd = cli(step)?;
    cmd.args(["config", "--format", "json"])
        .stdout(Stdio::piped());
    let (mut child, _group) = CommandGroup::spawn(&mut cmd).map_err(|_| TEMPLATE)?;
    child
        .stdin
        .take()
        .ok_or(TEMPLATE)?
        .write_all(&data)
        .await
        .map_err(|_| TEMPLATE)?;
    let mut bytes = Vec::new();
    child
        .stdout
        .take()
        .ok_or(TEMPLATE)?
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| TEMPLATE)?;
    if bytes.len() > LIMIT || !child.wait().await.map_err(|_| TEMPLATE)?.success() {
        return Err(TEMPLATE.into());
    }
    check(&bytes)?;
    let resolved: Value = serde_json::from_slice(&bytes).map_err(|_| TEMPLATE)?;
    let spec = &resolved["services"][service];
    if resolved["name"] != step.command[5]
        || resolved["services"]
            .as_object()
            .is_none_or(|o| o.len() != 1)
        || spec["image"] != *reference
        || spec["pull_policy"] != "never"
        || spec.get("build").is_some()
    {
        return Err(TEMPLATE.into());
    }
    Ok(Image {
        step,
        id,
        model: data,
        container: OnceLock::new(),
    })
}

fn matches_container(item: &Value, id: &str, image: &Image<'_>, running: bool) -> bool {
    let args = &image.step.command;
    let labels = &item["Config"]["Labels"];
    item["Id"] == id
        && item["Image"] == image.id
        && item["Config"]["Image"] == image.reference()
        && labels["com.docker.compose.project"] == args[5]
        && labels["com.docker.compose.service"] == args[9]
        && labels["com.docker.compose.project.working_dir"] == args[3].trim_end_matches('/')
        && labels["com.docker.compose.oneoff"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("false"))
        && (!running || item["State"]["Status"] == "running" && item["State"]["Running"] == true)
}

async fn current(image: &Image<'_>, recovering: Option<&Image<'_>>) -> Result<String, String> {
    let rows = engine::project_containers(&image.step.command[5])
        .await
        .map_err(|_| IDENTITY)?;
    let [row] = rows.as_array().ok_or(IDENTITY)?.as_slice() else {
        return Err(IDENTITY.into());
    };
    let id = row["Id"].as_str().ok_or(IDENTITY)?;
    let item = engine::inspect_container(id).await.map_err(|_| IDENTITY)?;
    if !matches_container(&item, id, image, recovering.is_none())
        && !recovering.is_some_and(|other| matches_container(&item, id, other, false))
    {
        return Err(IDENTITY.into());
    }
    Ok(id.to_owned())
}

impl<'a> Switch<'a> {
    pub(super) async fn prepare(plan: &'a DeploymentPlan) -> Result<Self, String> {
        validate_digest_plan(plan)?;
        if !cfg!(target_os = "linux") {
            return Err("Compose digest requires Linux".into());
        }
        let args = &plan.steps[0].command;
        let path = node_state_root().join(format!("compose-{}", args[5]));
        let owner = execution_lock(&path)?.ok_or("Compose project is busy")?;
        let mut raw = Vec::new();
        let mut file = std::fs::OpenOptions::new();
        file.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            file.custom_flags(
                (nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK).bits(),
            );
        }
        let file = file.open(&args[7]).map_err(|_| TEMPLATE)?;
        if !file.metadata().map_err(|_| TEMPLATE)?.is_file() {
            return Err(TEMPLATE.into());
        }
        std::io::Read::read_to_end(&mut std::io::Read::take(file, LIMIT as u64 + 1), &mut raw)
            .map_err(|_| TEMPLATE)?;
        if raw.len() > LIMIT {
            return Err(TEMPLATE.into());
        }
        let model = template(&raw, &args[9], &plan.rollback_steps[0].command[10])?;
        let old = image(&plan.rollback_steps[0], model.clone()).await?;
        let new = image(&plan.steps[0], model).await?;
        if old.id == new.id {
            return Err("Compose digest requires distinct image IDs".into());
        }
        let original = current(&old, None).await?;
        Ok(Self {
            _owner: owner,
            original,
            new,
            old,
            started: AtomicBool::new(false),
        })
    }

    pub(super) fn started(&self) -> bool {
        self.started.load(Ordering::Acquire)
    }

    pub(super) async fn verify(&self, rollback: bool) -> Result<(), String> {
        let image = if rollback { &self.old } else { &self.new };
        let id = current(image, None).await?;
        if image.container.get() != Some(&id) {
            return Err(IDENTITY.into());
        }
        Ok(())
    }

    pub(super) async fn run(&self, step: &DeployStep) -> Result<(), String> {
        let rollback = step == self.old.step;
        let target = if rollback { &self.old } else { &self.new };
        if step != target.step || rollback != self.started() {
            return Err(IDENTITY.into());
        }
        self.old.cached().await?;
        if !rollback {
            self.new.cached().await?;
        }
        let before = current(&self.old, rollback.then_some(&self.new)).await?;
        let expected = if rollback {
            self.new.container.get()
        } else {
            Some(&self.original)
        };
        if expected.is_some_and(|id| *id != before) {
            return Err(IDENTITY.into());
        }
        let mut cmd = cli(step)?;
        cmd.args(UP).arg(&step.command[9]);
        let (mut child, _group) = CommandGroup::spawn(&mut cmd).map_err(|_| TEMPLATE)?;
        self.started.store(true, Ordering::Release);
        child
            .stdin
            .take()
            .ok_or(TEMPLATE)?
            .write_all(&target.model)
            .await
            .map_err(|_| TEMPLATE)?;
        if !child.wait().await.map_err(|_| TEMPLATE)?.success() {
            return Err("offline Compose recreation failed".into());
        }
        let id = current(target, None).await?;
        if id == before {
            return Err(IDENTITY.into());
        }
        target.container.set(id).map_err(|_| IDENTITY.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> DeploymentPlan {
        let step = |id: &str, hex: &str| json!({"id":id, "command":["docker","compose","--project-directory","/srv/app/","--project-name","demo","-f","/srv/app/site.yml","jewel-digest","web",format!("r.test/a/site@sha256:{}",hex.repeat(64))]});
        let check = json!({"kind":"tcp","host":"127.0.0.1","port":8080});
        serde_json::from_value(json!({"plan_id":"p","revision":"v2","steps":[step("switch","b")],
            "rollback_steps":[step("rollback","a")],"health_check":check,"rollback_health_check":check})).unwrap()
    }

    #[test]
    fn digest_plan_checks_both_directions_before_running_anything() {
        let original = plan();
        validate_digest_plan(&original).unwrap();
        assert!(original.uses_digest());
        for (i, value) in [
            (3, "/"),
            (3, "/srv/app//"),
            (5, "-name"),
            (6, "--file"),
            (7, "/srv/app/../evil"),
            (7, "/srv/app/sub:file"),
            (7, "/srv/app/dir\\file"),
            (7, "/srv/app/dir\tfile"),
            (7, "/srv/app2/site.yml"),
            (8, "up"),
            (9, "Bad"),
            (10, "r.test/a/site:tag"),
        ] {
            let mut p = original.clone();
            p.steps[0].command[i] = value.into();
            p.rollback_steps[0].command[i] = value.into();
            assert!(validate_digest_plan(&p).is_err(), "{i}");
        }
        let mut p = original.clone();
        p.rollback_steps[0].command[9] = "other".into();
        assert!(validate_digest_plan(&p).is_err());
        let mut p = original.clone();
        p.steps[0]
            .environment
            .insert("JEWEL_REVISION".into(), "v2".into());
        assert!(validate_digest_plan(&p).is_err());
        p.rollback_steps[0].environment = p.steps[0].environment.clone();
        validate_digest_plan(&p).unwrap();
        p.steps[0]
            .environment
            .insert("DOCKER_HOST".into(), "tcp://host".into());
        p.rollback_steps[0].environment = p.steps[0].environment.clone();
        assert!(validate_digest_plan(&p).is_err());
        let mut p = original.clone();
        p.rollback_steps[0].command[10] = p.steps[0].command[10].clone();
        assert!(validate_digest_plan(&p).is_err());
        p.rollback_steps[0].command[10] = format!("r.test/a/other@sha256:{}", "a".repeat(64));
        assert!(validate_digest_plan(&p).is_err());
        let mut p = original.clone();
        p.steps.push(p.steps[0].clone());
        assert!(validate_digest_plan(&p).is_err());
        let mut p = original;
        p.rollback_health_check = None;
        assert!(validate_digest_plan(&p).is_err());
    }

    #[test]
    fn digest_template_has_no_external_inputs_or_implicit_pulls() {
        let model = |extra: &str| {
            format!("services:\n  web:\n    image: old\n    network_mode: none\n{extra}")
        };
        let valid = template(
            model("    command: [sleep, '60']\n").as_bytes(),
            "web",
            "old",
        )
        .unwrap();
        assert_eq!(valid["services"]["web"]["pull_policy"], "never");
        assert_eq!(
            UP,
            [
                "up",
                "-d",
                "--no-build",
                "--pull",
                "never",
                "--no-deps",
                "--force-recreate"
            ]
        );
        for extra in [
            "    build: .",
            "    pull_policy: always",
            "    profiles: [extra]",
            "    image: other",
            "    environment: {KEY: null}",
            "    command: ['${SECRET}']",
            "    volumes: ['/root:/share']",
            "    env_file: secret",
            "    extends: {file: 'https://example.test', service: a}",
            "    deploy: {replicas: 2}",
            "  db: {image: secret}",
            "include: [secret]",
        ] {
            assert_eq!(
                template(model(extra).as_bytes(), "web", "old").unwrap_err(),
                TEMPLATE,
                "{extra}"
            );
        }
        assert!(template(model("").as_bytes(), "other", "old").is_err());
        assert!(template(model("").as_bytes(), "web", "new").is_err());
    }

    #[test]
    fn digest_container_requires_exact_labels_reference_and_configuration() {
        let p = plan();
        let image = Image {
            step: &p.steps[0],
            id: "config".into(),
            model: vec![],
            container: OnceLock::new(),
        };
        let item = json!({"Id":"container","Image":"config","State":{"Status":"running","Running":true},
            "Config":{"Image":image.reference(),"Labels":{"com.docker.compose.project":"demo",
            "com.docker.compose.service":"web","com.docker.compose.project.working_dir":"/srv/app",
            "com.docker.compose.oneoff":"False"}}});
        assert!(matches_container(&item, "container", &image, true));
        for field in [
            "/Id",
            "/Image",
            "/Config/Image",
            "/Config/Labels/com.docker.compose.project",
            "/Config/Labels/com.docker.compose.service",
            "/Config/Labels/com.docker.compose.oneoff",
            "/Config/Labels/com.docker.compose.project.working_dir",
            "/State/Status",
            "/State/Running",
        ] {
            let mut bad = item.clone();
            *bad.pointer_mut(field).unwrap() = json!("wrong");
            assert!(!matches_container(&bad, "container", &image, true));
        }
    }
}
