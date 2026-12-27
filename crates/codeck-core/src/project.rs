//! Project identity: the git repository a directory belongs to (a git worktree folds into its main
//! repository), else the directory itself. Only `stat` and reading `.git` files, never writes.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::index::writer::ProjectRow;

/// Tools whose `file_path` / `notebook_path` input counts as an edit of that file's Project.
pub const EDIT_TOOLS: &[&str] = &["Edit", "Write", "MultiEdit", "NotebookEdit"];

/// Resolves directories to Projects, memoizing filesystem lookups (one instance per sync).
pub struct Resolver {
    /// `$HOME` is never a repository root (a dotfiles repo would swallow every directory below it).
    home: Option<PathBuf>,
    /// Edits under this directory (the data root: plans, memory) are not Project edits.
    excluded: Option<PathBuf>,
    roots: HashMap<PathBuf, Option<PathBuf>>,
    /// Directory → realpath of it or its nearest existing ancestor.
    existing: HashMap<PathBuf, Option<PathBuf>>,
}

impl Default for Resolver {
    fn default() -> Self {
        Self::new(std::env::var_os("HOME").map(PathBuf::from), None)
    }
}

impl Resolver {
    pub fn new(home: Option<PathBuf>, excluded: Option<&Path>) -> Self {
        let real = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        Self {
            home: home.as_deref().map(real),
            excluded: excluded.map(real),
            roots: HashMap::new(),
            existing: HashMap::new(),
        }
    }

    /// [`Resolver::default`] that also ignores edits under `data_root`.
    pub fn for_data_root(data_root: &Path) -> Self {
        Self::new(std::env::var_os("HOME").map(PathBuf::from), Some(data_root))
    }

    /// Project a Session started in: the repository of the realpath of its start cwd, else that
    /// realpath. When the directory no longer exists: the repository of its nearest existing
    /// ancestor (a removed worktree or subdirectory), else the raw cwd flagged missing. The encoded
    /// project dir when no entry carries a cwd.
    pub fn start_project(&mut self, cwd: Option<&str>, main_file: &Path) -> ProjectRow {
        match cwd.filter(|c| !c.is_empty()) {
            Some(c) => match fs::canonicalize(c) {
                Ok(real) => row(&self.repo_root(&real).unwrap_or(real), false),
                Err(_) => match self
                    .existing_ancestor(Path::new(c))
                    .and_then(|a| self.repo_root(&a))
                {
                    Some(root) => row(&root, false),
                    None => row(Path::new(c), true),
                },
            },
            None => row(main_file.parent().unwrap_or(main_file), false),
        }
    }

    /// Project of an edited file: its repository; the start Project for a file under it that is in
    /// no repository; `None` otherwise (relative paths, files outside any repository, files under
    /// the data root, …).
    pub fn edit_project(&mut self, file: &str, start: &ProjectRow) -> Option<ProjectRow> {
        let file = Path::new(file);
        if !file.is_absolute() {
            return None;
        }
        // The file itself may be gone; resolve its nearest existing ancestor.
        let real = self.existing_ancestor(file.parent()?)?;
        if self
            .excluded
            .as_deref()
            .is_some_and(|x| real.starts_with(x))
        {
            return None;
        }
        if let Some(root) = self.repo_root(&real) {
            return Some(row(&root, false));
        }
        (!start.missing && real.starts_with(&start.path)).then(|| start.clone())
    }

    /// Realpath of `dir` or of its nearest existing ancestor.
    fn existing_ancestor(&mut self, dir: &Path) -> Option<PathBuf> {
        if let Some(r) = self.existing.get(dir) {
            return r.clone();
        }
        // Fast path: if `dir`'s parent is already cached and `dir` is not a symlink, a single
        // `lstat` suffices instead of a full `canonicalize` walk from `/`.
        let is_plain_child = |p: &Path| {
            let b = p.as_os_str().as_encoded_bytes();
            !b.ends_with(b"/") && !b.ends_with(b"/.") && !b.ends_with(b"\\") && !b.ends_with(b"\\.")
        };
        if let (Some(parent), Some(name)) = (dir.parent(), dir.file_name())
            && is_plain_child(dir)
            && let Some(Some(parent_real)) = self.existing.get(parent)
        {
            match fs::symlink_metadata(dir) {
                Ok(meta) if !meta.file_type().is_symlink() => {
                    let real = parent_real.join(name);
                    self.existing.insert(dir.to_path_buf(), Some(real.clone()));
                    return Some(real);
                }
                Ok(_) => {}
                Err(_) => {
                    let found = Some(parent_real.clone());
                    self.existing.insert(dir.to_path_buf(), found.clone());
                    return found;
                }
            }
        }
        let mut visited = Vec::new();
        let mut found = None;
        for a in dir.ancestors() {
            if let Some(r) = self.existing.get(a) {
                found = r.clone();
                break;
            }
            visited.push(a);
            if let Ok(real) = fs::canonicalize(a) {
                if let (Some(parent), Some(real_parent)) = (a.parent(), real.parent())
                    && is_plain_child(a)
                    && !self.existing.contains_key(parent)
                    && fs::symlink_metadata(a).is_ok_and(|m| !m.file_type().is_symlink())
                {
                    self.existing
                        .insert(parent.to_path_buf(), Some(real_parent.to_path_buf()));
                }
                found = Some(real);
                break;
            }
        }
        for a in visited {
            self.existing.insert(a.to_path_buf(), found.clone());
        }
        found
    }

    /// Nearest repository root at or above `dir` (a realpath), below `$HOME`.
    fn repo_root(&mut self, dir: &Path) -> Option<PathBuf> {
        if let Some(r) = self.roots.get(dir) {
            return r.clone();
        }
        let mut visited = Vec::new();
        let mut found = None;
        for a in dir.ancestors() {
            if let Some(r) = self.roots.get(a) {
                found = r.clone();
                break;
            }
            visited.push(a);
            if a.parent().is_none() || self.home.as_deref() == Some(a) {
                break;
            }
            let git = a.join(".git");
            if let Ok(meta) = fs::metadata(&git) {
                found = Some(if meta.is_file() {
                    worktree_main(a, &git)
                } else {
                    a.to_path_buf()
                });
                break;
            }
        }
        for a in visited {
            self.roots.insert(a.to_path_buf(), found.clone());
        }
        found
    }
}

/// The main repository of a linked worktree (`.git` file reading `gitdir: <main>/.git/worktrees/<name>`);
/// `dir` itself for anything else, such as a submodule.
fn worktree_main(dir: &Path, git_file: &Path) -> PathBuf {
    let Some(gitdir) = fs::read_to_string(git_file)
        .ok()
        .and_then(|s| s.trim().strip_prefix("gitdir:").map(|g| dir.join(g.trim())))
    else {
        return dir.to_path_buf();
    };
    let worktrees = gitdir.parent();
    match worktrees.and_then(Path::parent) {
        Some(dot_git)
            if worktrees.and_then(Path::file_name) == Some("worktrees".as_ref())
                && dot_git.file_name() == Some(".git".as_ref()) =>
        {
            let main = dot_git.parent().unwrap_or(dot_git);
            fs::canonicalize(main).unwrap_or_else(|_| main.to_path_buf())
        }
        _ => dir.to_path_buf(),
    }
}

fn row(path: &Path, missing: bool) -> ProjectRow {
    let id = path.to_string_lossy().into_owned();
    let display_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| id.clone());
    ProjectRow {
        path: id.clone(),
        id,
        display_name,
        missing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `<tmp>/home/{ws/{api/.git/, api/src/, notes/}, wt/ (worktree of api)}`.
    fn layout() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let home = fs::canonicalize(tmp.path()).unwrap().join("home");
        fs::create_dir_all(home.join("ws/api/.git/worktrees/wt")).unwrap();
        fs::create_dir_all(home.join("ws/api/src")).unwrap();
        fs::create_dir_all(home.join("ws/notes")).unwrap();
        fs::create_dir_all(home.join("wt/src")).unwrap();
        let gitdir = home.join("ws/api/.git/worktrees/wt");
        fs::write(
            home.join("wt/.git"),
            format!("gitdir: {}\n", gitdir.display()),
        )
        .unwrap();
        (tmp, home)
    }

    fn s(p: &Path) -> String {
        p.to_string_lossy().into_owned()
    }

    #[test]
    fn start_project_is_the_repository_or_the_directory() {
        let (_t, home) = layout();
        let mut r = Resolver::new(Some(home.clone()), None);
        let main = Path::new("/x/projects/-enc/s.jsonl");
        assert_eq!(
            r.start_project(Some(&s(&home.join("ws/api/src"))), main).id,
            s(&home.join("ws/api"))
        );
        let ws = r.start_project(Some(&s(&home.join("ws"))), main);
        assert_eq!(
            (ws.id.as_str(), ws.display_name.as_str(), ws.missing),
            (s(&home.join("ws")).as_str(), "ws", false)
        );
        let gone = r.start_project(Some("/no/such/dir"), main);
        assert_eq!((gone.id.as_str(), gone.missing), ("/no/such/dir", true));
        assert_eq!(r.start_project(None, main).id, "/x/projects/-enc");
    }

    #[test]
    fn worktree_folds_into_its_main_repository() {
        let (_t, home) = layout();
        let mut r = Resolver::new(Some(home.clone()), None);
        let start = r.start_project(Some(&s(&home.join("wt/src"))), Path::new("/m"));
        assert_eq!(start.id, s(&home.join("ws/api")));
    }

    #[test]
    fn edit_project_resolves_repositories_and_falls_back_to_the_start_project() {
        let (_t, home) = layout();
        let mut r = Resolver::new(Some(home.clone()), None);
        let start = r.start_project(Some(&s(&home.join("ws"))), Path::new("/m"));
        let edit = |r: &mut Resolver, p: &str| r.edit_project(p, &start).map(|p| p.id);
        // A file that no longer exists still resolves through its directory.
        assert_eq!(
            edit(&mut r, &s(&home.join("ws/api/src/gone/new.rs"))),
            Some(s(&home.join("ws/api")))
        );
        assert_eq!(
            edit(&mut r, &s(&home.join("ws/notes/todo.md"))),
            Some(start.id.clone())
        );
        assert_eq!(edit(&mut r, &s(&home.join("elsewhere.md"))), None);
        assert_eq!(edit(&mut r, "relative/file.rs"), None);
    }

    #[test]
    fn removed_start_directory_inside_a_repository_belongs_to_it() {
        let (_t, home) = layout();
        let mut r = Resolver::new(Some(home.clone()), None);
        let gone = r.start_project(
            Some(&s(&home.join("ws/api/.claude/worktrees/feat"))),
            Path::new("/m"),
        );
        assert_eq!((gone.id, gone.missing), (s(&home.join("ws/api")), false));
    }

    #[test]
    fn edits_under_the_excluded_directory_do_not_count() {
        let (_t, home) = layout();
        let mut r = Resolver::new(Some(home.clone()), Some(&home.join("ws/api/src")));
        let start = r.start_project(Some(&s(&home.join("ws"))), Path::new("/m"));
        assert_eq!(
            r.edit_project(&s(&home.join("ws/api/src/plan.md")), &start),
            None
        );
        assert!(
            r.edit_project(&s(&home.join("ws/api/README.md")), &start)
                .is_some()
        );
    }

    #[test]
    fn home_is_never_a_repository_root() {
        let (_t, home) = layout();
        fs::create_dir_all(home.join(".git")).unwrap();
        let mut r = Resolver::new(Some(home.clone()), None);
        let ws = r.start_project(Some(&s(&home.join("ws/notes"))), Path::new("/m"));
        assert_eq!(ws.id, s(&home.join("ws/notes")));
    }

    #[test]
    fn existing_ancestor_caches_intermediate_ancestors() {
        let (_t, home) = layout();
        let mut r = Resolver::new(Some(home.clone()), None);
        let src = home.join("ws/api/src");
        let l1 = src.join("missing1");
        let l2 = l1.join("missing2");
        let l3 = l2.join("missing3");
        assert_eq!(r.existing_ancestor(&l3), Some(src.clone()));
        for dir in [&l3, &l2, &l1, &src] {
            assert_eq!(
                r.existing.get(dir),
                Some(&Some(src.clone())),
                "cached {}",
                dir.display()
            );
        }
        // Removing `src` proves a sibling under `missing2` hits the cached `missing2` entry
        // instead of re-walking the filesystem.
        fs::remove_dir_all(&src).unwrap();
        let sibling = l2.join("other");
        assert_eq!(r.existing_ancestor(&sibling), Some(src.clone()));
        assert_eq!(r.existing.get(&sibling), Some(&Some(src)));
    }

    #[test]
    fn repo_root_caches_intermediate_ancestors_worktrees_and_boundaries() {
        let (_t, home) = layout();
        let api = home.join("ws/api");
        let deep = api.join("a/b/c/d/e");
        fs::create_dir_all(&deep).unwrap();
        let wt_deep = home.join("wt/src/sub/leaf");
        fs::create_dir_all(&wt_deep).unwrap();
        let notes_deep = home.join("ws/notes/sub/leaf");
        fs::create_dir_all(&notes_deep).unwrap();
        let sub_repo = api.join("vendor/sub");
        let sub_src = sub_repo.join("src");
        fs::create_dir_all(sub_repo.join(".git")).unwrap();
        fs::create_dir_all(&sub_src).unwrap();
        let vendor_other = api.join("vendor/other");
        fs::create_dir_all(&vendor_other).unwrap();

        let mut r = Resolver::new(Some(home.clone()), None);

        // Deep repo path caches every visited intermediate directory up to the repo root.
        assert_eq!(r.repo_root(&deep), Some(api.clone()));
        for dir in [
            deep.clone(),
            api.join("a/b/c/d"),
            api.join("a/b/c"),
            api.join("a/b"),
            api.join("a"),
            api.clone(),
        ] {
            assert_eq!(
                r.roots.get(&dir),
                Some(&Some(api.clone())),
                "cached {}",
                dir.display()
            );
        }

        // Linked worktree caches every visited intermediate directory to the main repo root.
        assert_eq!(r.repo_root(&wt_deep), Some(api.clone()));
        for dir in [
            wt_deep.clone(),
            home.join("wt/src/sub"),
            home.join("wt/src"),
            home.join("wt"),
        ] {
            assert_eq!(
                r.roots.get(&dir),
                Some(&Some(api.clone())),
                "cached {}",
                dir.display()
            );
        }

        // Non-repo path caches every visited intermediate directory up to `$HOME` as `None`.
        assert_eq!(r.repo_root(&notes_deep), None);
        for dir in [
            notes_deep.clone(),
            home.join("ws/notes/sub"),
            home.join("ws/notes"),
            home.join("ws"),
            home.clone(),
        ] {
            assert_eq!(r.roots.get(&dir), Some(&None), "cached {}", dir.display());
        }

        // Nested repository is not shadowed by the already-cached outer repo root.
        assert_eq!(r.repo_root(&sub_src), Some(sub_repo.clone()));
        assert_eq!(r.roots.get(&sub_src), Some(&Some(sub_repo.clone())));
        assert_eq!(r.roots.get(&sub_repo), Some(&Some(sub_repo)));
        assert_eq!(r.repo_root(&vendor_other), Some(api.clone()));
    }

    #[cfg(unix)]
    #[test]
    fn existing_ancestor_fast_path_respects_symlinks() {
        let (_t, home) = layout();
        let src = home.join("ws/api/src");
        let a = src.join("a");
        fs::create_dir_all(&a).unwrap();
        let link = src.join("link_to_notes");
        std::os::unix::fs::symlink(home.join("ws/notes"), &link).unwrap();
        let broken = src.join("broken_link");
        std::os::unix::fs::symlink(home.join("no/such/target"), &broken).unwrap();

        let mut r = Resolver::new(Some(home.clone()), None);
        // Populates `src` in `r.existing` via `a`'s parent memoization.
        assert_eq!(r.existing_ancestor(&a), Some(a.clone()));
        assert_eq!(r.existing.get(&src), Some(&Some(src.clone())));
        // Symlink child resolves to its target, not `src/link_to_notes`.
        assert_eq!(r.existing_ancestor(&link), Some(home.join("ws/notes")));
        // Broken symlink falls back to `src`.
        assert_eq!(r.existing_ancestor(&broken), Some(src));
    }
}
