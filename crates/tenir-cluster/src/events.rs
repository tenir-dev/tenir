// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Kubernetes Events (`core/v1`), as a team's session driver writes them in
//! its own namespace (design section 8: the keeping counts crashes,
//! refusals and saves from them). Each write names its namespace and is
//! refused before it is sent when the writer's scope does not hold it, as
//! every other write of [`Writer`]. The keeper writes none.
//!
//! The Role these need: `events` in the core group, `create` and `patch`,
//! in the writer's own namespace.

use k8s_openapi::api::core::v1::Event;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use kube::api::{Api, Patch, PatchParams, PostParams};

use crate::Error;
use crate::writer::Writer;

/// What a patch of an Event came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Patched {
    Done,
    /// The Event is gone: the API server deletes Events after their time
    /// to live (an hour by default), so a series that goes on is written as
    /// a new one.
    Gone,
}

impl Writer {
    /// Creates `event` in `namespace`.
    pub async fn create_event(&self, namespace: &str, event: &Event) -> Result<(), Error> {
        self.check(namespace)?;
        let events: Api<Event> = Api::namespaced(self.client.clone(), namespace);
        events.create(&PostParams::default(), event).await?;
        Ok(())
    }

    /// Sets an Event's count, last time and message, as a repeat of it
    /// does: one merge patch.
    pub async fn patch_event(
        &self,
        namespace: &str,
        name: &str,
        count: i32,
        last: Time,
        message: &str,
    ) -> Result<Patched, Error> {
        self.check(namespace)?;
        let events: Api<Event> = Api::namespaced(self.client.clone(), namespace);
        let patch = serde_json::json!({
            "count": count,
            "lastTimestamp": last,
            "message": message,
        });
        match events
            .patch(name, &PatchParams::default(), &Patch::Merge(&patch))
            .await
        {
            Ok(_) => Ok(Patched::Done),
            Err(kube::Error::Api(status)) if status.code == 404 => Ok(Patched::Gone),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::Scope;

    async fn writer(server: &MockServer, scope: Scope) -> Writer {
        let kubeconfig: kube::config::Kubeconfig = serde_json::from_value(serde_json::json!({
            "apiVersion": "v1", "kind": "Config",
            "clusters": [{ "name": "fake", "cluster": { "server": server.uri() } }],
            "contexts": [{ "name": "fake", "context": { "cluster": "fake", "user": "driver" } }],
            "users": [{ "name": "driver", "user": { "token": "fake-token" } }],
            "current-context": "fake",
        }))
        .unwrap();
        let config = kube::Config::from_custom_kubeconfig(
            kubeconfig,
            &kube::config::KubeConfigOptions::default(),
        )
        .await
        .unwrap();
        crate::tls();
        Writer::from_client(kube::Client::try_from(config).unwrap(), scope)
    }

    fn event(name: &str) -> Event {
        Event {
            metadata: ObjectMeta {
                name: Some(name.into()),
                ..ObjectMeta::default()
            },
            reason: Some("Saved".into()),
            ..Event::default()
        }
    }

    #[tokio::test]
    async fn events_are_written_in_the_writer_s_scope_alone() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/namespaces/tenir-runs-growth/events"))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "apiVersion": "v1", "kind": "Event",
                "metadata": { "name": "notes.1" },
                "involvedObject": {},
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/api/v1/namespaces/tenir-runs-growth/events/notes.1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "apiVersion": "v1", "kind": "Event",
                "metadata": { "name": "notes.1" },
                "involvedObject": {},
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/api/v1/namespaces/tenir-runs-growth/events/gone.1"))
            .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
                "apiVersion": "v1", "kind": "Status", "status": "Failure",
                "reason": "NotFound", "code": 404, "message": "events \"gone.1\" not found",
            })))
            .mount(&server)
            .await;
        let w = writer(
            &server,
            Scope::new(vec!["tenir-runs-growth".into()], Vec::new()),
        )
        .await;
        w.create_event("tenir-runs-growth", &event("notes.1"))
            .await
            .unwrap();
        let last = Time(k8s_openapi::jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(
            w.patch_event("tenir-runs-growth", "notes.1", 3, last.clone(), "again")
                .await
                .unwrap(),
            Patched::Done
        );
        assert_eq!(
            w.patch_event("tenir-runs-growth", "gone.1", 2, last.clone(), "again")
                .await
                .unwrap(),
            Patched::Gone
        );
        // Elsewhere: refused before anything is sent.
        let before = server.received_requests().await.unwrap().len();
        for elsewhere in ["tenir-system", "tenir-runs-support"] {
            assert!(matches!(
                w.create_event(elsewhere, &event("x")).await,
                Err(Error::OutOfScope(_))
            ));
            assert!(matches!(
                w.patch_event(elsewhere, "x", 2, last.clone(), "m").await,
                Err(Error::OutOfScope(_))
            ));
        }
        assert_eq!(server.received_requests().await.unwrap().len(), before);
        let patch = server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.method.as_str() == "PATCH")
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&patch.body).unwrap();
        assert_eq!(body["count"], 3);
        assert_eq!(body["message"], "again");
        assert_eq!(
            patch.headers.get("content-type").unwrap(),
            "application/merge-patch+json"
        );
    }
}
