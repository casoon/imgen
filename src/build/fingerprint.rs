//! Build fingerprint (BLD-001): SHA-256 over the canonical resolved request, the bytes of every
//! reference, the model revision, the backend version and the relevant parameters.
//!
//! The fingerprint is computed from [`LockInputs`], which is also what the lockfile records, so
//! the stored inputs always explain the stored hash. Nothing in there is a timestamp, an absolute
//! path or the YAML text: the manifest is parsed first, so formatting and comments cannot change
//! the hash. Relative reference paths are not part of it either, only the reference bytes.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Bump when the canonical form changes; it is part of every hash.
pub const FINGERPRINT_VERSION: u32 = 1;

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelInput {
    pub id: String,
    pub revision: String,
    pub backend: String,
    pub quantization: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackendInput {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestInput {
    pub prompt: String,
    pub width: u32,
    pub height: u32,
    pub output_format: String,
    /// Only for lossy formats; kept as text so the float has one spelling.
    pub quality: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParamsInput {
    pub seed: u64,
    pub steps: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferenceInput {
    pub index: usize,
    pub asset: String,
    pub role: String,
    pub variant: Option<String>,
    pub media_type: String,
    /// SHA-256 of the file content.
    pub sha256: String,
}

/// A visual state a scene chose for an asset (PRJ-005). Left out of the canonical form while a
/// scene chooses none, so fingerprints of scenes without states are unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateInput {
    pub asset: String,
    pub variant: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockInputs {
    pub model: ModelInput,
    pub backend: BackendInput,
    pub request: RequestInput,
    pub params: ParamsInput,
    pub references: Vec<ReferenceInput>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<StateInput>,
}

/// JSON text with every object's keys sorted and no whitespace.
pub fn canonical_json(v: &Value) -> String {
    fn write(v: &Value, out: &mut String) {
        match v {
            Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                out.push('{');
                for (i, k) in keys.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&serde_json::to_string(k).expect("string"));
                    out.push(':');
                    write(&m[*k], out);
                }
                out.push('}');
            }
            Value::Array(a) => {
                out.push('[');
                for (i, x) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write(x, out);
                }
                out.push(']');
            }
            other => out.push_str(&serde_json::to_string(other).expect("scalar")),
        }
    }
    let mut s = String::new();
    write(v, &mut s);
    s
}

impl LockInputs {
    /// The scene fingerprint: identical inputs give the identical hash, on any machine.
    pub fn fingerprint(&self) -> String {
        let v = serde_json::json!({
            "fingerprint_version": FINGERPRINT_VERSION,
            "inputs": serde_json::to_value(self).expect("inputs serialize"),
        });
        sha256_hex(canonical_json(&v).as_bytes())
    }

    /// Human-readable differences to `new`, for the plan.
    pub fn diff(&self, new: &LockInputs) -> Vec<String> {
        let mut out = Vec::new();
        if self.request.prompt != new.request.prompt {
            out.push("prompt or composition changed".to_string());
        }
        if (self.request.width, self.request.height) != (new.request.width, new.request.height) {
            out.push(format!(
                "size changed ({}x{} -> {}x{})",
                self.request.width, self.request.height, new.request.width, new.request.height
            ));
        }
        if self.request.output_format != new.request.output_format
            || self.request.quality != new.request.quality
        {
            out.push("output format changed".to_string());
        }
        if self.params != new.params {
            out.push("seed or steps changed".to_string());
        }
        if self.model != new.model {
            out.push(format!(
                "model changed ({} {} -> {} {})",
                self.model.id, self.model.revision, new.model.id, new.model.revision
            ));
        }
        if self.backend != new.backend {
            out.push(format!(
                "backend changed ({} {} -> {} {})",
                self.backend.name, self.backend.version, new.backend.name, new.backend.version
            ));
        }
        if self.states != new.states {
            let label = |s: &[StateInput]| {
                if s.is_empty() {
                    "none".to_string()
                } else {
                    s.iter()
                        .map(|x| format!("{} {}", x.asset, x.variant))
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            };
            out.push(format!(
                "state changed ({} -> {})",
                label(&self.states),
                label(&new.states)
            ));
        }
        if self.references != new.references {
            let mut changed: Vec<String> = Vec::new();
            for r in new.references.iter() {
                if !self.references.iter().any(|o| o == r) {
                    changed.push(format!("{} ({})", r.asset, r.role));
                }
            }
            for r in self.references.iter() {
                if !new.references.iter().any(|n| n == r) {
                    let label = format!("{} ({})", r.asset, r.role);
                    if !changed.contains(&label) {
                        changed.push(label);
                    }
                }
            }
            out.push(format!("references changed: {}", changed.join(", ")));
        }
        out
    }
}

/// Key of one generated candidate: scene fingerprint, candidate index and the take (a forced
/// regeneration of the same candidate gets the next take).
pub fn candidate_key(fingerprint: &str, index: u32, take: u32) -> String {
    sha256_hex(format!("imgen-candidate-v1:{fingerprint}:{index}:{take}").as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn inputs() -> LockInputs {
        LockInputs {
            model: ModelInput {
                id: "m/x".into(),
                revision: "r1".into(),
                backend: "mock".into(),
                quantization: None,
            },
            backend: BackendInput {
                name: "mock".into(),
                version: "1".into(),
            },
            request: RequestInput {
                prompt: "a cat".into(),
                width: 64,
                height: 64,
                output_format: "png".into(),
                quality: None,
            },
            params: ParamsInput {
                seed: 7,
                steps: Some(20),
            },
            references: vec![ReferenceInput {
                index: 0,
                asset: "elin".into(),
                role: "figure".into(),
                variant: None,
                media_type: "image/png".into(),
                sha256: sha256_hex(b"ref-bytes"),
            }],
            states: Vec::new(),
        }
    }

    #[test]
    fn fingerprint_is_stable_and_sensitive_to_every_input() {
        let a = inputs();
        assert_eq!(a.fingerprint(), inputs().fingerprint());
        assert_eq!(a.fingerprint().len(), 64);
        let mut variants = Vec::new();
        let mut b = inputs();
        b.references[0].sha256 = sha256_hex(b"other");
        variants.push(b);
        let mut b = inputs();
        b.model.revision = "r2".into();
        variants.push(b);
        let mut b = inputs();
        b.backend.version = "2".into();
        variants.push(b);
        let mut b = inputs();
        b.request.prompt.push('!');
        variants.push(b);
        let mut b = inputs();
        b.params.seed = 8;
        variants.push(b);
        let mut b = inputs();
        b.states.push(StateInput {
            asset: "elin".into(),
            variant: "winter".into(),
            description: None,
        });
        variants.push(b);
        for v in variants {
            assert_ne!(a.fingerprint(), v.fingerprint(), "{:?}", a.diff(&v));
            assert!(!a.diff(&v).is_empty());
        }
    }

    #[test]
    fn canonical_json_sorts_keys_at_every_level() {
        let a: Value =
            serde_json::from_str(r#"{"b":1,"a":{"d":[{"y":1,"x":2}],"c":null}}"#).unwrap();
        assert_eq!(
            canonical_json(&a),
            r#"{"a":{"c":null,"d":[{"x":2,"y":1}]},"b":1}"#
        );
    }

    #[test]
    fn candidate_keys_differ_by_index_and_take() {
        let f = inputs().fingerprint();
        let k = candidate_key(&f, 0, 0);
        assert_ne!(k, candidate_key(&f, 1, 0));
        assert_ne!(k, candidate_key(&f, 0, 1));
        assert_eq!(k, candidate_key(&f, 0, 0));
    }
}
