// SPDX-License-Identifier: GPL-3.0-or-later
use super::{extract_html, ReplayReader, Store, StoreError, MARKER, MAX_HTML, MAX_STDOUT};
use crate::{remove_fixture_files, tests::trigger_admin, with_request_actor};
use std::path::PathBuf;

async fn fixture() -> Result<(Store, PathBuf, ReplayReader), StoreError> {
    let path = std::env::temp_dir().join(format!("jewel-preview-{}.db", uuid::Uuid::now_v7()));
    let store = Store::connect(&path).await?;
    let session = trigger_admin(&store).await?;
    let reader = with_request_actor("admin".into(), async {
        ReplayReader::capture(Some(&session))
    })
    .await?;
    sqlx::raw_sql(
        r#"INSERT INTO repositories(id,owner,name,default_branch,visibility)
             VALUES('repo','owner','app','main','private');
           INSERT INTO tasks(id,repository_id,title,description,mode,merge_policy,max_rework)
             VALUES('task','repo','App','','single','human_required',1);
           INSERT INTO runs(id,task_id,state) VALUES('run','task','Working');
           INSERT INTO pull_requests(id,repository_id,title,body,source_branch,target_branch)
             VALUES('pr','repo','Preview','','feature','main');
           INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed,host_key_fingerprint)
             VALUES('a','worker','host',22,'runner','worker','test','ready',1,'pin');
           INSERT INTO server_probes(server_id,last_probe)
             VALUES('a','{"node":{"job_sandbox":1,"job_deadline":1,"job_env_pipe":1}}');
           INSERT INTO jobs(id,run_id,workflow_name,job_key,commands,trust_level,max_attempts,workflow_deadline,auto_assign)
             VALUES('j','run','CI','batch:build','[["true"]]','presubmit',2,unixepoch()+3600,1);"#,
    )
    .execute(store.pool())
    .await?;
    sqlx::query(
        "INSERT INTO workflow_checks(job_id,pr_id,source_oid,target_oid,path,instance)
                 VALUES('j','pr',?,?,'CI','build')",
    )
    .bind("a".repeat(40))
    .bind("b".repeat(40))
    .execute(store.pool())
    .await?;
    store.claim_job("j").await?;
    Ok((store, path, reader))
}

async fn cleanup(store: Store, path: PathBuf) {
    store.pool().close().await;
    remove_fixture_files(path);
}

async fn missing(store: &Store, reader: &ReplayReader) {
    assert!(matches!(
        store.check_preview("j", reader).await,
        Err(StoreError::NotFound)
    ));
}

#[tokio::test]
async fn only_successful_retry_stdout_forms_the_preview() -> Result<(), StoreError> {
    let (store, path, reader) = fixture().await?;
    store
        .append_job_log("j", 1, "stdout", "JEWEL_PREVIEW_HTML old\n")
        .await?;
    store
        .finish_job_attempt("j", 1, false, Some("failed"))
        .await?;
    missing(&store, &reader).await;
    store.claim_job("j").await?;
    for (stream, content) in [
        ("stdout", "start\nJEWEL_PRE"),
        ("stderr", "JEWEL_PREVIEW_HTML err\n"),
        ("stdout", "VIEW_HTML <b>你"),
        ("system", "JEWEL_PREVIEW_HTML system\n"),
        ("stdout", "好</b>"),
        ("stdout", "\ndone"),
    ] {
        store.append_job_log("j", 2, stream, content).await?;
    }
    missing(&store, &reader).await;
    let done = store.finish_job_attempt("j", 2, true, None).await?;
    assert_eq!(
        serde_json::to_value(store.check_preview("j", &reader).await?).unwrap(),
        serde_json::json!({"job_id":"j","run_id":"run","state_version":done.state_version,
            "attempt":2,"pr_id":"pr","source_oid":"a".repeat(40),"target_oid":"b".repeat(40),
            "html":"<b>你好</b>"})
    );
    // Removing a segment from the final attempt must never join across an
    // unattributed or out-of-order write, even when it was on another stream.
    for attempt in [None, Some(1), Some(3)] {
        sqlx::query("UPDATE job_logs SET attempt=? WHERE job_id='j' AND stream='stderr'")
            .bind(attempt)
            .execute(store.pool())
            .await?;
        missing(&store, &reader).await;
    }
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn rechecks_human_session_and_delegated_log_access() -> Result<(), StoreError> {
    let (store, path, admin) = fixture().await?;
    store
        .append_job_log("j", 1, "stdout", "JEWEL_PREVIEW_HTML yes\n")
        .await?;
    store.finish_job_attempt("j", 1, true, None).await?;
    let automation =
        with_request_actor("api-token".into(), async { ReplayReader::capture(None) }).await?;
    assert!(matches!(
        store.check_preview("j", &automation).await,
        Err(StoreError::Forbidden)
    ));
    sqlx::raw_sql("INSERT INTO users(id,username,display_name) VALUES('u','owner','Owner');
                   INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('u','unused',0);
                   INSERT INTO server_grants(server_id,user_id,manage,operate,can_use,deploy) VALUES('a','u',0,0,1,0);
                   UPDATE jobs SET delegated_by='u' WHERE id='j';")
        .execute(store.pool()).await?;
    let session = store.issue_password_session("u", "unused").await?;
    let member =
        with_request_actor("u".into(), async { ReplayReader::capture(Some(&session)) }).await?;
    assert_eq!(store.check_preview("j", &member).await?.html, "yes");
    sqlx::query("DELETE FROM server_grants WHERE user_id='u'")
        .execute(store.pool())
        .await?;
    assert!(matches!(
        store.check_preview("j", &member).await,
        Err(StoreError::Forbidden)
    ));
    assert_eq!(store.check_preview("j", &admin).await?.html, "yes");
    sqlx::query("DELETE FROM auth_sessions WHERE user_id='admin'")
        .execute(store.pool())
        .await?;
    assert!(matches!(
        store.check_preview("j", &admin).await,
        Err(StoreError::Forbidden)
    ));
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn requires_full_matching_oids_and_the_successful_worker_assignment() -> Result<(), StoreError>
{
    let (store, path, reader) = fixture().await?;
    store
        .append_job_log("j", 1, "stdout", "JEWEL_PREVIEW_HTML x\n")
        .await?;
    store.finish_job_attempt("j", 1, true, None).await?;
    for (source, target) in [
        ("A".repeat(40), "a".repeat(40)),
        ("a".repeat(40), "g".repeat(40)),
        ("a".repeat(39), "b".repeat(39)),
        ("a".repeat(40), "b".repeat(64)),
    ] {
        sqlx::query("UPDATE workflow_checks SET source_oid=?, target_oid=? WHERE job_id='j'")
            .bind(source)
            .bind(target)
            .execute(store.pool())
            .await?;
        missing(&store, &reader).await;
    }
    sqlx::query("UPDATE workflow_checks SET source_oid=?, target_oid=? WHERE job_id='j'")
        .bind("1".repeat(64))
        .bind("2".repeat(64))
        .execute(store.pool())
        .await?;
    let preview = store.check_preview("j", &reader).await?;
    assert_eq!(
        (preview.source_oid, preview.target_oid),
        ("1".repeat(64), "2".repeat(64))
    );
    for change in [
        "DELETE FROM workflow_checks",
        "INSERT INTO workflow_checks(job_id,pr_id,source_oid,target_oid,path,instance)
         VALUES('j','pr',lower(hex(zeroblob(20))),lower(hex(zeroblob(20))),'CI','build');
         UPDATE jobs SET state='failed'",
        "UPDATE jobs SET state='succeeded',trust_level='postsubmit'",
        "UPDATE jobs SET trust_level='presubmit',runner_server_id=NULL",
        "UPDATE jobs SET runner_server_id='a',attempts=2; UPDATE job_logs SET attempt=2",
        "INSERT INTO job_attempts VALUES('j',2,'a','worker','trusted',1,2,'succeeded')",
        "UPDATE jobs SET attempts=1; UPDATE job_logs SET attempt=1",
    ] {
        sqlx::raw_sql(change).execute(store.pool()).await?;
        missing(&store, &reader).await;
    }
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn checks_total_bytes_and_segment_count_before_returning_any_html() -> Result<(), StoreError>
{
    let (store, path, reader) = fixture().await?;
    let line = format!("{MARKER}{}\n", "é".repeat(MAX_HTML / 2));
    let padding = "x".repeat(MAX_STDOUT as usize - line.len());
    store.append_job_log("j", 1, "stdout", &line).await?;
    store.append_job_log("j", 1, "stdout", &padding).await?;
    store.finish_job_attempt("j", 1, true, None).await?;
    sqlx::query(
        "INSERT INTO job_logs(job_id,sequence,attempt,stream,content)
                 WITH RECURSIVE seq(n) AS (VALUES(2) UNION ALL SELECT n+1 FROM seq WHERE n<255)
                 SELECT 'j',n,1,'stdout','' FROM seq",
    )
    .execute(store.pool())
    .await?;
    assert_eq!(
        store.check_preview("j", &reader).await?.html.len(),
        MAX_HTML
    );
    sqlx::query("UPDATE job_logs SET content='x' WHERE sequence=255")
        .execute(store.pool())
        .await?;
    missing(&store, &reader).await;
    sqlx::raw_sql("UPDATE job_logs SET content='' WHERE sequence=255;
                   INSERT INTO job_logs(job_id,sequence,attempt,stream,content) VALUES('j',256,1,'stdout','');")
        .execute(store.pool()).await?;
    missing(&store, &reader).await;
    sqlx::query("UPDATE job_logs SET stream='expired',attempt=NULL WHERE sequence=256")
        .execute(store.pool())
        .await?;
    missing(&store, &reader).await;
    sqlx::raw_sql(
        "DELETE FROM job_logs WHERE sequence=256;
         UPDATE jobs SET finished_at=datetime('now','-2 days') WHERE id='j';",
    )
    .execute(store.pool())
    .await?;
    assert_eq!(
        store.check_preview("j", &reader).await?.html.len(),
        MAX_HTML
    );
    assert!(store.maintain_job_logs(1).await?);
    missing(&store, &reader).await;
    cleanup(store, path).await;
    Ok(())
}

#[test]
fn requires_one_complete_nonblank_utf8_line() {
    let good = "JEWEL_PREVIEW_HTML  <p>ok</p> \n";
    assert_eq!(extract_html(good.as_bytes()), Some(" <p>ok</p> "));
    for bad in [
        "",
        " JEWEL_PREVIEW_HTML x\n",
        "JEWEL_PREVIEW_HTML x",
        "JEWEL_PREVIEW_HTML \n",
        "JEWEL_PREVIEW_HTML \t\u{2003}\n",
        "JEWEL_PREVIEW_HTML x\r\n",
        "JEWEL_PREVIEW_HTML x\0y\n",
    ] {
        assert!(extract_html(bad.as_bytes()).is_none());
    }
    for extra in [
        good,
        "JEWEL_PREVIEW_HTML x",
        "JEWEL_PREVIEW_HTML \n",
        "JEWEL_PREVIEW_HTML",
        "JEWEL_PREVIEW_",
    ] {
        assert!(extract_html(format!("{good}{extra}").as_bytes()).is_none());
    }
    assert!(extract_html(b"JEWEL_PREVIEW_HTML \xff\n").is_none());
    assert!(extract_html(format!("{MARKER}{}x\n", "é".repeat(MAX_HTML / 2)).as_bytes()).is_none());
}
