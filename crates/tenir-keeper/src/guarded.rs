// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The guards on the keeper's rights in the teams' namespaces. Each is an
//! admission policy that the record renders beside a right to create Jobs,
//! and the keeper does not use the right where its guard is not there.

use k8s_openapi::api::admissionregistration::v1::{
    ValidatingAdmissionPolicy, ValidatingAdmissionPolicyBinding,
};
use tenir_cluster::Reader;

/// Whether the guard `name` is on the cluster as Tenir renders it: the
/// admission policy, failing closed, and its binding, which denies. `Err`
/// says what is missing.
pub async fn is_there(reader: &Reader, name: &str) -> Result<(), String> {
    let policy = reader
        .get::<ValidatingAdmissionPolicy>(name)
        .await
        .map_err(|e| format!("Tenir could not read its policy {name}: {e}"))?
        .ok_or_else(|| format!("no admission policy {name}"))?;
    let spec = policy.spec.unwrap_or_default();
    if spec.failure_policy.as_deref().is_some_and(|f| f != "Fail") {
        return Err(format!("its policy {name} does not fail closed"));
    }
    if spec.validations.unwrap_or_default().is_empty() {
        return Err(format!("its policy {name} holds no rule"));
    }
    let binding = reader
        .get::<ValidatingAdmissionPolicyBinding>(name)
        .await
        .map_err(|e| format!("Tenir could not read its binding {name}: {e}"))?
        .ok_or_else(|| format!("no binding {name} of its policy"))?;
    let spec = binding.spec;
    let denies = spec.validation_actions.iter().any(|a| a == "Deny");
    if spec.policy_name != name || !denies {
        return Err(format!(
            "its binding {name} does not deny what its policy refuses"
        ));
    }
    Ok(())
}
