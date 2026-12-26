// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the plan wants for services. A cluster of services alone gets Argo CD
//! and Tenir, and nothing that agents or models run on. Argo CD on a cluster
//! that Tenir runs already gets the project and the application of services by a
//! change of its settings, once the charter allows services, and until it no
//! longer does and none is placed.

use std::path::Path;

use tenir_keeper::plan::{Inputs, Plan, Settings, plan};
use tenir_packs::Index;
use tenir_record::charter::{MayRun, WorkloadType};
use tenir_record::platform::Parameter;
use tenir_record::{ChangeClass, Name, Snapshot, UndoKind};

fn lab() -> Name {
    Name::new("lab").unwrap()
}

fn tree(name: &str) -> Snapshot {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees");
    let (snapshot, errors) = Snapshot::from_dir(&root.join(name)).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    snapshot
}

/// A platform of tasks alone, built, with Argo CD as Tenir installed it before
/// it knew services.
fn built() -> Snapshot {
    let mut record = tree("building");
    let platform = record.platforms.get_mut(&lab()).unwrap();
    platform.build = None;
    record
}

fn allow(record: &mut Snapshot) {
    let charter = record.charters.get_mut(&lab()).unwrap();
    charter.may_run.push(MayRun {
        kind: WorkloadType::Service,
        sandbox: WorkloadType::Service.sandbox(),
    });
}

fn place(record: &mut Snapshot) {
    let services = tree("services-serving").platforms[&lab()].services.clone();
    record.platforms.get_mut(&lab()).unwrap().services = services;
}

fn planned(record: &Snapshot) -> Plan {
    let inputs = Inputs {
        keeper_image: String::new(),
        keeper_identity: "spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper".into(),
        record_repository: "https://github.com/acme/record.git".into(),
        default_storage_class: Some("standard".into()),
        gitops_present: false,
        today: None,
        also: vec!["tenir".into()],
        registry_endpoints: Vec::new(),
        registry_read: false,
        issuer: Default::default(),
        for_models: None,
    };
    plan(record, &lab(), &Index::builtin().unwrap(), &inputs)
}

fn settings(record: &Snapshot) -> Option<Settings> {
    let mut settings = planned(record).settings;
    assert!(settings.len() <= 1, "{settings:#?}");
    settings.pop()
}

/// The record once the change is merged.
fn merged(mut record: Snapshot, change: Settings) -> Snapshot {
    let platform = record.platforms.get_mut(&lab()).unwrap();
    for component in &mut platform.components {
        if component.name == change.component.name {
            *component = change.component.clone();
        }
    }
    record
}

#[test]
fn argo_cd_gets_the_application_of_services_by_one_change_and_keeps_it() {
    // The platform is as before for a charter that allows none.
    assert_eq!(settings(&built()), None);

    let mut record = built();
    allow(&mut record);
    if tenir_charter::services::SERVED {
        assert!(settings(&record).is_some());
    } else {
        // A build that runs no service brings nothing for them.
        assert_eq!(settings(&record), None);
    }

    place(&mut record);
    let change = settings(&record).expect("a change of Argo CD's settings");
    assert_eq!(change.component.name.as_str(), "argo-cd");
    let [services] = change.changes.as_slice() else {
        panic!("{:#?}", change.changes);
    };
    assert_eq!(services.parameter, "services");
    assert_eq!(services.to, Some(Parameter::Flag(true)));
    assert_eq!(
        (services.class, services.undo),
        (ChangeClass::PlatformPatch, UndoKind::Revert)
    );
    let steps: Vec<&str> = change.steps.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(steps, ["applications"]);
    assert!(!change.restarts && !change.pauses);
    let said = planned(&record).summary.join("\n");
    assert!(
        said.contains("`tenir-services`") && !said.contains("worker pool"),
        "{said}"
    );

    let mut record = merged(record, change);
    assert_eq!(settings(&record), None, "one change, and no other");
    // While one is placed it stays, whatever the charter says by then.
    let charter = record.charters.get_mut(&lab()).unwrap();
    charter.may_run.retain(|m| m.kind != WorkloadType::Service);
    assert_eq!(settings(&record), None);
    record.platforms.get_mut(&lab()).unwrap().services.clear();
    let back = settings(&record).expect("a change that takes it back");
    assert_eq!(back.changes[0].to, None);
    assert_eq!(settings(&merged(record, back)), None);
}

fn components(plan: &Plan) -> Vec<&str> {
    let all = plan.components.iter();
    all.map(|p| p.component.name.as_str()).collect()
}

/// Of the two, the first build of an empty cluster brings both, and nothing
/// more is wanted once they are there, before the service is placed and after.
#[test]
fn a_cluster_of_services_alone_wants_argo_cd_and_tenir() {
    let mut record = tree("services-serving");
    let services = std::mem::take(&mut record.platforms.get_mut(&lab()).unwrap().services);
    let first = planned(&record);
    assert_eq!(components(&first), ["argo-cd", "tenir"]);
    assert!(first.blocked.is_empty(), "{:#?}", first.blocked);

    let platform = record.platforms.get_mut(&lab()).unwrap();
    platform.components = first.components.into_iter().map(|p| p.component).collect();
    let nothing = |record: &Snapshot| {
        let plan = planned(record);
        assert_eq!(components(&plan), [""; 0]);
        assert!(plan.blocked.is_empty(), "{:#?}", plan.blocked);
    };
    nothing(&record);
    record.platforms.get_mut(&lab()).unwrap().services = services;
    nothing(&record);
    // Retired, and still there: what applies it and checks it stays too.
    record.workloads.clear();
    nothing(&record);
}
