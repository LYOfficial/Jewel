// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

pub enum TagEdit<'a> {
    Create {
        branch: &'a str,
        expected_head: &'a str,
        annotation: Option<(&'a str, &'a str, &'a str)>,
    },
    Delete {
        expected_object: &'a str,
    },
}

/// The caller supplies a reviewed branch tip, never an arbitrary object to
/// publish. Deletions compare the tag object itself, not its peeled commit.
pub fn edit_tag(
    repo: &Path,
    name: &str,
    edit: TagEdit<'_>,
    before_publish: impl FnOnce(&Path, &str) -> Result<(), GitError>,
) -> Result<String, GitError> {
    validate_branch(name)?;
    // Existing tags can have names outside the web creation policy.
    if name.len() > 4096 {
        return Err(GitError::InvalidRef);
    }
    let reference = format!("refs/tags/{name}");
    let (commands, object) = match edit {
        TagEdit::Create {
            branch,
            expected_head,
            annotation,
        } => {
            if name.len() > 128 || name.starts_with('-') || name.starts_with("refs/") {
                return Err(GitError::InvalidRef);
            }
            check_oid(expected_head)?;
            let tip = branch_head(repo, branch)?;
            if tip != expected_head || optional_ref(repo, &reference)?.is_some() {
                return Err(GitError::CasRejected);
            }
            let kind = git_output(repo, "cat-file", &["-t", &tip])?;
            if !kind.status.success() || kind.stdout != b"commit\n" {
                return Err(GitError::InvalidRef);
            }
            let oid = match annotation {
                None => tip.clone(),
                Some((message, author, email)) => {
                    if message.trim().is_empty()
                        || message.len() > 4096
                        || message.contains('\0')
                        || [author, email].iter().any(|v| {
                            v.trim().is_empty()
                                || v.contains(['<', '>'])
                                || v.chars().any(char::is_control)
                        })
                    {
                        return Err(GitError::Operation("invalid tag annotation".into()));
                    }
                    let timestamp = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_err(|e| GitError::Operation(e.to_string()))?
                        .as_secs();
                    let text = format!(
                        "object {tip}\ntype commit\ntag {name}\ntagger {author} <{email}> {timestamp} +0000\n\n{}\n",
                        message.trim_end()
                    );
                    let output = git_with_input(repo, &["mktag"], &text)?;
                    if !output.status.success() {
                        return Err(GitError::Operation("cannot create tag object".into()));
                    }
                    let oid = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                    check_oid(&oid)?;
                    oid
                }
            };
            (
                format!("verify refs/heads/{branch} {tip}\ncreate {reference} {oid}\n"),
                oid,
            )
        }
        TagEdit::Delete { expected_object } => {
            check_oid(expected_object)?;
            if direct_ref(repo, &reference)?.as_str() != expected_object {
                return Err(GitError::CasRejected);
            }
            (
                format!("delete {reference} {expected_object}\n"),
                expected_object.to_owned(),
            )
        }
    };
    publish_refs(repo, &commands, |path| before_publish(path, &object))?;
    Ok(object)
}
