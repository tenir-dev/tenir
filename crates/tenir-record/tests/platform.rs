// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

mod common;

use tenir_record::Platform;
use tenir_record::platform::Parameter;

#[test]
fn platform_files_load_and_fail_as_expected() {
    let loaded = common::assert_all_load::<Platform>("platforms/valid");
    common::assert_all_fail_as_expected::<Platform>("platforms/invalid");

    let built = &loaded
        .iter()
        .find(|(path, _)| path.ends_with("built.yaml"))
        .unwrap()
        .1;
    let substrate = built.component("agent-substrate").unwrap();
    assert_eq!(substrate.version, "v1.0.1");
    assert_eq!(
        substrate.parameters["credentialProvider"],
        Parameter::Flag(true)
    );
    assert_eq!(
        built.component("worker-pool").unwrap().parameters["replicas"],
        Parameter::Number(4)
    );
    assert!(built.component("ax").unwrap().pin.is_some());

    let upgrading = &loaded
        .iter()
        .find(|(path, _)| path.ends_with("upgrading.yaml"))
        .unwrap()
        .1;
    let change = upgrading.component("ax").unwrap().change.as_ref().unwrap();
    assert_eq!(
        (change.target.as_deref(), change.step.as_str()),
        (Some("1a2b3c4d5e6f"), "wrap-images")
    );

    // A platform of 0.6.2 has no build; one under way names its entry and
    // where it began.
    assert!(built.build.is_none() && upgrading.build.is_none());
    let building = &loaded
        .iter()
        .find(|(path, _)| path.ends_with("building.yaml"))
        .unwrap()
        .1;
    let build = building.build.as_ref().unwrap();
    assert_eq!(
        (build.entry.as_str(), build.from.as_str()),
        (
            "build-lab-0-1-0",
            "06da3b73fc9aacf144a061f1c9beb110949f1814"
        )
    );
    assert!(building.components.iter().all(|c| c.change.is_none()));
}
