// SPDX-License-Identifier: GPL-3.0-or-later
//! Only the node opens a local Engine socket. Worker probes request just the
//! build cache summary. Never use a caller's host, proxy, URL or request body.
use super::{DockerMethod as Op, DockerPolicyError as Error, DockerRpcParams as Params};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

type Result<T> = std::result::Result<T, Error>;

struct Engine {
    client: reqwest::Client,
    base: String,
}

pub(super) fn socket_path() -> Result<std::path::PathBuf> {
    let socket = std::env::var_os("JEWEL_DOCKER_SOCKET")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("XDG_RUNTIME_DIR")
                .map(|p| std::path::PathBuf::from(p).join("docker.sock"))
                .filter(|p| p.exists())
        })
        .unwrap_or_else(|| "/var/run/docker.sock".into());
    if !socket.is_absolute() {
        return Err(Error::Engine);
    }
    Ok(socket)
}

#[cfg(unix)]
fn local() -> Result<Engine> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .unix_socket(socket_path()?)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| Error::Engine)?;
    Ok(Engine {
        client,
        base: "http://localhost/v1.44".into(),
    })
}

#[cfg(any(target_os = "linux", test))]
pub(super) async fn cached_image(reference: &str) -> Result<String> {
    if jewel_core::registry::digest_repository(reference).is_none() {
        return Err(Error::Engine);
    }
    let bytes = local()?
        .request(reqwest::Method::GET, &format!("/images/{reference}/json"))
        .await?;
    super::registry_pull::inspect(&bytes, reference).ok_or(Error::Engine)
}

#[cfg(not(any(target_os = "linux", test)))]
pub(super) async fn cached_image(_: &str) -> Result<String> {
    Err(Error::Disabled)
}

pub(super) async fn project_containers(project: &str) -> Result<Value> {
    let filters = json!({"label":[format!("com.docker.compose.project={project}")]}).to_string();
    let mut url =
        reqwest::Url::parse("http://localhost/containers/json?all=1").map_err(|_| Error::Engine)?;
    url.query_pairs_mut().append_pair("filters", &filters);
    local()?
        .get(&format!(
            "/containers/json?{}",
            url.query().ok_or(Error::Engine)?
        ))
        .await
}

pub(super) async fn inspect_container(id: &str) -> Result<Value> {
    if !hex_id(id) {
        return Err(Error::Engine);
    }
    local()?.get(&format!("/containers/{id}/json")).await
}

pub(super) async fn probe() -> Option<bool> {
    let info = tokio::time::timeout(Duration::from_secs(2), execute(Op::Info, Params::default()))
        .await
        .ok()?
        .ok()?;
    info["rootless"].as_bool()
}

// Do not walk container filesystems or volumes on a periodic SSH probe.
pub(super) async fn cache_probe() -> Option<Value> {
    tokio::time::timeout(Duration::from_secs(3), local().ok()?.build_cache())
        .await
        .ok()?
}

pub(super) async fn published_ports(required: bool) -> Result<Option<Value>> {
    if !required
        && std::env::var_os("JEWEL_DOCKER_SOCKET").is_none()
        && !socket_path()?.try_exists().map_err(|_| Error::Engine)?
    {
        return Ok(None);
    }
    local()?.get("/containers/json").await.map(Some)
}

pub(super) async fn execute(op: Op, p: Params) -> Result<Value> {
    tokio::time::timeout(Duration::from_secs(13), local()?.run(op, p))
        .await
        .map_err(|_| Error::Engine)?
}

#[cfg(not(unix))]
fn local() -> Result<Engine> {
    Err(Error::Disabled)
}

impl Engine {
    async fn build_cache(&self) -> Option<Value> {
        let data = self.get("/system/df?type=build-cache").await.ok()?;
        cache_summary(&data)
    }

    async fn request(&self, method: reqwest::Method, path: &str) -> Result<Vec<u8>> {
        let mut response = self
            .client
            .request(method, format!("{}{path}", self.base))
            .send()
            .await
            .map_err(|_| Error::Engine)?;
        if !response.status().is_success() {
            return Err(Error::Engine);
        }
        let mut body = Vec::new();
        while let Some(bytes) = response.chunk().await.map_err(|_| Error::Engine)? {
            if body.len() + bytes.len() > 2 * 1024 * 1024 {
                return Err(Error::Engine);
            }
            body.extend_from_slice(&bytes);
        }
        Ok(body)
    }
    async fn get(&self, path: &str) -> Result<Value> {
        serde_json::from_slice(&self.request(reqwest::Method::GET, path).await?)
            .map_err(|_| Error::Engine)
    }
    async fn run(&self, op: Op, p: Params) -> Result<Value> {
        use reqwest::Method;
        match op {
            Op::Info => {
                let info = self.get("/info").await?;
                let rootless = array(&info["SecurityOptions"])?
                    .iter()
                    .any(|v| v == "name=rootless");
                Ok(
                    json!({"rootless":rootless,"version":info["ServerVersion"],"containers":info["Containers"],"images":info["Images"]}),
                )
            }
            Op::DiskUsage if p == Params::default() => disk_usage(&self.get("/system/df").await?),
            Op::Ps => {
                let containers = self.get("/containers/json?all=1").await?;
                let items=array(&containers)?.iter().filter(|c| !sandbox(&c["Labels"]))
                    .map(|c|json!({"id":c["Id"],"name":name(&c["Names"][0]),"image":c["Image"],"state":c["State"],
                        "status":c["Status"],"ports":c["Ports"],"owner":owner(&c["Labels"])})).collect::<Vec<_>>();
                Ok(json!({"items":items}))
            }
            Op::ImagesList | Op::ImagesPrune => {
                let images = self.get("/images/json?all=1").await?;
                let containers = self.get("/containers/json?all=1").await?;
                let plan = inventory(array(&images)?, array(&containers)?, &p)?;
                if op == Op::ImagesList || p.confirmation.is_none() {
                    return Ok(plan);
                }
                if plan["preview"].as_str() != p.confirmation.as_deref() {
                    return Err(Error::StalePreview);
                }
                let mut removed = Vec::new();
                for item in array(&plan["items"])?
                    .iter()
                    .filter(|i| i["reclaimable"] == true)
                {
                    let digest = item["id"].as_str().ok_or(Error::Engine)?;
                    self.request(
                        Method::DELETE,
                        &format!("/images/{digest}?force=false&noprune=true"),
                    )
                    .await?;
                    removed.push(digest);
                }
                Ok(json!({"removed":removed}))
            }
            Op::VolumesList | Op::NetworksList => {
                let volumes = op == Op::VolumesList;
                let data = self
                    .get(if volumes { "/volumes" } else { "/networks" })
                    .await?;
                let list = if volumes { &data["Volumes"] } else { &data };
                let items=list.as_array().into_iter().flatten().filter(|v|!sandbox(&v["Labels"]))
                    .map(|v|json!({"name":v["Name"],"driver":v["Driver"],"scope":v["Scope"],"owner":owner(&v["Labels"])})).collect::<Vec<_>>();
                Ok(json!({"items":items}))
            }
            Op::Inspect
            | Op::Logs
            | Op::Stats
            | Op::Start
            | Op::Stop
            | Op::Restart
            | Op::Kill
            | Op::Remove => {
                let id = p.resource.as_deref().ok_or(Error::MissingResource)?;
                if !hex_id(id) {
                    return Err(Error::UnsafeResource);
                }
                let path = format!("/containers/{id}");
                let c = self.get(&format!("{path}/json")).await?;
                let labels = &c["Config"]["Labels"];
                if c["Id"] != id || sandbox(labels) {
                    return Err(Error::UnmanagedResource);
                }
                let name = name(&c["Name"]);
                match op {
                    Op::Inspect => {
                        let env = c["Config"]["Env"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|v| v.as_str()?.split_once('=').map(|(k, _)| k))
                            .collect::<Vec<_>>();
                        Ok(
                            json!({"name":name,"image":c["Image"],"owner":owner(labels),"state":c["State"]["Status"],
                             "started_at":c["State"]["StartedAt"],"restarts":c["RestartCount"],"ports":c["NetworkSettings"]["Ports"],"env_names":env}),
                        )
                    }
                    Op::Logs => {
                        let tail = p.tail.unwrap_or(100).clamp(1, 500);
                        let since = p.since.unwrap_or(0);
                        let bytes = self
                            .request(
                                Method::GET,
                                &format!("{path}/logs?stdout=1&stderr=1&tail={tail}&since={since}"),
                            )
                            .await?;
                        let logs =
                            logs(&bytes, c["Config"]["Tty"].as_bool().ok_or(Error::Engine)?)?;
                        Ok(json!({"logs":logs}))
                    }
                    Op::Stats => Ok(stats(
                        &self.get(&format!("{path}/stats?stream=false")).await?,
                    )),
                    _ => {
                        if owner(labels).is_null() {
                            return Err(Error::UnmanagedResource);
                        }
                        if name.is_empty() || p.confirmation.as_deref() != Some(name) {
                            return Err(Error::ConfirmationRequired);
                        }
                        let (method, suffix) = match op {
                            Op::Start => (Method::POST, "/start"),
                            Op::Stop => (Method::POST, "/stop?t=5"),
                            Op::Restart => (Method::POST, "/restart?t=5"),
                            Op::Kill => (Method::POST, "/kill"),
                            Op::Remove => (Method::DELETE, "?v=false&force=false"),
                            _ => return Err(Error::Disabled),
                        };
                        self.request(method, &format!("{path}{suffix}")).await?;
                        Ok(json!({"id":id,"name":name}))
                    }
                }
            }
            _ => Err(Error::Disabled),
        }
    }
}

fn array(v: &Value) -> Result<&[Value]> {
    v.as_array().map(Vec::as_slice).ok_or(Error::Engine)
}
fn name(v: &Value) -> &str {
    v.as_str().unwrap_or_default().trim_start_matches('/')
}
fn hex_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
pub(super) fn sandbox(l: &Value) -> bool {
    l["io.jewel.sandbox"] == "true"
}
fn owner(l: &Value) -> Value {
    if l["io.jewel.managed"] != "true"
        || sandbox(l)
        || ["io.jewel.repo", "io.jewel.env", "io.jewel.deployment"]
            .iter()
            .any(|k| l[*k].as_str().is_none_or(|s| s.trim().is_empty()))
    {
        return Value::Null;
    }
    json!({"repo":l["io.jewel.repo"],"env":l["io.jewel.env"],"deployment":l["io.jewel.deployment"]})
}

// Docker multiplexes stdout and stderr in eight-byte frames except for TTYs.
fn logs(mut bytes: &[u8], tty: bool) -> Result<String> {
    if tty {
        return Ok(String::from_utf8_lossy(bytes).into_owned());
    }
    let mut out = Vec::new();
    while !bytes.is_empty() {
        if bytes.len() < 8 || !matches!(bytes[0], 1 | 2) || bytes[1..4] != [0; 3] {
            return Err(Error::Engine);
        }
        let len = u32::from_be_bytes(bytes[4..8].try_into().unwrap()) as usize;
        bytes = &bytes[8..];
        if len > bytes.len() {
            return Err(Error::Engine);
        }
        out.extend_from_slice(&bytes[..len]);
        bytes = &bytes[len..];
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

fn stats(data: &Value) -> Value {
    let n = |v: &Value| v.as_u64().unwrap_or_default();
    let cpu = &data["cpu_stats"];
    let prev = &data["precpu_stats"];
    let delta =
        n(&cpu["cpu_usage"]["total_usage"]).saturating_sub(n(&prev["cpu_usage"]["total_usage"]));
    let system = n(&cpu["system_cpu_usage"]).saturating_sub(n(&prev["system_cpu_usage"]));
    let percent = (system > 0)
        .then(|| 100. * delta as f64 * n(&cpu["online_cpus"]).max(1) as f64 / system as f64);
    let net = |key: &str| {
        data["networks"]
            .as_object()
            .into_iter()
            .flat_map(|m| m.values())
            .map(|v| n(&v[key]))
            .fold(0u64, u64::saturating_add)
    };
    let io = |op: &str| {
        data["blkio_stats"]["io_service_bytes_recursive"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|i| i["op"].as_str().is_some_and(|s| s.eq_ignore_ascii_case(op)))
            .map(|i| n(&i["value"]))
            .fold(0u64, u64::saturating_add)
    };
    json!({"cpu":percent,"memory":data["memory_stats"]["usage"],"limit":data["memory_stats"]["limit"],
        "rx":net("rx_bytes"),"tx":net("tx_bytes"),"read":io("read"),"write":io("write")})
}

// Keep Engine-wide aggregates only. /system/df includes container commands,
// cache descriptions, mount paths and credentials in driver options.
fn disk_usage(data: &Value) -> Result<Value> {
    // Some Engines encode unavailable lists as null. Preserve independent
    // measurements, but never report an unavailable list as empty.
    if !data.is_object() || data.get("LayersSize").is_none() {
        return Err(Error::Engine);
    }
    let images = data["Images"].as_array();
    let containers = data["Containers"].as_array();
    let volumes = data["Volumes"].as_array();
    let unused = images.and_then(|rows| {
        rows.iter().try_fold(0usize, |n, image| {
            Some(n + usize::from(image["Containers"].as_u64()? == 0))
        })
    });
    let writable = containers.and_then(|rows| {
        rows.iter().try_fold(0u64, |n, c| {
            // Docker omits a zero SizeRw in API 1.44.
            n.checked_add(match c.get("SizeRw") {
                None if c.is_object() => 0,
                size => size?.as_u64()?,
            })
        })
    });
    let volume_bytes = volumes.and_then(|rows| {
        rows.iter()
            .try_fold(0u64, |n, v| n.checked_add(v["UsageData"]["Size"].as_u64()?))
    });
    Ok(
        json!({"image_bytes":data["LayersSize"].as_u64(),"unreferenced_images":unused,
        "writable_bytes":writable,"volume_bytes":volume_bytes,"build_cache":cache_summary(data)}),
    )
}

// Shared records may already be accounted for in image layers. Idle means
// not currently used by the builder, not approved for deletion.
fn cache_summary(data: &Value) -> Option<Value> {
    let mut total = 0u64;
    let mut idle = 0u64;
    for row in data["BuildCache"].as_array()? {
        if !row["Shared"].as_bool()? {
            let size = row["Size"].as_u64()?;
            total = total.checked_add(size)?;
            if !row["InUse"].as_bool()? {
                idle = idle.checked_add(size)?;
            }
        }
    }
    Some(json!({"bytes":total,"idle_bytes":idle}))
}

fn inventory(images: &[Value], containers: &[Value], p: &Params) -> Result<Value> {
    let keep = p.keep.unwrap_or(5);
    if !(1..=100).contains(&keep) {
        return Err(Error::UnsafeResource);
    }
    let mut users: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for c in containers {
        let id = c["ImageID"].as_str().ok_or(Error::Engine)?;
        users
            .entry(id)
            .or_default()
            .insert(if sandbox(&c["Labels"]) {
                "[reserved]"
            } else {
                name(&c["Names"][0])
            });
    }
    let mut ordered: Vec<_> = images.iter().filter(|i| !sandbox(&i["Labels"])).collect();
    ordered.sort_by_key(|i| std::cmp::Reverse((i["Created"].as_i64(), i["Id"].as_str())));
    let mut ranks = BTreeMap::new();
    let mut items = Vec::new();
    for i in ordered {
        let id = i["Id"]
            .as_str()
            .filter(|id| id.strip_prefix("sha256:").is_some_and(hex_id))
            .ok_or(Error::Engine)?;
        let labels = &i["Labels"];
        let owner = owner(labels);
        let revision = &labels["io.jewel.revision"];
        let pinned =
            labels["io.jewel.pinned"] == "true" || p.pins.iter().any(|pin| revision == pin);
        let used = users.get(id);
        // Untagged layers, aliases and repeated builds cannot evict a usable
        // version from the retention window. Only rank eligible SHA tags.
        let eligible = !owner.is_null()
            && revision.as_str().is_some_and(|s| {
                matches!(s.len(), 40 | 64)
                    && s.bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            })
            && i["Created"].is_i64()
            && i["RepoTags"].as_array().is_some_and(|tags| {
                tags.len() == 1
                    && tags[0]
                        .as_str()
                        .is_some_and(|s| s.rsplit_once(':').is_some_and(|(_, tag)| revision == tag))
            });
        let reclaimable = eligible && {
            let retained = ranks
                .entry((
                    labels["io.jewel.repo"].as_str(),
                    labels["io.jewel.env"].as_str(),
                ))
                .or_insert_with(BTreeSet::new);
            let sha = revision.as_str().unwrap();
            if retained.len() < usize::from(keep) {
                retained.insert(sha);
            }
            !retained.contains(sha) && !pinned && used.is_none()
        };
        items.push(json!({"id":id,"tags":i["RepoTags"],"size":i["Size"],"owner":owner,"pinned":pinned,"used_by":used,"reclaimable":reclaimable}));
    }
    let preview = hex::encode(Sha256::digest(
        serde_json::to_vec(&(keep, &items)).map_err(|_| Error::Engine)?,
    ));
    Ok(json!({"preview":preview,"items":items,"keep":keep}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    // Exact request sequence: even an unexpected extra write fails the test.
    async fn fixture(responses: Vec<(String, Vec<u8>)>) -> (Engine, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let engine = Engine {
            client: reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(3))
                .build()
                .unwrap(),
            base: format!("http://{}/v1.44", listener.local_addr().unwrap()),
        };
        let handle = tokio::spawn(async move {
            for (path, data) in responses {
                let mut stream = BufReader::new(listener.accept().await.unwrap().0);
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                assert_eq!(line, format!("{path} HTTP/1.1\r\n"));
                loop {
                    line.clear();
                    assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                }
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    data.len()
                );
                stream.write_all(header.as_bytes()).await.unwrap();
                stream.write_all(&data).await.unwrap();
                stream.shutdown().await.unwrap();
            }
        });
        (engine, handle)
    }
    fn labels() -> Value {
        json!({"io.jewel.managed":"true","io.jewel.repo":"acme/shop","io.jewel.env":"stage","io.jewel.deployment":"release"})
    }
    fn row(request: &str, body: Value) -> (String, Vec<u8>) {
        (request.to_owned(), serde_json::to_vec(&body).unwrap())
    }
    #[tokio::test]
    async fn scoped_inventory_and_redacted_inspection() {
        let id = "a".repeat(64);
        let inspect = format!("GET /v1.44/containers/{id}/json");
        let details = json!({"Id":id,"Name":"/app","Config":{"Labels":labels(),"Env":["KEY=private-value"],"Tty":false}});
        let hidden = json!({"Labels":{"io.jewel.sandbox":"true"}});
        let objects = json!([{"Name":"project","Labels":labels()},hidden]);
        let (engine,server)=fixture(vec![
            row("GET /v1.44/info",json!({"SecurityOptions":["name=rootless"]})),
            row("GET /v1.44/containers/json?all=1",json!([{"Id":id,"Names":["/app"],"Labels":labels()},hidden])),
            row("GET /v1.44/volumes",json!({"Volumes":objects})),row("GET /v1.44/networks",objects),
            row(&inspect,details.clone()),row(&inspect,details.clone()),
            (format!("GET /v1.44/containers/{id}/logs?stdout=1&stderr=1&tail=500&since=7"),b"\x01\0\0\0\0\0\0\x02hi\x02\0\0\0\0\0\0\x01!".to_vec()),
            row(&inspect,details),row(&format!("GET /v1.44/containers/{id}/stats?stream=false"),json!({"cpu_stats":{"cpu_usage":{"total_usage":20},"online_cpus":2,"system_cpu_usage":100},"precpu_stats":{"cpu_usage":{"total_usage":10},"system_cpu_usage":60},"memory_stats":{"usage":123}})),
        ]).await;
        assert_eq!(
            engine.run(Op::Info, Params::default()).await.unwrap()["rootless"],
            true
        );
        for op in [Op::Ps, Op::VolumesList, Op::NetworksList] {
            let result = engine.run(op, Params::default()).await.unwrap();
            assert_eq!(array(&result["items"]).unwrap().len(), 1);
            assert_eq!(result["items"][0]["owner"]["repo"], "acme/shop");
        }
        let p = Params {
            resource: Some(id),
            tail: Some(999),
            since: Some(7),
            ..Default::default()
        };
        let view = engine.run(Op::Inspect, p.clone()).await.unwrap();
        assert_eq!(view["env_names"], json!(["KEY"]));
        assert!(!view.to_string().contains("private-value"));
        assert_eq!(
            engine.run(Op::Logs, p.clone()).await.unwrap()["logs"],
            "hi!"
        );
        assert!(logs(&[1, 0, 0, 0, 0, 0, 0, 4], false).is_err());
        assert_eq!(engine.run(Op::Stats, p).await.unwrap()["cpu"], 50.0);
        server.await.unwrap();
    }
    #[tokio::test]
    async fn periodic_cache_query_only_reads_the_builder_and_never_returns_descriptions() {
        let path = "GET /v1.44/system/df?type=build-cache";
        let record = json!({"Shared":false,"Size":9_u64<<30,"InUse":false,"Description":"private"});
        let (engine, server) = fixture(vec![
            row(path, json!({"BuildCache":[record,{"Shared":true},{"Shared":false,"InUse":true,"Size":1}]})),
            row(path, json!({"BuildCache":[record,{"Shared":false,"Size":42}]})),
            row(path, json!({"BuildCache":[record,{"Shared":false,"Size":u64::MAX,"InUse":true}]})),
            row(path, json!({"BuildCache":[]})),
        ]).await;
        assert_eq!(
            engine.build_cache().await,
            Some(json!({"bytes":(9_u64<<30)+1,"idle_bytes":9_u64<<30}))
        );
        assert_eq!(engine.build_cache().await, None);
        assert_eq!(engine.build_cache().await, None);
        assert_eq!(
            engine.build_cache().await,
            Some(json!({"bytes":0,"idle_bytes":0}))
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn disk_usage_omits_sensitive_fields_and_distinguishes_unknown_from_zero() {
        let mut data = json!({"LayersSize":120,"Images":[{"Size":100,"Containers":1},{"Size":100,"Containers":0}],
            "Containers":[{"Command":"private"},{"SizeRw":13}],
            "Volumes":[{"Options":{"password":"private"},"UsageData":{"Size":20}}],
            "BuildCache":[{"Shared":true,"Size":80,"InUse":false},
                {"Shared":false,"Size":2,"InUse":true},
                {"Shared":false,"Size":5,"InUse":false,"Description":"private"}]});
        let (engine, server) = fixture(vec![row("GET /v1.44/system/df", data.clone())]).await;
        assert_eq!(
            engine.run(Op::DiskUsage, Params::default()).await.unwrap(),
            json!({
            "image_bytes":120,"unreferenced_images":1,"writable_bytes":13,"volume_bytes":20,
            "build_cache":{"bytes":7,"idle_bytes":5}})
        );
        server.await.unwrap();
        data["Volumes"][0]["UsageData"]["Size"] = json!(-1);
        data["Images"][0]["Containers"] = json!(-1);
        data["BuildCache"] = json!([]);
        let report = disk_usage(&data).unwrap();
        assert!(report["volume_bytes"].is_null() && report["unreferenced_images"].is_null());
        assert_eq!(report["build_cache"]["bytes"], 0);
        data["BuildCache"] = Value::Null;
        assert!(disk_usage(&data).unwrap()["build_cache"].is_null());
        data["Containers"] = Value::Null;
        let report = disk_usage(&data).unwrap();
        assert!(report["writable_bytes"].is_null());
        assert_eq!(report["image_bytes"], 120);
        let empty =
            disk_usage(&json!({"LayersSize":0,"Images":[],"Containers":[],"Volumes":[]})).unwrap();
        assert_eq!(empty["unreferenced_images"], 0);
        assert_eq!(empty["volume_bytes"], 0);
        assert_eq!(empty["writable_bytes"], 0);
        assert!(empty["build_cache"].is_null());
        assert!(disk_usage(&json!({"message":"bad response"})).is_err());
    }

    #[tokio::test]
    async fn container_writes_require_live_labels_and_exact_name() {
        let id = "a".repeat(64);
        let inspect = format!("GET /v1.44/containers/{id}/json");
        let managed = json!({"Id":id,"Name":"/app","Config":{"Labels":labels()}});
        let mut responses = vec![
            row(&inspect, json!({"Id":id,"Name":"/app"})),
            row(&inspect, managed.clone()),
        ];
        let writes = [
            (Op::Start, "POST", "/start"),
            (Op::Stop, "POST", "/stop?t=5"),
            (Op::Restart, "POST", "/restart?t=5"),
            (Op::Kill, "POST", "/kill"),
            (Op::Remove, "DELETE", "?v=false&force=false"),
        ];
        for (_, verb, suffix) in writes {
            responses.push(row(&inspect, managed.clone()));
            responses.push(row(
                &format!("{verb} /v1.44/containers/{id}{suffix}"),
                Value::Null,
            ));
        }
        let (engine, server) = fixture(responses).await;
        let mut p = Params {
            resource: Some("../other".into()),
            confirmation: Some("app".into()),
            ..Default::default()
        };
        assert_eq!(
            engine.run(Op::Start, p.clone()).await,
            Err(Error::UnsafeResource)
        );
        p.resource = Some(id);
        assert_eq!(
            engine.run(Op::Remove, p.clone()).await,
            Err(Error::UnmanagedResource)
        );
        assert_eq!(
            engine
                .run(
                    Op::Stop,
                    Params {
                        confirmation: None,
                        ..p.clone()
                    }
                )
                .await,
            Err(Error::ConfirmationRequired)
        );
        for (op, _, _) in writes {
            engine.run(op, p.clone()).await.unwrap();
        }
        server.await.unwrap();
    }
    #[test]
    fn retention_counts_distinct_usable_versions_in_each_environment() {
        let image = |n: u64, revision: u64, env: &str| {
            let mut l = labels();
            let sha = format!("{revision:040x}");
            l["io.jewel.revision"] = json!(sha);
            l["io.jewel.env"] = json!(env);
            json!({"Labels":l,"Id":format!("sha256:{n:064x}"),"RepoTags":[format!("app{n}:{sha}")],"Created":n})
        };
        let mut images = vec![
            image(1, 1, "stage"),
            image(2, 2, "stage"),
            image(3, 3, "stage"),
            image(4, 3, "stage"),
            image(5, 4, "prod"),
            image(6, 5, "stage"),
            image(7, 6, "stage"),
        ];
        images[5]["RepoTags"] = Value::Null;
        images[6]["RepoTags"] = json!(["app:latest", "app:next"]);
        let plan = inventory(
            &images,
            &[],
            &Params {
                keep: Some(2),
                ..Default::default()
            },
        )
        .unwrap();
        let candidates: Vec<_> = array(&plan["items"])
            .unwrap()
            .iter()
            .filter(|i| i["reclaimable"] == true)
            .map(|i| &i["id"])
            .collect();
        assert_eq!(candidates, [&images[0]["Id"]]);
    }

    #[tokio::test]
    async fn preview_recomputed_before_non_forced_image_removal() {
        let images:Vec<_>=(1..=5).map(|n|{
            let mut l=labels();let sha=format!("{n:040x}");l["io.jewel.revision"]=json!(sha);
            if n==3 {l["io.jewel.pinned"]=json!("true");}
            json!({"Labels":l,"Id":format!("sha256:{n:064x}"),"RepoTags":[format!("app:{sha}")],"Created":n})
        }).collect();
        let mut responses = vec![];
        for _ in 0..4 {
            responses.push(row("GET /v1.44/images/json?all=1", json!(images)));
            responses.push(row(
                "GET /v1.44/containers/json?all=1",
                json!([{"ImageID":images[1]["Id"],"Names":["/stopped"]}]),
            ));
        }
        let old = images[0]["Id"].as_str().unwrap();
        responses.push(row(
            &format!("DELETE /v1.44/images/{old}?force=false&noprune=true"),
            json!([]),
        ));
        let (engine, server) = fixture(responses).await;
        let mut p = Params {
            keep: Some(1),
            pins: vec![format!("{:040x}", 4)],
            ..Default::default()
        };
        assert_eq!(
            engine.run(Op::ImagesList, p.clone()).await.unwrap()["items"][0]["reclaimable"],
            false
        );
        let plan = engine.run(Op::ImagesPrune, p.clone()).await.unwrap();
        p.confirmation = Some(plan["preview"].as_str().unwrap().to_owned());
        assert_eq!(
            engine
                .run(
                    Op::ImagesPrune,
                    Params {
                        pins: vec![],
                        ..p.clone()
                    }
                )
                .await,
            Err(Error::StalePreview)
        );
        assert_eq!(
            engine.run(Op::ImagesPrune, p).await.unwrap()["removed"],
            json!([old])
        );
        server.await.unwrap();
    }
}
