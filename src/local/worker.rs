//! One worker child process. It is started through `fsguard::worker_command` (program and
//! arguments, never a shell) and speaks the JSON-lines protocol of [`super::protocol`].
//!
//! Any failure other than an error answer from the worker (crash, timeout, garbled output)
//! kills and reaps the child: afterwards [`WorkerProcess::is_alive`] is `false` and the owner
//! starts a new process. Dropping the value also kills and reaps, so no child is left behind.

use std::collections::VecDeque;
use std::fmt;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;

use super::protocol::{
    ErrorBody, GenerateInfo, HandshakeInfo, HealthInfo, LoadInfo, Op, Request, Response,
    PROTOCOL_VERSION,
};
use crate::fsguard::{worker_command, SpawnError};
use crate::security::redact;

const STDERR_TAIL_LINES: usize = 20;
const STDERR_LINE_CHARS: usize = 400;

#[derive(Debug, Clone)]
pub struct Timeouts {
    pub handshake: Duration,
    pub health: Duration,
    pub load: Duration,
    pub generate: Duration,
    /// Time the worker gets to exit after `shutdown` before it is killed.
    pub shutdown: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            handshake: Duration::from_secs(30),
            health: Duration::from_secs(10),
            load: Duration::from_secs(600),
            generate: Duration::from_secs(600),
            shutdown: Duration::from_secs(10),
        }
    }
}

#[derive(Debug, Clone)]
pub struct WorkerSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Working directory of the worker: the project root. Output paths are relative to it.
    pub work_dir: PathBuf,
    pub timeouts: Timeouts,
}

#[derive(Debug)]
pub enum WorkerError {
    Spawn(String),
    /// No answer in time; the worker was killed.
    Timeout {
        op: &'static str,
        seconds: u64,
    },
    /// The process ended or closed its pipes. `stderr` is the redacted tail of its log.
    Crashed {
        exit: String,
        stderr: String,
    },
    /// Garbled, unexpected or incompatible protocol traffic; the worker was killed.
    Protocol(String),
    /// The worker answered with an error; it is still running.
    Remote(ErrorBody),
}

impl fmt::Display for WorkerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WorkerError::Spawn(m) => write!(f, "cannot start worker: {m}"),
            WorkerError::Timeout { op, seconds } => {
                write!(
                    f,
                    "worker did not answer `{op}` within {seconds} seconds; stopped it"
                )
            }
            WorkerError::Crashed { exit, stderr } if stderr.is_empty() => {
                write!(f, "worker crashed ({exit})")
            }
            WorkerError::Crashed { exit, stderr } => {
                write!(f, "worker crashed ({exit}); last log lines: {stderr}")
            }
            WorkerError::Protocol(m) => write!(f, "worker protocol error: {m}"),
            WorkerError::Remote(e) => write!(f, "worker error {}: {}", e.code, e.message),
        }
    }
}

impl std::error::Error for WorkerError {}

impl From<SpawnError> for WorkerError {
    fn from(e: SpawnError) -> Self {
        WorkerError::Spawn(e.to_string())
    }
}

pub struct WorkerProcess {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    threads: Vec<JoinHandle<()>>,
    next_id: u64,
    reaped: bool,
    timeouts: Timeouts,
    info: HandshakeInfo,
}

impl WorkerProcess {
    /// Start the process and run the handshake. A worker with another protocol version is
    /// stopped and refused.
    pub fn start(spec: &WorkerSpec) -> Result<Self, WorkerError> {
        let mut cmd = worker_command(&spec.program, &spec.args)?;
        cmd.current_dir(&spec.work_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd
            .spawn()
            .map_err(|e| WorkerError::Spawn(e.kind().to_string()))?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("stdout is piped");
        let stderr = child.stderr.take().expect("stderr is piped");

        let (tx, lines) = mpsc::channel();
        let out_thread = thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let tail = Arc::new(Mutex::new(VecDeque::new()));
        let tail_w = Arc::clone(&tail);
        let err_thread = thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let line: String = redact(&line).chars().take(STDERR_LINE_CHARS).collect();
                let mut t = tail_w.lock().unwrap();
                if t.len() == STDERR_TAIL_LINES {
                    t.pop_front();
                }
                t.push_back(line);
            }
        });

        let mut w = Self {
            child,
            stdin,
            lines,
            stderr_tail: tail,
            threads: vec![out_thread, err_thread],
            next_id: 0,
            reaped: false,
            timeouts: spec.timeouts.clone(),
            info: HandshakeInfo {
                protocol: 0,
                worker_version: String::new(),
                pid: 0,
                engine: String::new(),
                engine_version: None,
                engine_license: None,
                engine_available: false,
            },
        };
        let info: HandshakeInfo = w.call(Op::Handshake, w.timeouts.handshake, "handshake")?;
        if info.protocol != PROTOCOL_VERSION {
            let msg = format!(
                "worker speaks protocol {}, host expects {PROTOCOL_VERSION}",
                info.protocol
            );
            w.kill_and_reap();
            return Err(WorkerError::Protocol(msg));
        }
        w.info = info;
        Ok(w)
    }

    pub fn info(&self) -> &HandshakeInfo {
        &self.info
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// `false` once the process ended or was stopped after an error.
    pub fn is_alive(&mut self) -> bool {
        !self.reaped && matches!(self.child.try_wait(), Ok(None))
    }

    pub fn health(&mut self) -> Result<HealthInfo, WorkerError> {
        self.call(Op::Health, self.timeouts.health, "health")
    }

    pub fn load_model(
        &mut self,
        model: &str,
        revision: &str,
        path: Option<&str>,
        params: Option<&serde_json::Value>,
    ) -> Result<LoadInfo, WorkerError> {
        let op = Op::LoadModel {
            model,
            revision,
            path,
            params,
        };
        self.call(op, self.timeouts.load, "load_model")
    }

    #[allow(clippy::too_many_arguments)]
    pub fn generate(
        &mut self,
        job_id: &str,
        prompt: &str,
        width: u32,
        height: u32,
        seed: Option<u64>,
        steps: Option<u32>,
        references: &[String],
        output: &str,
    ) -> Result<GenerateInfo, WorkerError> {
        let op = Op::Generate {
            job_id,
            prompt,
            width,
            height,
            seed,
            steps,
            references,
            output,
        };
        self.call(op, self.timeouts.generate, "generate")
    }

    /// Ask the worker to finish, wait for it to exit, kill it after the grace period, and reap
    /// the process in every case.
    pub fn shutdown(mut self) {
        if self.is_alive() {
            let grace = self.timeouts.shutdown;
            let _ = self.call::<serde_json::Value>(Op::Shutdown, grace, "shutdown");
            self.stdin = None;
            let deadline = Instant::now() + grace;
            while Instant::now() < deadline && matches!(self.child.try_wait(), Ok(None)) {
                thread::sleep(Duration::from_millis(10));
            }
        }
        self.kill_and_reap();
    }

    fn call<T: DeserializeOwned>(
        &mut self,
        op: Op<'_>,
        timeout: Duration,
        name: &'static str,
    ) -> Result<T, WorkerError> {
        self.next_id += 1;
        let id = self.next_id;
        let req = Request {
            v: PROTOCOL_VERSION,
            id,
            op,
        };
        let mut line = serde_json::to_string(&req).expect("request serializes");
        line.push('\n');

        let written = match self.stdin.as_mut() {
            Some(s) => s.write_all(line.as_bytes()).and_then(|_| s.flush()),
            None => Err(std::io::ErrorKind::BrokenPipe.into()),
        };
        if written.is_err() {
            return Err(self.crashed());
        }

        let deadline = Instant::now() + timeout;
        let raw = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(l) if l.trim().is_empty() => continue,
                Ok(l) => break l,
                Err(RecvTimeoutError::Timeout) => {
                    self.kill_and_reap();
                    return Err(WorkerError::Timeout {
                        op: name,
                        seconds: timeout.as_secs(),
                    });
                }
                Err(RecvTimeoutError::Disconnected) => return Err(self.crashed()),
            }
        };

        let resp: Response = match serde_json::from_str(&raw) {
            Ok(r) => r,
            Err(_) => return Err(self.protocol_violation("answer is not a protocol message")),
        };
        if resp.v != PROTOCOL_VERSION || resp.id != Some(id) {
            return Err(self.protocol_violation("answer does not match the request"));
        }
        if !resp.ok {
            return Err(WorkerError::Remote(resp.error.unwrap_or(ErrorBody {
                code: "unknown".into(),
                message: "worker reported an error without details".into(),
            })));
        }
        match serde_json::from_value(resp.result) {
            Ok(v) => Ok(v),
            Err(_) => Err(self.protocol_violation("result has an unexpected shape")),
        }
    }

    fn protocol_violation(&mut self, msg: &str) -> WorkerError {
        self.kill_and_reap();
        WorkerError::Protocol(msg.to_string())
    }

    /// The pipes closed: collect the exit status and the log tail.
    fn crashed(&mut self) -> WorkerError {
        // The process may still be winding down; give it a moment, then make sure it is gone.
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && matches!(self.child.try_wait(), Ok(None)) {
            thread::sleep(Duration::from_millis(10));
        }
        let exit = match self.child.try_wait() {
            Ok(Some(st)) => st.to_string(),
            _ => "no exit status".to_string(),
        };
        self.kill_and_reap();
        let stderr = self
            .stderr_tail
            .lock()
            .unwrap()
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join(" | ");
        WorkerError::Crashed { exit, stderr }
    }

    fn kill_and_reap(&mut self) {
        if self.reaped {
            return;
        }
        self.stdin = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.reaped = true;
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

impl Drop for WorkerProcess {
    fn drop(&mut self) {
        self.kill_and_reap();
    }
}
