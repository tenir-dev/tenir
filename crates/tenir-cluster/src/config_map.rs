// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the keeper writes down in a ConfigMap of its own, to read it again
//! when what it was read from is gone.

use std::collections::BTreeMap;

use k8s_openapi::api::core::v1::ConfigMap;
use kube::api::{Api, Patch, PatchParams};

use crate::Error;
use crate::writer::Writer;

/// Whose the fields are: a key that is in `data` no more goes.
const FIELD_MANAGER: &str = "tenir-keeper";

impl Writer {
    /// Has the ConfigMap `name` hold `data` and nothing else.
    pub async fn write_config_map(
        &self,
        namespace: &str,
        name: &str,
        data: &BTreeMap<String, String>,
    ) -> Result<(), Error> {
        self.check(namespace)?;
        let maps: Api<ConfigMap> = Api::namespaced(self.client.clone(), namespace);
        let map = serde_json::json!({
            "apiVersion": "v1",
            "kind": "ConfigMap",
            "metadata": {
                "name": name,
                "labels": { "app.kubernetes.io/managed-by": "tenir" },
            },
            "data": data,
        });
        let own = PatchParams::apply(FIELD_MANAGER).force();
        maps.patch(name, &own, &Patch::Apply(&map)).await?;
        Ok(())
    }
}
