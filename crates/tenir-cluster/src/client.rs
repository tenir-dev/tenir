// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Read-only access to a cluster.
//!
//! [`Reader`] offers reads only: get, list, watch, logs and discovery. Its
//! transport refuses every request that is not a `GET`, so no write leaves it,
//! not even through a method added later.

use std::fmt::Debug;
use std::path::Path;
use std::pin::Pin;
use std::task::{Context, Poll};

use futures::{AsyncBufRead, Stream, TryStreamExt};
use http::{Method, Request};
use k8s_openapi::api::core::v1::Pod;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{APIGroupList, APIResourceList};
use k8s_openapi::apimachinery::pkg::version::Info;
use k8s_openapi::{ClusterResourceScope, NamespaceResourceScope};
use kube::api::{
    ApiResource, DynamicObject, ListParams, LogParams, ObjectList, PartialObjectMeta, WatchEvent,
    WatchParams,
};
use kube::client::ClientBuilder;
use kube::config::{KubeConfigOptions, Kubeconfig, KubeconfigError};
use kube::{Api, Client, Config, Resource};
use serde::de::DeserializeOwned;
use tower::{Layer, Service};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("kubeconfig {path}: {source}")]
    Kubeconfig {
        path: String,
        #[source]
        source: KubeconfigError,
    },
    #[error("not inside a pod: {0}")]
    InCluster(#[from] kube::config::InClusterError),
    #[error("no cluster configuration found: {0}")]
    Infer(#[from] kube::config::InferConfigError),
    #[error(transparent)]
    Kube(#[from] kube::Error),
    #[error("{0} does not exist")]
    Missing(String),
    #[error("the keeper does not write in namespace {0}")]
    OutOfScope(String),
    /// The GitOps engine's application cannot keep the revision the keeper
    /// pins it to, with why.
    #[error("{0}")]
    Unpinned(String),
}

impl Error {
    /// Whether the API server refused the request: the account lacks the
    /// right.
    pub fn refused(&self) -> bool {
        matches!(self, Self::Kube(kube::Error::Api(status)) if status.code == 403)
    }
}

/// A cluster client that can only read.
#[derive(Clone)]
pub struct Reader {
    pub(crate) client: Client,
}

/// Who a client acts as, instead of the kubeconfig's own user, by
/// Kubernetes' impersonation: the suite gives the keeper's code the
/// keeper's own account this way, so that its Role is what it gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActAs {
    pub user: String,
    pub groups: Vec<String>,
}

impl ActAs {
    /// A service account, with the groups Kubernetes gives one.
    pub fn service_account(namespace: &str, name: &str) -> Self {
        Self {
            user: format!("system:serviceaccount:{namespace}:{name}"),
            groups: vec![
                "system:serviceaccounts".into(),
                format!("system:serviceaccounts:{namespace}"),
                "system:authenticated".into(),
            ],
        }
    }

    /// The keeper's own account.
    pub fn keeper() -> Self {
        Self::service_account("tenir-system", "tenir-keeper")
    }

    pub(crate) fn apply(&self, config: &mut Config) {
        config.auth_info.impersonate = Some(self.user.clone());
        config.auth_info.impersonate_groups = Some(self.groups.clone());
    }
}

impl Reader {
    /// The client, which refuses every write too, for readers elsewhere,
    /// such as of a worker pool's log.
    pub fn read_only_client(&self) -> Client {
        self.client.clone()
    }

    /// Reads through the kubeconfig at `path`, with its current context or the one named.
    pub async fn from_kubeconfig(path: &Path, context: Option<&str>) -> Result<Self, Error> {
        Self::from_kubeconfig_as(path, context, None).await
    }

    /// As [`Reader::from_kubeconfig`], acting as `act_as` when given.
    pub async fn from_kubeconfig_as(
        path: &Path,
        context: Option<&str>,
        act_as: Option<&ActAs>,
    ) -> Result<Self, Error> {
        let kubeconfig_error = |source| Error::Kubeconfig {
            path: path.display().to_string(),
            source,
        };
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
        Self::from_config(config)
    }

    /// Reads through the kubeconfig `kubectl` would use, `KUBECONFIG` or
    /// `~/.kube/config`, with its current context or the one named.
    pub async fn from_default_kubeconfig(context: Option<&str>) -> Result<Self, Error> {
        let options = KubeConfigOptions {
            context: context.map(str::to_owned),
            ..KubeConfigOptions::default()
        };
        let config =
            Config::from_kubeconfig(&options)
                .await
                .map_err(|source| Error::Kubeconfig {
                    path: "KUBECONFIG or ~/.kube/config".to_owned(),
                    source,
                })?;
        Self::from_config(config)
    }

    /// Reads as the service account of the pod it runs in.
    pub fn in_cluster() -> Result<Self, Error> {
        Self::from_config(Config::incluster()?)
    }

    /// Reads through the configuration `kubectl` would use: `KUBECONFIG`,
    /// `~/.kube/config`, or the service account of the pod it runs in.
    pub async fn infer() -> Result<Self, Error> {
        Self::from_config(Config::infer().await?)
    }

    fn from_config(config: Config) -> Result<Self, Error> {
        crate::tls();
        let client = ClientBuilder::try_from(config)?
            .with_layer(&ReadOnlyLayer)
            .build();
        Ok(Self { client })
    }

    /// The API server's version.
    pub async fn server_version(&self) -> Result<Info, Error> {
        Ok(self.client.apiserver_version().await?)
    }

    /// The API groups the server serves, with their versions.
    pub async fn api_groups(&self) -> Result<APIGroupList, Error> {
        Ok(self.client.list_api_groups().await?)
    }

    /// The resources one group version serves, such as `certificates.k8s.io/v1beta1`.
    pub async fn api_resources(&self, group_version: &str) -> Result<APIResourceList, Error> {
        Ok(self.client.list_api_group_resources(group_version).await?)
    }

    /// The names and labels of the objects of a kind, without their bodies.
    pub async fn list_metadata<K>(
        &self,
        params: &ListParams,
    ) -> Result<ObjectList<PartialObjectMeta<K>>, Error>
    where
        K: Resource<DynamicType = ()> + Clone + DeserializeOwned + Debug,
    {
        Ok(Api::<K>::all(self.client.clone())
            .list_metadata(params)
            .await?)
    }

    /// A cluster-scoped object, or `None` when it does not exist.
    pub async fn get<K>(&self, name: &str) -> Result<Option<K>, Error>
    where
        K: Resource<Scope = ClusterResourceScope, DynamicType = ()>
            + Clone
            + DeserializeOwned
            + Debug,
    {
        Ok(Api::<K>::all(self.client.clone()).get_opt(name).await?)
    }

    /// An object in a namespace, or `None` when it does not exist.
    pub async fn get_in<K>(&self, namespace: &str, name: &str) -> Result<Option<K>, Error>
    where
        K: Resource<Scope = NamespaceResourceScope, DynamicType = ()>
            + Clone
            + DeserializeOwned
            + Debug,
    {
        Ok(Api::<K>::namespaced(self.client.clone(), namespace)
            .get_opt(name)
            .await?)
    }

    /// The metadata of an object in a namespace, never its body, or `None`
    /// when it does not exist: whether a Secret is there, without its data.
    pub async fn get_metadata_in<K>(
        &self,
        namespace: &str,
        name: &str,
    ) -> Result<Option<PartialObjectMeta<K>>, Error>
    where
        K: Resource<Scope = NamespaceResourceScope, DynamicType = ()>
            + Clone
            + DeserializeOwned
            + Debug,
    {
        Ok(Api::<K>::namespaced(self.client.clone(), namespace)
            .get_metadata_opt(name)
            .await?)
    }

    /// The objects of a kind: all of a cluster-scoped kind, or those in every namespace.
    pub async fn list<K>(&self, params: &ListParams) -> Result<ObjectList<K>, Error>
    where
        K: Resource<DynamicType = ()> + Clone + DeserializeOwned + Debug,
    {
        Ok(Api::<K>::all(self.client.clone()).list(params).await?)
    }

    /// The objects of a kind in one namespace.
    pub async fn list_in<K>(
        &self,
        namespace: &str,
        params: &ListParams,
    ) -> Result<ObjectList<K>, Error>
    where
        K: Resource<Scope = NamespaceResourceScope, DynamicType = ()>
            + Clone
            + DeserializeOwned
            + Debug,
    {
        Ok(Api::<K>::namespaced(self.client.clone(), namespace)
            .list(params)
            .await?)
    }

    /// Changes to the objects of a kind after `version`, cluster-wide or in every namespace.
    pub async fn watch<K>(
        &self,
        params: &WatchParams,
        version: &str,
    ) -> Result<impl Stream<Item = Result<WatchEvent<K>, Error>> + use<K>, Error>
    where
        K: Resource<DynamicType = ()> + Clone + DeserializeOwned + Debug + Send + 'static,
    {
        let events = Api::<K>::all(self.client.clone())
            .watch(params, version)
            .await?;
        Ok(events.map_err(Error::from))
    }

    /// Changes to the objects of a kind in one namespace after `version`.
    pub async fn watch_in<K>(
        &self,
        namespace: &str,
        params: &WatchParams,
        version: &str,
    ) -> Result<impl Stream<Item = Result<WatchEvent<K>, Error>> + use<K>, Error>
    where
        K: Resource<Scope = NamespaceResourceScope, DynamicType = ()>
            + Clone
            + DeserializeOwned
            + Debug
            + Send
            + 'static,
    {
        let events = Api::<K>::namespaced(self.client.clone(), namespace)
            .watch(params, version)
            .await?;
        Ok(events.map_err(Error::from))
    }

    /// The objects of a kind known only at run time, such as a custom resource,
    /// in one namespace or, without one, cluster-wide.
    pub async fn list_dynamic(
        &self,
        resource: &ApiResource,
        namespace: Option<&str>,
        params: &ListParams,
    ) -> Result<ObjectList<DynamicObject>, Error> {
        Ok(self.dynamic(resource, namespace).list(params).await?)
    }

    /// The metadata of every object of a kind known only at run time, on the
    /// whole cluster, never their bodies.
    pub async fn list_metadata_dynamic(
        &self,
        resource: &ApiResource,
        params: &ListParams,
    ) -> Result<ObjectList<PartialObjectMeta<DynamicObject>>, Error> {
        Ok(self.dynamic(resource, None).list_metadata(params).await?)
    }

    /// An object of a kind known only at run time, or `None` when it does not exist.
    pub async fn get_dynamic(
        &self,
        resource: &ApiResource,
        namespace: Option<&str>,
        name: &str,
    ) -> Result<Option<DynamicObject>, Error> {
        Ok(self.dynamic(resource, namespace).get_opt(name).await?)
    }

    fn dynamic(&self, resource: &ApiResource, namespace: Option<&str>) -> Api<DynamicObject> {
        match namespace {
            Some(namespace) => Api::namespaced_with(self.client.clone(), namespace, resource),
            None => Api::all_with(self.client.clone(), resource),
        }
    }

    /// A pod's log as it stands.
    pub async fn logs(
        &self,
        namespace: &str,
        pod: &str,
        params: &LogParams,
    ) -> Result<String, Error> {
        Ok(Api::<Pod>::namespaced(self.client.clone(), namespace)
            .logs(pod, params)
            .await?)
    }

    /// A pod's log as a stream of lines, which follows the log when `params.follow` is set.
    pub async fn log_stream(
        &self,
        namespace: &str,
        pod: &str,
        params: &LogParams,
    ) -> Result<impl AsyncBufRead + use<>, Error> {
        Ok(Api::<Pod>::namespaced(self.client.clone(), namespace)
            .log_stream(pod, params)
            .await?)
    }
}

/// A request that the transport refused because it would not only read.
#[derive(Debug, thiserror::Error)]
#[error("refused {method} {path}: this client only reads")]
pub struct WriteRefused {
    pub method: Method,
    pub path: String,
}

/// A layer that refuses every request that is not a `GET`.
#[derive(Clone, Copy, Debug, Default)]
pub struct ReadOnlyLayer;

impl<S> Layer<S> for ReadOnlyLayer {
    type Service = ReadOnly<S>;

    fn layer(&self, inner: S) -> ReadOnly<S> {
        ReadOnly { inner }
    }
}

/// The service that [`ReadOnlyLayer`] puts in front of the transport.
#[derive(Clone, Debug)]
pub struct ReadOnly<S> {
    inner: S,
}

impl<S, B> Service<Request<B>> for ReadOnly<S>
where
    S: Service<Request<B>>,
    S::Error: Into<BoxError>,
    S::Response: Send + 'static,
    S::Future: Send + 'static,
{
    type Response = S::Response;
    type Error = BoxError;
    type Future = Pin<Box<dyn Future<Output = Result<S::Response, BoxError>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), BoxError>> {
        self.inner.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, request: Request<B>) -> Self::Future {
        if request.method() != Method::GET {
            let refused = WriteRefused {
                method: request.method().clone(),
                path: request.uri().path().to_owned(),
            };
            return Box::pin(std::future::ready(Err(refused.into())));
        }
        let response = self.inner.call(request);
        Box::pin(async move { response.await.map_err(Into::into) })
    }
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn counting_service(
        calls: Arc<AtomicUsize>,
    ) -> impl Service<Request<()>, Response = &'static str, Error = Infallible, Future: Send + 'static>
    {
        tower::service_fn(move |_request: Request<()>| {
            calls.fetch_add(1, Ordering::SeqCst);
            std::future::ready(Ok::<_, Infallible>("passed"))
        })
    }

    fn request(method: Method) -> Request<()> {
        Request::builder()
            .method(method)
            .uri("http://cluster/api/v1/namespaces/default/configmaps")
            .body(())
            .expect("request")
    }

    #[tokio::test]
    async fn transport_passes_get() {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut service = ReadOnlyLayer.layer(counting_service(calls.clone()));
        let response = service
            .call(request(Method::GET))
            .await
            .expect("a GET passes");
        assert_eq!(response, "passed");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn transport_refuses_every_other_method() {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut service = ReadOnlyLayer.layer(counting_service(calls.clone()));
        for method in [
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::HEAD,
            Method::OPTIONS,
        ] {
            let error = service
                .call(request(method.clone()))
                .await
                .expect_err("only a GET passes");
            let refused = error
                .downcast_ref::<WriteRefused>()
                .expect("refused by the read-only layer");
            assert_eq!(refused.method, method);
            assert_eq!(refused.path, "/api/v1/namespaces/default/configmaps");
        }
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "nothing reached the transport"
        );
    }
}
