//! Local-first policy, secret handling and redaction (SEC-001).

use std::fmt;

use crate::backend::Locality;

pub const REDACTED: &str = "[REDACTED]";

// ---------------------------------------------------------------------------
// Egress policy
// ---------------------------------------------------------------------------

/// Why a request to an external service is allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloudConsent {
    /// Nothing was approved: only local backends may run.
    None,
    /// The user picked a cloud provider explicitly (e.g. the Replicate CLI).
    ExplicitProvider,
    /// The project's manifest approves cloud use.
    ProjectApproved,
}

#[derive(Debug, PartialEq)]
pub struct EgressDenied {
    pub backend: String,
}

impl fmt::Display for EgressDenied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Backend {} sends data to an external service, but no cloud provider was selected or approved",
            self.backend
        )
    }
}

impl std::error::Error for EgressDenied {}

/// Must run before any request leaves the machine on behalf of a backend.
pub fn ensure_egress(
    backend: &str,
    locality: Locality,
    consent: CloudConsent,
) -> Result<(), EgressDenied> {
    match (locality, consent) {
        (Locality::Local, _)
        | (Locality::Cloud, CloudConsent::ExplicitProvider)
        | (Locality::Cloud, CloudConsent::ProjectApproved) => Ok(()),
        (Locality::Cloud, CloudConsent::None) => Err(EgressDenied {
            backend: backend.to_string(),
        }),
    }
}

// ---------------------------------------------------------------------------
// Secrets
// ---------------------------------------------------------------------------

/// A secret value. `Debug` and `Display` never show it.
#[derive(Clone)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

/// Where secrets come from: the environment first, then the macOS keychain (see [`secrets`]).
pub trait SecretStore {
    fn get(&self, name: &str) -> Option<Secret>;
}

pub struct EnvSecrets;

impl SecretStore for EnvSecrets {
    fn get(&self, name: &str) -> Option<Secret> {
        std::env::var(name)
            .ok()
            .filter(|v| !v.is_empty())
            .map(Secret::new)
    }
}

/// Reads a generic password from the macOS keychain; the service name is the variable name.
#[cfg(target_os = "macos")]
pub struct KeychainSecrets;

#[cfg(target_os = "macos")]
impl SecretStore for KeychainSecrets {
    fn get(&self, name: &str) -> Option<Secret> {
        use std::process::{Command, Stdio};

        let out = Command::new("/usr/bin/security")
            .args(["find-generic-password", "-s", name, "-w"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        parse_keychain_output(&String::from_utf8(out.stdout).ok()?).map(Secret::new)
    }
}

/// The value printed by `security ... -w`: without the trailing newline, `None` when empty.
#[cfg(any(target_os = "macos", test))]
fn parse_keychain_output(raw: &str) -> Option<String> {
    let v = raw.trim_end_matches(['\n', '\r']);
    (!v.is_empty()).then(|| v.to_string())
}

/// Asks each store in order and returns the first hit.
pub struct ChainedSecrets(pub Vec<Box<dyn SecretStore>>);

impl SecretStore for ChainedSecrets {
    fn get(&self, name: &str) -> Option<Secret> {
        self.0.iter().find_map(|s| s.get(name))
    }
}

/// The default secret lookup: environment first, then the macOS keychain (macOS only).
pub fn secrets() -> ChainedSecrets {
    #[allow(unused_mut)]
    let mut stores: Vec<Box<dyn SecretStore>> = vec![Box::new(EnvSecrets)];
    #[cfg(target_os = "macos")]
    stores.push(Box::new(KeychainSecrets));
    ChainedSecrets(stores)
}

/// Error text for a credential that no store has.
pub fn missing_secret(name: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("{name} is not set (environment or macOS keychain)")
    } else {
        format!("Environment variable {name} is not set")
    }
}

// ---------------------------------------------------------------------------
// Redaction
// ---------------------------------------------------------------------------

/// Token prefixes of well-known services (Replicate, Hugging Face, OpenAI-style, GitHub, Google
/// API keys); the rest of the token is replaced.
const TOKEN_PREFIXES: [&str; 5] = ["r8_", "hf_", "sk-", "ghp_", "AIza"];
const MIN_TOKEN_TAIL: usize = 8;

/// Replace credentials in free text (log lines, error messages, serialized state):
/// `Bearer <value>` and tokens with a well-known prefix.
pub fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev: Option<char> = None;
    let mut rest = text;
    while let Some(ch) = rest.chars().next() {
        let at_boundary = prev.is_none_or(|p| !p.is_ascii_alphanumeric());
        if at_boundary {
            if let Some((keep, total)) = secret_at(rest) {
                out.push_str(keep);
                out.push_str(REDACTED);
                prev = Some(']');
                rest = &rest[total..];
                continue;
            }
        }
        out.push(ch);
        prev = Some(ch);
        rest = &rest[ch.len_utf8()..];
    }
    out
}

/// `(text to keep, total length to replace)` when a secret starts at the beginning of `s`.
fn secret_at(s: &str) -> Option<(&'static str, usize)> {
    const BEARER: &str = "Bearer ";
    if let Some(after) = s.strip_prefix(BEARER) {
        let n = after.find(char::is_whitespace).unwrap_or(after.len());
        if n > 0 {
            return Some((BEARER, BEARER.len() + n));
        }
    }
    for p in TOKEN_PREFIXES {
        if let Some(after) = s.strip_prefix(p) {
            let n = after
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                .count();
            if n >= MIN_TOKEN_TAIL {
                return Some(("", p.len() + n));
            }
        }
    }
    None
}

/// True when `text` still contains something `redact` would replace. For tests and checks
/// on files that must stay token-free (e.g. the lockfile).
#[allow(dead_code)] // for tests and checks on token-free files
pub fn contains_secret(text: &str) -> bool {
    redact(text) != text
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use super::*;
    use crate::backend::mock::MockBackend;
    use crate::backend::{
        run_job_with_consent, BackendError, GenerationRequest, ImageBackend, JobStatus,
        OutputFormat, PollOptions,
    };

    const TOKEN: &str = "r8_AbCdEf0123456789SECRET";

    fn req() -> GenerationRequest {
        GenerationRequest {
            prompt: "x".into(),
            model: "m".into(),
            width: 64,
            height: 64,
            output_format: OutputFormat::Png,
            references: Vec::<PathBuf>::new(),
            seed: None,
            steps: None,
        }
    }

    fn poll() -> PollOptions {
        PollOptions {
            interval: Duration::from_millis(1),
            timeout: Duration::from_secs(1),
        }
    }

    fn done() -> Vec<JobStatus> {
        vec![JobStatus::Succeeded {
            output_url: "mock://img".into(),
        }]
    }

    #[tokio::test]
    async fn cloud_backend_without_consent_sends_nothing() {
        let mut b = MockBackend::new(done());
        b.set_locality(Locality::Cloud);
        let caps = b.capabilities("m").await.unwrap();
        let err = run_job_with_consent(&b, &req(), &caps, poll(), CloudConsent::None)
            .await
            .unwrap_err();
        assert!(matches!(err, BackendError::EgressDenied(_)), "{err:?}");
        assert!(b.submitted().is_empty(), "no request may leave the machine");
    }

    #[tokio::test]
    async fn cloud_backend_runs_with_explicit_choice_or_project_approval() {
        for consent in [
            CloudConsent::ExplicitProvider,
            CloudConsent::ProjectApproved,
        ] {
            let mut b = MockBackend::new(done());
            b.set_locality(Locality::Cloud);
            let caps = b.capabilities("m").await.unwrap();
            run_job_with_consent(&b, &req(), &caps, poll(), consent)
                .await
                .unwrap();
            assert_eq!(b.submitted().len(), 1);
        }
    }

    #[tokio::test]
    async fn local_backend_needs_no_consent() {
        let b = MockBackend::new(done());
        let caps = b.capabilities("m").await.unwrap();
        run_job_with_consent(&b, &req(), &caps, poll(), CloudConsent::None)
            .await
            .unwrap();
    }

    #[test]
    fn secret_never_prints() {
        let s = Secret::new(TOKEN);
        assert!(!format!("{s:?}").contains("SECRET"));
        assert!(!format!("{s}").contains("SECRET"));
        assert_eq!(s.expose(), TOKEN);
    }

    #[test]
    fn chained_store_returns_first_hit() {
        struct Fixed(Option<&'static str>);
        impl SecretStore for Fixed {
            fn get(&self, _: &str) -> Option<Secret> {
                self.0.map(Secret::new)
            }
        }
        let chain = ChainedSecrets(vec![Box::new(Fixed(None)), Box::new(Fixed(Some("v")))]);
        assert_eq!(chain.get("X").unwrap().expose(), "v");
        assert!(ChainedSecrets(vec![Box::new(Fixed(None))])
            .get("X")
            .is_none());
    }

    #[test]
    fn chained_store_prefers_earlier_store() {
        struct Fixed(Option<&'static str>);
        impl SecretStore for Fixed {
            fn get(&self, _: &str) -> Option<Secret> {
                self.0.map(Secret::new)
            }
        }
        let chain = ChainedSecrets(vec![Box::new(Fixed(Some("a"))), Box::new(Fixed(Some("b")))]);
        assert_eq!(chain.get("X").unwrap().expose(), "a");
    }

    #[test]
    fn keychain_output_loses_only_the_trailing_newline() {
        assert_eq!(parse_keychain_output("key\n").as_deref(), Some("key"));
        assert_eq!(parse_keychain_output("key\r\n").as_deref(), Some("key"));
        assert_eq!(parse_keychain_output(" k y \n").as_deref(), Some(" k y "));
        assert_eq!(parse_keychain_output("\n"), None);
        assert_eq!(parse_keychain_output(""), None);
    }

    #[test]
    fn missing_secret_names_the_variable() {
        let msg = missing_secret("GEMINI_API_KEY");
        assert!(msg.contains("GEMINI_API_KEY is not set"), "{msg}");
        assert_eq!(msg.contains("keychain"), cfg!(target_os = "macos"));
    }

    #[test]
    fn redacts_tokens_and_bearer_headers() {
        let text = format!("auth failed for {TOKEN}, header Bearer abc.def-123 sent");
        let out = redact(&text);
        assert!(!out.contains("SECRET") && !out.contains("abc.def"), "{out}");
        assert!(out.contains("Bearer [REDACTED]"));
        assert!(out.starts_with("auth failed for [REDACTED],"));
        for t in [
            "hf_abcdefghijklmnop",
            "sk-abcdefghijklmnop",
            "ghp_abcdefghijkl",
            "AIzaSyAbCdEf0123456789",
        ] {
            assert_eq!(redact(t), REDACTED);
        }
    }

    #[test]
    fn redaction_leaves_ordinary_text_alone() {
        for t in [
            "Error: Either a prompt argument or --prompt-file is required",
            "task-12345678 failed",
            "sk-short",
            "black-forest-labs/flux-1.1-pro",
            "Größe überschritten",
        ] {
            assert_eq!(redact(t), t);
        }
    }

    #[test]
    fn contains_secret_flags_leaks() {
        assert!(contains_secret(&format!(r#"{{"token":"{TOKEN}"}}"#)));
        assert!(!contains_secret(r#"{"model":"a/b","revision":"r1"}"#));
    }
}
