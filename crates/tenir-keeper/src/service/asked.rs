// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The version that the accepted file of a service asks for.

use tenir_record::Name;
use tenir_record::charter::Charter;
use tenir_record::service::{
    PlacedScenario, ServiceCredential, ServicePhase, ServicePromise, ServiceVersion,
};
use tenir_record::snapshot::WorkloadDir;
use tenir_record::values::{Host, WorkloadRef};

use super::entry::floor;

/// The credentials that a copy of a service gets: those of its team whose host
/// the service may call, with the variable and the key that the charter gives
/// each.
fn credentials_given(charter: &Charter, team: &Name, hosts: &[Host]) -> Vec<ServiceCredential> {
    let names = charter.reach.get(team).map(|r| r.credentials.as_slice());
    let mut given: Vec<ServiceCredential> = names
        .unwrap_or_default()
        .iter()
        .filter_map(|name| {
            let credential = charter.credentials.get(name)?;
            hosts.contains(&credential.host).then_some(())?;
            Some(ServiceCredential {
                name: name.clone(),
                env: credential.env.clone()?,
                key: credential.key.clone(),
            })
        })
        .collect();
    given.sort_by(|a, b| a.name.cmp(&b.name));
    given
}

/// The version that an accepted file asks for, as it comes to the platform:
/// `proving`, with the fewest copies that Tenir runs and the most that the file
/// allows. `Err` says what the file or the charter lacks.
pub fn version_asked(
    charter: &Charter,
    w: &WorkloadRef,
    dir: &WorkloadDir,
) -> Result<ServiceVersion, String> {
    let accepted = &dir.workload;
    let missing = accepted.missing(dir.scenarios.len());
    let parts = accepted.service.as_ref().and_then(|service| {
        let serve = &service.serve;
        Some((
            service,
            accepted.image.clone()?,
            accepted.allocation.as_ref()?,
            serve.ready.clone()?,
            serve.answer_within.clone()?,
        ))
    });
    let (Some((service, image, allocation, ready, answer_within)), true) =
        (parts, missing.is_empty())
    else {
        return Err(format!(
            "{w} is not accepted as a service: it lacks {}",
            missing.join(", ")
        ));
    };
    let scenarios = dir.scenarios.iter();
    let scenarios = scenarios
        .map(|(name, scenario)| {
            let placed = PlacedScenario::of(scenario)
                .ok_or_else(|| format!("scenario {name} of {w} sends no request with a check"))?;
            Ok((name.clone(), placed))
        })
        .collect::<Result<_, String>>()?;
    let mut version = ServiceVersion {
        id: String::new(),
        image,
        port: service.serve.port(),
        ready,
        settings: service.settings.clone(),
        credentials: credentials_given(charter, &w.team, &accepted.reach.hosts),
        hosts: accepted.reach.hosts.clone(),
        architectures: Vec::new(),
        cpu: allocation.cpu.clone(),
        memory: allocation.memory.clone(),
        promise: ServicePromise {
            answer_within,
            pass: accepted.pass,
            scenarios,
        },
        at_least: floor(allocation.at_once),
        at_most: allocation.at_once,
        phase: ServicePhase::Proving,
        anyway: false,
        restart: None,
        stopped: false,
    };
    version.id = version.computed_id();
    Ok(version)
}
