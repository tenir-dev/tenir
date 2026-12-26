// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The keeper's writes: only in Tenir's own namespaces, and only its Jobs
//! and its lease. Every call names its namespace, and one outside the scope
//! is refused before it leaves the process; the cluster's roles refuse it too.

use std::path::Path;
use std::sync::Arc;

use kube::config::{KubeConfigOptions, Kubeconfig};
use kube::{Client, Config};

use crate::Error;

/// The namespaces the keeper writes in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    namespaces: Vec<String>,
    prefixes: Vec<String>,
}

impl Scope {
    /// `tenir-system`, the teams' runs namespaces, `tenir-runs-<team>`, those
    /// of their models, `tenir-models-<team>`, where the keeper starts the
    /// fetch of a model's files, and those of their services,
    /// `tenir-services-<team>`, where it starts the proof of a version.
    pub fn tenir() -> Self {
        Self {
            namespaces: vec!["tenir-system".into()],
            prefixes: vec![
                "tenir-runs-".into(),
                "tenir-models-".into(),
                "tenir-services-".into(),
            ],
        }
    }

    pub fn new(namespaces: Vec<String>, prefixes: Vec<String>) -> Self {
        Self {
            namespaces,
            prefixes,
        }
    }

    pub fn allows(&self, namespace: &str) -> bool {
        self.namespaces.iter().any(|n| n == namespace)
            || self
                .prefixes
                .iter()
                .any(|p| namespace.len() > p.len() && namespace.starts_with(p.as_str()))
    }
}

#[derive(Clone)]
pub struct Writer {
    pub(crate) client: Client,
    scope: Arc<Scope>,
}

impl Writer {
    /// The pod's own service account.
    pub async fn in_cluster(scope: Scope) -> Result<Self, Error> {
        crate::tls();
        Ok(Self::from_client(
            Client::try_from(Config::incluster()?)?,
            scope,
        ))
    }

    /// Through a kubeconfig, with its current context or the one named.
    pub async fn from_kubeconfig(
        path: &Path,
        context: Option<&str>,
        scope: Scope,
    ) -> Result<Self, Error> {
        Self::from_kubeconfig_as(path, context, scope, None).await
    }

    /// As [`Writer::from_kubeconfig`], acting as `act_as` when given.
    pub async fn from_kubeconfig_as(
        path: &Path,
        context: Option<&str>,
        scope: Scope,
        act_as: Option<&crate::client::ActAs>,
    ) -> Result<Self, Error> {
        let kubeconfig_error = |source| Error::Kubeconfig {
            path: path.display().to_string(),
            source,
        };
        crate::tls();
        let kubeconfig = Kubeconfig::read_from(path).map_err(kubeconfig_error)?;
        let options = KubeConfigOptions {
            context: context.map(str::to_owned),
            ..KubeConfigOptions::default()
        };
        let mut config = Config::from_custom_kubeconfig(kubeconfig, &options)
            .await
            .map_err(kubeconfig_error)?;
        if let Some(act_as) = act_as {
            act_as.apply(&mut config);
        }
        Ok(Self::from_client(Client::try_from(config)?, scope))
    }

    pub fn from_client(client: Client, scope: Scope) -> Self {
        Self {
            client,
            scope: Arc::new(scope),
        }
    }

    pub(crate) fn check(&self, namespace: &str) -> Result<(), Error> {
        if self.scope.allows(namespace) {
            Ok(())
        } else {
            Err(Error::OutOfScope(namespace.to_owned()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_keeper_writes_only_in_its_namespaces() {
        let scope = Scope::tenir();
        assert!(scope.allows("tenir-system"));
        assert!(scope.allows("tenir-runs-growth"));
        assert!(!scope.allows("tenir-runs-"));
        assert!(scope.allows("tenir-models-growth"));
        assert!(!scope.allows("tenir-models-"));
        assert!(!scope.allows("tenir-models"));
        assert!(scope.allows("tenir-services-shop"));
        assert!(!scope.allows("tenir-services-"));
        assert!(!scope.allows("tenir-install"));
        assert!(!scope.allows("ax-system"));
        assert!(!scope.allows("kube-system"));
    }
}
