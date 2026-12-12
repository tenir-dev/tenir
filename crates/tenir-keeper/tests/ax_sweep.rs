// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The tasks that killed runs leave go: a workload without a run Job that
//! lives has its run tasks deleted, and nothing else of AX is touched.

use std::sync::Mutex;

use tenir_ax::{AxApi, Error, Gateway, Task, TaskRef, TaskStatus, Workspace};
use tenir_keeper::ax_sync::sweep;
use tenir_record::values::WorkloadRef;

/// AX with tasks, by atespace and name.
struct Tasks(Mutex<Vec<(String, String)>>);

impl AxApi for Tasks {
    async fn ensure_gateway(&self, _: &Gateway) -> Result<(), Error> {
        Ok(())
    }
    async fn gateway(&self, _: &str, _: &str) -> Result<Option<Gateway>, Error> {
        Ok(None)
    }
    async fn list_gateways(&self, _: &str) -> Result<Vec<String>, Error> {
        Ok(Vec::new())
    }
    async fn list_workspaces(&self, _: &str) -> Result<Vec<String>, Error> {
        Ok(Vec::new())
    }
    async fn ensure_workspace(&self, _: &Workspace) -> Result<(), Error> {
        Ok(())
    }
    async fn create_task(&self, task: &Task) -> Result<TaskRef, Error> {
        Ok(TaskRef {
            atespace: task.atespace.clone(),
            name: task.name.clone(),
        })
    }
    async fn resume_task(&self, _: &TaskRef) -> Result<(), Error> {
        Ok(())
    }
    async fn task(&self, _: &TaskRef) -> Result<TaskStatus, Error> {
        Err(Error::Unavailable("not here".into()))
    }
    async fn list_tasks(&self, atespace: &str) -> Result<Vec<String>, Error> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|(a, _)| a == atespace)
            .map(|(_, n)| n.clone())
            .collect())
    }
    async fn delete_task(&self, task: &TaskRef) -> Result<(), Error> {
        self.0
            .lock()
            .unwrap()
            .retain(|(a, n)| !(a == &task.atespace && n == &task.name));
        Ok(())
    }
    async fn delete_workspace(&self, _: &str, _: &str) -> Result<(), Error> {
        Ok(())
    }
    async fn delete_gateway(&self, _: &str, _: &str) -> Result<(), Error> {
        Ok(())
    }
}

#[tokio::test]
async fn a_killed_run_s_task_goes_and_nothing_else() {
    let ax = Tasks(Mutex::new(
        [
            ("growth", "release-notes-20261121t070003-7f3a"),
            ("growth", "release-notes--20261121t080003-7f3b"),
            ("growth", "release-notes-sab12cd-20261121t070003-7f3a"),
            ("growth", "release-notes-sab12cd--20261121t080003-7f3b"),
            ("growth", "triage-20261121t070003-0001"),
            ("growth", "release-notes"),
            ("claims", "release-notes-20261121t070003-0002"),
        ]
        .map(|(a, n)| (a.to_owned(), n.to_owned()))
        .into(),
    ));
    let idle = [WorkloadRef::parse("growth/release-notes").unwrap()];
    let swept = sweep(&ax, &idle).await;
    assert_eq!(
        swept.deleted,
        [
            "task growth/release-notes-20261121t070003-7f3a",
            "task growth/release-notes--20261121t080003-7f3b",
        ],
        "a run's task under the old name and under the new one"
    );
    let left: Vec<String> =
        ax.0.lock()
            .unwrap()
            .iter()
            .map(|(a, n)| format!("{a}/{n}"))
            .collect();
    assert_eq!(
        left,
        [
            "growth/release-notes-sab12cd-20261121t070003-7f3a",
            "growth/release-notes-sab12cd--20261121t080003-7f3b",
            "growth/triage-20261121t070003-0001",
            "growth/release-notes",
            "claims/release-notes-20261121t070003-0002",
        ],
        "a scenario's task, another workload's, and another team's stay"
    );
}
