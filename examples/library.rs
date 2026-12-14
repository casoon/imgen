//! Plans and builds a project through the imgen library: no command line, no network.
//!
//! The "backend" below is a tiny in-process fake that paints a flat image, so the example runs
//! anywhere. A real program passes `imgen::backend::replicate::ReplicateBackend` or its own
//! `ImageBackend` instead.
//!
//!     cargo run --example library [PROJECT_DIR]
//!
//! Without an argument the project is created in a temporary directory.

use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use imgen::api::{self, ApplyRequest, Mode, Options, Runtime, SceneOutcome};
use imgen::backend::{
    BackendError, Capabilities, GenerationRequest, ImageBackend, JobHandle, JobStatus, Locality,
    PollOptions,
};

const MANIFEST: &str = "schema_version: 1
project: { id: library-example, default_profile: draft }
profiles:
  - { id: draft, model: fixture/with-references, width: 1024, height: 576 }
scenes:
  - { id: harbor, prompt: A small harbor town at dawn }
  - { id: lighthouse, prompt: A lighthouse on a cliff in a storm }
outputs:
  - { id: images, dir: output, format: png }
";

/// Answers every request with a flat image of the requested size.
struct FakeBackend;

impl ImageBackend for FakeBackend {
    // Models name the backend they belong to in the catalog; the fixture catalog says "mock".
    fn name(&self) -> &'static str {
        "mock"
    }

    // Anything that is not `Local` counts as cloud and needs the caller's approval first.
    fn locality(&self) -> Locality {
        Locality::Local
    }

    async fn capabilities(&self, _model: &str) -> Result<Capabilities, BackendError> {
        Ok(Capabilities::default())
    }

    async fn submit(&self, req: &GenerationRequest) -> Result<JobHandle, BackendError> {
        Ok(JobHandle {
            id: format!("fake-{}", req.seed.unwrap_or(0)),
            status: JobStatus::Succeeded {
                output_url: format!("fake://{}x{}", req.width, req.height),
            },
            poll_hint: None,
        })
    }

    async fn status(&self, handle: &JobHandle) -> Result<JobStatus, BackendError> {
        Ok(handle.status.clone())
    }

    async fn fetch_output(&self, url: &str) -> Result<Vec<u8>, BackendError> {
        let size = url.trim_start_matches("fake://");
        let (w, h) = size.split_once('x').expect("fake url");
        let img = image::RgbImage::from_pixel(
            w.parse().unwrap(),
            h.parse().unwrap(),
            [90, 120, 160].into(),
        );
        let mut png = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut png, image::ImageFormat::Png)
            .map_err(|e| BackendError::InvalidResponse(e.to_string()))?;
        Ok(png.into_inner())
    }
}

#[tokio::main]
async fn main() -> Result<(), api::Error> {
    let given = std::env::args_os().nth(1).map(PathBuf::from);
    let dir = given.clone().unwrap_or_else(|| {
        std::env::temp_dir().join(format!("imgen-library-example-{}", std::process::id()))
    });
    std::fs::create_dir_all(&dir).expect("create the project directory");
    std::fs::write(dir.join("imgen.yaml"), MANIFEST).expect("write the manifest");

    let mut opts = Options::new(&dir);
    opts.catalog = Some(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/models/catalog.fixture.json"),
    );

    // How the library gets a backend: one function per mode. Planning needs no credentials.
    let rt = Runtime {
        open: Box::new(|_mode: Mode| Ok(FakeBackend)),
        poll: PollOptions {
            interval: Duration::from_millis(10),
            timeout: Duration::from_secs(30),
        },
        retry_delay: Duration::from_millis(10),
    };

    let plan = api::plan(&opts, &rt, &[])?;
    println!("plan: {} scene(s), nothing was written", plan.entries.len());

    let outcome = api::apply(
        &opts,
        &rt,
        ApplyRequest {
            progress: Some(Arc::new(|line| println!("progress: {line}"))),
            ..ApplyRequest::default()
        },
    )
    .await?;
    let report = outcome.report.as_ref().expect("not a dry run");
    for s in &report.scenes {
        match &s.outcome {
            SceneOutcome::Built { output } => println!("built {} -> {output}", s.scene),
            other => println!("{}: {other:?}", s.scene),
        }
    }
    println!("exit code {}", outcome.exit_code);
    for a in api::artifacts(&dir)? {
        println!("artifact {} {}", a.path, a.sha256);
    }
    if given.is_none() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    Ok(())
}
