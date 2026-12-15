//! Tests for the build engine with the mock backend. Each test builds a small project in a
//! temporary directory; nothing touches the network or a GPU.

use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use super::apply::{apply, resume, ApplyOptions, ApplyReport, SceneOutcome};
use super::cache::{candidates, select_candidate, set_approved};
use super::fingerprint::sha256_hex;
use super::plan::{plan, prepare_all, Plan, PlanOptions, Prep, Status};
use super::quality::testutil::png;
use super::state::{HistoryKind, JobState};
use super::{BackendInfo, BuildError, Workspace};
use crate::backend::mock::MockBackend;
use crate::backend::{BackendError, JobStatus, Locality, PollOptions};
use crate::models::catalog::Catalog;
use crate::models::testutil::TempDir;
use crate::project::Project;
use crate::security::{contains_secret, CloudConsent};

const CATALOG: &str = include_str!("../../fixtures/models/catalog.fixture.json");
const TOKEN: &str = "r8_AbCdEf0123456789SECRET";

fn manifest(variants: u32, prompt_a: &str) -> String {
    format!(
        r#"schema_version: 1
project: {{ id: t, default_profile: p }}
profiles:
  - {{ id: p, model: fixture/with-references, width: 512, height: 512, variants: {variants} }}
assets:
  - {{ id: elin, kind: figure, description: Elin, references: [{{ path: refs/elin.png }}] }}
  - {{ id: bjorn, kind: figure, description: Bjorn, references: [{{ path: refs/bjorn.png }}] }}
scenes:
  - {{ id: a, prompt: "{prompt_a}", assets: [elin] }}
  - {{ id: b, prompt: "Bjorn at the bar", assets: [bjorn] }}
  - {{ id: c, prompt: "Elin and Bjorn", assets: [elin, bjorn] }}
outputs:
  - {{ id: web, dir: output/web, format: png }}
"#
    )
}

struct Env {
    dir: TempDir,
    catalog: Catalog,
}

impl Env {
    fn new(variants: u32) -> Self {
        let dir = TempDir::new();
        fs::create_dir(dir.path().join("refs")).unwrap();
        fs::write(dir.path().join("refs/elin.png"), png(1, 1, 1)).unwrap();
        fs::write(dir.path().join("refs/bjorn.png"), png(1, 1, 2)).unwrap();
        let e = Self {
            dir,
            catalog: Catalog::parse(CATALOG).unwrap(),
        };
        e.write_manifest(&manifest(variants, "Elin at dusk"));
        e
    }

    fn write_manifest(&self, text: &str) {
        fs::write(self.dir.path().join("imgen.yaml"), text).unwrap();
    }

    fn project(&self) -> Project {
        Project::load(self.dir.path()).unwrap()
    }

    fn read(&self, rel: &str) -> Vec<u8> {
        fs::read(self.dir.path().join(rel)).unwrap()
    }

    fn exists(&self, rel: &str) -> bool {
        self.dir.path().join(rel).exists()
    }

    fn plan(&self, info: &BackendInfo, force: &[&str]) -> Plan {
        let p = self.project();
        let ws = Workspace::peek(&p).unwrap();
        plan(&ws, &p, &self.catalog, info, &popts(force))
    }

    async fn apply(
        &self,
        b: &MockBackend,
        force: &[&str],
        o: &ApplyOptions,
    ) -> (Plan, ApplyReport) {
        let p = self.project();
        let mut ws = Workspace::open(&p).unwrap();
        let pl = plan(
            &ws,
            &p,
            &self.catalog,
            &BackendInfo::of(b),
            &popts_with(force, o),
        );
        let r = apply(&mut ws, &p, &self.catalog, b, &pl, o).await.unwrap();
        (pl, r)
    }
}

fn popts(force: &[&str]) -> PlanOptions {
    PlanOptions {
        consent: Some(CloudConsent::None),
        force: force.iter().map(|s| s.to_string()).collect(),
        ..PlanOptions::default()
    }
}

fn popts_with(force: &[&str], o: &ApplyOptions) -> PlanOptions {
    PlanOptions {
        consent: Some(o.consent),
        ..PlanOptions {
            force: popts(force).force,
            ..o.plan.clone()
        }
    }
}

fn opts() -> ApplyOptions {
    let mut o = ApplyOptions::new(
        CloudConsent::None,
        PollOptions {
            interval: Duration::from_millis(2),
            timeout: Duration::from_secs(5),
        },
    );
    o.retry_delay = Duration::ZERO;
    o
}

fn short_poll(mut o: ApplyOptions) -> ApplyOptions {
    o.poll.timeout = Duration::from_millis(40);
    o
}

fn backend() -> MockBackend {
    let b = MockBackend::instant();
    b.set_images(vec![png(512, 512, 10)]);
    b
}

fn info() -> BackendInfo {
    BackendInfo::of(&MockBackend::instant())
}

fn status(p: &Plan, scene: &str) -> Status {
    p.entry(scene).unwrap().status
}

// ---------------------------------------------------------------------------
// BLD-001 fingerprint and lockfile
// ---------------------------------------------------------------------------

fn fingerprints(e: &Env) -> Vec<(String, String)> {
    let p = e.project();
    prepare_all(&p, &e.catalog, &info(), CloudConsent::None)
        .into_iter()
        .map(|x| match x {
            Prep::Ready(p) => (p.scene.id.clone(), p.fingerprint.clone()),
            Prep::Blocked { scene, reasons } => panic!("{scene}: {reasons:?}"),
        })
        .collect()
}

#[test]
fn reference_bytes_change_the_fingerprint_yaml_formatting_does_not() {
    let e = Env::new(1);
    let before = fingerprints(&e);

    // Same manifest, different text: comments, key order, block style, other quoting.
    e.write_manifest(
        r#"# a comment
schema_version: 1
project:
  default_profile: p
  id: t
profiles:
  - variants: 1
    height: 512
    width: 512
    model: fixture/with-references
    id: p
assets:
  - id: elin
    kind: figure
    description: Elin
    references:
      - path: refs/elin.png
  - id: bjorn
    kind: figure
    description: Bjorn
    references:
      - path: refs/bjorn.png
scenes:
  - id: a
    prompt: 'Elin at dusk'
    assets: [elin]
  - id: b
    prompt: Bjorn at the bar
    assets: [bjorn]
  - id: c
    prompt: Elin and Bjorn
    assets: [elin, bjorn]
outputs:
  - { id: web, dir: output/web, format: png }
"#,
    );
    assert_eq!(
        fingerprints(&e),
        before,
        "formatting must not change any hash"
    );

    fs::write(e.dir.path().join("refs/elin.png"), png(1, 1, 99)).unwrap();
    let after = fingerprints(&e);
    let changed: Vec<&str> = before
        .iter()
        .zip(&after)
        .filter(|(b, a)| b.1 != a.1)
        .map(|(b, _)| b.0.as_str())
        .collect();
    assert_eq!(
        changed,
        ["a", "c"],
        "only scenes that use the figure change"
    );
}

#[test]
fn backend_version_and_model_revision_are_part_of_the_fingerprint() {
    let e = Env::new(1);
    let before = fingerprints(&e);
    let mut v2 = MockBackend::instant();
    v2.set_version("2");
    let p = e.project();
    let bumped: Vec<String> =
        prepare_all(&p, &e.catalog, &BackendInfo::of(&v2), CloudConsent::None)
            .into_iter()
            .map(|x| match x {
                Prep::Ready(p) => p.fingerprint.clone(),
                Prep::Blocked { reasons, .. } => panic!("{reasons:?}"),
            })
            .collect();
    assert!(before.iter().zip(&bumped).all(|(b, n)| &b.1 != n));

    let mut changed = e.catalog.clone();
    changed.models[1].revision = "fixture-rev-2".into();
    let after: Vec<String> = prepare_all(&p, &changed, &info(), CloudConsent::None)
        .into_iter()
        .map(|x| match x {
            Prep::Ready(p) => p.fingerprint.clone(),
            Prep::Blocked { reasons, .. } => panic!("{reasons:?}"),
        })
        .collect();
    assert!(before.iter().zip(&after).all(|(b, n)| &b.1 != n));
}

#[test]
fn timestamps_and_absolute_paths_do_not_influence_the_hash() {
    let e = Env::new(1);
    let before = fingerprints(&e);
    // Another directory (other absolute path) and a new modification time.
    let other = Env::new(1);
    assert_ne!(e.dir.path(), other.dir.path());
    assert_eq!(fingerprints(&other), before);
    let f = fs::File::options()
        .write(true)
        .open(e.dir.path().join("refs/elin.png"))
        .unwrap();
    f.set_modified(std::time::SystemTime::now() + Duration::from_secs(3600))
        .unwrap();
    assert_eq!(fingerprints(&e), before);
}

#[tokio::test]
async fn lockfile_is_deterministic_portable_and_token_free() {
    let e = Env::new(1);
    let mut m = manifest(1, "Elin at dusk");
    m = m.replace(
        "description: Elin,",
        &format!("description: Elin, provenance: {{ author: \"leaked {TOKEN} here\", source: /Users/x/private }},"),
    );
    e.write_manifest(&m);
    let b = backend();
    e.apply(&b, &[], &opts()).await;
    let text = String::from_utf8(e.read("imgen.lock")).unwrap();

    assert!(!contains_secret(&text), "no token in the lockfile");
    assert!(
        text.contains("[REDACTED]"),
        "the token was replaced, not copied"
    );
    assert!(
        !text.contains(e.dir.path().to_str().unwrap()),
        "no absolute project path"
    );
    assert!(
        !text.contains("/Users/x/private"),
        "private paths are scrubbed"
    );
    assert!(text.ends_with("}\n"));

    // Rebuilding changes nothing byte for byte.
    let b2 = backend();
    let (_, r) = e.apply(&b2, &[], &opts()).await;
    assert_eq!(r.submitted, 0);
    assert_eq!(String::from_utf8(e.read("imgen.lock")).unwrap(), text);

    // Portable: the project in another directory (with lock and outputs, without .imgen) is
    // already up to date.
    let moved = TempDir::new();
    fs::create_dir_all(moved.path().join("refs")).unwrap();
    for f in [
        "imgen.yaml",
        "imgen.lock",
        "refs/elin.png",
        "refs/bjorn.png",
    ] {
        fs::copy(e.dir.path().join(f), moved.path().join(f)).unwrap();
    }
    fs::create_dir_all(moved.path().join("output/web")).unwrap();
    for s in ["a", "b", "c"] {
        let rel = format!("output/web/{s}.png");
        fs::copy(e.dir.path().join(&rel), moved.path().join(&rel)).unwrap();
    }
    let p = Project::load(moved.path()).unwrap();
    let ws = Workspace::peek(&p).unwrap();
    let pl = plan(&ws, &p, &e.catalog, &info(), &popts(&[]));
    assert_eq!(pl.count(Status::Unchanged), 3, "{pl:#?}");
}

#[tokio::test]
async fn tokens_never_reach_state_events_or_errors() {
    let e = Env::new(1);
    let b = backend();
    b.fail_next_submit(BackendError::Api {
        provider: "mock",
        status: 400,
        message: format!("bad request, token {TOKEN}"),
    });
    let (_, r) = e.apply(&b, &[], &opts()).await;
    let state = String::from_utf8(e.read(".imgen/state.json")).unwrap();
    assert!(!contains_secret(&state));
    assert!(state.contains("[REDACTED]"));
    for s in &r.scenes {
        if let SceneOutcome::Failed(m) = &s.outcome {
            assert!(!contains_secret(m), "{m}");
        }
    }
    assert!(r.events.iter().all(|m| !contains_secret(m)));
}

// ---------------------------------------------------------------------------
// BLD-002 plan
// ---------------------------------------------------------------------------

#[test]
fn plan_has_no_side_effects_and_says_what_it_does_not_know() {
    let e = Env::new(2);
    let pl = e.plan(&info(), &[]);
    assert_eq!(pl.count(Status::Create), 3);
    assert_eq!(pl.jobs_total(), 6, "two candidates per scene");
    assert!(!e.exists(".imgen") && !e.exists("output") && !e.exists("imgen.lock"));
    // Local backend: no cost; run time unknown without a benchmark.
    assert_eq!(pl.estimate.cost_usd, Some(0.0));
    assert_eq!(pl.estimate.seconds, None);

    let cloud = BackendInfo {
        may_adjust_size: false,
        locality: Locality::Cloud,
        ..info()
    };
    let p = e.project();
    let ws = Workspace::peek(&p).unwrap();
    let cloud_plan = plan(
        &ws,
        &p,
        &e.catalog,
        &cloud,
        &PlanOptions {
            consent: Some(CloudConsent::ExplicitProvider),
            ..PlanOptions::default()
        },
    );
    assert_eq!(cloud_plan.estimate.cost_usd, None, "cloud price is unknown");
    let known = plan(
        &ws,
        &p,
        &e.catalog,
        &cloud,
        &PlanOptions {
            consent: Some(CloudConsent::ExplicitProvider),
            seconds_per_job: Some(10.0),
            cost_per_job_usd: Some(0.5),
            ..PlanOptions::default()
        },
    );
    assert_eq!(known.estimate.seconds, Some(60.0));
    assert_eq!(known.estimate.cost_usd, Some(3.0));
}

#[tokio::test]
async fn changed_figure_invalidates_only_dependent_scenes_and_orphans_are_kept() {
    let e = Env::new(1);
    e.apply(&backend(), &[], &opts()).await;
    let pl = e.plan(&info(), &[]);
    assert_eq!(pl.count(Status::Unchanged), 3);
    assert_eq!(pl.jobs_total(), 0);

    fs::write(e.dir.path().join("refs/elin.png"), png(1, 1, 77)).unwrap();
    let pl = e.plan(&info(), &[]);
    assert_eq!(status(&pl, "a"), Status::Update);
    assert_eq!(status(&pl, "c"), Status::Update);
    assert_eq!(status(&pl, "b"), Status::Unchanged);
    let reasons = pl.entry("a").unwrap().reasons.join("; ");
    assert!(
        reasons.contains("references changed: elin (figure)"),
        "{reasons}"
    );

    // Remove scene b from the manifest: orphan, file stays, even after apply.
    let m = manifest(1, "Elin at dusk").replace(
        "  - { id: b, prompt: \"Bjorn at the bar\", assets: [bjorn] }\n",
        "",
    );
    e.write_manifest(&m);
    let pl = e.plan(&info(), &[]);
    assert_eq!(status(&pl, "b"), Status::Orphan);
    let (pl, _) = e.apply(&backend(), &[], &opts()).await;
    assert_eq!(status(&pl, "b"), Status::Orphan);
    assert!(e.exists("output/web/b.png"), "orphans are never deleted");
}

#[test]
fn blocked_scenes_carry_their_reasons() {
    let e = Env::new(1);
    let base = manifest(1, "Elin at dusk");
    // Unknown model (catalog), unclear commercial rights (license), missing reference (composer).
    e.write_manifest(
        &base
            .replace(
                "{ id: a, prompt:",
                "{ id: a, overrides: { model: nope/none }, prompt:",
            )
            .replace(
                "{ id: b, prompt:",
                "{ id: b, overrides: { commercial: true }, prompt:",
            )
            .replace("path: refs/elin.png", "path: refs/gone.png"),
    );
    let pl = e.plan(&info(), &[]);
    assert_eq!(status(&pl, "a"), Status::Blocked);
    assert!(pl.entry("a").unwrap().reasons[0].contains("Unknown model"));
    assert_eq!(status(&pl, "b"), Status::Blocked);
    assert!(pl
        .entry("b")
        .unwrap()
        .reasons
        .join(" ")
        .contains("model fixture/with-references"));
    assert_eq!(status(&pl, "c"), Status::Blocked);
    assert!(pl
        .entry("c")
        .unwrap()
        .reasons
        .join(" ")
        .contains("gone.png"));
    assert!(pl.entry("c").unwrap().jobs.is_empty());

    // Wrong backend and cloud without consent.
    let e = Env::new(1);
    let other = BackendInfo {
        may_adjust_size: false,
        name: "other".into(),
        ..info()
    };
    assert!(e.plan(&other, &[]).entries[0].reasons[0].contains("belongs to backend mock"));
    let cloud = BackendInfo {
        may_adjust_size: false,
        locality: Locality::Cloud,
        ..info()
    };
    let pl = e.plan(&cloud, &[]);
    assert_eq!(pl.count(Status::Blocked), 3);
    assert!(pl.entries[0].reasons[0].contains("no cloud provider was selected"));
}

#[tokio::test]
async fn an_existing_foreign_file_is_never_overwritten() {
    let e = Env::new(1);
    fs::create_dir_all(e.dir.path().join("output/web")).unwrap();
    fs::write(e.dir.path().join("output/web/a.png"), b"mine").unwrap();
    let b = backend();
    let (pl, r) = e.apply(&b, &[], &opts()).await;
    assert_eq!(status(&pl, "a"), Status::Blocked);
    assert_eq!(r.outcome("a"), Some(&SceneOutcome::Skipped));
    assert_eq!(e.read("output/web/a.png"), b"mine");
    assert_eq!(b.submitted().len(), 2, "the other scenes still ran");
}

// ---------------------------------------------------------------------------
// BLD-003 apply and state
// ---------------------------------------------------------------------------

#[tokio::test]
async fn second_apply_runs_zero_jobs_and_a_stale_plan_is_rejected() {
    let e = Env::new(1);
    let b = backend();
    let (pl, r) = e.apply(&b, &[], &opts()).await;
    assert_eq!(pl.jobs_total(), 3);
    assert_eq!(r.submitted, 3);
    assert_eq!(b.submitted().len(), 3);

    let b2 = backend();
    let (pl2, r2) = e.apply(&b2, &[], &opts()).await;
    assert_eq!(pl2.count(Status::Unchanged), 3);
    assert_eq!((r2.submitted, b2.submitted().len()), (0, 0));

    // A plan made before a change must not be applied after it.
    let before = e.read("output/web/a.png");
    let old = e.plan(&info(), &[]);
    e.write_manifest(&manifest(1, "Elin at dawn"));
    let p = e.project();
    let mut ws = Workspace::open(&p).unwrap();
    let b3 = backend();
    let err = apply(&mut ws, &p, &e.catalog, &b3, &old, &opts())
        .await
        .unwrap_err();
    assert!(matches!(err, BuildError::StalePlan { .. }), "{err}");
    assert!(err.to_string().contains("run plan again"));
    assert!(b3.submitted().is_empty(), "nothing ran");
    assert_eq!(e.read("output/web/a.png"), before);
}

#[tokio::test]
async fn aborted_runs_leave_previous_outputs_intact() {
    let e = Env::new(1);
    let b = backend();
    e.apply(&b, &[], &opts()).await;
    let old_png = e.read("output/web/a.png");
    let old_lock = e.read("imgen.lock");

    e.write_manifest(&manifest(1, "Elin at dawn"));
    // The provider fails every attempt.
    let failing = MockBackend::new(vec![
        JobStatus::Failed {
            message: "out of memory".into(),
        };
        8
    ]);
    let mut o = opts();
    o.max_attempts = 2;
    let (_, r) = e.apply(&failing, &[], &o).await;
    assert!(
        matches!(r.outcome("a"), Some(SceneOutcome::Failed(_))),
        "{r:?}"
    );
    assert_eq!(e.read("output/web/a.png"), old_png, "old image intact");
    assert_eq!(e.read("imgen.lock"), old_lock, "lockfile intact");

    // Cancelled while polling.
    let hang = MockBackend::new(vec![]);
    let flag = Arc::new(AtomicBool::new(false));
    let mut o = opts();
    o.max_attempts = 5;
    o.cancel = Some(flag.clone());
    let f2 = flag.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        f2.store(true, Ordering::SeqCst);
    });
    let (_, r) = e.apply(&hang, &[], &o).await;
    assert_eq!(r.outcome("a"), Some(&SceneOutcome::Cancelled));
    assert_eq!(e.read("output/web/a.png"), old_png);
    let p = e.project();
    let ws = Workspace::peek(&p).unwrap();
    assert!(ws
        .state()
        .jobs
        .iter()
        .any(|j| j.state == JobState::Cancelled));
    assert!(ws.open_jobs().is_empty());
    drop(ws);

    // Without the flag the next apply finishes the update with a fresh job.
    let (_, r) = e.apply(&backend(), &[], &opts()).await;
    assert!(matches!(r.outcome("a"), Some(SceneOutcome::Built { .. })));
    assert_ne!(e.read("imgen.lock"), old_lock);
}

#[tokio::test]
async fn an_output_edited_outside_imgen_is_not_overwritten() {
    let e = Env::new(1);
    e.apply(&backend(), &[], &opts()).await;
    fs::write(e.dir.path().join("output/web/a.png"), b"hand edited").unwrap();
    let b = backend();
    let (pl, r) = e.apply(&b, &[], &opts()).await;
    assert_eq!(status(&pl, "a"), Status::Blocked);
    assert!(pl.entry("a").unwrap().reasons[0].contains("changed outside imgen"));
    assert_eq!(r.outcome("a"), Some(&SceneOutcome::Skipped));
    assert_eq!(e.read("output/web/a.png"), b"hand edited");
    assert!(b.submitted().is_empty());
}

#[tokio::test]
async fn outputs_are_written_atomically_and_registered() {
    let e = Env::new(1);
    e.apply(&backend(), &[], &opts()).await;
    let leftovers: Vec<_> = fs::read_dir(e.dir.path().join("output/web"))
        .unwrap()
        .filter_map(|f| f.ok())
        .filter(|f| f.file_name().to_string_lossy().contains("imgen-tmp"))
        .collect();
    assert!(leftovers.is_empty());

    // The registry survives a restart and bounds cleanup.
    fs::write(e.dir.path().join("output/web/keep.png"), b"not ours").unwrap();
    let p = e.project();
    let mut ws = Workspace::open(&p).unwrap();
    let reg = ws.registry().unwrap();
    let entries: Vec<&String> = reg.entries().collect();
    assert!(entries.iter().any(|r| r.as_str() == "output/web/a.png"));
    assert!(entries.iter().any(|r| r.starts_with(".imgen/candidates/")));
    let err = ws.clean(&["output/web/keep.png".to_string()]).unwrap_err();
    assert!(
        err.to_string().contains("not a registered artifact"),
        "{err}"
    );
    assert!(e.exists("output/web/keep.png"));
    assert_eq!(ws.clean(&["output/web/a.png".to_string()]).unwrap(), 1);
    assert!(!e.exists("output/web/a.png"));
    assert!(!ws.state().artifacts.contains("output/web/a.png"));
    drop(ws);
    let ws = Workspace::peek(&p).unwrap();
    assert!(
        !ws.state().artifacts.contains("output/web/a.png"),
        "persisted"
    );
    assert!(ws
        .state()
        .history
        .iter()
        .any(|h| h.kind == HistoryKind::Cleaned));
}

// ---------------------------------------------------------------------------
// BLD-004 cache and candidates
// ---------------------------------------------------------------------------

#[tokio::test]
async fn identical_requests_reuse_cached_artifacts() {
    let e = Env::new(1);
    e.apply(&backend(), &[], &opts()).await;
    let img = e.read("output/web/a.png");

    // Output gone: restored from the cache without a job.
    fs::remove_file(e.dir.path().join("output/web/a.png")).unwrap();
    let b = backend();
    let (pl, r) = e.apply(&b, &[], &opts()).await;
    assert_eq!(status(&pl, "a"), Status::Missing);
    assert!(pl.entry("a").unwrap().jobs.is_empty());
    assert_eq!(r.submitted, 0);
    assert_eq!(e.read("output/web/a.png"), img);

    // Lockfile and output gone as well (fresh checkout with a warm cache): still no job.
    fs::remove_file(e.dir.path().join("output/web/a.png")).unwrap();
    fs::remove_file(e.dir.path().join("imgen.lock")).unwrap();
    // The artifact registry knows the file, so it is ours to recreate.
    let (pl, r) = e.apply(&b, &[], &opts()).await;
    assert_eq!(status(&pl, "a"), Status::Create);
    assert_eq!(pl.jobs_total(), 0, "cache hit");
    assert_eq!(r.submitted, 0);
    assert!(e.exists("output/web/a.png"));
}

fn two_images() -> MockBackend {
    let b = MockBackend::instant();
    // Candidates 0 and 1 of every scene; later fetches repeat the last image.
    b.set_images(vec![png(512, 512, 1), png(512, 512, 2)]);
    b
}

#[tokio::test]
async fn approved_image_stays_until_explicitly_replaced() {
    let e = Env::new(2);
    let b = two_images();
    e.apply(&b, &[], &opts()).await;
    let p = e.project();
    let first = e.read("output/web/a.png");
    assert_eq!(first, png(512, 512, 1), "candidate 0 is selected first");

    let mut ws = Workspace::open(&p).unwrap();
    set_approved(&mut ws, "a", true).unwrap();
    drop(ws);

    e.write_manifest(&manifest(2, "Elin at dawn"));
    let b2 = MockBackend::instant();
    b2.set_images(vec![png(512, 512, 5), png(512, 512, 6)]);
    let (pl, r) = e.apply(&b2, &[], &opts()).await;
    let a = pl.entry("a").unwrap();
    assert!(a.keep_approved && a.status == Status::Update);
    assert!(a.reasons.join(" ").contains("approved image is kept"));
    assert_eq!(r.outcome("a"), Some(&SceneOutcome::KeptApproved));
    assert_eq!(
        e.read("output/web/a.png"),
        first,
        "approved image untouched"
    );
    assert_eq!(status(&pl, "c"), Status::Unchanged);

    // Second apply: the new candidates are cached, nothing runs.
    let b3 = backend();
    let (_, r) = e.apply(&b3, &[], &opts()).await;
    assert_eq!((r.submitted, b3.submitted().len()), (0, 0));
    assert_eq!(e.read("output/web/a.png"), first);

    // Explicit replacement.
    let p = e.project();
    let mut ws = Workspace::open(&p).unwrap();
    let prepared = match prepare_all(&p, &e.catalog, &info(), CloudConsent::None).remove(0) {
        Prep::Ready(p) => p,
        Prep::Blocked { reasons, .. } => panic!("{reasons:?}"),
    };
    let views = candidates(&ws, &prepared);
    assert_eq!(views.len(), 2);
    assert!(views.iter().all(|v| !v.selected));
    let pick = views[1].sha256.clone();
    select_candidate(&mut ws, &p, &e.catalog, &info(), "a", &pick[..10], true).unwrap();
    assert_eq!(e.read("output/web/a.png"), png(512, 512, 6));
    assert_eq!(sha256_hex(&e.read("output/web/a.png")), pick);
    let h = ws.state().history.last().unwrap();
    assert_eq!(h.kind, HistoryKind::Approved);
    assert_eq!(h.previous.as_deref(), Some(sha256_hex(&first).as_str()));
    assert_eq!(h.candidate.as_deref(), Some(pick.as_str()));
    assert!(candidates(&ws, &prepared)
        .iter()
        .any(|v| v.selected && v.index == 1));
    drop(ws);
    assert_eq!(e.plan(&info(), &[]).count(Status::Unchanged), 3);

    // Unknown and ambiguous selections are errors.
    let mut ws = Workspace::open(&p).unwrap();
    assert!(select_candidate(&mut ws, &p, &e.catalog, &info(), "a", "ffffffff", false).is_err());
    assert!(select_candidate(&mut ws, &p, &e.catalog, &info(), "nope", "a", false).is_err());
}

#[tokio::test]
async fn forced_regeneration_and_switching_candidates_are_traceable() {
    let e = Env::new(2);
    e.apply(&two_images(), &[], &opts()).await;

    let pl = e.plan(&info(), &["a"]);
    let a = pl.entry("a").unwrap();
    assert_eq!(a.status, Status::Update);
    assert_eq!(a.reasons, ["forced regeneration"]);
    assert_eq!(a.jobs.iter().map(|j| j.take).collect::<Vec<_>>(), [1, 1]);
    assert_eq!(status(&pl, "b"), Status::Unchanged);

    let b = MockBackend::instant();
    b.set_images(vec![png(512, 512, 7), png(512, 512, 8)]);
    let (_, r) = e.apply(&b, &["a"], &opts()).await;
    assert_eq!(r.submitted, 2);
    assert_eq!(
        e.read("output/web/a.png"),
        png(512, 512, 7),
        "not approved: replaced"
    );

    let p = e.project();
    let ws = Workspace::peek(&p).unwrap();
    let forced: Vec<_> = ws
        .state()
        .history
        .iter()
        .filter(|h| h.kind == HistoryKind::Forced && h.scene == "a")
        .collect();
    assert!(forced.len() >= 2, "{forced:?}");
    let last = ws.state().history.last().unwrap();
    assert_eq!(last.kind, HistoryKind::Forced);
    assert_eq!(
        last.previous.as_deref(),
        Some(sha256_hex(&png(512, 512, 1)).as_str())
    );
    // Old and new takes are both in the store.
    assert_eq!(ws.state().candidates.iter().filter(|c| c.forced).count(), 2);
    drop(ws);

    // Without force nothing is regenerated.
    let (pl, r) = e.apply(&backend(), &[], &opts()).await;
    assert_eq!(pl.count(Status::Unchanged), 3);
    assert_eq!(r.submitted, 0);

    // Switch to the other candidate of the current generation.
    let mut ws = Workspace::open(&p).unwrap();
    let sha = sha256_hex(&png(512, 512, 8));
    select_candidate(&mut ws, &p, &e.catalog, &info(), "a", &sha, false).unwrap();
    assert_eq!(e.read("output/web/a.png"), png(512, 512, 8));
    assert_eq!(
        ws.state().history.last().unwrap().kind,
        HistoryKind::Selected
    );
    assert!(!ws.lock.scenes["a"].approved);
}

// ---------------------------------------------------------------------------
// JOB-001 queue and resume
// ---------------------------------------------------------------------------

#[tokio::test]
async fn restart_continues_a_running_job_without_submitting_again() {
    let e = Env::new(1);
    let hang = MockBackend::new(vec![]);
    let (_, r) = e.apply(&hang, &[], &short_poll(opts())).await;
    assert!(
        matches!(r.outcome("a"), Some(SceneOutcome::Pending(_))),
        "{r:?}"
    );
    assert_eq!(hang.submitted().len(), 3, "every scene has its own job");

    // New process: the job is on disk with its provider id.
    let p = e.project();
    let ws = Workspace::peek(&p).unwrap();
    let job = ws
        .open_jobs()
        .into_iter()
        .next()
        .expect("running job")
        .clone();
    assert_eq!(job.state, JobState::Running);
    assert_eq!(job.provider_job_id.as_deref(), Some("mock-1"));
    drop(ws);

    let b = backend();
    let mut ws = Workspace::open(&p).unwrap();
    let r = resume(&mut ws, &p, &e.catalog, &b, &opts()).await.unwrap();
    assert!(
        matches!(r.outcome("a"), Some(SceneOutcome::Built { .. })),
        "{r:?}"
    );
    assert!(r
        .events
        .iter()
        .any(|m| m.contains("resuming at the provider")));
    assert_eq!(ws.state().job(&job.key).unwrap().state, JobState::Succeeded);
    assert!(
        b.submitted().is_empty(),
        "all three jobs were continued, none repeated"
    );
    assert_eq!(r.submitted, 0);
}

#[tokio::test]
async fn external_jobs_with_unclear_state_are_not_repeated_blindly() {
    let e = Env::new(1);
    let mut cloud = backend();
    cloud.set_locality(Locality::Cloud);
    let mut o = opts();
    o.consent = CloudConsent::ExplicitProvider;

    // The request may have reached the provider, but no answer came back.
    cloud.fail_next_submit(BackendError::Transport("connection reset".into()));
    let (_, r) = e.apply(&cloud, &[], &o).await;
    assert!(
        matches!(r.outcome("a"), Some(SceneOutcome::Unresolved(_))),
        "{r:?}"
    );
    let p = e.project();
    let ws = Workspace::peek(&p).unwrap();
    let pl = plan(
        &ws,
        &p,
        &e.catalog,
        &BackendInfo::of(&cloud),
        &popts_with(&[], &o),
    );
    drop(ws);
    assert!(pl
        .entry("a")
        .unwrap()
        .reasons
        .join(" ")
        .contains("state unknown"));

    // The next run does not submit it again...
    let (_, r) = e.apply(&cloud, &[], &o).await;
    assert!(matches!(r.outcome("a"), Some(SceneOutcome::Unresolved(_))));
    assert_eq!(
        cloud.submitted().len(),
        2,
        "only b and c were submitted (once each)"
    );

    // ... unless the caller accepts the risk.
    o.allow_unclear_retry = true;
    let (_, r) = e.apply(&cloud, &[], &o).await;
    assert!(
        matches!(r.outcome("a"), Some(SceneOutcome::Built { .. })),
        "{r:?}"
    );
    assert_eq!(cloud.submitted().len(), 3);

    // A local backend has nothing to be charged: the same error is retried.
    let e = Env::new(1);
    let local = backend();
    local.fail_next_submit(BackendError::Transport("connection reset".into()));
    let (_, r) = e.apply(&local, &[], &opts()).await;
    assert!(matches!(r.outcome("a"), Some(SceneOutcome::Built { .. })));
}

#[tokio::test]
async fn unknown_provider_status_keeps_the_job_and_never_submits_again() {
    let e = Env::new(1);
    let mut cloud = MockBackend::new(vec![]);
    cloud.set_locality(Locality::Cloud);
    let mut o = short_poll(opts());
    o.consent = CloudConsent::ExplicitProvider;
    let (_, r) = e.apply(&cloud, &[], &o).await;
    assert!(matches!(r.outcome("a"), Some(SceneOutcome::Pending(_))));
    assert_eq!(cloud.submitted().len(), 3);

    // After a restart the provider cannot say what became of the job.
    let mut after = backend();
    after.set_locality(Locality::Cloud);
    after.fail_next_status(BackendError::Transport("timeout".into()));
    let (_, r) = e.apply(&after, &[], &o).await;
    match r.outcome("a") {
        Some(SceneOutcome::Pending(m)) => assert!(m.contains("not submitted again"), "{m}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(after.submitted().len(), 0, "nothing was submitted for a");
    let p = e.project();
    let ws = Workspace::peek(&p).unwrap();
    let job = ws
        .open_jobs()
        .into_iter()
        .find(|j| j.scene == "a")
        .unwrap()
        .clone();
    assert!(job.unclear);
    assert_eq!(job.provider_job_id.as_deref(), Some("mock-1"));
    drop(ws);

    // The status comes back: the same job finishes.
    let (_, r) = e.apply(&after, &[], &o).await;
    assert!(
        matches!(r.outcome("a"), Some(SceneOutcome::Built { .. })),
        "{r:?}"
    );
}

#[tokio::test]
async fn retries_are_bounded_and_resetting_them_is_explicit() {
    let e = Env::new(1);
    let failing = MockBackend::new(vec![
        JobStatus::Failed {
            message: "boom".into()
        };
        20
    ]);
    let mut o = opts();
    o.max_attempts = 2;
    let (_, r) = e.apply(&failing, &[], &o).await;
    match r.outcome("a") {
        Some(SceneOutcome::Failed(m)) => assert!(m.contains("retries exhausted"), "{m}"),
        other => panic!("{other:?}"),
    }
    // Scene a used exactly two attempts; b and c ran into the same wall.
    assert_eq!(failing.submitted().len(), 6);

    let again = backend();
    let (_, r) = e.apply(&again, &[], &o).await;
    assert!(matches!(r.outcome("a"), Some(SceneOutcome::Failed(_))));
    assert_eq!(again.submitted().len(), 0, "no endless retries across runs");

    // Forcing a scene whose job failed for good starts a new take.
    let (_, r) = e.apply(&again, &["a"], &o).await;
    assert!(
        matches!(r.outcome("a"), Some(SceneOutcome::Built { .. })),
        "{r:?}"
    );
    assert_eq!(again.submitted().len(), 1);

    let p = e.project();
    let mut ws = Workspace::open(&p).unwrap();
    let keys: Vec<String> = ws.state().jobs.iter().map(|j| j.key.clone()).collect();
    for k in &keys {
        ws.retry_job(k).unwrap();
    }
    drop(ws);
    let (_, r) = e.apply(&again, &[], &o).await;
    assert!(
        matches!(r.outcome("b"), Some(SceneOutcome::Built { .. })),
        "{r:?}"
    );
}

#[tokio::test]
async fn cancel_pending_marks_open_jobs_and_changed_inputs_supersede_them() {
    let e = Env::new(1);
    let hang = MockBackend::new(vec![]);
    e.apply(&hang, &[], &short_poll(opts())).await;
    let p = e.project();
    let mut ws = Workspace::open(&p).unwrap();
    assert!(!ws.open_jobs().is_empty());
    ws.cancel_pending().unwrap();
    assert!(ws.open_jobs().is_empty());
    drop(ws);

    // A job left open for inputs that have since changed is superseded, not resumed.
    let e = Env::new(1);
    e.apply(&MockBackend::new(vec![]), &[], &short_poll(opts()))
        .await;
    e.write_manifest(&manifest(1, "Elin at dawn"));
    let b = backend();
    let (_, r) = e.apply(&b, &[], &opts()).await;
    assert!(
        r.events.iter().any(|m| m.contains("superseded")),
        "{:?}",
        r.events
    );
    assert!(matches!(r.outcome("a"), Some(SceneOutcome::Built { .. })));
}

// ---------------------------------------------------------------------------
// QLT-001 technical validation in the apply path
// ---------------------------------------------------------------------------

#[tokio::test]
async fn defective_png_is_quarantined_and_never_marked_successful() {
    let e = Env::new(1);
    let good = png(512, 512, 3);
    let broken = good[..good.len() - 20].to_vec();
    let b = MockBackend::instant();
    b.set_images(vec![broken.clone()]);
    let mut o = opts();
    o.max_attempts = 1;
    let (_, r) = e.apply(&b, &[], &o).await;
    assert!(
        matches!(r.outcome("a"), Some(SceneOutcome::Failed(_))),
        "{r:?}"
    );
    assert!(!e.exists("output/web/a.png"), "no output");
    assert!(!e.exists("imgen.lock"), "nothing recorded as built");
    let p = e.project();
    let ws = Workspace::peek(&p).unwrap();
    assert!(ws.state().candidates.is_empty());
    assert!(ws.state().jobs.iter().all(|j| j.state == JobState::Failed));
    let q = format!(".imgen/quarantine/{}.bad", sha256_hex(&broken));
    assert!(e.exists(&q), "kept for inspection");
    assert!(ws.state().artifacts.contains(&q));
    assert!(ws
        .state()
        .history
        .iter()
        .any(|h| h.kind == HistoryKind::Quarantined && h.detail.contains("cannot be decoded")));
    drop(ws);

    // Not a picture at all, and the wrong size, are rejected as well.
    for bad in [b"mock-image-bytes".to_vec(), png(100, 100, 1)] {
        let e = Env::new(1);
        let b = MockBackend::instant();
        b.set_images(vec![bad]);
        let (_, r) = e.apply(&b, &[], &o).await;
        assert!(matches!(r.outcome("a"), Some(SceneOutcome::Failed(_))));
        assert!(!e.exists("output/web/a.png"));
    }
}

#[tokio::test]
async fn a_retry_after_a_defective_output_succeeds_and_records_the_check() {
    let e = Env::new(1);
    let good = png(512, 512, 3);
    let b = MockBackend::instant();
    b.set_images(vec![good[..40].to_vec(), good.clone()]);
    let (_, r) = e.apply(&b, &[], &opts()).await;
    assert!(
        matches!(r.outcome("a"), Some(SceneOutcome::Built { .. })),
        "{r:?}"
    );
    assert_eq!(e.read("output/web/a.png"), good);

    let lock: serde_json::Value = serde_json::from_slice(&e.read("imgen.lock")).unwrap();
    let out = &lock["scenes"]["a"]["output"];
    assert_eq!(out["path"], "output/web/a.png");
    assert_eq!(out["check"]["format"], "png");
    assert_eq!(out["check"]["width"], 512);
    assert_eq!(out["check"]["height"], 512);
    assert_eq!(out["check"]["bytes"], good.len());
    assert_eq!(out["check"]["sha256"], sha256_hex(&good));
    let p = e.project();
    let ws = Workspace::peek(&p).unwrap();
    let c = &ws.state().candidates[0];
    assert_eq!(c.check.sha256, sha256_hex(&good));
    assert!(e.exists(&c.blob));
    assert!(ws
        .state()
        .history
        .iter()
        .any(|h| h.kind == HistoryKind::Quarantined));
}

// ---------------------------------------------------------------------------
// PRJ-005 state variants
// ---------------------------------------------------------------------------

/// Elin has a "winter" state (text only) and a "scarred" state (own reference). Scene a keeps the
/// base figure, scene c picks a state.
fn state_manifest(c_variant: &str) -> String {
    format!(
        r#"schema_version: 1
project: {{ id: t, default_profile: p }}
profiles:
  - {{ id: p, model: fixture/with-references, width: 512, height: 512 }}
assets:
  - id: elin
    kind: figure
    description: Elin
    references: [{{ path: refs/elin.png }}]
    variants:
      - {{ id: winter, description: wears a heavy fur coat }}
      - {{ id: scarred, references: [{{ path: refs/scar.png }}] }}
scenes:
  - {{ id: a, prompt: Elin at dusk, assets: [elin] }}
  - {{ id: c, prompt: Elin at the harbor, assets: [elin]{c_variant} }}
outputs:
  - {{ id: web, dir: output/web, format: png }}
"#
    )
}

#[tokio::test]
async fn scenes_with_different_states_differ_and_base_assets_stay_untouched() {
    let e = Env::new(1);
    fs::write(e.dir.path().join("refs/scar.png"), png(1, 1, 7)).unwrap();
    let fp = |e: &Env, scene: &str| {
        fingerprints(e)
            .into_iter()
            .find(|(s, _)| s == scene)
            .unwrap()
            .1
    };

    e.write_manifest(&state_manifest(""));
    let (a, c_base) = (fp(&e, "a"), fp(&e, "c"));

    // A text-only state changes the fingerprint (and reaches the prompt); so does a state with
    // its own reference, and the two differ from each other.
    e.write_manifest(&state_manifest(", variants: { elin: winter }"));
    let c_winter = fp(&e, "c");
    e.write_manifest(&state_manifest(", variants: { elin: scarred }"));
    let c_scarred = fp(&e, "c");
    assert_ne!(c_base, c_winter);
    assert_ne!(c_base, c_scarred);
    assert_ne!(c_winter, c_scarred);
    assert_eq!(
        fp(&e, "a"),
        a,
        "a scene without a state keeps its fingerprint"
    );

    e.write_manifest(&state_manifest(", variants: { elin: winter }"));
    let p = e.project();
    let prep = prepare_all(&p, &e.catalog, &info(), CloudConsent::None);
    let Prep::Ready(c) = &prep[1] else { panic!() };
    assert!(
        c.request
            .prompt
            .contains("elin (winter): wears a heavy fur coat"),
        "{}",
        c.request.prompt
    );
    assert_eq!(c.inputs.states.len(), 1);
    assert_eq!(
        c.request.references.len(),
        1,
        "text-only state adds no reference"
    );
    // The base asset itself still has no state and its own reference list is unchanged.
    let elin = p.asset("elin").unwrap();
    assert_eq!(elin.references.len(), 1);
    assert_eq!(elin.variants.len(), 2);

    // Build, then change only the state of scene c: a stays unchanged.
    e.write_manifest(&state_manifest(""));
    let b = backend();
    e.apply(&b, &[], &opts()).await;
    e.write_manifest(&state_manifest(", variants: { elin: winter }"));
    let pl = e.plan(&info(), &[]);
    assert_eq!(status(&pl, "a"), Status::Unchanged);
    assert_eq!(status(&pl, "c"), Status::Update);
    assert!(
        pl.entry("c")
            .unwrap()
            .reasons
            .iter()
            .any(|r| r.contains("state changed")),
        "{:?}",
        pl.entry("c").unwrap().reasons
    );
}

// ---------------------------------------------------------------------------
// RTE-001 routing in the plan, RTE-002 budget
// ---------------------------------------------------------------------------

fn auto_manifest(prefer: &str) -> String {
    manifest(1, "Elin at dusk")
        .replace("model: fixture/with-references", "model: auto")
        .replace(
            "profiles:",
            &format!("routing: {{ prefer: [{prefer}] }}\nprofiles:"),
        )
}

#[test]
fn auto_scenes_show_why_a_model_was_chosen_and_blocked_scenes_say_why_not() {
    let e = Env::new(1);
    e.write_manifest(&auto_manifest(""));
    let pl = e.plan(&info(), &[]);
    // Scene a, b and c all need a reference: the text-only model is never an option.
    for s in ["a", "b", "c"] {
        let en = pl.entry(s).unwrap();
        assert_eq!(en.status, Status::Create, "{s}: {:?}", en.reasons);
        let r = en.route.as_ref().expect("route is part of the plan");
        assert_eq!(r.chosen.as_deref(), Some("fixture/with-references"));
        assert!(r.reasons.iter().any(|x| x.contains("qualify")), "{r:?}");
        assert!(r
            .rejected
            .iter()
            .any(|x| x.model == "fixture/text-only" && x.reasons[0].contains("text-to-image")));
    }
    let json = serde_json::to_value(&pl).unwrap();
    assert_eq!(
        json["entries"][0]["route"]["chosen"],
        "fixture/with-references"
    );

    // Nothing qualifies (size no model takes): blocked, every model has a reason, no job.
    e.write_manifest(
        &auto_manifest("").replace("width: 512, height: 512", "width: 9000, height: 9000"),
    );
    let pl = e.plan(&info(), &[]);
    let en = pl.entry("a").unwrap();
    assert_eq!(en.status, Status::Blocked);
    assert!(en.jobs.is_empty());
    assert!(
        en.reasons[0].contains("no model qualifies"),
        "{:?}",
        en.reasons
    );
    assert!(en
        .reasons
        .iter()
        .any(|r| r.starts_with("fixture/text-only:")));
    assert!(en.reasons.len() >= 4);
}

#[tokio::test]
async fn auto_routing_is_stable_between_plan_and_apply() {
    let e = Env::new(1);
    e.write_manifest(&auto_manifest("cheapest"));
    let b = backend();
    let (pl, rep) = e.apply(&b, &[], &opts()).await;
    assert_eq!(pl.jobs_total(), 3);
    assert_eq!(rep.submitted, 3);
    assert!(b
        .submitted()
        .iter()
        .all(|r| r.model == "fixture/with-references"));
    // Second apply: the chosen model is part of the fingerprint, nothing to do.
    let (pl, rep) = e.apply(&b, &[], &opts()).await;
    assert_eq!((pl.jobs_total(), rep.submitted), (0, 0));
}

fn cloud_backend() -> MockBackend {
    let mut b = backend();
    b.set_locality(Locality::Cloud);
    b
}

fn priced(max: Option<f64>) -> crate::estimate::Estimator {
    crate::estimate::Estimator {
        prices: Some(
            crate::estimate::PriceTable::parse(include_str!(
                "../../fixtures/pricing/prices.example.json"
            ))
            .unwrap(),
        ),
        max_cost_usd: max,
        ..Default::default()
    }
}

#[tokio::test]
async fn a_budget_blocks_cloud_jobs_before_anything_is_sent() {
    let e = Env::new(1);
    let b = cloud_backend();
    let mut o = opts();
    o.consent = CloudConsent::ExplicitProvider;
    // Example price $0.04 per image: a and b fit into $0.09, c does not.
    o.plan = PlanOptions {
        estimator: priced(Some(0.09)),
        ..PlanOptions::default()
    };
    let (pl, rep) = e.apply(&b, &[], &o).await;
    assert_eq!(status(&pl, "a"), Status::Create);
    assert_eq!(status(&pl, "b"), Status::Create);
    assert_eq!(status(&pl, "c"), Status::Blocked);
    let why = pl.entry("c").unwrap().reasons.join("; ");
    assert!(why.contains("exceed the budget of $0.09"), "{why}");
    assert!(why.contains("nothing is sent"), "{why}");
    assert_eq!(
        rep.submitted, 2,
        "the blocked scene never reached the backend"
    );
    assert!(!e.exists("output/web/c.png"));
    assert_eq!(pl.estimate.cost_usd, Some(0.08));
    assert!(pl.notes[0].contains("examples"), "{:?}", pl.notes);
}

#[test]
fn unknown_cost_cannot_be_checked_against_a_budget_and_stays_unknown_without_one() {
    let e = Env::new(1);
    let cloud = BackendInfo::of(&cloud_backend());
    let p = e.project();
    let ws = Workspace::peek(&p).unwrap();
    let with = |est: crate::estimate::Estimator| {
        plan(
            &ws,
            &p,
            &e.catalog,
            &cloud,
            &PlanOptions {
                consent: Some(CloudConsent::ExplicitProvider),
                estimator: est,
                ..PlanOptions::default()
            },
        )
    };
    // No price list at all: unknown, but not blocked without a budget.
    let pl = with(Default::default());
    assert_eq!(pl.estimate.cost_usd, None);
    assert_eq!(pl.count(Status::Blocked), 0);
    // With a budget the unknown cost cannot be verified: blocked.
    let pl = with(crate::estimate::Estimator {
        max_cost_usd: Some(100.0),
        ..Default::default()
    });
    assert_eq!(pl.count(Status::Blocked), 3);
    assert!(pl
        .entry("a")
        .unwrap()
        .reasons
        .join(" ")
        .contains("cost unknown"));
    assert_eq!(pl.jobs_total(), 0);
}

#[test]
fn measured_run_time_feeds_the_plan_and_other_resolutions_stay_unknown() {
    let e = Env::new(1);
    let mut bench = crate::estimate::Benchmarks::default();
    bench
        .record(crate::estimate::Measurement {
            hardware: "hw".into(),
            model: "fixture/with-references".into(),
            quantization: None,
            width: 512,
            height: 512,
            seconds: 20.0,
            load_seconds: None,
            peak_bytes: None,
        })
        .unwrap();
    let p = e.project();
    let ws = Workspace::peek(&p).unwrap();
    let est = crate::estimate::Estimator {
        hardware: "hw".into(),
        benchmarks: bench,
        ..Default::default()
    };
    let pl = plan(
        &ws,
        &p,
        &e.catalog,
        &info(),
        &PlanOptions {
            consent: Some(CloudConsent::None),
            estimator: est.clone(),
            ..PlanOptions::default()
        },
    );
    assert_eq!(pl.estimate.seconds, Some(60.0));
    e.write_manifest(&manifest(1, "x").replace("512", "768"));
    let p = e.project();
    let pl = plan(
        &ws,
        &p,
        &e.catalog,
        &info(),
        &PlanOptions {
            consent: Some(CloudConsent::None),
            estimator: est,
            ..PlanOptions::default()
        },
    );
    assert_eq!(pl.estimate.seconds, None, "no measurement at 768x768");
}

// ---------------------------------------------------------------------------
// QLT-002 assessment, QLT-003 review and ranking
// ---------------------------------------------------------------------------

use super::review::{
    approve_current, assess_scene, reject, review_scene, select, ChoiceSource, Context,
    CriterionScore, FigureFinding, RawAssessment, ReviewStore, ScriptedAssessor, Seen, Weights,
    DEFAULT_CRITERIA,
};

fn raw(score: u8, bjorn: Seen) -> RawAssessment {
    RawAssessment {
        scores: DEFAULT_CRITERIA
            .iter()
            .map(|c| CriterionScore {
                criterion: c.to_string(),
                score: Some(score),
                uncertainty: 0.1,
                reason: "stand-in".into(),
            })
            .collect(),
        figures: vec![
            FigureFinding {
                asset: "elin".into(),
                seen: Seen::Yes,
                reason: "stand-in".into(),
            },
            FigureFinding {
                asset: "bjorn".into(),
                seen: bjorn,
                reason: "stand-in".into(),
            },
        ],
    }
}

#[tokio::test]
async fn manual_choice_beats_the_ranking_and_assessing_again_creates_no_images() {
    let e = Env::new(2);
    let b = MockBackend::instant();
    b.set_images(vec![png(512, 512, 10), png(512, 512, 11)]);
    let mut o = opts();
    o.only = Some("c".into());
    e.apply(&b, &[], &o).await;
    assert_eq!(b.submitted().len(), 2);

    let popts = PlanOptions::default();
    let inf = info();
    let p = e.project();
    let cx = Context {
        project: &p,
        catalog: &e.catalog,
        info: &inf,
        plan: &popts,
    };
    let mut store = ReviewStore::default();
    let mut ws = Workspace::open(&p).unwrap();
    let prep = super::cache::prepare_one(&p, &e.catalog, &inf, &popts, "c").unwrap();
    let shas: Vec<String> = candidates(&ws, &prep)
        .into_iter()
        .map(|c| c.sha256)
        .collect();
    assert_eq!(shas.len(), 2);
    let candidates_before = ws.state().candidates.clone();
    let lock_before = ws.lock.to_text();

    // Candidate 0 lacks a figure and scores lower; candidate 1 is clean and scores higher.
    let mut assessor = ScriptedAssessor::new("scripted-1");
    assessor.answer(&shas[0], raw(1, Seen::No));
    assessor.answer(&shas[1], raw(2, Seen::Yes));
    let criteria: Vec<String> = DEFAULT_CRITERIA.iter().map(|s| s.to_string()).collect();
    assert_eq!(
        assess_scene(&ws, &p, &prep, &assessor, &criteria, &mut store).unwrap(),
        2
    );
    assert_eq!(
        assess_scene(&ws, &p, &prep, &assessor, &criteria, &mut store).unwrap(),
        2
    );

    // Assessing twice replaced the records and created nothing: no job, no candidate, no change
    // of the lockfile, and no approval.
    assert_eq!(store.assessments.len(), 2);
    assert_eq!(b.submitted().len(), 2);
    assert_eq!(ws.state().candidates, candidates_before);
    assert_eq!(ws.lock.to_text(), lock_before);
    assert!(
        !ws.lock.scenes["c"].approved,
        "an assessment never approves"
    );

    let r = review_scene(&ws, &prep, &store, &Weights::default());
    assert_eq!(r.suggestion.as_deref(), Some(shas[1].as_str()));
    assert_eq!(r.candidates[0].sha256, shas[1]);
    assert_eq!(r.candidates[0].rank, Some(1));
    assert!(r.candidates[1].warnings.iter().any(|w| w.contains("bjorn")));
    assert_eq!(r.manual, None);
    assert_eq!(r.choice_source, ChoiceSource::Default);
    // The ranking suggests, it does not switch: the scene still uses its first image.
    assert_eq!(r.choice.as_deref(), Some(shas[0].as_str()));

    // A person picks the lower-ranked candidate: that beats the ranking and stays.
    select(
        &mut ws,
        &cx,
        "c",
        &shas[0][..12],
        true,
        Some("better mood".into()),
        &mut store,
    )
    .unwrap();
    let r = review_scene(&ws, &prep, &store, &Weights::default());
    assert_eq!(r.manual.as_deref(), Some(shas[0].as_str()));
    assert_eq!(r.choice.as_deref(), Some(shas[0].as_str()));
    assert_eq!(r.choice_source, ChoiceSource::Manual);
    assert_eq!(
        r.suggestion.as_deref(),
        Some(shas[1].as_str()),
        "ranking unchanged"
    );
    assert!(ws.lock.scenes["c"].approved);
    assert_eq!(
        r.candidates
            .iter()
            .find(|c| c.sha256 == shas[0])
            .unwrap()
            .note
            .as_deref(),
        Some("better mood")
    );
    // Persisted: a fresh load sees the same decisions.
    assert_eq!(ReviewStore::load(&ws.root).unwrap(), store);
    drop(ws);

    // Another apply keeps the manual choice and generates nothing.
    let (pl, rep) = e.apply(&b, &[], &o).await;
    assert_eq!((pl.entry("c").unwrap().jobs.len(), rep.submitted), (0, 0));
    let ws = Workspace::peek(&p).unwrap();
    assert_eq!(ws.lock.scenes["c"].output.check.sha256, shas[0]);
    assert_eq!(sha256_hex(&e.read("output/web/c.png")), shas[0]);
}

#[tokio::test]
async fn rejecting_and_releasing_are_recorded_and_delete_nothing() {
    let e = Env::new(2);
    let b = MockBackend::instant();
    b.set_images(vec![png(512, 512, 10), png(512, 512, 11)]);
    let mut o = opts();
    o.only = Some("c".into());
    e.apply(&b, &[], &o).await;

    let popts = PlanOptions::default();
    let inf = info();
    let p = e.project();
    let cx = Context {
        project: &p,
        catalog: &e.catalog,
        info: &inf,
        plan: &popts,
    };
    let mut store = ReviewStore::default();
    let mut ws = Workspace::open(&p).unwrap();
    let prep = super::cache::prepare_one(&p, &e.catalog, &inf, &popts, "c").unwrap();
    let shas: Vec<String> = candidates(&ws, &prep)
        .into_iter()
        .map(|c| c.sha256)
        .collect();
    let mut assessor = ScriptedAssessor::new("scripted-1");
    assessor.answer(&shas[0], raw(1, Seen::Yes));
    assessor.answer(&shas[1], raw(2, Seen::Yes));
    let criteria: Vec<String> = DEFAULT_CRITERIA.iter().map(|s| s.to_string()).collect();
    assess_scene(&ws, &p, &prep, &assessor, &criteria, &mut store).unwrap();

    reject(
        &ws,
        &cx,
        "c",
        &shas[1][..10],
        Some("wrong coat".into()),
        &mut store,
    )
    .unwrap();
    let r = review_scene(&ws, &prep, &store, &Weights::default());
    let rejected = r.candidates.iter().find(|c| c.sha256 == shas[1]).unwrap();
    assert!(rejected.rejected && rejected.rank.is_none());
    assert_eq!(rejected.note.as_deref(), Some("wrong coat"));
    assert_eq!(
        r.suggestion.as_deref(),
        Some(shas[0].as_str()),
        "rejected is never suggested"
    );
    assert_eq!(
        r.candidates.last().unwrap().sha256,
        shas[1],
        "rejected is listed last"
    );
    assert!(
        ws.state()
            .candidate_by_sha(&prep.fingerprint, &shas[1])
            .len()
            == 1
    );
    assert!(e.exists(&format!(
        ".imgen/candidates/{}/{}.png",
        &shas[1][..2],
        shas[1]
    )));

    approve_current(&mut ws, &cx, "c", false, None, &mut store).unwrap();
    assert!(ws.lock.scenes["c"].approved);
    approve_current(
        &mut ws,
        &cx,
        "c",
        true,
        Some("changed my mind".into()),
        &mut store,
    )
    .unwrap();
    assert!(!ws.lock.scenes["c"].approved);

    // Unknown or ambiguous candidates are errors, not guesses.
    assert!(reject(&ws, &cx, "c", "zzzz", None, &mut store).is_err());
}

// ---------------------------------------------------------------------------
// EXT-001 export and upscaling, LIC-001 AK-02
// ---------------------------------------------------------------------------

use super::export::{export, ExportFormat, ExportOptions, Storyboard};

fn export_opts(dir: &std::path::Path) -> ExportOptions {
    ExportOptions {
        out_dir: dir.to_path_buf(),
        format: None,
        quality: None,
        size: None,
        scenes: vec![],
        approved_only: false,
    }
}

/// A built 16:9 project (1024x576) whose first figure carries a private absolute path in its
/// provenance, which must never reach an export.
async fn built_16_9() -> Env {
    let e = Env::new(1);
    let m = manifest(1, "Elin at dusk")
        .replace("width: 512, height: 512", "width: 1024, height: 576")
        .replace(
            "description: Elin,",
            "description: Elin, provenance: { source: /Users/someone/private/elin.png, author: A. Writer },",
        );
    e.write_manifest(&m);
    let b = MockBackend::instant();
    b.set_images(vec![png(1024, 576, 10)]);
    e.apply(&b, &[], &opts()).await;
    e
}

#[tokio::test]
async fn export_to_1080p_derives_a_file_and_leaves_the_original_alone() {
    let e = built_16_9().await;
    let before = e.read("output/web/a.png");
    let lock_before = e.read("imgen.lock");
    let out = TempDir::new();
    let p = e.project();
    let ws = Workspace::peek(&p).unwrap();

    let mut o = export_opts(out.path());
    o.size = Some((1920, 1080));
    let board = export(&ws, &p, &o).unwrap();
    assert_eq!(board.scenes.len(), 3);
    assert!(board.skipped.is_empty(), "{:?}", board.skipped);

    // The original and the lockfile are byte-identical.
    assert_eq!(e.read("output/web/a.png"), before);
    assert_eq!(e.read("imgen.lock"), lock_before);

    let a = &board.scenes[0];
    assert_eq!(
        (a.scene.as_str(), a.file.as_str(), a.order),
        ("a", "a.png", 0)
    );
    let img = image::open(out.path().join("a.png")).unwrap();
    assert_eq!((img.width(), img.height()), (1920, 1080));
    assert!(a.transform.upscaled);
    assert_eq!(a.transform.filter.as_deref(), Some("lanczos3"));
    assert_eq!((a.source_width, a.source_height), (1024, 576));
    assert_eq!(a.source_sha256, sha256_hex(&before));
    // Scene order of the manifest, stable names.
    let names: Vec<&str> = board.scenes.iter().map(|s| s.file.as_str()).collect();
    assert_eq!(names, ["a.png", "b.png", "c.png"]);
    let text = fs::read_to_string(out.path().join("storyboard.json")).unwrap();
    let on_disk: Storyboard = serde_json::from_str(&text).unwrap();
    assert_eq!(on_disk, board);

    // AK-02: the fingerprint covers the source and the transformation, and is reproducible.
    let again = export(&ws, &p, &o).unwrap();
    assert_eq!(again.scenes[0].export_fingerprint, a.export_fingerprint);
    assert_eq!(again.scenes[0].sha256, a.sha256, "deterministic resize");
    let out2 = TempDir::new();
    let mut o2 = export_opts(out2.path());
    o2.size = Some((1280, 720));
    let other = export(&ws, &p, &o2).unwrap();
    assert_ne!(other.scenes[0].export_fingerprint, a.export_fingerprint);
    let mut o3 = export_opts(out2.path());
    o3.format = Some(ExportFormat::Webp);
    let webp = export(&ws, &p, &o3).unwrap();
    assert_ne!(webp.scenes[0].export_fingerprint, a.export_fingerprint);
    assert_eq!(webp.scenes[0].file, "a.webp");
    assert!(image::open(out2.path().join("a.webp")).is_ok());
}

#[tokio::test]
async fn same_format_and_size_copies_the_original_bytes_and_provenance_has_no_private_paths() {
    let e = built_16_9().await;
    let out = TempDir::new();
    let p = e.project();
    let ws = Workspace::peek(&p).unwrap();
    let board = export(&ws, &p, &export_opts(out.path())).unwrap();
    assert_eq!(
        fs::read(out.path().join("a.png")).unwrap(),
        e.read("output/web/a.png"),
        "no re-encoding when nothing is transformed"
    );
    assert!(!board.scenes[0].transform.upscaled);
    assert!(board.scenes[0].transform.filter.is_none());

    // LIC-001 AK-02: provenance is there, without private or absolute paths.
    let text = fs::read_to_string(out.path().join("storyboard.json")).unwrap();
    assert!(text.contains("\"provenance\""), "{text}");
    assert!(text.contains("A. Writer"));
    assert!(
        !text.contains("/Users/someone"),
        "private path leaked: {text}"
    );
    assert!(
        !text.contains(e.dir.path().to_str().unwrap()),
        "project path leaked"
    );
    assert!(
        !text.contains(out.path().to_str().unwrap()),
        "export path leaked"
    );
    assert!(!contains_secret(&text));
}

#[tokio::test]
async fn export_refuses_instead_of_guessing() {
    let e = built_16_9().await;
    let p = e.project();
    let ws = Workspace::peek(&p).unwrap();

    // Another aspect ratio: no cropping, no stretching.
    let out = TempDir::new();
    let mut o = export_opts(out.path());
    o.size = Some((1000, 1000));
    let board = export(&ws, &p, &o).unwrap();
    assert!(board.scenes.is_empty());
    assert!(
        board.skipped[0].reason.contains("aspect ratio"),
        "{:?}",
        board.skipped
    );

    // A foreign file with the target name is not overwritten; a scene filter and unknown scenes.
    let out = TempDir::new();
    fs::write(out.path().join("a.png"), b"mine").unwrap();
    let board = export(&ws, &p, &export_opts(out.path())).unwrap();
    assert_eq!(fs::read(out.path().join("a.png")).unwrap(), b"mine");
    assert!(board
        .skipped
        .iter()
        .any(|s| s.scene == "a" && s.reason.contains("not exported by imgen")));
    assert_eq!(board.scenes.len(), 2);
    // Exporting again replaces our own files, and a partial run keeps the earlier ones listed.
    let mut o = export_opts(out.path());
    o.scenes = vec!["b".into()];
    let board = export(&ws, &p, &o).unwrap();
    let ids: Vec<&str> = board.scenes.iter().map(|s| s.scene.as_str()).collect();
    assert_eq!(ids, ["b", "c"]);
    o.scenes = vec!["zzz".into()];
    assert!(export(&ws, &p, &o).is_err());

    // Never over the original.
    let board = export(&ws, &p, &{
        let mut o = export_opts(&e.dir.path().join("output/web"));
        o.scenes = vec!["a".into()];
        o
    })
    .unwrap();
    assert!(board.scenes.is_empty());
    assert!(
        board.skipped[0].reason.contains("overwrite the original"),
        "{:?}",
        board.skipped
    );
    assert!(export(&ws, &p, &export_opts(&e.dir.path().join(".imgen/x"))).is_err());

    // An original changed outside imgen is not exported; approved_only skips unapproved scenes.
    fs::write(e.dir.path().join("output/web/b.png"), png(2, 2, 3)).unwrap();
    let out = TempDir::new();
    let board = export(&ws, &p, &export_opts(out.path())).unwrap();
    assert!(board
        .skipped
        .iter()
        .any(|s| s.scene == "b" && s.reason.contains("changed outside imgen")));
    let fresh = TempDir::new();
    let mut o = export_opts(fresh.path());
    o.approved_only = true;
    let board = export(&ws, &p, &o).unwrap();
    assert!(board.scenes.is_empty());
    assert!(board
        .skipped
        .iter()
        .all(|s| s.reason.contains("not approved") || s.reason.contains("changed")));
}
