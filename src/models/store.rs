//! Local model store: install, verify, remove. Downloads go through a [`Fetcher`] so tests
//! never touch the network.
//!
//! Layout under the store root:
//!
//! ```text
//! <root>/<owner>__<name>/<revision>/   installed model, contains MARKER
//! <root>/.partial/<owner>__<name>__<revision>/   download in progress (`*.part` files)
//! ```
//!
//! A model counts as installed only when its revision directory carries the marker. The
//! directory is moved into place after every file passed its size and SHA-256 check, so an
//! interrupted download can never look installed.

use std::fmt;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::catalog::{ModelEntry, ModelFile};

const MARKER: &str = ".imgen-model.json";
const PARTIAL_DIR: &str = ".partial";

/// Downloads one file into `dest`, appending after `resume_from` bytes that are already there.
#[allow(async_fn_in_trait)]
pub trait Fetcher {
    async fn fetch(&self, url: &str, dest: &Path, resume_from: u64) -> anyhow::Result<()>;
}

#[derive(Debug)]
pub enum StoreError {
    FixtureNotPullable(String),
    NoFiles(String),
    NotInstalled(String),
    Integrity { path: String, detail: String },
    Foreign(PathBuf),
    Fetch { url: String, source: String },
    Io(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::FixtureNotPullable(id) => {
                write!(
                    f,
                    "{id} is a fixture entry (test data) and cannot be pulled"
                )
            }
            StoreError::NoFiles(id) => write!(f, "{id} lists no files to download"),
            StoreError::NotInstalled(id) => write!(f, "{id} is not installed"),
            StoreError::Integrity { path, detail } => {
                write!(f, "Integrity check failed for {path}: {detail}")
            }
            StoreError::Foreign(p) => write!(
                f,
                "{} was not created by imgen; refusing to touch it",
                p.display()
            ),
            StoreError::Fetch { url, source } => write!(f, "Download of {url} failed: {source}"),
            StoreError::Io(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<std::io::Error> for StoreError {
    fn from(e: std::io::Error) -> Self {
        StoreError::Io(e.to_string())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum InstallState {
    NotInstalled,
    /// An interrupted download exists; the model is not usable.
    Partial,
    Installed,
}

impl fmt::Display for InstallState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            InstallState::NotInstalled => "not installed",
            InstallState::Partial => "incomplete download",
            InstallState::Installed => "installed",
        })
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Marker {
    managed_by: String,
    id: String,
    revision: String,
}

#[derive(Debug, Clone)]
pub struct ModelStore {
    root: PathBuf,
}

impl ModelStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn dir_name(id: &str) -> String {
        id.replace('/', "__")
    }

    fn model_dir(&self, e: &ModelEntry) -> PathBuf {
        self.root.join(Self::dir_name(&e.id)).join(&e.revision)
    }

    fn partial_dir(&self, e: &ModelEntry) -> PathBuf {
        self.root
            .join(PARTIAL_DIR)
            .join(format!("{}__{}", Self::dir_name(&e.id), e.revision))
    }

    /// Directory of an installed model, or `None` when it is not (completely) installed.
    /// No network access involved.
    pub fn installed_dir(&self, e: &ModelEntry) -> Option<PathBuf> {
        let dir = self.model_dir(e);
        match read_marker(&dir) {
            Some(m) if m.managed_by == "imgen" && m.id == e.id && m.revision == e.revision => {
                Some(dir)
            }
            _ => None,
        }
    }

    pub fn state(&self, e: &ModelEntry) -> InstallState {
        if self.installed_dir(e).is_some() {
            InstallState::Installed
        } else if self.partial_dir(e).exists() {
            InstallState::Partial
        } else {
            InstallState::NotInstalled
        }
    }

    /// Check every file of an installed model against size and SHA-256 of the catalog.
    /// Works offline. Returns the model directory.
    pub fn verify(&self, e: &ModelEntry) -> Result<PathBuf, StoreError> {
        let dir = self
            .installed_dir(e)
            .ok_or_else(|| StoreError::NotInstalled(e.id.clone()))?;
        for f in &e.files {
            check_file(&dir.join(&f.path), f)?;
        }
        Ok(dir)
    }

    /// Install a model. Returns `false` when a verified install already exists (no fetch).
    pub async fn pull<F: Fetcher>(
        &self,
        e: &ModelEntry,
        fetcher: &F,
        progress: &mut dyn FnMut(&str),
    ) -> Result<bool, StoreError> {
        if e.fixture {
            return Err(StoreError::FixtureNotPullable(e.id.clone()));
        }
        if e.files.is_empty() {
            return Err(StoreError::NoFiles(e.id.clone()));
        }
        if self.verify(e).is_ok() {
            return Ok(false);
        }

        let final_dir = self.model_dir(e);
        if final_dir.exists() {
            // Present but not matching (stale or corrupt): replace only what imgen owns.
            self.remove_dir_checked(&final_dir)?;
        }

        let partial = self.partial_dir(e);
        for f in &e.files {
            let target = partial.join(&f.path);
            if target.exists() {
                continue; // completed and verified in an earlier run
            }
            let part = partial.join(format!("{}.part", f.path));
            fs::create_dir_all(part.parent().expect("file path has a parent"))?;
            let mut have = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
            if have > f.size {
                fs::remove_file(&part)?;
                have = 0;
            }
            if have < f.size {
                progress(&format!("Downloading {} ({} bytes)…", f.path, f.size));
                let url = f.download_url(e);
                fetcher
                    .fetch(&url, &part, have)
                    .await
                    .map_err(|err| StoreError::Fetch {
                        url,
                        source: format!("{err:#}"),
                    })?;
            }
            if let Err(err) = check_file(&part, f) {
                let _ = fs::remove_file(&part);
                return Err(err);
            }
            fs::rename(&part, &target)?;
        }

        let marker = Marker {
            managed_by: "imgen".into(),
            id: e.id.clone(),
            revision: e.revision.clone(),
        };
        fs::write(
            partial.join(MARKER),
            serde_json::to_vec_pretty(&marker).expect("marker serializes"),
        )?;
        fs::create_dir_all(final_dir.parent().expect("model dir has a parent"))?;
        fs::rename(&partial, &final_dir)?;
        Ok(true)
    }

    /// Remove an installed model and any partial download of it. Only directories that carry
    /// imgen's marker for this model are deleted. Returns `false` when there was nothing.
    pub fn remove(&self, e: &ModelEntry) -> Result<bool, StoreError> {
        let mut removed = false;
        let dir = self.model_dir(e);
        if dir.exists() {
            self.remove_dir_checked(&dir)?;
            removed = true;
            let parent = dir.parent().expect("model dir has a parent");
            let _ = fs::remove_dir(parent); // only succeeds when empty
        }
        let partial = self.partial_dir(e);
        if partial.exists() {
            fs::remove_dir_all(&partial)?;
            removed = true;
        }
        Ok(removed)
    }

    fn remove_dir_checked(&self, dir: &Path) -> Result<(), StoreError> {
        match read_marker(dir) {
            Some(m) if m.managed_by == "imgen" => Ok(fs::remove_dir_all(dir)?),
            _ => Err(StoreError::Foreign(dir.to_path_buf())),
        }
    }
}

fn read_marker(dir: &Path) -> Option<Marker> {
    serde_json::from_slice(&fs::read(dir.join(MARKER)).ok()?).ok()
}

fn check_file(path: &Path, f: &ModelFile) -> Result<(), StoreError> {
    let integrity = |detail: String| StoreError::Integrity {
        path: f.path.clone(),
        detail,
    };
    let meta = fs::metadata(path).map_err(|_| integrity("file is missing".into()))?;
    if meta.len() != f.size {
        return Err(integrity(format!(
            "size {} does not match {}",
            meta.len(),
            f.size
        )));
    }
    let actual = sha256_file(path)?;
    if actual != f.sha256 {
        return Err(integrity("SHA-256 does not match".into()));
    }
    Ok(())
}

pub fn sha256_file(path: &Path) -> Result<String, StoreError> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// HTTPS fetcher with resume support (HTTP Range). Sends no credentials.
pub struct HttpFetcher {
    client: reqwest::Client,
}

impl HttpFetcher {
    pub fn new(client: reqwest::Client) -> Self {
        Self { client }
    }
}

impl Fetcher for HttpFetcher {
    async fn fetch(&self, url: &str, dest: &Path, resume_from: u64) -> anyhow::Result<()> {
        use tokio::io::AsyncWriteExt;

        if !url.starts_with("https://") {
            anyhow::bail!("only https:// sources are allowed");
        }
        let mut req = self.client.get(url);
        if resume_from > 0 {
            req = req.header("Range", format!("bytes={resume_from}-"));
        }
        let mut resp = req.send().await?.error_for_status()?;
        let append = resume_from > 0 && resp.status() == reqwest::StatusCode::PARTIAL_CONTENT;
        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .append(append)
            .truncate(!append)
            .open(dest)
            .await?;
        while let Some(chunk) = resp.chunk().await? {
            file.write_all(&chunk).await?;
        }
        file.flush().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::models::catalog::{License, ModelCapabilities, SizeLimits, Source};
    use crate::models::testutil::TempDir;

    const CONTENT: &[u8] = b"0123456789abcdef-model-bytes";

    fn sha(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    fn entry(id: &str) -> ModelEntry {
        ModelEntry {
            id: id.into(),
            revision: "r1".into(),
            backend: "mock".into(),
            quantization: None,
            engine: None,
            platforms: None,
            memory: None,
            capabilities: ModelCapabilities::default(),
            limits: SizeLimits {
                min_side: 64,
                max_side: 2048,
                max_pixels: None,
            },
            license: License {
                spdx: "LicenseRef-test".into(),
                url: None,
                commercial_use: None,
                restrictions: None,
            },
            source: Source {
                url: "https://example.invalid/m".into(),
            },
            files: vec![ModelFile {
                path: "w/weights.bin".into(),
                sha256: sha(CONTENT),
                size: CONTENT.len() as u64,
                url: None,
            }],
            fixture: false,
        }
    }

    /// Serves `CONTENT` from memory and records every request. Can break off mid-file.
    struct MockFetcher {
        requests: Mutex<Vec<(String, u64)>>,
        content: Vec<u8>,
        fail_after: Option<usize>,
    }

    impl MockFetcher {
        fn new() -> Self {
            Self {
                requests: Mutex::new(vec![]),
                content: CONTENT.to_vec(),
                fail_after: None,
            }
        }
        fn count(&self) -> usize {
            self.requests.lock().unwrap().len()
        }
    }

    impl Fetcher for MockFetcher {
        async fn fetch(&self, url: &str, dest: &Path, resume_from: u64) -> anyhow::Result<()> {
            self.requests
                .lock()
                .unwrap()
                .push((url.to_string(), resume_from));
            let from = resume_from as usize;
            let end = self.fail_after.unwrap_or(self.content.len());
            let mut data = if from > 0 { fs::read(dest)? } else { vec![] };
            data.extend_from_slice(&self.content[from..end]);
            fs::write(dest, data)?;
            if self.fail_after.is_some() {
                anyhow::bail!("connection reset");
            }
            Ok(())
        }
    }

    fn quiet() -> impl FnMut(&str) {
        |_| {}
    }

    #[tokio::test]
    async fn pull_installs_and_verify_works_offline() {
        let tmp = TempDir::new();
        let store = ModelStore::new(tmp.path());
        let e = entry("acme/model");
        let fetcher = MockFetcher::new();

        assert_eq!(store.state(&e), InstallState::NotInstalled);
        assert!(store.pull(&e, &fetcher, &mut quiet()).await.unwrap());
        assert_eq!(fetcher.count(), 1);
        assert_eq!(
            fetcher.requests.lock().unwrap()[0].0,
            "https://example.invalid/m/w/weights.bin"
        );

        // Offline use: no fetcher involved at all.
        assert_eq!(store.state(&e), InstallState::Installed);
        let dir = store.verify(&e).unwrap();
        assert_eq!(fs::read(dir.join("w/weights.bin")).unwrap(), CONTENT);

        // A second pull of a verified model does not fetch again.
        assert!(!store.pull(&e, &fetcher, &mut quiet()).await.unwrap());
        assert_eq!(fetcher.count(), 1);
    }

    #[tokio::test]
    async fn interrupted_download_is_not_installed_and_resumes() {
        let tmp = TempDir::new();
        let store = ModelStore::new(tmp.path());
        let e = entry("acme/model");

        let mut broken = MockFetcher::new();
        broken.fail_after = Some(10);
        assert!(store.pull(&e, &broken, &mut quiet()).await.is_err());
        assert_eq!(store.state(&e), InstallState::Partial);
        assert!(store.installed_dir(&e).is_none());
        assert!(matches!(store.verify(&e), Err(StoreError::NotInstalled(_))));

        let ok = MockFetcher::new();
        assert!(store.pull(&e, &ok, &mut quiet()).await.unwrap());
        assert_eq!(ok.requests.lock().unwrap()[0].1, 10, "resumed at byte 10");
        assert_eq!(store.state(&e), InstallState::Installed);
        store.verify(&e).unwrap();
    }

    #[tokio::test]
    async fn corrupt_download_is_rejected_and_not_installed() {
        let tmp = TempDir::new();
        let store = ModelStore::new(tmp.path());
        let e = entry("acme/model");
        let mut bad = MockFetcher::new();
        bad.content = b"XXXXXXXXXXXXXXXXXXXXXXXXXXXX".to_vec();
        let err = store.pull(&e, &bad, &mut quiet()).await.unwrap_err();
        assert!(matches!(err, StoreError::Integrity { .. }), "{err}");
        assert_ne!(store.state(&e), InstallState::Installed);
    }

    #[tokio::test]
    async fn verify_detects_tampering() {
        let tmp = TempDir::new();
        let store = ModelStore::new(tmp.path());
        let e = entry("acme/model");
        store
            .pull(&e, &MockFetcher::new(), &mut quiet())
            .await
            .unwrap();
        let file = store.installed_dir(&e).unwrap().join("w/weights.bin");
        let mut bytes = fs::read(&file).unwrap();
        bytes[0] ^= 1;
        fs::write(&file, bytes).unwrap();
        assert!(matches!(
            store.verify(&e),
            Err(StoreError::Integrity { .. })
        ));
    }

    #[tokio::test]
    async fn revision_change_is_not_satisfied_by_old_install() {
        let tmp = TempDir::new();
        let store = ModelStore::new(tmp.path());
        let e = entry("acme/model");
        store
            .pull(&e, &MockFetcher::new(), &mut quiet())
            .await
            .unwrap();
        let mut newer = e.clone();
        newer.revision = "r2".into();
        assert_eq!(store.state(&newer), InstallState::NotInstalled);
        assert!(store.verify(&newer).is_err());
    }

    #[tokio::test]
    async fn remove_deletes_only_own_models() {
        let tmp = TempDir::new();
        let store = ModelStore::new(tmp.path());
        let e = entry("acme/model");
        store
            .pull(&e, &MockFetcher::new(), &mut quiet())
            .await
            .unwrap();
        assert!(store.remove(&e).unwrap());
        assert_eq!(store.state(&e), InstallState::NotInstalled);
        assert!(!store.remove(&e).unwrap(), "nothing left to remove");

        // A foreign directory at the model's place (no marker) is left untouched.
        let other = entry("acme/foreign");
        let foreign = tmp.path().join("acme__foreign").join("r1");
        fs::create_dir_all(&foreign).unwrap();
        fs::write(foreign.join("user-file.bin"), b"precious").unwrap();
        assert!(matches!(store.remove(&other), Err(StoreError::Foreign(_))));
        assert!(foreign.join("user-file.bin").exists());
        assert!(matches!(
            store.pull(&other, &MockFetcher::new(), &mut quiet()).await,
            Err(StoreError::Foreign(_))
        ));
        assert!(foreign.join("user-file.bin").exists());
    }

    #[tokio::test]
    async fn fixture_entries_cannot_be_pulled() {
        let tmp = TempDir::new();
        let store = ModelStore::new(tmp.path());
        let mut e = entry("fixture/x");
        e.fixture = true;
        let fetcher = MockFetcher::new();
        assert!(matches!(
            store.pull(&e, &fetcher, &mut quiet()).await,
            Err(StoreError::FixtureNotPullable(_))
        ));
        assert_eq!(fetcher.count(), 0);
    }

    #[tokio::test]
    async fn http_fetcher_refuses_plain_http() {
        let tmp = TempDir::new();
        let f = HttpFetcher::new(reqwest::Client::new());
        let err = f
            .fetch("http://example.invalid/x", &tmp.path().join("x"), 0)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("https"));
    }
}
