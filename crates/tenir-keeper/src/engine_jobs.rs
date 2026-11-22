// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The engine's jobs in the cluster. Each job is a pod with the model key
//! and no cluster rights: its service account mounts no token, and a
//! NetworkPolicy lets it reach the keeper and, outside the cluster, the
//! model, and nothing else. The keeper holds the job's evidence; the pod
//! fetches it and hands back its answer, each time with a token that is
//! valid for that job only and only until the answer arrives. The keeper
//! validates the answer before anything uses it.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use k8s_openapi::api::batch::v1::Job as KubeJob;
use ring::rand::{SecureRandom, SystemRandom};
use sha2::{Digest, Sha256};
use tenir_cluster::Writer;
use tenir_engine::evidence::{LIMIT, bundle};
use tenir_engine::{Engine, Error, Job, Limits, Output, validate};
use tokio::sync::oneshot;

/// The label that marks an engine job's pod, which the NetworkPolicy
/// selects.
pub const LABEL: &str = "tenir.dev/engine-job";
/// The account the pods run as: it mounts no token and has no rights.
pub const ACCOUNT: &str = "tenir-engine";

struct Slot {
    token: [u8; 32],
    evidence: serde_json::Value,
    answer: Option<oneshot::Sender<String>>,
}

/// The jobs waiting for their answers, by id.
#[derive(Clone, Default)]
pub struct Pending(Arc<Mutex<HashMap<String, Slot>>>);

fn digest(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("authorization")?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

impl Pending {
    /// Holds a job's evidence until its pod hands back an answer; gives the
    /// pod's token and where the answer arrives.
    pub fn hold(&self, id: &str, job: &Job) -> Result<(String, oneshot::Receiver<String>), Error> {
        let mut bytes = [0u8; 32];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| Error::Failed {
                job: job.name(),
                why: "no randomness for its token".into(),
            })?;
        let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let evidence = serde_json::to_value(bundle(job, LIMIT).job).expect("a job is JSON");
        let (tx, rx) = oneshot::channel();
        self.0.lock().expect("the pending jobs").insert(
            id.to_owned(),
            Slot {
                token: digest(&token),
                evidence,
                answer: Some(tx),
            },
        );
        Ok((token, rx))
    }

    pub fn forget(&self, id: &str) {
        self.0.lock().expect("the pending jobs").remove(id);
    }

    fn evidence(&self, id: &str, token: &str) -> Option<serde_json::Value> {
        let slots = self.0.lock().expect("the pending jobs");
        let slot = slots.get(id)?;
        (slot.token == digest(token)).then(|| slot.evidence.clone())
    }

    fn answer(&self, id: &str, token: &str, text: String) -> bool {
        let mut slots = self.0.lock().expect("the pending jobs");
        let valid = slots
            .get(id)
            .is_some_and(|slot| slot.token == digest(token));
        if !valid {
            return false;
        }
        // The token is good for one answer.
        let slot = slots.remove(id).expect("checked above");
        if let Some(tx) = slot.answer {
            let _ = tx.send(text);
        }
        true
    }
}

async fn get_evidence(
    State(pending): State<Pending>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> impl IntoResponse {
    match bearer(&headers).and_then(|token| pending.evidence(&id, token)) {
        Some(evidence) => axum::Json(evidence).into_response(),
        None => StatusCode::UNAUTHORIZED.into_response(),
    }
}

async fn post_answer(
    State(pending): State<Pending>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: String,
) -> impl IntoResponse {
    match bearer(&headers) {
        Some(token) if pending.answer(&id, token, body) => StatusCode::ACCEPTED,
        _ => StatusCode::UNAUTHORIZED,
    }
}

/// The engine jobs' endpoints: a pod reads its evidence and hands back its
/// answer.
pub fn router(pending: Pending) -> Router {
    Router::new()
        .route("/engine/jobs/{id}", get(get_evidence))
        .route("/engine/jobs/{id}/answer", post(post_answer))
        .with_state(pending)
}

/// The engine on the cluster: each job in a pod of its own.
pub struct ClusterEngine {
    pub writer: Writer,
    pub pending: Pending,
    pub namespace: String,
    /// Tenir's image, whose `tenir engine-job` runs the job.
    pub image: String,
    /// The keeper as the pods reach it.
    pub keeper: String,
    /// The Secret with the model's `key`, `url` and `model`.
    pub model_secret: String,
}

impl ClusterEngine {
    fn pod(&self, id: &str, token: &str, limits: Limits) -> Result<KubeJob, String> {
        let secret = |key: &str| serde_json::json!({ "secretKeyRef": { "name": self.model_secret, "key": key } });
        serde_json::from_value(serde_json::json!({
            "apiVersion": "batch/v1",
            "kind": "Job",
            "metadata": {
                "name": id,
                "namespace": self.namespace,
                "labels": { LABEL: id, "app.kubernetes.io/managed-by": "tenir" },
            },
            "spec": {
                "backoffLimit": 0,
                "activeDeadlineSeconds": limits.time.as_secs() + 60,
                "ttlSecondsAfterFinished": 600,
                "template": {
                    "metadata": { "labels": { LABEL: id } },
                    "spec": {
                        "serviceAccountName": ACCOUNT,
                        "automountServiceAccountToken": false,
                        "enableServiceLinks": false,
                        "restartPolicy": "Never",
                        "securityContext": {
                            "runAsNonRoot": true,
                            "runAsUser": 10001,
                            "seccompProfile": { "type": "RuntimeDefault" },
                        },
                        "containers": [{
                            "name": "engine",
                            "image": self.image,
                            "args": ["engine-job", "--keeper", self.keeper, "--job", id,
                                     "--turns", limits.turns.to_string(),
                                     "--tokens", limits.tokens.to_string(),
                                     "--seconds", limits.time.as_secs().to_string()],
                            "env": [
                                { "name": "TENIR_ENGINE_TOKEN", "value": token },
                                { "name": "TENIR_ENGINE_KEY", "valueFrom": secret("key") },
                                { "name": "TENIR_ENGINE_URL", "valueFrom": secret("url") },
                                { "name": "TENIR_ENGINE_MODEL", "valueFrom": secret("model") },
                                { "name": "TENIR_ENGINE_PROVIDER", "valueFrom": { "secretKeyRef": {
                                    "name": self.model_secret, "key": "provider", "optional": true } } },
                            ],
                            "securityContext": {
                                "allowPrivilegeEscalation": false,
                                "readOnlyRootFilesystem": true,
                                "capabilities": { "drop": ["ALL"] },
                            },
                        }],
                    },
                },
            },
        }))
        .map_err(|e| e.to_string())
    }
}

impl Engine for ClusterEngine {
    fn run<'a>(
        &'a self,
        job: &'a Job,
        limits: Limits,
    ) -> Pin<Box<dyn Future<Output = Result<Option<Output>, Error>> + Send + 'a>> {
        Box::pin(async move {
            let name = job.name();
            let failed = |why: String| Error::Failed { job: name, why };
            let mut suffix = [0u8; 4];
            SystemRandom::new()
                .fill(&mut suffix)
                .map_err(|_| failed("no randomness for its name".into()))?;
            let id = format!(
                "tenir-engine-{name}-{}",
                suffix
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
            );
            let (token, answer) = self.pending.hold(&id, job)?;
            let pod = self.pod(&id, &token, limits).map_err(&failed)?;
            if let Err(e) = self.writer.start_job(&self.namespace, &pod).await {
                self.pending.forget(&id);
                return Err(failed(e.to_string()));
            }
            let waited = tokio::time::timeout(limits.time + Duration::from_secs(60), answer).await;
            self.pending.forget(&id);
            let text = match waited {
                Ok(Ok(text)) => text,
                Ok(Err(_)) => return Err(failed("its pod gave no answer".into())),
                Err(_) => {
                    return Err(failed(format!(
                        "no answer within {}s",
                        limits.time.as_secs() + 60
                    )));
                }
            };
            validate(job, &text).map(Some)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tenir_engine::jobs::ExplainInput;

    fn job() -> Job {
        Job::Explain(ExplainInput {
            workload: "growth/echo".into(),
            failed_checks: vec!["it exited with 1".into()],
            task_state: Vec::new(),
            platform_state: Vec::new(),
            recent_changes: Vec::new(),
            diagnosis: None,
        })
    }

    #[test]
    fn a_token_is_good_for_its_own_job_and_for_one_answer() {
        let pending = Pending::default();
        let (token, mut answer) = pending.hold("one", &job()).unwrap();
        let (other, _) = pending.hold("two", &job()).unwrap();
        assert!(pending.evidence("one", &token).is_some());
        assert!(
            pending.evidence("one", &other).is_none(),
            "another job's token"
        );
        assert!(pending.evidence("one", "nonsense").is_none());
        assert!(!pending.answer("one", &other, "{}".into()));
        assert!(pending.answer("one", &token, "{\"cause\": \"x\"}".into()));
        assert_eq!(answer.try_recv().unwrap(), "{\"cause\": \"x\"}");
        assert!(!pending.answer("one", &token, "{}".into()), "only once");
        assert!(pending.evidence("one", &token).is_none());
    }
}
