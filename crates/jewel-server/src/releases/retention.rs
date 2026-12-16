// SPDX-License-Identifier: GPL-3.0-or-later
//! Never hold a SQLite transaction across the deployment target connection.
use super::*;
use jewel_store::ReleaseArchive;

pub(crate) async fn collect_archives(store: Store, days: u32) {
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        let items = match store.expired_release_archives(days).await {
            Ok(items) => items,
            Err(error) => {
                tracing::warn!(%error,"cannot list deployment archives");
                continue;
            }
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
        for item in items {
            match tokio::time::timeout_at(deadline, collect(&store, &item, days)).await {
                Ok(Ok(())) => (),
                Ok(Err(error)) => {
                    tracing::warn!(%error,server=%item.server_id,"deployment archive cleanup deferred")
                }
                Err(_) => break,
            }
        }
    }
}

async fn collect(store: &Store, item: &ReleaseArchive, days: u32) -> Result<()> {
    let Some(_access) = crate::server_revocation::access(&item.server_id) else {
        return Ok(());
    };
    if !store.check_release_archive(item, days).await? {
        return Ok(());
    }
    let server = store.server(&item.server_id).await?;
    anyhow::ensure!(
        server.role == "deploy"
            && server.status == "ready"
            && server.host_key_confirmed == 1
            && !server.host_key_fingerprint.trim().is_empty(),
        "deployment target unavailable"
    );
    let mut session = NodeSession::connect(enrollment::options(store, &server).await?).await?;
    let result = async {
        let info = session
            .request(RpcRequest {
                id: 1,
                method: "node.info".into(),
                params: json!({}),
            })
            .await?;
        anyhow::ensure!(
            checked(info, "missing node capabilities")?["archive_retention"] == 1,
            "upgrade deployment node"
        );
        let Ok(_gate) = artifact_gate(&item.digest).try_lock() else {
            return Ok(());
        };
        if !store.check_release_archive(item, days).await? {
            return Ok(());
        }
        let response = session
            .request(RpcRequest {
                id: 2,
                method: "release_archive.remove".into(),
                params: json!({"digest":item.digest,"receipt":item.receipt}),
            })
            .await?;
        let reply = checked(response, "target refused archive cleanup")?;
        anyhow::ensure!(
            reply["digest"] == item.digest && reply["receipt"] == item.receipt,
            "archive receipt mismatch"
        );
        store
            .retire_release_archive(
                item,
                reply["outcome"]
                    .as_str()
                    .context("missing cleanup outcome")?,
            )
            .await?;
        Ok(())
    }
    .await;
    let _ = session.close().await;
    result
}
