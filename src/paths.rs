//! Path safety (HANDOFF section 4, rule 2).
//!
//! Every path from the client is a relative string. It is split into plain
//! components (no `..`, no NUL, not absolute) and resolved under a root one
//! component at a time with `lstat`, refusing to pass through or end on a
//! symlink. A path that stops existing part-way is allowed (a folder deleted
//! from the live side), but nothing past that point can be a symlink because
//! nothing past that point exists.

use std::{
    fmt,
    path::{Path, PathBuf},
};

/// Top-level names that are never shown or entered under the NAS root or a
/// snapshot root: the snapshot directory itself and the recycle bin.
pub const HIDDEN_TOP: [&str; 2] = [".zfs", ".recycle"];

#[derive(Debug, PartialEq, Eq)]
pub enum PathError {
    Nul,
    Absolute,
    DotDot,
    Hidden,
    Symlink(String),
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PathError::Nul => write!(f, "path contains a NUL byte"),
            PathError::Absolute => write!(f, "path must be relative"),
            PathError::DotDot => write!(f, "path may not contain '..'"),
            PathError::Hidden => write!(f, "that folder is not browsable here"),
            PathError::Symlink(p) => write!(f, "'{p}' is a symbolic link and is not followed"),
        }
    }
}

impl std::error::Error for PathError {}

/// A validated relative path: plain components joined with '/', no leading or
/// trailing slash. Empty means the root itself.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RelPath(String);

impl RelPath {
    /// Validates a client-supplied path. `hide_top` rejects `.zfs` / `.recycle`
    /// as the first component (NAS and snapshot roots).
    pub fn parse(s: &str, hide_top: bool) -> Result<Self, PathError> {
        if s.contains('\0') {
            return Err(PathError::Nul);
        }
        if s.starts_with('/') || s.starts_with('\\') {
            return Err(PathError::Absolute);
        }
        let mut parts = Vec::new();
        for c in s.split('/') {
            match c {
                "" | "." => continue,
                ".." => return Err(PathError::DotDot),
                c => parts.push(c),
            }
        }
        if hide_top && parts.first().is_some_and(|p| HIDDEN_TOP.contains(p)) {
            return Err(PathError::Hidden);
        }
        Ok(Self(parts.join("/")))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_root(&self) -> bool {
        self.0.is_empty()
    }

    pub fn components(&self) -> impl Iterator<Item = &str> {
        self.0.split('/').filter(|c| !c.is_empty())
    }

    pub fn join(&self, name: &str) -> String {
        if self.0.is_empty() { name.to_owned() } else { format!("{}/{name}", self.0) }
    }

    pub fn parent(&self) -> Option<RelPath> {
        if self.0.is_empty() {
            return None;
        }
        Some(RelPath(self.0.rsplit_once('/').map(|(p, _)| p.to_owned()).unwrap_or_default()))
    }

    pub fn file_name(&self) -> Option<&str> {
        self.components().last()
    }
}

#[derive(Debug)]
pub struct Resolved {
    pub path: PathBuf,
    /// False when some component does not exist (yet nothing on the way was a symlink).
    pub exists: bool,
}

/// Resolves `rel` under `root` without following symlinks anywhere on the way.
/// `root` itself is trusted (it comes from the config or a validated snapshot name).
pub fn resolve(root: &Path, rel: &RelPath) -> Result<Resolved, PathError> {
    let mut path = root.to_path_buf();
    let mut exists = true;
    let mut so_far = String::new();
    for c in rel.components() {
        path.push(c);
        if !so_far.is_empty() {
            so_far.push('/');
        }
        so_far.push_str(c);
        if exists {
            match std::fs::symlink_metadata(&path) {
                Ok(m) if m.file_type().is_symlink() => return Err(PathError::Symlink(so_far)),
                Ok(_) => {}
                Err(_) => exists = false,
            }
        }
    }
    Ok(Resolved { path, exists })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_normalises_and_rejects() {
        assert_eq!(RelPath::parse("", true).unwrap().as_str(), "");
        assert_eq!(RelPath::parse("a//b/./c/", true).unwrap().as_str(), "a/b/c");
        assert_eq!(RelPath::parse("Media/Video/TV Shows", true).unwrap().as_str(), "Media/Video/TV Shows");
        assert_eq!(RelPath::parse("a/../b", true), Err(PathError::DotDot));
        assert_eq!(RelPath::parse("..", true), Err(PathError::DotDot));
        assert_eq!(RelPath::parse("/etc/passwd", true), Err(PathError::Absolute));
        assert_eq!(RelPath::parse("\\x", true), Err(PathError::Absolute));
        assert_eq!(RelPath::parse("a\0b", true), Err(PathError::Nul));
        assert_eq!(RelPath::parse(".zfs/snapshot", true), Err(PathError::Hidden));
        assert_eq!(RelPath::parse("./.recycle/x", true), Err(PathError::Hidden));
        assert!(RelPath::parse(".recycle/x", false).is_ok());
        // Names that merely contain dots are fine.
        assert!(RelPath::parse("a/..b/c...", true).is_ok());
        assert!(RelPath::parse("x/.zfs", true).is_ok());
    }

    #[test]
    fn parent() {
        let p = RelPath::parse("a/b/c", true).unwrap();
        assert_eq!(p.parent().unwrap().as_str(), "a/b");
        assert_eq!(RelPath::parse("a", true).unwrap().parent().unwrap().as_str(), "");
        assert!(RelPath::default().parent().is_none());
    }

    #[test]
    fn resolve_refuses_symlinks() {
        let dir = std::env::temp_dir().join(format!("anamnesis-pathtest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("root");
        std::fs::create_dir_all(root.join("real/sub")).unwrap();
        std::fs::write(root.join("real/file"), "x").unwrap();
        std::fs::create_dir_all(dir.join("outside")).unwrap();
        std::os::unix::fs::symlink(dir.join("outside"), root.join("escape")).unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("inside")).unwrap();

        let r = |s: &str| resolve(&root, &RelPath::parse(s, false).unwrap());
        assert!(r("real/sub").unwrap().exists);
        assert!(r("real/file").unwrap().exists);
        let gone = r("real/gone/deeper").unwrap();
        assert!(!gone.exists);
        assert_eq!(gone.path, root.join("real/gone/deeper"));
        assert_eq!(r("escape").unwrap_err(), PathError::Symlink("escape".into()));
        assert_eq!(r("escape/x").unwrap_err(), PathError::Symlink("escape".into()));
        // Even symlinks that stay inside the root are not followed.
        assert_eq!(r("inside/sub").unwrap_err(), PathError::Symlink("inside".into()));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
