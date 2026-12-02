//! Discover checkouts inside a project folder and resolve unambiguous repository mentions.
use std::{
    cmp::Reverse,
    fs,
    path::{Path, PathBuf},
};

fn checkout_marker(path: &Path) -> bool {
    fs::symlink_metadata(path.join(".git")).is_ok_and(|git| git.is_dir() || git.is_file())
}

/// Inspect up to three directory levels (for example team/services/backend). Stop
/// at each checkout so that its submodules and generated worktrees stay private.
#[must_use]
pub fn children(parent: &Path) -> Vec<PathBuf> {
    if checkout_marker(parent) {
        return Vec::new();
    }
    let mut repos = Vec::new();
    let mut groups = vec![(PathBuf::new(), 0)];
    while let Some((group, depth)) = groups.pop() {
        let Ok(entries) = fs::read_dir(parent.join(&group)) else { continue };
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.starts_with('.') {
                continue;
            }
            let path = group.join(name);
            if checkout_marker(&entry.path()) {
                repos.push(path);
            } else if depth < 2
                && !matches!(name, "node_modules" | "target" | "vendor" | "build" | "dist")
            {
                groups.push((path, depth + 1));
            }
        }
    }
    repos.sort();
    repos
}

fn name_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-')
}

fn mentions<'a>(
    text: &str,
    name: &str,
    repo: &'a Path,
    found: &mut Vec<(usize, Reverse<usize>, &'a Path)>,
) {
    for (start, name) in text.match_indices(name) {
        let end = start + name.len();
        let before = text.get(..start).unwrap_or_default();
        let after = text.get(end..).unwrap_or_default();
        if before.ends_with(name_char)
            || after.starts_with(name_char)
            || before.strip_suffix('.').is_some_and(|s| s.ends_with(name_char))
            || after.strip_prefix('.').is_some_and(|s| s.starts_with(name_char))
        {
            continue;
        }
        found.push((start, Reverse(end), repo));
    }
}

/// A full path such as services/api identifies a checkout even when another
/// group has its own api. A separate mention of a second repository stays ambiguous.
#[must_use]
pub fn suggest_repository(repos: &[PathBuf], text: &str) -> Option<PathBuf> {
    if let [repo] = repos {
        return Some(repo.clone());
    }
    let text = text.to_lowercase().replace('\\', "/");
    let mut found = Vec::new();
    for repo in repos {
        let Some(leaf) = repo.file_name().and_then(|s| s.to_str()) else { continue };
        let full = repo.to_str()?.to_lowercase().replace('\\', "/");
        let leaf = leaf.to_lowercase();
        mentions(&text, &leaf, repo, &mut found);
        if full != leaf {
            mentions(&text, &full, repo, &mut found);
        }
    }
    found.sort_unstable();
    let mut outer = None;
    let mut selected = None;
    for (start, Reverse(end), repo) in found {
        if outer.is_some_and(|(a, b)| end <= b && (a, b) != (start, end)) {
            continue;
        }
        if selected.is_some_and(|choice| choice != repo) {
            return None;
        }
        outer = Some((start, end));
        selected = Some(repo);
    }
    selected.map(Path::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_only_a_single_repository_with_a_distinct_mention() {
        let repos =
            ["client", "client-api", "team/api", "apps/api", "Платёжный сервис"].map(PathBuf::from);
        for (text, expected) in [
            ("Исправь CLIENT.", Some("client")),
            ("client-api/src/main.rs", Some("client-api")),
            ("в `team/api` пересобери схему", Some("team/api")),
            (r"apps\api\main.rs", Some("apps/api")),
            ("проверь ПЛАТЁЖНЫЙ СЕРВИС", Some("Платёжный сервис")),
            ("почини clients и my-client", None),
            ("смотри client.toml", None),
            ("почини api", None),
            ("оба: apps/api и team/api", None),
            ("обновить client, а затем apps/api", None),
            ("Исправь сбой при входе", None),
        ] {
            assert_eq!(suggest_repository(&repos, text), expected.map(PathBuf::from), "{text}");
        }
        assert_eq!(suggest_repository(&["one".into()], ""), Some("one".into()));
        assert_eq!(suggest_repository(&[], ""), None);
    }

    #[test]
    fn finds_children_in_groups_without_entering_checkouts_or_following_links() {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path();
        for path in [
            "web/.git",
            "web/submodule/.git",
            "team/services/api/.git",
            ".agent-hub-worktrees/1/.git",
            "node_modules/dependency/.git",
            "linked",
        ] {
            fs::create_dir_all(parent.join(path)).unwrap();
        }
        fs::write(parent.join("linked/.git"), "gitdir: ../web/.git/worktrees/linked").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(parent.join("team"), parent.join("alias")).unwrap();
        assert_eq!(children(parent), ["linked", "team/services/api", "web"].map(PathBuf::from));
        assert!(children(&parent.join("web")).is_empty());
    }
}
