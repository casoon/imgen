//! File and process safety (SEC-002): project-relative path validation (traversal, symlinks,
//! size limits), worker start without a shell, and cleanup limited to registered artifacts.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A manifest larger than this is rejected before it is parsed.
pub const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
/// A reference image larger than this is rejected.
pub const MAX_REFERENCE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, PartialEq)]
pub enum PathError {
    Empty,
    Absolute,
    Traversal,
    InvalidChar,
    Symlink,
    NotAFile,
    Missing,
    TooLarge { size: u64, limit: u64 },
    Io(String),
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PathError::Empty => f.write_str("path is empty"),
            PathError::Absolute => f.write_str("absolute paths are not allowed"),
            PathError::Traversal => f.write_str("`..`, `.` and empty segments are not allowed"),
            PathError::InvalidChar => {
                f.write_str("backslashes, `:` and control characters are not allowed")
            }
            PathError::Symlink => f.write_str("symbolic links are not allowed"),
            PathError::NotAFile => f.write_str("not a regular file"),
            PathError::Missing => f.write_str("file not found"),
            PathError::TooLarge { size, limit } => {
                write!(f, "file is {size} bytes, the limit is {limit}")
            }
            PathError::Io(m) => write!(f, "cannot read file: {m}"),
        }
    }
}

impl std::error::Error for PathError {}

/// Syntax check of a project-relative path (no file system access).
pub fn validate_relative(p: &str) -> Result<(), PathError> {
    if p.is_empty() {
        return Err(PathError::Empty);
    }
    if p.starts_with('/') {
        return Err(PathError::Absolute);
    }
    if p.chars().any(|c| c.is_control() || c == '\\' || c == ':') {
        return Err(PathError::InvalidChar);
    }
    if p.split('/').any(|s| s.is_empty() || s == "." || s == "..") {
        return Err(PathError::Traversal);
    }
    Ok(())
}

/// Resolve `rel` below `root` and check it on disk: no symlink in any component, a regular file
/// no larger than `max_bytes`. Returns the joined path.
pub fn resolve_file(root: &Path, rel: &str, max_bytes: u64) -> Result<PathBuf, PathError> {
    validate_relative(rel)?;
    let mut cur = root.to_path_buf();
    let mut meta = None;
    for seg in rel.split('/') {
        cur.push(seg);
        let m = fs::symlink_metadata(&cur).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => PathError::Missing,
            _ => PathError::Io(e.kind().to_string()),
        })?;
        if m.file_type().is_symlink() {
            return Err(PathError::Symlink);
        }
        meta = Some(m);
    }
    let m = meta.ok_or(PathError::Empty)?;
    if !m.is_file() {
        return Err(PathError::NotAFile);
    }
    if m.len() > max_bytes {
        return Err(PathError::TooLarge {
            size: m.len(),
            limit: max_bytes,
        });
    }
    Ok(cur)
}

/// Create the project-relative directory `rel` below `root`, refusing a symbolic link in any
/// component. Returns the joined path.
pub fn ensure_dir(root: &Path, rel: &str) -> Result<PathBuf, PathError> {
    validate_relative(rel)?;
    let mut cur = root.to_path_buf();
    for seg in rel.split('/') {
        cur.push(seg);
        match fs::symlink_metadata(&cur) {
            Ok(m) if m.file_type().is_symlink() => return Err(PathError::Symlink),
            Ok(m) if !m.is_dir() => return Err(PathError::NotAFile),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&cur).map_err(|e| PathError::Io(e.kind().to_string()))?
            }
            Err(e) => return Err(PathError::Io(e.kind().to_string())),
        }
    }
    Ok(cur)
}

/// Write `bytes` to `path` atomically: a temporary file in the same directory is written and
/// synced, then renamed over the target. A reader sees the old or the new content, never a
/// partial file. An existing target must be a regular file, not a symbolic link.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    if let Ok(m) = fs::symlink_metadata(path) {
        if !m.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "target is not a regular file",
            ));
        }
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("out");
    let tmp = path.with_file_name(format!(".{name}.imgen-tmp-{}", std::process::id()));
    let result = (|| {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Read a file the caller already checked, never more than `max_bytes + 1` bytes.
pub fn read_limited(path: &Path, max_bytes: u64) -> Result<Vec<u8>, PathError> {
    let f = fs::File::open(path).map_err(|e| PathError::Io(e.kind().to_string()))?;
    let mut buf = Vec::new();
    f.take(max_bytes + 1)
        .read_to_end(&mut buf)
        .map_err(|e| PathError::Io(e.kind().to_string()))?;
    if buf.len() as u64 > max_bytes {
        return Err(PathError::TooLarge {
            size: buf.len() as u64,
            limit: max_bytes,
        });
    }
    Ok(buf)
}

// ---------------------------------------------------------------------------
// Worker start
// ---------------------------------------------------------------------------

/// Shell interpreters, compared on the lower-cased program name without a trailing `.exe` or
/// `.com`. Batch files (`.bat`, `.cmd`) are refused as well: Windows runs them through `cmd.exe`.
const SHELLS: [&str; 11] = [
    "sh",
    "bash",
    "zsh",
    "dash",
    "fish",
    "csh",
    "tcsh",
    "ksh",
    "cmd",
    "powershell",
    "pwsh",
];

/// Name of the program as the operating system would see it, whatever the host: both `/` and
/// `\` separate components (so a Windows path is checked correctly on any host), trailing dots
/// and spaces are ignored (Windows drops them), case is folded, and an `.exe` or `.com`
/// extension is removed. Batch files keep their extension and are matched by it.
fn program_name(program: &str) -> String {
    let base = program.rsplit(['/', '\\']).next().unwrap_or_default();
    let base = base.trim_end_matches(['.', ' ']).to_ascii_lowercase();
    for ext in [".exe", ".com"] {
        if let Some(stem) = base.strip_suffix(ext) {
            return stem.to_string();
        }
    }
    base
}

fn is_shell(program: &str) -> bool {
    let name = program_name(program);
    SHELLS.contains(&name.as_str()) || name.ends_with(".bat") || name.ends_with(".cmd")
}

#[derive(Debug, PartialEq)]
pub enum SpawnError {
    EmptyProgram,
    Shell(String),
    NulByte,
}

impl fmt::Display for SpawnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SpawnError::EmptyProgram => f.write_str("worker program is empty"),
            SpawnError::Shell(s) => write!(
                f,
                "refusing to start {s}: workers are started directly, never through a shell"
            ),
            SpawnError::NulByte => f.write_str("worker program or argument contains a NUL byte"),
        }
    }
}

impl std::error::Error for SpawnError {}

/// Build the command for a worker process: program and arguments are passed as separate
/// values to the operating system, so shell metacharacters in arguments stay data. Shell
/// interpreters are refused as programs, so `sh -c <string>` cannot be built with this.
pub fn worker_command<S: Into<OsString>>(
    program: impl AsRef<Path>,
    args: impl IntoIterator<Item = S>,
) -> Result<Command, SpawnError> {
    let program = program.as_ref();
    if program.as_os_str().is_empty() {
        return Err(SpawnError::EmptyProgram);
    }
    let display = program.to_string_lossy();
    if is_shell(&display) {
        let name = display.rsplit(['/', '\\']).next().unwrap_or_default();
        return Err(SpawnError::Shell(name.to_string()));
    }
    let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    let has_nul = |s: &OsString| s.to_string_lossy().contains('\0');
    if program.to_string_lossy().contains('\0') || args.iter().any(has_nul) {
        return Err(SpawnError::NulByte);
    }
    let mut cmd = Command::new(program);
    cmd.args(args);
    Ok(cmd)
}

// ---------------------------------------------------------------------------
// Cleanup of registered artifacts
// ---------------------------------------------------------------------------

#[derive(Debug, PartialEq)]
pub enum CleanupError {
    InvalidPath(String),
    NotRegistered(String),
    Unsafe(String),
    Io(String),
}

impl fmt::Display for CleanupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CleanupError::InvalidPath(m) => write!(f, "invalid artifact path: {m}"),
            CleanupError::NotRegistered(p) => {
                write!(
                    f,
                    "{p} is not a registered artifact of this project; not deleted"
                )
            }
            CleanupError::Unsafe(p) => write!(f, "{p} is not a regular file; not deleted"),
            CleanupError::Io(m) => write!(f, "cannot delete artifact: {m}"),
        }
    }
}

impl std::error::Error for CleanupError {}

/// Artifacts a project created (project-relative paths). Cleanup deletes only entries that were
/// registered here, only regular files and never through a symlink. The build state persists the
/// registry (`with_entries`, `entries`).
#[derive(Debug)]
pub struct ArtifactRegistry {
    root: PathBuf,
    entries: BTreeSet<String>,
}

impl ArtifactRegistry {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            entries: BTreeSet::new(),
        }
    }

    /// Rebuild a registry from persisted entries (the build state).
    pub fn with_entries(
        root: impl Into<PathBuf>,
        entries: impl IntoIterator<Item = String>,
    ) -> Result<Self, CleanupError> {
        let mut reg = Self::new(root);
        for rel in entries {
            reg.register(&rel)?;
        }
        Ok(reg)
    }

    /// The registered project-relative paths, for persisting.
    pub fn entries(&self) -> impl Iterator<Item = &String> {
        self.entries.iter()
    }

    pub fn register(&mut self, rel: &str) -> Result<(), CleanupError> {
        validate_relative(rel).map_err(|e| CleanupError::InvalidPath(format!("{rel}: {e}")))?;
        self.entries.insert(rel.to_string());
        Ok(())
    }

    /// Delete one registered artifact. Returns `false` when it was already gone.
    pub fn remove(&mut self, rel: &str) -> Result<bool, CleanupError> {
        if !self.entries.contains(rel) {
            return Err(CleanupError::NotRegistered(rel.to_string()));
        }
        let path = match resolve_file(&self.root, rel, u64::MAX) {
            Ok(p) => p,
            Err(PathError::Missing) => {
                self.entries.remove(rel);
                return Ok(false);
            }
            Err(_) => return Err(CleanupError::Unsafe(rel.to_string())),
        };
        fs::remove_file(path).map_err(|e| CleanupError::Io(e.kind().to_string()))?;
        self.entries.remove(rel);
        Ok(true)
    }

    /// Delete every registered artifact; returns how many files were removed.
    pub fn remove_all(&mut self) -> Result<usize, CleanupError> {
        let all: Vec<String> = self.entries.iter().cloned().collect();
        let mut n = 0;
        for rel in all {
            if self.remove(&rel)? {
                n += 1;
            }
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::testutil::TempDir;

    #[test]
    fn relative_path_syntax() {
        for ok in ["a.png", "refs/a b.png", "refs/we;ird $(x)&.png"] {
            assert_eq!(validate_relative(ok), Ok(()), "{ok}");
        }
        assert_eq!(validate_relative(""), Err(PathError::Empty));
        assert_eq!(validate_relative("/etc/passwd"), Err(PathError::Absolute));
        for bad in ["../x", "a/../../x", "a//b", "./a", "a/.", "a/"] {
            assert_eq!(validate_relative(bad), Err(PathError::Traversal), "{bad}");
        }
        for bad in ["a\\b", "C:/x", "a\nb", "a\0b"] {
            assert_eq!(
                validate_relative(bad),
                Err(PathError::InvalidChar),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn resolve_checks_files_size_and_symlinks() {
        let t = TempDir::new();
        fs::create_dir(t.path().join("refs")).unwrap();
        fs::write(t.path().join("refs/a.png"), b"12345").unwrap();
        assert!(resolve_file(t.path(), "refs/a.png", 10).is_ok());
        assert_eq!(
            resolve_file(t.path(), "refs/a.png", 4),
            Err(PathError::TooLarge { size: 5, limit: 4 })
        );
        assert_eq!(
            resolve_file(t.path(), "refs/none.png", 10),
            Err(PathError::Missing)
        );
        assert_eq!(resolve_file(t.path(), "refs", 10), Err(PathError::NotAFile));
        assert_eq!(
            resolve_file(t.path(), "../x", 10),
            Err(PathError::Traversal)
        );
        assert_eq!(
            read_limited(&t.path().join("refs/a.png"), 4)
                .unwrap_err()
                .to_string(),
            "file is 5 bytes, the limit is 4"
        );
    }

    #[test]
    fn ensure_dir_and_atomic_write() {
        let t = TempDir::new();
        let d = ensure_dir(t.path(), "out/web").unwrap();
        assert!(d.is_dir());
        assert_eq!(ensure_dir(t.path(), "out/web").unwrap(), d, "idempotent");
        assert_eq!(ensure_dir(t.path(), "../x"), Err(PathError::Traversal));
        let f = d.join("a.png");
        write_atomic(&f, b"one").unwrap();
        write_atomic(&f, b"two").unwrap();
        assert_eq!(fs::read(&f).unwrap(), b"two");
        let names: Vec<_> = fs::read_dir(&d).unwrap().collect();
        assert_eq!(names.len(), 1, "no temporary file is left behind");
        assert!(
            write_atomic(&d, b"x").is_err(),
            "a directory is not a target"
        );
    }

    #[cfg(unix)]
    #[test]
    fn ensure_dir_and_atomic_write_refuse_symlinks() {
        let t = TempDir::new();
        let outside = TempDir::new();
        std::os::unix::fs::symlink(outside.path(), t.path().join("out")).unwrap();
        assert_eq!(ensure_dir(t.path(), "out/web"), Err(PathError::Symlink));
        fs::write(outside.path().join("x"), b"x").unwrap();
        std::os::unix::fs::symlink(outside.path().join("x"), t.path().join("l")).unwrap();
        assert!(write_atomic(&t.path().join("l"), b"y").is_err());
        assert_eq!(fs::read(outside.path().join("x")).unwrap(), b"x");
    }

    #[test]
    fn registry_round_trips_through_entries() {
        let t = TempDir::new();
        let reg = ArtifactRegistry::with_entries(t.path(), ["a/b.png".to_string(), "c.png".into()])
            .unwrap();
        let again = ArtifactRegistry::with_entries(t.path(), reg.entries().cloned()).unwrap();
        assert_eq!(again.entries().count(), 2);
        assert!(ArtifactRegistry::with_entries(t.path(), ["../x".to_string()]).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_rejected_even_inside_the_project() {
        let t = TempDir::new();
        let outside = TempDir::new();
        fs::write(outside.path().join("secret.png"), b"x").unwrap();
        fs::write(t.path().join("real.png"), b"x").unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret.png"), t.path().join("l.png"))
            .unwrap();
        std::os::unix::fs::symlink(outside.path(), t.path().join("dir")).unwrap();
        std::os::unix::fs::symlink(t.path().join("real.png"), t.path().join("inner.png")).unwrap();
        for p in ["l.png", "dir/secret.png", "inner.png"] {
            assert_eq!(
                resolve_file(t.path(), p, 10),
                Err(PathError::Symlink),
                "{p}"
            );
        }
    }

    #[test]
    fn worker_refuses_shells_and_keeps_metacharacters_as_data() {
        assert!(matches!(
            worker_command("/bin/sh", ["-c", "echo hi"]),
            Err(SpawnError::Shell(_))
        ));
        assert!(matches!(
            worker_command("bash", ["-c", "x"]),
            Err(SpawnError::Shell(_))
        ));
        // Windows spellings are refused on any host; interpreters and launchers are not shells.
        for p in [
            r"C:\Windows\System32\cmd.exe",
            "CMD.EXE",
            "cmd.exe ",
            "powershell.exe",
            r"C:\Program Files\PowerShell\7\pwsh.exe",
            "bash.exe",
            "run.bat",
            r"C:\tools\setup.CMD",
            "/usr/bin/tcsh",
        ] {
            assert!(
                matches!(worker_command(p, ["x"]), Err(SpawnError::Shell(_))),
                "{p}"
            );
        }
        for p in [
            "python3",
            "python.exe",
            r"C:\Python312\python.exe",
            r"C:\Users\a\venv\Scripts\python.exe",
            "py",
            "py.exe",
            "/opt/venv/bin/python",
        ] {
            assert!(worker_command(p, ["w.py"]).is_ok(), "{p}");
        }
        assert_eq!(
            worker_command("", ["a"]).unwrap_err(),
            SpawnError::EmptyProgram
        );
        assert_eq!(
            worker_command("w", ["a\0b"]).unwrap_err(),
            SpawnError::NulByte
        );
    }

    #[cfg(unix)]
    #[test]
    fn shell_metacharacters_reach_the_worker_verbatim() {
        let t = TempDir::new();
        let marker = t.path().join("pwned");
        let nasty = format!(
            "$(touch {m}); `touch {m}` | touch {m} & > {m}",
            m = marker.display()
        );
        let out = worker_command("/bin/echo", [nasty.as_str(), "*", "~"])
            .unwrap()
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            format!("{nasty} * ~\n")
        );
        assert!(!marker.exists(), "nothing was executed by a shell");
    }

    #[test]
    fn cleanup_only_deletes_registered_project_artifacts() {
        let t = TempDir::new();
        fs::create_dir(t.path().join("out")).unwrap();
        fs::write(t.path().join("out/a.png"), b"a").unwrap();
        fs::write(t.path().join("out/keep.png"), b"k").unwrap();
        let mut reg = ArtifactRegistry::new(t.path());
        reg.register("out/a.png").unwrap();
        assert!(matches!(
            reg.register("../evil"),
            Err(CleanupError::InvalidPath(_))
        ));
        assert_eq!(
            reg.remove("out/keep.png"),
            Err(CleanupError::NotRegistered("out/keep.png".into()))
        );
        assert_eq!(reg.remove_all(), Ok(1));
        assert!(!t.path().join("out/a.png").exists());
        assert!(t.path().join("out/keep.png").exists());
        assert_eq!(reg.remove_all(), Ok(0));
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_does_not_follow_symlinks() {
        let t = TempDir::new();
        let outside = TempDir::new();
        fs::write(outside.path().join("precious"), b"p").unwrap();
        std::os::unix::fs::symlink(outside.path().join("precious"), t.path().join("a.png"))
            .unwrap();
        let mut reg = ArtifactRegistry::new(t.path());
        reg.register("a.png").unwrap();
        assert_eq!(
            reg.remove("a.png"),
            Err(CleanupError::Unsafe("a.png".into()))
        );
        assert!(outside.path().join("precious").exists());
    }
}
