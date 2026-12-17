// SPDX-License-Identifier: GPL-3.0-or-later
//! Single-parent PR publication without a worktree, checkout or user hooks.
use super::*;
use std::collections::BTreeSet;

const MAX_COMMITS: usize = 64;

// A linear result need not reach the reviewed source. Retain it in the same
// transaction as the result and bind the method to the recovery evidence.
pub(super) fn source_ref(attempt: &str, method: MergeMethod) -> Result<String, GitError> {
    validate_checkpoint_run_id(attempt)?;
    Ok(format!("refs/jewel/reviewed/{}/{attempt}", method.as_str()))
}

struct Original {
    parent: String,
    author: String,
    message: String,
}

fn original(repo: &Path, oid: &str) -> Result<Original, GitError> {
    let size = run_git(repo, &["cat-file", "-s", oid], None)?;
    if !matches!(size.trim().parse::<usize>(), Ok(1..=65536)) {
        return Err(GitError::RebaseUnavailable);
    }
    let raw = git_output(repo, "cat-file", &["commit", oid])?;
    let text = std::str::from_utf8(&raw.stdout).map_err(|_| GitError::RebaseUnavailable)?;
    let (header, message) = text.split_once("\n\n").ok_or(GitError::RebaseUnavailable)?;
    let mut parents = header.lines().filter_map(|l| l.strip_prefix("parent "));
    let parent = parents.next().ok_or(GitError::RebaseUnavailable)?;
    let mut authors = header.lines().filter(|l| l.starts_with("author "));
    let author = authors.next().ok_or(GitError::RebaseUnavailable)?;
    if !raw.status.success()
        || !full_oid(parent)
        || parents.next().is_some()
        || authors.next().is_some()
        || text.contains('\0')
        || author.contains('\r')
        || header
            .lines()
            .any(|l| l.starts_with("encoding ") && !l.eq_ignore_ascii_case("encoding UTF-8"))
    {
        return Err(GitError::RebaseUnavailable);
    }
    Ok(Original {
        parent: parent.into(),
        author: author.into(),
        message: message.into(),
    })
}

fn series(repo: &Path, source: &str, target: &str) -> Result<Vec<String>, GitError> {
    let list = run_git(
        repo,
        &[
            "rev-list",
            "--first-parent",
            &format!("--max-count={}", MAX_COMMITS + 1),
            source,
            &format!("^{target}"),
            "--",
        ],
        None,
    )?;
    let ids: Vec<_> = list.lines().rev().map(str::to_owned).collect();
    if ids.is_empty() || ids.len() > MAX_COMMITS || ids.iter().any(|id| !full_oid(id)) {
        return Err(GitError::RebaseUnavailable);
    }
    Ok(ids)
}

/// Keep the original author line and message byte-for-byte. Signatures and
/// other headers from the original cannot authenticate a rewritten commit.
fn replay_commit(
    repo: &Path,
    tree: &str,
    parent: &str,
    original: &Original,
) -> Result<String, GitError> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| GitError::RebaseUnavailable)?
        .as_secs();
    let content = format!(
        "tree {tree}\nparent {parent}\n{}\ncommitter Jewel <jewel@localhost> {now} +0000\n\n{}",
        original.author, original.message
    );
    if content.len() > 65536 {
        return Err(GitError::RebaseUnavailable);
    }
    let result = git_with_input(
        repo,
        &["hash-object", "-t", "commit", "-w", "--stdin"],
        &content,
    )?;
    let oid = String::from_utf8_lossy(&result.stdout).trim().to_owned();
    if !result.status.success() || !full_oid(&oid) {
        return Err(GitError::RebaseUnavailable);
    }
    Ok(oid)
}

pub fn prepare_linear(
    repo: &Path,
    method: MergeMethod,
    source: &str,
    target: &str,
    tree: &str,
    title: &str,
    capacity: impl Fn(&Path) -> Result<(), GitError>,
) -> Result<String, GitError> {
    for oid in [source, target, tree] {
        check_oid(oid)?;
    }
    capacity(repo)?;
    if method == MergeMethod::Squash {
        return commit_tree(repo, tree, &[target], title);
    }
    if method != MergeMethod::Rebase {
        return Err(GitError::InvalidValue("merge method".into()));
    }
    let reviewed: BTreeSet<_> = merge_paths(repo, target, tree)?.into_iter().collect();
    let base = run_git(repo, &["merge-base", "--all", target, source], None)?;
    let mut previous = base.trim().to_owned();
    check_oid(&previous)?;
    let mut head = target.to_owned();
    let mut current_tree = rev_parse(repo, &format!("{target}^{{tree}}"))?;
    for oid in series(repo, source, target)? {
        capacity(repo)?;
        let item = original(repo, &oid)?;
        if item.parent != previous {
            return Err(GitError::RebaseUnavailable);
        }
        // Git 2.38 has no merge-tree --merge-base. Use a temporary object
        // whose only parent is exactly the base of this individual patch.
        let onto = commit_tree(repo, &current_tree, &[&previous], "Replay base")?;
        let result = merge_objects(repo, &onto, &oid)?;
        // Do not publish intermediate changes to paths absent from the PR's
        // approvals, or transient versions of the repository approval policy.
        for path in merge_paths(repo, &current_tree, &result)? {
            if !reviewed.contains(&path) || (path == ".jewel/owners" && result != tree) {
                return Err(GitError::RebaseUnavailable);
            }
        }
        head = replay_commit(repo, &result, &head, &item)?;
        previous = oid;
        current_tree = result;
    }
    if current_tree != tree || previous != source {
        return Err(GitError::RebaseUnavailable);
    }
    Ok(head)
}

// The journal pins the exact tip (and thus every parent and tree). Inspect
// both chains read-only on recovery, never run merge-tree or rewrite again.
pub(super) fn verify_replay(
    repo: &Path,
    source: &str,
    target: &str,
    commit: &str,
) -> Result<String, GitError> {
    let originals = series(repo, source, target)?;
    let mut parent = target.to_owned();
    let mut previous = run_git(repo, &["merge-base", "--all", target, source], None)?
        .trim()
        .to_owned();
    for (old, new) in originals.iter().zip(series(repo, commit, target)?) {
        let a = original(repo, old)?;
        let b = original(repo, &new)?;
        if a.parent != previous
            || b.parent != parent
            || a.author != b.author
            || a.message != b.message
        {
            return Err(GitError::CasRejected);
        }
        if new == commit && old == source {
            return Ok(parent);
        }
        previous.clone_from(old);
        parent = new;
    }
    Err(GitError::CasRejected)
}

#[cfg(test)]
#[test]
fn linear_publication_rejects_hidden_paths_conflicts_and_partial_evidence() {
    use MergeMethod::{Rebase, Squash};
    let root = std::env::temp_dir().join(format!("jewel-linear-{}", uuid::Uuid::now_v7()));
    let repo = init_bare_with_branch(&root, "alice", "demo", "main").unwrap();
    let git = |args: &[&str]| run_git(&repo, args, None).unwrap().trim().to_owned();
    let edit = |parent, path: &str, text: Option<&str>| {
        prepare_commit(
            &repo,
            parent,
            "Change\n\nDetails",
            "Demo",
            "demo@example.org",
            &[FileChange {
                path: path.into(),
                content: text.map(str::to_owned),
                previous_path: None,
            }],
        )
        .unwrap()
    };
    let base = edit(None, "existing", Some("original\n"));
    let target = edit(Some(&base), "existing", Some("target\n"));
    let replay = |source: &str, tree: &str| {
        prepare_linear(&repo, Rebase, source, &target, tree, "title", |_| Ok(()))
    };
    let add = edit(Some(&base), "secret", Some("transient"));
    let remove = edit(Some(&add), "secret", None);
    let proposal = edit(Some(&remove), "public", Some("reviewed"));
    let tree = merge_objects(&repo, &target, &proposal).unwrap();
    assert!(matches!(
        replay(&proposal, &tree),
        Err(GitError::RebaseUnavailable)
    ));
    let conflict = edit(Some(&base), "existing", Some("conflict\n"));
    let undo = edit(Some(&conflict), "existing", Some("original\n"));
    let clean = edit(Some(&undo), "public", Some("reviewed"));
    assert_eq!(merge_objects(&repo, &target, &clean).unwrap(), tree);
    assert!(
        matches!(replay(&clean, &tree), Err(GitError::MergeConflict(paths)) if paths == ["existing"])
    );
    let nested = prepare_merge(&repo, &proposal, &target, &tree, "two parents").unwrap();
    assert!(matches!(
        replay(&nested, &tree),
        Err(GitError::RebaseUnavailable)
    ));
    let source = edit(Some(&base), "public", Some("reviewed"));
    assert!(matches!(
        replay(&source, &base),
        Err(GitError::RebaseUnavailable)
    ));
    git(&["update-ref", "refs/heads/main", &target]);
    git(&["update-ref", "refs/heads/topic", &source]);
    for (id, method, wrong) in [("one", Squash, Rebase), ("two", Rebase, Squash)] {
        let tip =
            prepare_linear(&repo, method, &source, &target, &tree, "title", |_| Ok(())).unwrap();
        let pin = source_ref(id, method).unwrap();
        let recover =
            |kind| reconcile_merge(&repo, (id, kind), "main", &tip, &tree, &source, &target);
        arm_merge(&repo, id, &target).unwrap();
        let publish = |allowed| {
            publish_merge(
                &repo,
                ("topic", "main"),
                &source,
                &target,
                &tip,
                Some((id, method)),
                |locked| {
                    assert!(locked.join(format!("{pin}.lock")).exists());
                    if allowed {
                        Ok(())
                    } else {
                        Err(GitError::StorageFull)
                    }
                },
            )
        };
        assert!(matches!(publish(false), Err(GitError::StorageFull)));
        assert_eq!(optional_ref(&repo, &pin).unwrap(), None);
        assert_eq!(branch_head(&repo, "main").unwrap(), target);
        git(&["update-ref", "refs/heads/topic", &proposal]);
        assert!(publish(true).is_err());
        git(&["update-ref", "refs/heads/topic", &source]);
        publish(true).unwrap();
        assert!(recover(method).unwrap());
        assert!(recover(wrong).is_err());
        git(&["symbolic-ref", &pin, "refs/heads/topic"]);
        assert!(recover(method).is_err());
        git(&["symbolic-ref", "--delete", &pin]);
        assert!(recover(method).is_err());
        git(&["update-ref", "refs/heads/main", &target]);
    }
    std::fs::remove_dir_all(root).unwrap();
}
