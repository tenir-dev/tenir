// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Jobs in Tenir's namespaces: start one from a template, read its result,
//! delete it. A run driver writes its result onto its own Job as the
//! annotation `tenir.dev/result`.

use k8s_openapi::api::batch::v1::Job;
use kube::api::{Api, DeleteParams, Patch, PatchParams, PostParams, Preconditions};
use serde_json::Value;

use crate::Error;
use crate::writer::Writer;

pub const RESULT_ANNOTATION: &str = "tenir.dev/result";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobState {
    Running,
    Succeeded,
    Failed { reason: String, message: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct JobResult {
    pub state: JobState,
    /// What the Job wrote onto itself, when it did.
    pub result: Option<Value>,
}

impl Writer {
    /// Creates a Job from a template, and returns its name, which the
    /// cluster makes when the template asks for one with `generateName`.
    pub async fn start_job(&self, namespace: &str, template: &Job) -> Result<String, Error> {
        self.check(namespace)?;
        let jobs: Api<Job> = Api::namespaced(self.client.clone(), namespace);
        let created = jobs.create(&PostParams::default(), template).await?;
        Ok(created.metadata.name.unwrap_or_default())
    }

    /// A Job's state and result, or `None` when it does not exist.
    pub async fn job_result(
        &self,
        namespace: &str,
        name: &str,
    ) -> Result<Option<JobResult>, Error> {
        self.check(namespace)?;
        let jobs: Api<Job> = Api::namespaced(self.client.clone(), namespace);
        Ok(jobs.get_opt(name).await?.map(|job| result_of(&job)))
    }

    /// Writes a result onto a Job, as the annotation `tenir.dev/result`.
    pub async fn write_result(
        &self,
        namespace: &str,
        name: &str,
        result: &Value,
    ) -> Result<(), Error> {
        self.check(namespace)?;
        let jobs: Api<Job> = Api::namespaced(self.client.clone(), namespace);
        let patch = serde_json::json!({
            "metadata": { "annotations": { RESULT_ANNOTATION: result.to_string() } },
        });
        jobs.patch(name, &PatchParams::default(), &Patch::Merge(&patch))
            .await?;
        Ok(())
    }

    /// Deletes `job`, as it was read, with its pods, and no other that took its
    /// name since.
    pub async fn delete_this_job(&self, namespace: &str, job: &Job) -> Result<(), Error> {
        self.check(namespace)?;
        let jobs: Api<Job> = Api::namespaced(self.client.clone(), namespace);
        let only = DeleteParams {
            preconditions: Some(Preconditions {
                uid: job.metadata.uid.clone(),
                resource_version: None,
            }),
            ..DeleteParams::background()
        };
        let name = job.metadata.name.as_deref().unwrap_or_default();
        match jobs.delete(name, &only).await {
            Ok(_) => Ok(()),
            Err(kube::Error::Api(status)) if is_gone(&status) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// Deletes a Job with its pods.
    pub async fn delete_job(&self, namespace: &str, name: &str) -> Result<(), Error> {
        self.check(namespace)?;
        let jobs: Api<Job> = Api::namespaced(self.client.clone(), namespace);
        match jobs.delete(name, &DeleteParams::background()).await {
            Ok(_) => Ok(()),
            Err(kube::Error::Api(status)) if status.code == 404 => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

/// Whether the API server refused to delete an object since another one has its
/// name by now, or none.
fn is_gone(status: &kube::core::Status) -> bool {
    matches!(status.code, 404 | 409)
}

pub fn result_of(job: &Job) -> JobResult {
    let status = job.status.clone().unwrap_or_default();
    let failed = status
        .conditions
        .iter()
        .flatten()
        .find(|c| c.type_ == "Failed" && c.status == "True");
    let state = if status.succeeded.unwrap_or(0) > 0 {
        JobState::Succeeded
    } else if let Some(condition) = failed {
        JobState::Failed {
            reason: condition.reason.clone().unwrap_or_default(),
            message: condition.message.clone().unwrap_or_default(),
        }
    } else {
        JobState::Running
    };
    let result = job
        .metadata
        .annotations
        .as_ref()
        .and_then(|a| a.get(RESULT_ANNOTATION))
        .and_then(|text| serde_json::from_str(text).ok());
    JobResult { state, result }
}
