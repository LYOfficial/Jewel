// SPDX-License-Identifier: GPL-3.0-or-later
//! Pin the human commit privately until the next Agent publication. A crash
//! before SQLite accepts the handoff can leave an unreachable-by-API pin, but
//! cannot advance a business branch or cause a later attempt to adopt it.
use super::*;

pub struct HandoffCommit {
    repo: PathBuf,
    pub revision: String,
    pub files: Vec<DiffFile>,
}

/// A missing path can be a new file created by the interrupted Agent. Do not
/// treat an unreadable original (including a symlink) as an empty file.
pub fn handoff_base(repo: &Path, base: &str, path: &str) -> Result<Option<String>, GitError> {
    check_oid(base)?;
    validate_relative_path(path)?;
    if path.is_empty() {
        return Err(GitError::InvalidPath);
    }
    if run_git(
        repo,
        &["--literal-pathspecs", "ls-tree", "-z", base, "--", path],
        None,
    )?
    .is_empty()
    {
        return Ok(None);
    }
    read_edit_snapshot(repo, base, path, 128 * 1024).map(|(_, text)| Some(text))
}

pub fn prepare_handoff(
    repo: &Path,
    base: &str,
    username: &str,
    message: &str,
    changes: &[FileChange],
) -> Result<HandoffCommit, GitError> {
    check_oid(base)?;
    if username.is_empty()
        || username.contains(['<', '>', '\r', '\n'])
        || message.trim().is_empty()
        || !(1..=16).contains(&changes.len())
        || changes.iter().any(|c| {
            c.previous_path.is_some()
                || c.content
                    .as_ref()
                    .is_none_or(|s| s.len() > 128 * 1024 || s.contains('\0'))
        })
    {
        return Err(GitError::InvalidValue("invalid handoff".into()));
    }
    let revision = prepare_commit(
        repo,
        Some(base),
        message,
        username,
        &format!("{username}@users.jewel.localhost"),
        changes,
    )?;
    let (files, _) = review_diff::read(repo, base, &revision, 2 * 1024 * 1024)?;
    // Reject empty edits, file/directory collisions, implicit deletions and
    // binary attributes. Every changed path must have been explicitly selected.
    if files.len() != changes.len()
        || files
            .iter()
            .any(|f| f.binary || !changes.iter().any(|c| c.path == f.path))
    {
        return Err(GitError::InvalidValue("unexpected handoff diff".into()));
    }
    Ok(HandoffCommit {
        repo: repo.into(),
        revision,
        files,
    })
}

fn reference(lease: &str, revision: &str) -> Result<String, GitError> {
    validate_checkpoint_run_id(lease)?;
    check_oid(revision)?;
    Ok(format!("refs/jewel/handoffs/{lease}/{revision}"))
}

impl HandoffCommit {
    /// The only side effect outside SQLite is an immutable retention root.
    pub fn pin(&self, lease: &str, branch: &str, original: &str) -> Result<(), GitError> {
        self.pin_checked(lease, branch, original, |_| Ok(()))
    }

    pub fn pin_checked(
        &self,
        lease: &str,
        branch: &str,
        original: &str,
        before_publish: impl FnOnce(&Path) -> Result<(), GitError>,
    ) -> Result<(), GitError> {
        validate_branch(branch)?;
        check_oid(original)?;
        let name = reference(lease, &self.revision)?;
        let op = match optional_ref(&self.repo, &name)? {
            Some(id) if id == self.revision => "verify",
            Some(_) => return Err(GitError::CasRejected),
            None => "create",
        };
        let commands = format!(
            "verify refs/heads/{branch} {original}\n{op} {name} {}\n",
            self.revision
        );
        publish_refs(&self.repo, &commands, before_publish)
    }
}

/// Serve a single immutable head through the short-lived checkout listener.
/// Never unhide refs/jewel on the source repository or copy the object store.
pub fn handoff_checkout(
    repo: &Path,
    directory: &Path,
    lease: &str,
    revision: &str,
) -> Result<PathBuf, GitError> {
    let name = reference(lease, revision)?;
    if optional_ref(repo, &name)?.as_deref() != Some(revision) {
        return Err(GitError::CasRejected);
    }
    let objects = repo
        .join("objects")
        .canonicalize()
        .map_err(|_| GitError::NotFound)?;
    let path = objects
        .to_str()
        .filter(|p| !p.contains(['\n', '\r']))
        .ok_or(GitError::InvalidPath)?;
    let view = init_bare_with_branch(directory, "private", "checkout", "handoff")?;
    std::fs::write(view.join("objects/info/alternates"), format!("{path}\n"))
        .map_err(|e| GitError::Operation(e.to_string()))?;
    run_git(
        &view,
        &["update-ref", "refs/heads/handoff", revision, ""],
        None,
    )?;
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_handoff_is_a_parent_not_a_publication() {
        let dir = std::env::temp_dir().join(format!("jewel-handoff-{}", uuid::Uuid::now_v7()));
        let repo = init_bare(&dir, "owner", "api").unwrap();
        let empty =
            String::from_utf8(git_with_input(&repo, &["mktree"], "").unwrap().stdout).unwrap();
        let seed = run_git(
            &repo,
            &[
                "-c",
                "user.name=Seed",
                "-c",
                "user.email=seed@localhost",
                "commit-tree",
                empty.trim(),
                "-m",
                "seed",
            ],
            None,
        )
        .unwrap();
        let seed = seed.trim();
        run_git(&repo, &["update-ref", "refs/heads/main", seed], None).unwrap();
        let change = |text: &str| FileChange {
            path: "test.txt".into(),
            content: Some(text.into()),
            previous_path: None,
        };
        let mut head = seed.to_owned();
        let mut previous = None;
        for (lease, branch) in [("one", "main"), ("two", "agent/r")] {
            let handoff =
                prepare_handoff(&repo, &head, "alice", "Fix test", &[change(lease)]).unwrap();
            let human = &handoff.revision;
            assert_eq!(
                handoff_base(&repo, human, "test.txt").unwrap().as_deref(),
                Some(lease)
            );
            assert_eq!(handoff_base(&repo, human, "new.txt").unwrap(), None);
            assert!(handoff.pin(lease, branch, human).is_err());
            handoff.pin(lease, branch, &head).unwrap();
            handoff.pin(lease, branch, &head).unwrap();
            assert_eq!(branch_head(&repo, branch).unwrap(), head);
            let view = handoff_checkout(&repo, &dir.join(lease), lease, human).unwrap();
            assert_eq!(branch_head(&view, "handoff").unwrap(), *human);
            assert_eq!(read_blob(&view, "HEAD", "test.txt", 32).unwrap(), lease);
            assert!(handoff_checkout(&repo, &dir, "forged", human).is_err());
            assert!(prepare_handoff(&repo, human, "alice", "empty", &[change(lease)]).is_err());
            let publish = |text: &str| {
                prepare_agent_publication(
                    &repo,
                    "r",
                    human,
                    previous.clone(),
                    &[change(text)],
                    |_| Ok(vec![change("checkpoint")]),
                )
                .unwrap()
                .after_handoff(&head)
            };
            if previous.is_some() {
                assert!(publish("finished one").is_err());
            }
            let p = publish(&format!("finished {lease}")).unwrap();
            p.publish(lease).unwrap();
            assert!(reconcile_publication(
                &repo,
                lease,
                "r",
                human,
                p.revision(),
                previous.as_deref(),
                &p.checkpoint.commit_id
            )
            .unwrap());
            assert_eq!(rev_parse(&repo, "refs/heads/agent/r^1").unwrap(), *human);
            assert_eq!(rev_parse(&repo, "refs/heads/agent/r~2").unwrap(), head);
            assert_eq!(branch_head(&repo, "main").unwrap(), seed);
            previous = Some(p.checkpoint.commit_id);
            head = p.revision;
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
