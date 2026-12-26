// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What `REBUILD.md` says of the models: what they need of the cluster, what
//! comes before the build, and after it the commands that bring back each model
//! that answered its callers, with the files that it runs from.
//!
//! The files of a model are not in the record, and its volume comes back
//! empty. Tenir fetches them with a Job that is in no file, so the notes hold
//! that Job ([`model_fetch::by_hand`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use tenir_record::charter::Charter;
use tenir_record::model::{ModelVersion, PlacedModel};
use tenir_record::platform::Platform;
use tenir_record::{Name, RecordPath};

use super::super::model::{FETCHER, GPU, STARTUP_SECONDS};
use super::super::model_door::{self, models_namespace, version_name};
use super::super::model_fetch::{self, FETCH_DEADLINE_SECONDS, fetch_name, keys_needed};
use super::super::{RenderError, door};
use super::{apply, parameter};
use crate::Index;
use crate::needs::{CERT_MANAGER, KSERVE, MODEL_DOOR, PROMETHEUS};

/// The platform's models, for the notes of its rebuild.
pub(super) struct Models<'a> {
    pub cluster: &'a Name,
    pub platform: &'a Platform,
    pub charter: &'a Charter,
    pub packs: &'a Index,
    pub files: &'a BTreeMap<RecordPath, Vec<u8>>,
}

/// What a component's pods wait for that is in no file of its own: the door in
/// front of models mounts its routes, which follow the models.
pub(super) fn waited_for(
    pack: &str,
    cluster: &Name,
    files: &BTreeMap<RecordPath, Vec<u8>>,
) -> Vec<String> {
    match pack {
        MODEL_DOOR => under(files, &format!("platform/{cluster}/models/door/")),
        _ => Vec::new(),
    }
}

/// The record's files whose path begins with `prefix`.
fn under(files: &BTreeMap<RecordPath, Vec<u8>>, prefix: &str) -> Vec<String> {
    let paths = files.keys().map(ToString::to_string);
    paths.filter(|path| path.starts_with(prefix)).collect()
}

/// `1 for a and 2 for b`, or of a single one alone its name.
fn shared(among: &BTreeMap<String, u32>) -> String {
    match among.iter().collect::<Vec<_>>().as_slice() {
        [(one, _)] => (*one).clone(),
        several => {
            let each = several
                .iter()
                .map(|(name, count)| format!("{count} {name}"));
            crate::requirements::listed_parts(&each.collect::<Vec<_>>())
        }
    }
}

impl Models<'_> {
    /// The versions that answer callers, which come back. One that is tried
    /// would hold its GPUs with nobody there to prove it.
    fn answering(&self) -> impl Iterator<Item = (&PlacedModel, &ModelVersion)> {
        let models = self.platform.models.iter();
        models.flat_map(|model| {
            let versions = model.versions.iter();
            let answers = |v: &&ModelVersion| model.runs(v) && !v.phase.on_trial();
            versions.filter(answers).map(move |v| (model, v))
        })
    }

    fn has(&self, pack: &str) -> bool {
        let mut components = self.platform.components.iter();
        components.any(|c| c.pack.as_str() == pack)
    }

    fn teams(&self) -> BTreeSet<&Name> {
        self.platform.models.iter().map(|m| &m.team).collect()
    }

    fn parameter(&self, pack: &str, name: &str) -> Option<String> {
        let mut components = self.platform.components.iter();
        let component = components.find(|c| c.pack.as_str() == pack)?;
        parameter(component, self.packs.get(pack)?, name).filter(|value| !value.is_empty())
    }

    /// What the cluster needs for them, a line each: what the platform had from
    /// somebody else is in no file of the record.
    pub(super) fn needs(&self) -> String {
        let mut out = String::new();
        for (pack, called) in [(CERT_MANAGER, "cert-manager"), (KSERVE, "KServe")] {
            if let Some(pack) = self.packs.get(pack).filter(|_| !self.has(pack)) {
                let _ = writeln!(
                    out,
                    "- {called} {} is there. The platform used the cluster's own, so this repository does not hold it.",
                    pack.pin.version()
                );
            }
        }
        if let Some(kinds) = self.parameter(KSERVE, "crdsInCluster") {
            let _ = writeln!(
                out,
                "- The kinds {} are there. They came with the last cluster, so this repository does not hold them.",
                kinds
                    .split(',')
                    .map(|kind| format!("`{}`", kind.trim()))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        let mut gpus: BTreeMap<&Name, BTreeMap<String, u32>> = BTreeMap::new();
        let mut volumes = BTreeMap::new();
        for (model, version) in self.answering() {
            let of = gpus.entry(&version.gpu.kind).or_default();
            *of.entry(format!("for {}", model.workload())).or_insert(0) +=
                version.gpu.count * version.replicas;
            if self.charter.fetches(&version.source)
                && let Some(size) = &model.volume_size
            {
                volumes.insert(model.workload(), size);
            }
        }
        for (kind, among) in &gpus {
            let labels = self.charter.gpus.get(*kind).map(|gpu| &gpu.nodes);
            let labels = labels.into_iter().flatten();
            let labels: Vec<String> = labels.map(|(k, v)| format!("`{k}={v}`")).collect();
            let _ = writeln!(
                out,
                "- Nodes with the labels {} have {} GPUs (`{GPU}`) to spare: {}.",
                labels.join(" and "),
                among.values().sum::<u32>(),
                shared(among)
            );
        }
        if let Some(class) = self
            .charter
            .checkpoint_class()
            .filter(|_| !volumes.is_empty())
        {
            let volumes = volumes.iter();
            let volumes: Vec<String> = volumes
                .map(|(of, size)| format!("{size} for {of}"))
                .collect();
            let _ = writeln!(
                out,
                "- The storage class `{}` makes volumes that several nodes write to (ReadWriteMany): {}.",
                class.as_str(),
                crate::requirements::listed_parts(&volumes)
            );
        }
        if let Some(at) = self.charter.must_reuse.prometheus.as_ref()
            && !self.has(PROMETHEUS)
        {
            let _ = writeln!(
                out,
                "- Prometheus answers at `{at}`, as the charter says. The models serve without it, and nothing measures them."
            );
        }
        if self.has(MODEL_DOOR) {
            let issuer = self.parameter(MODEL_DOOR, door::ISSUER_PARAMETER);
            let issuer = issuer.unwrap_or_else(|| door::DEFAULT_ISSUER.to_owned());
            let door = self.packs.get(MODEL_DOOR).zip(self.component(MODEL_DOOR));
            let door =
                door.map_or_else(String::new, |(pack, name)| pack.folder(self.cluster, name));
            let _ = writeln!(
                out,
                "- The API server's `issuer` is `{issuer}`: `kubectl get --raw /.well-known/openid-configuration` shows it. The door in front of the models refuses every caller whose token has another one. A new cluster of a cloud often has another. Then first run `sed -i.old 's|{issuer}|<the new issuer>|g' {door}config.yaml {door}door.yaml`, and commit both files, or Argo CD puts the old issuer back."
            );
        }
        out
    }

    fn component(&self, pack: &str) -> Option<&Name> {
        let mut components = self.platform.components.iter();
        Some(&components.find(|c| c.pack.as_str() == pack)?.name)
    }

    /// The Secrets that people make, each with what it is for, and the commands
    /// that make them.
    fn secrets(&self) -> (Vec<String>, Vec<String>) {
        let (mut says, mut commands) = (Vec::new(), Vec::new());
        let registry = self.charter.registry();
        if let Some(secret) = registry.as_ref().and_then(|r| r.pull_secret()) {
            says.push(format!(
                "`{secret}` pulls Tenir's own image, which the door and the fetches run."
            ));
            let door = self
                .has(MODEL_DOOR)
                .then(|| model_door::NAMESPACE.to_owned());
            let teams = self.teams().into_iter().map(models_namespace);
            for namespace in door.into_iter().chain(teams) {
                commands.push(format!(
                    "kubectl -n {namespace} create secret generic {secret} --type=kubernetes.io/dockerconfigjson --from-file=.dockerconfigjson=<your Docker configuration>"
                ));
            }
        }
        let secret = self.charter.checkpoints.as_ref();
        if let Some(secret) = secret.and_then(|c| c.read_secret.as_ref()) {
            let mut keys: BTreeMap<&Name, BTreeSet<&str>> = BTreeMap::new();
            let fetched = self.answering().filter(|(_, v)| !v.source.is_a_volume());
            for (model, version) in fetched {
                let of = keys.entry(&model.team).or_default();
                of.extend(keys_needed(&version.source));
            }
            if !keys.is_empty() {
                says.push(if self.charter.checkpoint_class().is_some() {
                    format!("`{secret}` reads the models' files. Leave it out if none of them asks for a sign-in.")
                } else {
                    format!("`{secret}` reads the models' files. No server starts without it.")
                });
            }
            for (team, keys) in keys {
                let keys = keys
                    .iter()
                    .map(|key| format!(" --from-literal={key}=<its value>"));
                commands.push(format!(
                    "kubectl -n {} create secret generic {secret}{}",
                    models_namespace(team),
                    keys.collect::<String>()
                ));
            }
        }
        (says, commands)
    }

    /// Whether the notes ask people for a Secret of the models.
    pub(super) fn asks(&self) -> bool {
        !self.secrets().1.is_empty()
    }

    /// What comes before the build, since parts of it wait for that: the
    /// namespaces that models are in, and what the record does not hold.
    pub(super) fn first(&self) -> String {
        let mut out = String::from(
            "\n## Before the build\n\nThe models' namespaces come first. Parts of the build act in them, and would wait for them.\n\n```sh\n",
        );
        let door = self.packs.get(MODEL_DOOR).zip(self.component(MODEL_DOOR));
        let mut namespaces: Vec<String> = door
            .map(|(pack, name)| format!("{}namespace.yaml", pack.folder(self.cluster, name)))
            .into_iter()
            .collect();
        let (cluster, teams) = (self.cluster, self.teams());
        namespaces.extend(teams.into_iter().map(|team| {
            format!(
                "platform/{cluster}/system/{}/models.yaml",
                models_namespace(team)
            )
        }));
        let there = under(self.files, &format!("platform/{cluster}/"));
        for path in namespaces.iter().filter(|path| there.contains(path)) {
            out.push_str(&apply(path));
        }
        out.push_str("```\n");
        let (says, commands) = self.secrets();
        if !commands.is_empty() {
            out.push_str("\nThen the Secrets, which this repository never holds. Put in your own values:\n\n");
            for line in says {
                let _ = writeln!(out, "- {line}");
            }
            let _ = write!(out, "\n```sh\n{}\n```\n", commands.join("\n"));
        }
        let own: BTreeSet<String> = self
            .answering()
            .filter_map(|(model, version)| {
                let claim = version.source.claim()?;
                let namespace = models_namespace(&model.team);
                Some(format!(
                    "- `{claim}` in `{namespace}`: {} reads its files there, from `{}`.",
                    model.workload(),
                    version.source
                ))
            })
            .collect();
        if !own.is_empty() {
            out.push_str("\nThen the volume claims that your teams made themselves, with their files. Nothing here brings them back:\n\n");
            for line in own {
                let _ = writeln!(out, "{line}");
            }
        }
        out
    }

    /// The commands that fill the volume of `model` with the files of
    /// `version`, or nothing where no Job does.
    fn fetch(&self, model: &PlacedModel, version: &ModelVersion) -> Result<Option<String>, String> {
        let image = door::tenir_image(self.platform, self.packs);
        let job = model_fetch::by_hand(model, version, self.charter, &image)?;
        let Some((job, name)) = job.zip(fetch_name(model, version)) else {
            return Ok(None);
        };
        // A person's shell reads it.
        let job = job.to_string().replace('\'', r"'\''");
        let of = format!("kubectl -n {}", models_namespace(&model.team));
        // It ends when the Job does, whichever way.
        Ok(Some(format!(
            "printf '%s' '{job}' | kubectl apply --server-side --force-conflicts -f -\n\
             until {of} get job {name} -o jsonpath='{{.status.conditions[*].type}}' | grep -qE 'Complete|Fail'; do sleep 10; done; {of} logs job/{name} --tail=1; {of} wait --for=condition=Complete --timeout=1m job/{name}\n"
        )))
    }

    /// The commands that bring back the models, once what they run on is there.
    pub(super) fn build(&self) -> Result<String, Vec<RenderError>> {
        let mut errors = Vec::new();
        let mut out = String::from("\n## Models\n\n");
        let answering: Vec<_> = self.answering().collect();
        let mut fetched = false;
        let mut around: BTreeSet<&Name> = BTreeSet::new();
        let mut models = String::new();
        for model in &self.platform.models {
            let of_it = || answering.iter().filter(|(m, _)| std::ptr::eq(*m, model));
            if of_it().next().is_none() {
                continue;
            }
            let _ = write!(models, "\n### {}\n\n```sh\n", model.workload());
            let folder = format!(
                "platform/{}/models/{}/{}/",
                self.cluster, model.team, model.name
            );
            let volume = format!("{folder}checkpoints.yaml");
            let files = under(self.files, &folder);
            if files.contains(&volume) {
                // The account of the Job, and what its pods may reach.
                if around.insert(&model.team) {
                    let namespace = models_namespace(&model.team);
                    models.push_str(&apply(&format!(
                        "platform/{}/system/{namespace}/fetch.yaml",
                        self.cluster
                    )));
                }
                models.push_str(&apply(&volume));
            }
            let mut fetches = BTreeSet::new();
            for (_, version) in of_it() {
                match self.fetch(model, version) {
                    Ok(Some(commands)) => {
                        fetched = true;
                        // Two versions can run from the same files.
                        if fetches.insert(commands.clone()) {
                            models.push_str(&commands);
                        }
                    }
                    Ok(None) => {}
                    Err(why) => errors.push(RenderError::new(
                        format!("platform/{}/platform.yaml: models", self.cluster),
                        why,
                    )),
                }
            }
            let left_out = |path: &String| {
                let file = &path[folder.len()..];
                let mut versions = model.versions.iter();
                versions.any(|v| {
                    file.starts_with(&format!("{}-", v.id)) && !of_it().any(|(_, a)| a.id == v.id)
                })
            };
            for path in files.iter().filter(|p| **p != volume && !left_out(p)) {
                models.push_str(&apply(path));
            }
            for (_, version) in of_it() {
                let name = version_name(model, version);
                let router = model_door::router_service(model, version);
                // It is read into the GPU within an hour, once its image is on
                // the node. Without a volume its pod fetches the files first.
                let own = !version.source.is_a_volume() && !self.charter.fetches(&version.source);
                let hours = u64::from(STARTUP_SECONDS) / 3_600
                    + 1
                    + if own {
                        FETCH_DEADLINE_SECONDS / 3_600
                    } else {
                        0
                    };
                for (deployment, within) in [
                    (format!("{name}-kserve"), format!("{hours}h")),
                    (router, "15m".into()),
                ] {
                    let of = format!("kubectl -n {}", models_namespace(&model.team));
                    let _ = writeln!(
                        models,
                        "{of} wait --for=create --timeout=15m deployment/{deployment} && {of} wait --for=jsonpath='{{.status.readyReplicas}}' --timeout={within} deployment/{deployment}"
                    );
                }
            }
            models.push_str("```\n");
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        if answering.is_empty() {
            out.push_str("No model answered its callers yet, so none comes back here.\n");
        } else {
            out.push_str(if fetched {
                "The files of each model first, which can take hours, and then its server, so that no GPU waits for a download. Nobody is answered before the server has read them.\n\nIf a fetch ends in an error, the line before it says why. Mend that, delete the Job (`kubectl -n <namespace> delete job <name>`) and start it again with the same command: it goes on from what is there.\n"
            } else {
                "Nobody is answered before a model's server has read its files.\n"
            });
            if answering
                .iter()
                .any(|(_, v)| !v.source.is_a_volume() && !self.charter.fetches(&v.source))
            {
                let _ = write!(
                    out,
                    "\nEach copy fetches its own files first, in its container `{FETCHER}`, which can take hours.\n"
                );
            }
            out.push_str(&models);
            out.push_str(&self.callers());
        }
        out.push_str(&self.left_out());
        Ok(out)
    }

    /// Where the models that came back answer, and what their callers do.
    fn callers(&self) -> String {
        let mut out = String::from(
            "\n### Their callers\n\nThe models answer the callers that they had, at the addresses that they had:\n\n",
        );
        let answers = self.platform.models.iter();
        for model in answers.filter(|m| self.answering().any(|(of, _)| std::ptr::eq(of, *m))) {
            let callers: Vec<String> = model.callers.iter().map(ToString::to_string).collect();
            let _ = writeln!(
                out,
                "- `{}`: {}",
                model_door::address(&model.workload()),
                callers.join(", ")
            );
        }
        if self.has(MODEL_DOOR) {
            let _ = write!(
                out,
                "\nThe door's certificate has a new authority. Give each pod that calls it this one in place of the old one:\n\n```sh\nkubectl -n {} get configmap {} -o jsonpath='{{.data.ca\\.crt}}'\n```\n",
                model_door::NAMESPACE,
                model_door::CA_CONFIG_MAP
            );
        }
        out.push_str("\nTenir, once it runs here again, goes on with these models as they are, and proves none of them anew.\n");
        out
    }

    /// What of the models does not come back here.
    fn left_out(&self) -> String {
        let tried: Vec<String> = self
            .platform
            .models
            .iter()
            .filter_map(|model| {
                let mut versions = model.versions.iter();
                if !model.answers() {
                    return Some(model.workload().to_string());
                }
                let tried = versions.find(|v| v.phase.on_trial())?;
                Some(format!("version {} of {}", tried.id, model.workload()))
            })
            .collect();
        if tried.is_empty() {
            return String::new();
        }
        format!(
            "\nLeft out, since nobody is let in to it yet: {}. Tenir goes on with it once it runs here again.\n",
            crate::requirements::listed_parts(&tried)
        )
    }
}
