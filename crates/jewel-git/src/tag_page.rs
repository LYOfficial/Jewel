// SPDX-License-Identifier: GPL-3.0-or-later
//! A request-local shortcut for many lightweight tags sharing the same object.
use super::*;
use std::{cmp::Reverse, collections::HashMap, io::Read, process::Stdio};

const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_OBJECTS: usize = 512;

// Cap both the name scan and the metadata lookup. In particular a Git pattern
// can start matching descendants when a tag is deleted between the two reads.
fn bounded(repo: &Path, args: &[&str], max: usize) -> Option<Vec<u8>> {
    let mut child = Command::new("git")
        .current_dir(repo)
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .arg("for-each-ref")
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut bytes = Vec::with_capacity(8192);
    let result = child
        .stdout
        .take()
        .unwrap()
        .take(max as u64)
        .read_to_end(&mut bytes);
    if result.is_err() || bytes.len() == max {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    child.wait().ok()?.success().then_some(bytes)
}

fn scan(repo: &Path) -> Option<Vec<u8>> {
    bounded(
        repo,
        &[
            "--sort=refname",
            "--format=%(if)%(symref)%(then)%(else)%(refname:strip=2)%00%(objectname)%(end)",
            "refs/tags/",
        ],
        MAX_BYTES,
    )
}

pub(super) fn grouped(
    repo: &Path,
    offset: usize,
    limit: usize,
    query: &str,
) -> Option<(Vec<TagSummary>, bool)> {
    page_from_scan(repo, &scan(repo)?, offset, limit, query)
}

fn page_from_scan(
    repo: &Path,
    raw: &[u8],
    offset: usize,
    limit: usize,
    query: &str,
) -> Option<(Vec<TagSummary>, bool)> {
    let mut objects = HashMap::new();
    let mut refs = Vec::new();
    let mut names = Vec::new();
    let mut arg_bytes = 0;
    // Borrow the names; don't retain an owned TagSummary per ref. Object IDs
    // and representative names must both come from the same direct ref scan.
    for line in std::str::from_utf8(raw)
        .ok()?
        .split_terminator('\n')
        .filter(|l| !l.is_empty())
    {
        let (name, oid) = line.split_once('\0')?;
        if line.len() > 7900 || !full_oid(oid) {
            return None;
        }
        if !query.is_empty() && !name.to_lowercase().contains(query) {
            continue;
        }
        let index = *objects.entry(oid).or_insert_with(|| {
            names.push(format!("refs/tags/{name}"));
            arg_bytes += name.len() + 12;
            names.len() - 1
        });
        if names.len() > MAX_OBJECTS || arg_bytes > 16384 || refs.len() == 65536 {
            return None;
        }
        refs.push((name, index));
    }
    if refs.is_empty() {
        return Some((vec![], false));
    }
    // Git supplies both the presentation date and the numeric sort key. Do
    // not sort ISO strings: equal instants may have different UTC offsets.
    let count = format!("--count={}", names.len());
    let mut args = vec!["--sort=refname", &count, concat!(
        "--format=%(if)%(symref)%(then)%(else)%(refname:strip=2)%00%(objectname)%00",
        "%(objecttype)%00%(*objecttype)%00%(*objectname)%00%(creatordate:iso8601-strict)%00%(creatordate:unix)%(end)"
    )];
    for name in &names {
        validate_branch(name).ok()?;
        args.push(name);
    }
    let metadata = bounded(repo, &args, 256 * 1024)?;
    let mut details = Vec::with_capacity(names.len());
    for line in std::str::from_utf8(&metadata).ok()?.split_terminator('\n') {
        let (row, date) = line.rsplit_once('\0')?;
        let item = parse_tag(row).ok()?;
        let index = details.len();
        if names.get(index)?.strip_prefix("refs/tags/")? != item.name
            || objects.get(item.object_id.as_str()) != Some(&index)
        {
            // A representative changed, vanished or became a symbolic alias.
            // Fall back to Git's single-pass sort, never mix the two versions.
            return None;
        }
        let seconds = if date.is_empty() {
            0
        } else {
            date.parse::<u64>().ok()?
        };
        details.push((Reverse(seconds), item));
    }
    if details.len() != names.len() {
        return None;
    }
    if offset >= refs.len() {
        return Some((vec![], false));
    }
    if details.len() > 1 {
        refs.sort_unstable_by_key(|&(name, index)| (details[index].0, name));
    }
    let more = refs.len() > offset + limit;
    let items = refs
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|(name, index)| TagSummary {
            name: name.into(),
            ..details[index].1.clone()
        })
        .collect();
    Some((items, more))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grouped_matches_git_across_timezones_ties_and_object_types() {
        let root = std::env::temp_dir().join(format!("jewel-tags-{}", uuid::Uuid::now_v7()));
        let repo = init_bare(&root, "owner", "tags").unwrap();
        let write = |kind: &str, data: &str| {
            let out =
                git_with_input(&repo, &["hash-object", "-t", kind, "-w", "--stdin"], data).unwrap();
            assert!(out.status.success());
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        let tree = write("tree", "");
        let blob = write("blob", "text");
        let commit = |date: &str| {
            let ident = format!("Demo <test@example.org> {date}");
            write(
                "commit",
                &format!("tree {tree}\nauthor {ident}\ncommitter {ident}\n\nDemo\n"),
            )
        };
        let a = commit("1700000000 +0800");
        let b = commit("1700000000 -1200");
        let c = commit("1700000001 -1200");
        let tag = write("tag", &format!("object {a}\ntype commit\ntag release\ntagger Demo <test@example.org> 1700000002 +0000\n\nmessage\n"));
        let mut refs = String::new();
        for (name, oid) in [
            ("a", &a),
            ("nested/B", &b),
            ("c", &c),
            ("file", &blob),
            ("tree", &tree),
            ("release", &tag),
            ("nested/copy", &tag),
            ("nested/β", &a),
            ("v-2", &b),
        ] {
            refs.push_str(&format!("create refs/tags/{name} {oid}\n"));
        }
        assert!(git_with_input(&repo, &["update-ref", "--stdin"], &refs)
            .unwrap()
            .status
            .success());
        run_git(&repo, &["pack-refs", "--all"], None).unwrap();
        run_git(
            &repo,
            &["symbolic-ref", "refs/tags/0", "refs/tags/release"],
            None,
        )
        .unwrap();
        run_git(
            &repo,
            &["update-ref", &format!("refs/replace/{a}"), &c],
            None,
        )
        .unwrap();
        for (offset, limit, q) in [
            (0, 100, ""),
            (1, 3, ""),
            (6, 3, ""),
            (1, 1, "nested/"),
            (0, 1, "β"),
        ] {
            assert_eq!(
                grouped(&repo, offset, limit, q).unwrap(),
                sorted_tags(&repo, offset, limit, q).unwrap()
            );
        }
        let snapshot = scan(&repo).unwrap();
        run_git(&repo, &["update-ref", "refs/tags/a", &c], None).unwrap();
        assert!(page_from_scan(&repo, &snapshot, 0, 100, "").is_none());
        run_git(&repo, &["update-ref", "-d", "refs/tags/a"], None).unwrap();
        assert!(page_from_scan(&repo, &snapshot, 0, 100, "").is_none());
        // A symbolic alias pointing at the very same object must also invalidate the scan.
        run_git(
            &repo,
            &["symbolic-ref", "refs/tags/a", "refs/tags/nested/β"],
            None,
        )
        .unwrap();
        assert!(page_from_scan(&repo, &snapshot, 0, 100, "").is_none());
        assert_eq!(
            tags(&repo, 0, 100, "").unwrap(),
            sorted_tags(&repo, 0, 100, "").unwrap()
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
