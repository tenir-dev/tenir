// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! How a model's files get into their volume: the Job that the keeper starts
//! for it, and what the record holds around that Job, rendered from
//! `fixtures/packs/models`. The rules of the guard on the keeper's right are
//! evaluated here, on the Job and on what is not that Job. Nothing here has
//! run on a cluster.

use std::path::Path;

use k8s_openapi::api::admissionregistration::v1::{
    ValidatingAdmissionPolicy, ValidatingAdmissionPolicyBinding,
};
use k8s_openapi::api::core::v1::ServiceAccount;
use k8s_openapi::api::networking::v1::NetworkPolicy;
use k8s_openapi::api::rbac::v1::{Role, RoleBinding};
use serde_json::{Value, json};
use tenir_packs::Index;
use tenir_packs::render::model_fetch::{self, Fetch};
use tenir_packs::render::{ArgoCd, Generated, RenderError, door, model, model_door, render};
use tenir_record::model::ModelPhase;
use tenir_record::values::{ModelSource, Quantity, StorageClassName};
use tenir_record::{Charter, Name, Platform, Snapshot};

const NAMESPACE: &str = "tenir-models-support";
const GUARD: &str = "tenir-keeper-fetch-support";
const FETCH: &str = "platform/lab/system/tenir-models-support/fetch.yaml";
const RIGHT: &str = "platform/lab/system/tenir-models-support/keeper-fetch.yaml";

fn lab() -> Name {
    Name::new("lab").unwrap()
}

/// The record of the fixture, changed by `edit`. A model whose files are no
/// longer fetched has no size of a volume, as the keeper would leave it.
fn record(edit: impl Fn(&mut Platform, &mut Charter)) -> Snapshot {
    as_written(|platform, charter| {
        edit(platform, charter);
        for model in &mut platform.models {
            if charter.volume_size(&model.versions).is_none() {
                model.volume_size = None;
            }
        }
    })
}

/// The record of the fixture, changed by `edit` and by nothing else.
fn as_written(edit: impl Fn(&mut Platform, &mut Charter)) -> Snapshot {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/packs/models");
    let (mut record, errors) = Snapshot::from_dir(&root).expect("readable");
    assert!(errors.is_empty(), "{errors:#?}");
    edit(
        record.platforms.get_mut(&lab()).unwrap(),
        record.charters.get_mut(&lab()).unwrap(),
    );
    record
}

fn attempt(record: &Snapshot) -> Result<Generated, Vec<RenderError>> {
    let packs = Index::builtin().expect("the packs in packs/ load");
    render(record, &lab(), &packs, &ArgoCd)
}

fn rendered(edit: impl Fn(&mut Platform, &mut Charter)) -> Generated {
    attempt(&record(edit)).unwrap_or_else(|e| panic!("{e:#?}"))
}

fn paths(tree: &Generated) -> Vec<String> {
    tree.files
        .keys()
        .map(ToString::to_string)
        .filter(|p| p.contains("/system/tenir-models-") || p.contains("/models/support/"))
        .collect()
}

fn text(tree: &Generated, path: &str) -> String {
    let file = tree.files.iter().find(|(p, _)| p.to_string() == path);
    let (_, bytes) = file.unwrap_or_else(|| panic!("no {path}"));
    String::from_utf8(bytes.clone()).unwrap()
}

fn objects(tree: &Generated, path: &str) -> Vec<Value> {
    serde_saphyr::from_multiple(&text(tree, path)).unwrap()
}

fn object(tree: &Generated, path: &str, kind: &str) -> Value {
    let mut found = objects(tree, path)
        .into_iter()
        .filter(|o| o["kind"] == kind);
    let one = found
        .next()
        .unwrap_or_else(|| panic!("no {kind} in {path}"));
    assert_eq!(found.next(), None, "one {kind} in {path}");
    one
}

/// The object as its type reads it, which loses no field of it.
fn typed<T: serde::de::DeserializeOwned + serde::Serialize>(object: &Value) -> T {
    let read: T = serde_json::from_value(object.clone()).unwrap();
    assert_eq!(&serde_json::to_value(&read).unwrap(), object);
    read
}

/// The Job for a version of the fixture's, by the place of its model.
fn job_of(record: &Snapshot, model: usize, signs_in: bool) -> Result<Value, String> {
    let packs = Index::builtin().unwrap();
    let (platform, charter) = (&record.platforms[&lab()], &record.charters[&lab()]);
    let model = &platform.models[model];
    let job = model_fetch::fetch_job(&Fetch {
        model,
        version: model.versions.last().unwrap(),
        charter,
        tenir_image: &door::tenir_image(platform, &packs),
        signs_in,
    })?;
    Ok(serde_json::to_value(job).unwrap())
}

/// The second model of the fixture, with its files still to be fetched.
fn fetching(platform: &mut Platform, _: &mut Charter) {
    platform.models[1].versions[0].phase = ModelPhase::Fetching;
}

/// A version whose files are fetched has the volume they go to and what is
/// around their fetch, and nothing that holds a GPU or answers.
#[test]
fn a_version_that_is_fetched_holds_no_gpu() {
    let proving = rendered(|_, _| {});
    let tree = rendered(fetching);
    let gone: Vec<String> = paths(&proving)
        .into_iter()
        .filter(|p| !paths(&tree).contains(p))
        .collect();
    assert_eq!(
        gone,
        [
            "platform/lab/models/support/triage/9667cf89-router.yaml",
            "platform/lab/models/support/triage/9667cf89-server.yaml",
        ]
    );
    let volume = "platform/lab/models/support/triage/checkpoints.yaml";
    // Its files stay as they are when it goes on to its proof.
    // The guard on a proof alone changes: it names what is being proven.
    let guard = "platform/lab/system/tenir-models-support/proof.yaml";
    for path in paths(&tree).into_iter().filter(|p| p != guard) {
        assert_eq!(text(&tree, &path), text(&proving, &path), "{path}");
    }
    assert!(text(&proving, guard).contains("triage-9667cf89"));
    assert!(!text(&tree, guard).contains("triage-9667cf89"));
    assert!(paths(&tree).contains(&volume.to_owned()));
}

/// The door has no route to a version whose files are fetched, not even the
/// one that a proof calls. The model has its address all the same, which says
/// what it waits for, and lets in who may call it. Beside a version that
/// serves, that one keeps what it has.
#[test]
fn the_door_says_that_a_model_s_files_are_fetched() {
    let doors = |tree: &Generated| -> String {
        let files = tree.files.iter();
        let of_door = files.filter(|(p, _)| p.to_string().contains("/door/"));
        let texts = of_door.map(|(_, bytes)| String::from_utf8(bytes.clone()).unwrap());
        texts.collect()
    };
    let proving = doors(&rendered(|_, _| {}));
    let first = doors(&rendered(fetching));
    assert!(proving.contains("triage-9667cf89") && proving.contains("triage@9667cf89"));
    assert!(!first.contains("9667cf89"), "{first}");
    let says = "The model support/triage serves nobody yet: its files are still being fetched, which can take hours, and its first version is proven after that. Its address answers once that version has passed its proof. The team support sees in `tenir status` how far the files are, and what stops them if something does.";
    assert!(first.contains(says) && !proving.contains(says));
    assert!(first.contains("model_being_proven"));
    for untrue in ["is still being proven", "was retired. Ask the team support"] {
        assert!(!first.contains(untrue), "{untrue}");
    }

    let beside = |phase: ModelPhase| {
        doors(&rendered(move |platform, _| {
            let versions = &mut platform.models[0].versions;
            (versions[0].phase, versions[0].weight) = (phase, 0);
            versions[1].weight = 100;
        }))
    };
    let (measured, fetched) = (beside(ModelPhase::Proving), beside(ModelPhase::Fetching));
    assert!(measured.contains("support-assistant@5e4673b0"));
    assert!(measured.contains("support-assistant-5e4673b0"));
    assert!(!fetched.contains("5e4673b0"), "{fetched}");
    assert!(fetched.contains("support-assistant-fa78ff25"));
    // Who may call it reads that sentence. The proof has nothing to call.
    let callers = |edit: &dyn Fn(&mut Platform, &mut Charter)| {
        let record = record(edit);
        let models = &record.platforms[&lab()].models;
        model_door::config(&models[1..], &[], &[], "https://issuer.example").callers
    };
    assert_eq!(callers(&|_, _| {}), ["support-apps", NAMESPACE]);
    assert_eq!(callers(&fetching), ["support-apps"]);
}

/// A version whose server did not come up holds no GPU: nothing of it runs,
/// its files stay in their volume, and the door has no route to it. Who calls
/// the model reads that it serves nobody yet.
#[test]
fn a_model_that_is_stopped_holds_no_gpu_and_keeps_its_files() {
    let stopped = |platform: &mut Platform, _: &mut Charter| platform.models[1].stopped = true;
    let (proving, tree) = (rendered(|_, _| {}), rendered(stopped));
    // What stays on the cluster is what a version has while it is fetched.
    assert_eq!(paths(&tree), paths(&rendered(fetching)));
    for path in paths(&tree) {
        assert_eq!(text(&tree, &path), text(&proving, &path), "{path}");
    }
    assert!(paths(&tree).contains(&"platform/lab/models/support/triage/checkpoints.yaml".into()));

    let of_door = tree
        .files
        .iter()
        .filter(|(p, _)| p.to_string().contains("/door/"));
    let door: String = of_door
        .map(|(_, bytes)| String::from_utf8(bytes.clone()).unwrap())
        .collect();
    assert!(!door.contains("9667cf89"), "{door}");
    assert!(door.contains("The model support/triage serves nobody yet: its server is stopped, since it did not come up or its proof did not let its callers in. Its address answers once a version of it has passed its proof. The team support sees in `tenir status` what went wrong and how it goes on."));
    for untrue in ["is still being proven", "was retired. Ask the team support"] {
        assert!(!door.contains(untrue), "{untrue}");
    }
    let record = record(stopped);
    let models = &record.platforms[&lab()].models;
    let config = model_door::config(&models[1..], &[], &[], "https://issuer.example");
    assert_eq!(config.callers, ["support-apps"]);
}

/// What could not run is told before its files are fetched.
#[test]
fn what_could_not_run_is_not_fetched() {
    let why = |edit: &dyn Fn(&mut Platform, &mut Charter)| {
        let errors = attempt(&as_written(|p, c| {
            fetching(p, c);
            edit(p, c);
        }))
        .expect_err("an error");
        let texts: Vec<String> = errors.iter().map(ToString::to_string).collect();
        texts.join("\n")
    };
    assert!(
        why(&|p, _| p.models[1].versions[0].gpu.count = 5)
            .contains("one copy has 5 GPUs of the type nvidia-l4, and a node has 4")
    );
    let nothing = "platform/lab/platform.yaml: models[1].versions[0].phase: is fetching, and nothing fetches its files: either they are in a volume already, or the charter names no checkpoints.storageClass";
    // Which is all that is said of it, and not of its volume too.
    let said = why(&|_, c| c.checkpoints = None);
    assert!(said.contains(nothing) && !said.contains("models[1].volumeSize"));
    assert_eq!(
        why(&|p, _| {
            p.models[1].versions[0].source = ModelSource::parse("pvc://acme/triage").unwrap();
        }),
        nothing
    );
}

/// A volume has the size that the model's entry gives, whatever the charter
/// would give a new one by now. An entry that gives none where there is a
/// volume, or one where there is none, is an error.
#[test]
fn a_volume_is_as_large_as_its_model_says() {
    let size = |edit: &dyn Fn(&mut Platform, &mut Charter)| {
        let volume = object(
            &rendered(edit),
            "platform/lab/models/support/triage/checkpoints.yaml",
            "PersistentVolumeClaim",
        );
        volume["spec"]["resources"]["requests"]["storage"].clone()
    };
    let gpus = |charter: &mut Charter, memory: &str| {
        for gpu in charter.gpus.values_mut() {
            gpu.memory = Quantity::parse(memory).unwrap();
        }
    };
    assert_eq!(size(&|_, _| {}), "192Gi");
    assert_eq!(size(&|_, c| gpus(c, "1Gi")), "192Gi");
    assert_eq!(size(&|_, c| gpus(c, "900Gi")), "192Gi");
    let larger = |p: &mut Platform, _: &mut Charter| {
        p.models[1].volume_size = Some(Quantity::parse("2Ti").unwrap());
    };
    assert_eq!(size(&larger), "2Ti");

    let why = |edit: &dyn Fn(&mut Platform, &mut Charter)| {
        let errors = attempt(&as_written(edit)).expect_err("an error");
        let texts: Vec<String> = errors.iter().map(ToString::to_string).collect();
        texts.join("\n")
    };
    assert_eq!(
        why(&|p, _| p.models[1].volume_size = None),
        "platform/lab/platform.yaml: models[1].volumeSize: is missing, and the charter keeps the models' files in a volume (checkpoints.storageClass): it says how large the model's is"
    );
    let nothing = "platform/lab/platform.yaml: models[1].volumeSize: is there, and nothing goes into a volume: either the files are in one already, or the charter names no checkpoints.storageClass";
    assert_eq!(
        why(&|p, _| {
            p.models[1].versions[0].source = ModelSource::parse("pvc://acme/triage").unwrap();
        }),
        nothing
    );
    assert!(why(&|_, c| c.checkpoints = None).contains(nothing));
}

/// The files around a fetch are there only where one can be: the charter names
/// a class for the volumes, and a model of the team has files to fetch.
#[test]
fn nothing_is_around_a_fetch_that_never_is() {
    let around = |edit: &dyn Fn(&mut Platform, &mut Charter)| {
        let paths = paths(&rendered(edit));
        assert_eq!(
            paths.contains(&FETCH.to_owned()),
            paths.contains(&RIGHT.to_owned())
        );
        paths.contains(&FETCH.to_owned())
    };
    assert!(around(&|_, _| {}));
    assert!(!around(&|_, c| {
        c.checkpoints.as_mut().unwrap().storage_class = None;
    }));
    assert!(!around(&|p, _| {
        for version in p.models.iter_mut().flat_map(|m| &mut m.versions) {
            version.source = ModelSource::parse("pvc://acme/qwen").unwrap();
        }
    }));
}

/// The keeper may start a fetch, follow it, read why it failed and delete it,
/// there alone, and nothing of a Secret. The right comes after its guard.
#[test]
fn the_keeper_s_right_is_this_and_no_more() {
    let tree = rendered(|_, _| {});
    let role: Role = typed(&object(&tree, RIGHT, "Role"));
    assert_eq!(role.metadata.name.as_deref(), Some("tenir-keeper-fetch"));
    assert_eq!(role.metadata.namespace.as_deref(), Some(NAMESPACE));
    let rules = serde_json::to_value(role.rules).unwrap();
    assert_eq!(
        rules,
        json!([
            { "apiGroups": ["batch"], "resources": ["jobs"], "verbs": ["create", "get", "list", "watch", "delete"] },
            { "apiGroups": [""], "resources": ["pods"], "verbs": ["get", "list"] },
            { "apiGroups": [""], "resources": ["pods/log"], "verbs": ["get"] },
        ])
    );
    let binding: RoleBinding = typed(&object(&tree, RIGHT, "RoleBinding"));
    assert_eq!(binding.metadata.namespace.as_deref(), Some(NAMESPACE));
    assert_eq!(binding.role_ref.kind, "Role");
    assert_eq!(binding.role_ref.name, "tenir-keeper-fetch");
    assert_eq!(
        serde_json::to_value(binding.subjects).unwrap(),
        json!([{ "kind": "ServiceAccount", "name": "tenir-keeper", "namespace": "tenir-system" }])
    );
    assert_eq!(objects(&tree, RIGHT).len(), 2);

    let waves = |path: &str| -> Vec<u32> {
        let objects = objects(&tree, path);
        let wave = |o: &Value| {
            let wave = &o["metadata"]["annotations"]["argocd.argoproj.io/sync-wave"];
            wave.as_str().unwrap().parse().unwrap()
        };
        objects.iter().map(wave).collect()
    };
    let (guard, right) = (waves(FETCH), waves(RIGHT));
    assert!(
        guard.iter().max() < right.iter().min(),
        "{guard:?} {right:?}"
    );
}

/// The account of a fetch has no right in Kubernetes and mounts no token. Its
/// pods reach DNS and port 443, nothing reaches them, and no other pod is
/// held to that.
#[test]
fn a_fetch_runs_with_no_right_and_answers_nobody() {
    let tree = rendered(|_, _| {});
    let account: ServiceAccount = typed(&object(&tree, FETCH, "ServiceAccount"));
    assert_eq!(account.metadata.name.as_deref(), Some("tenir-fetch"));
    assert_eq!(account.automount_service_account_token, Some(false));
    assert_eq!(account.image_pull_secrets, None);
    for (path, bytes) in &tree.files {
        let text = std::str::from_utf8(bytes).unwrap();
        if path.to_string() != FETCH {
            assert!(!text.contains("name: tenir-fetch\n"), "{path} names it");
        }
    }

    let policy = object(&tree, FETCH, "NetworkPolicy");
    let policy: NetworkPolicy = serde_json::from_value(policy).unwrap();
    let spec = serde_json::to_value(policy.spec.unwrap()).unwrap();
    assert_eq!(spec["policyTypes"], json!(["Ingress", "Egress"]));
    assert_eq!(spec["ingress"].as_array().map_or(0, Vec::len), 0);
    assert_eq!(
        spec["egress"],
        json!([
            { "ports": [{ "protocol": "UDP", "port": 53 }, { "protocol": "TCP", "port": 53 }] },
            { "ports": [{ "protocol": "TCP", "port": 443 }] },
        ])
    );
    let selected = spec["podSelector"]["matchLabels"].as_object().unwrap();
    assert_eq!(selected.len(), 1);
    let job = job_of(&record(|_, _| {}), 0, false).unwrap();
    let labels = &job["spec"]["template"]["metadata"]["labels"];
    for (key, value) in selected {
        assert_eq!(&labels[key], value);
    }
    let marked = format!("{}: {}", "tenir.dev/job", "model-fetch");
    let others: Vec<String> = paths(&tree).into_iter().filter(|p| p != FETCH).collect();
    for path in others {
        assert!(!text(&tree, &path).contains(&marked), "{path}");
    }
}

/// The Secret that the charter names for Tenir's image is the account's, so
/// the Job names none.
#[test]
fn the_account_pulls_tenir_s_image() {
    let named = |text: &str| {
        let text = text.to_owned();
        move |_: &mut Platform, charter: &mut Charter| {
            charter.registry = Some(serde_saphyr::from_str(&text).unwrap());
        }
    };
    let tree = rendered(named(
        "{ wraps: registry.example.com/acme/agents, pushSecret: push, pullSecret: tenir-pull }",
    ));
    assert_eq!(
        object(&tree, FETCH, "ServiceAccount")["imagePullSecrets"],
        json!([{ "name": "tenir-pull" }])
    );
}

/// The Job as the keeper creates it, with the sign-in that its files ask for.
#[test]
fn the_job_that_fetches_a_model() {
    let job = job_of(&record(|_, _| {}), 0, true).unwrap();
    insta::assert_snapshot!(serde_saphyr::to_string(&job).unwrap());
}

/// A fetch is told which folders of the volume belong to a version that the
/// record places, in one order whatever the versions' is: it removes the
/// others that Tenir made, and nothing else.
#[test]
fn a_fetch_keeps_the_files_of_every_placed_version() {
    let two = |turned: bool| {
        record(move |p, _| {
            let versions = &mut p.models[0].versions;
            versions[1].source =
                ModelSource::parse("hf://Qwen/Qwen3-8B:1c925d64d72725edaf899c6cb9c377fd0709d9c5")
                    .unwrap();
            if turned {
                versions.reverse();
            }
        })
    };
    let args = |record: &Snapshot, model: usize| {
        let job = job_of(record, model, false).unwrap();
        let args = &job["spec"]["template"]["spec"]["containers"][0]["args"];
        serde_json::from_value::<Vec<String>>(args.clone()).unwrap()
    };
    let kept = ["--keep", "1c925d64d727", "--keep", "9c925d64d727"];
    for (turned, into) in [(false, kept[1]), (true, kept[3])] {
        let args = args(&two(turned), 0);
        assert_eq!(
            args[3..5],
            ["--into".to_owned(), format!("/checkpoints/{into}")]
        );
        assert_eq!(args[5..], kept);
    }
    // Two versions of the same files have one folder, and files that are in a
    // volume of the team's own have none.
    assert_eq!(args(&record(|_, _| {}), 0)[5..], ["--keep", "9c925d64d727"]);
    let mixed = record(|p, _| {
        p.models[0].versions[0].source = ModelSource::parse("pvc://acme/qwen").unwrap();
    });
    assert_eq!(args(&mixed, 0)[5..], ["--keep", "9c925d64d727"]);

    // A folder that is kept has a name that a fetch may remove once no
    // version has it, and what is not Tenir's has none.
    for model in [0, 1] {
        let args = args(&two(false), model);
        for folder in args[5..].iter().filter(|a| *a != "--keep") {
            assert!(model_fetch::is_checkpoint_folder(folder), "{folder}");
        }
    }
    for other in [
        "lost+found",
        "",
        ".",
        "..",
        "9c925d64d72",
        "9c925d64d7277",
        "9C925D64D727",
        "9c925d64d72g",
        "9c925d64d72/",
        "../5d64d7277",
        ".9c925d64d72",
        "tokenizer.js",
    ] {
        assert!(!model_fetch::is_checkpoint_folder(other), "{other}");
    }
}

/// The same files have one Job, whichever version reads them, and files in
/// another place have another.
#[test]
fn the_name_of_a_job_is_its_files() {
    let record = record(|_, _| {});
    let models = &record.platforms[&lab()].models;
    let name =
        |m: usize, v: usize| model_fetch::fetch_name(&models[m], &models[m].versions[v]).unwrap();
    assert_eq!(name(0, 0), "support-assistant-fetch-9c925d64d727");
    assert_eq!(name(0, 0), name(0, 1));
    assert_ne!(name(0, 0), name(1, 0));
    let mut longest = models[0].clone();
    longest.name = Name::new("m".repeat(tenir_record::model::NAME_MAX)).unwrap();
    let name = model_fetch::fetch_name(&longest, &longest.versions[0]).unwrap();
    // A pod's name is the Job's with six characters more, and no longer than
    // a label's value.
    assert!(name.len() + 6 <= 63, "{name}");
}

/// The Secret is in the fetch only when the files ask for a sign-in, key by
/// key, and never as a value.
#[test]
fn a_fetch_has_the_secret_only_to_sign_in() {
    let read = record(|_, _| {});
    let env = |job: Value| job["spec"]["template"]["spec"]["containers"][0]["env"].clone();
    for model in [0, 1] {
        assert_eq!(env(job_of(&read, model, false).unwrap()), Value::Null);
    }
    let key = |key: &str| json!({ "name": key, "valueFrom": { "secretKeyRef": { "name": "hf-token", "key": key } } });
    let mut endpoint = key("AWS_ENDPOINT_URL");
    endpoint["valueFrom"]["secretKeyRef"]["optional"] = json!(true);
    let mut region = key("AWS_REGION");
    region["valueFrom"]["secretKeyRef"]["optional"] = json!(true);
    assert_eq!(
        env(job_of(&read, 0, true).unwrap()),
        json!([key("HF_TOKEN")])
    );
    assert_eq!(
        env(job_of(&read, 1, true).unwrap()),
        json!([
            key("AWS_ACCESS_KEY_ID"),
            key("AWS_SECRET_ACCESS_KEY"),
            endpoint,
            region
        ])
    );
}

#[test]
fn a_fetch_that_cannot_be_says_why() {
    let none = record(|_, c| c.checkpoints.as_mut().unwrap().read_secret = None);
    assert_eq!(
        job_of(&none, 1, true).unwrap_err(),
        "s3://acme-models/triage-small asks for a sign-in, and the charter names no Secret to read it with: ops name one under checkpoints.readSecret"
    );
    assert!(job_of(&none, 1, false).is_ok());
    let volume = record(|p, _| {
        p.models[1].versions[0].source = ModelSource::parse("pvc://acme/triage").unwrap();
    });
    assert_eq!(
        job_of(&volume, 1, false).unwrap_err(),
        "pvc://acme/triage is a volume already, so nothing fetches it"
    );
    let no_class = record(|_, c| c.checkpoints.as_mut().unwrap().storage_class = None);
    assert_eq!(
        job_of(&no_class, 1, false).unwrap_err(),
        "the charter names no checkpoints.storageClass, so there is no volume to fetch into"
    );
}

/// What the guard says of a Job that the keeper creates, or of one that it
/// deletes: the words of each rule that refuses. A rule that does not
/// evaluate refuses, as the policy fails closed.
fn refusals(policy: &Value, operation: &str, job: &Value) -> Vec<String> {
    let mut context = cel::Context::default();
    let request = json!({ "operation": operation });
    context.add_variable("request", request).unwrap();
    let (object, old) = match operation {
        "DELETE" => (&Value::Null, job),
        _ => (job, &Value::Null),
    };
    context.add_variable("object", object).unwrap();
    context.add_variable("oldObject", old).unwrap();
    let rules = policy["spec"]["validations"].as_array().unwrap();
    rules
        .iter()
        .filter_map(|rule| {
            let expression = rule["expression"].as_str().unwrap();
            let program =
                cel::Program::compile(expression).unwrap_or_else(|e| panic!("{expression}: {e}"));
            let admits = matches!(program.execute(&context), Ok(cel::Value::Bool(true)));
            (!admits).then(|| rule["message"].as_str().unwrap().to_owned())
        })
        .collect()
}

/// The Job as the API server holds it when the guard reads it, with what it
/// fills in itself.
fn as_stored(mut job: Value) -> Value {
    let metadata = &mut job["metadata"];
    metadata["uid"] = json!("u");
    metadata["resourceVersion"] = json!("7");
    metadata["generation"] = json!(1);
    metadata["creationTimestamp"] = json!("2026-12-23T12:00:00Z");
    metadata["managedFields"] = json!([{ "manager": "tenir" }]);
    let spec = &mut job["spec"];
    spec["parallelism"] = json!(1);
    spec["completions"] = json!(1);
    spec["completionMode"] = json!("NonIndexed");
    spec["suspend"] = json!(false);
    spec["manualSelector"] = json!(false);
    spec["selector"] = json!({ "matchLabels": { "batch.kubernetes.io/controller-uid": "u" } });
    let name = job["metadata"]["name"].clone();
    let labels = &mut job["spec"]["template"]["metadata"]["labels"];
    for (key, value) in [
        ("batch.kubernetes.io/controller-uid", json!("u")),
        ("batch.kubernetes.io/job-name", name.clone()),
        ("controller-uid", json!("u")),
        ("job-name", name),
    ] {
        labels[key] = value;
    }
    let pod = &mut job["spec"]["template"]["spec"];
    pod["serviceAccount"] = pod["serviceAccountName"].clone();
    pod["dnsPolicy"] = json!("ClusterFirst");
    pod["schedulerName"] = json!("default-scheduler");
    pod["terminationGracePeriodSeconds"] = json!(30);
    let container = &mut pod["containers"][0];
    container["imagePullPolicy"] = json!("IfNotPresent");
    container["terminationMessagePath"] = json!("/dev/termination-log");
    container["terminationMessagePolicy"] = json!("File");
    job
}

/// The guard holds the keeper alone, in the team's namespace, whatever it does
/// to a Job.
#[test]
fn the_guard_holds_the_keeper_s_jobs() {
    let tree = rendered(|_, _| {});
    let policy: ValidatingAdmissionPolicy =
        typed(&object(&tree, FETCH, "ValidatingAdmissionPolicy"));
    assert_eq!(policy.metadata.name.as_deref(), Some(GUARD));
    assert_eq!(
        model_fetch::fetch_guard(&Name::new("support").unwrap()),
        GUARD
    );
    let spec = serde_json::to_value(policy.spec.unwrap()).unwrap();
    assert_eq!(spec["failurePolicy"], "Fail");
    assert_eq!(
        spec["matchConstraints"],
        json!({
            "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": NAMESPACE } },
            "resourceRules": [{
                "apiGroups": ["batch"],
                "apiVersions": ["*"],
                "operations": ["CREATE", "UPDATE", "DELETE"],
                "resources": ["jobs"],
            }],
        })
    );
    // A proof has a guard of its own: `model_proof.rs` holds the two together.
    let conditions = spec["matchConditions"].as_array().unwrap();
    assert_eq!(conditions.len(), 2);
    assert_eq!(
        conditions[0],
        json!({
            "name": "the-keeper",
            "expression": "request.userInfo.username == 'system:serviceaccount:tenir-system:tenir-keeper'",
        })
    );
    assert_eq!(conditions[1]["name"], "no-proof");
    let binding: ValidatingAdmissionPolicyBinding =
        typed(&object(&tree, FETCH, "ValidatingAdmissionPolicyBinding"));
    let binding = binding.spec;
    assert_eq!(binding.policy_name, GUARD);
    assert_eq!(binding.validation_actions, ["Deny"]);
    assert_eq!(objects(&tree, FETCH).len(), 4);
}

/// The guard admits the Job of each version that the record places, as it is
/// written and as the API server fills it in, and one that failed to be
/// admitted for another record is none of this one's.
#[test]
fn the_guard_admits_the_fetch_of_a_placed_version() {
    let none = Vec::<String>::new();
    let placed = record(|_, _| {});
    let policy = object(
        &attempt(&placed).unwrap(),
        FETCH,
        "ValidatingAdmissionPolicy",
    );
    for model in [0, 1] {
        for signs_in in [false, true] {
            let job = job_of(&placed, model, signs_in).unwrap();
            assert_eq!(refusals(&policy, "CREATE", &job), none);
            let stored = as_stored(job.clone());
            assert_eq!(refusals(&policy, "CREATE", &stored), none);
            assert_eq!(refusals(&policy, "UPDATE", &stored), none);
            assert_eq!(refusals(&policy, "DELETE", &job), none);
        }
    }
    let other = record(|p, _| {
        p.models[1].versions[0].source = ModelSource::parse("s3://acme-models/other").unwrap();
    });
    let job = job_of(&other, 1, false).unwrap();
    let said = refusals(&policy, "CREATE", &job);
    assert_eq!(said.len(), 1, "{said:#?}");
    assert!(said[0].starts_with("the keeper's Job in tenir-models-support fetches the files of a version that the record places there"));
    // Without a Secret in the charter, none is in the fetch.
    let none_named = record(|_, c| c.checkpoints.as_mut().unwrap().read_secret = None);
    let policy = object(
        &attempt(&none_named).unwrap(),
        FETCH,
        "ValidatingAdmissionPolicy",
    );
    let job = job_of(&placed, 0, true).unwrap();
    let said = refusals(&policy, "CREATE", &job);
    assert_eq!(said.len(), 1, "{said:#?}");
    assert!(said[0].contains("nothing in its environment, and the volume at /checkpoints"));
    let job = job_of(&placed, 0, false).unwrap();
    assert_eq!(refusals(&policy, "CREATE", &job), none);
}

/// Anything else that the right to create a Job would let the keeper run is
/// refused, each by the rule that speaks of it.
#[test]
fn the_guard_refuses_every_other_job() {
    let placed = record(|_, _| {});
    let tree = attempt(&placed).unwrap();
    let policy = object(&tree, FETCH, "ValidatingAdmissionPolicy");
    let good = as_stored(job_of(&placed, 0, true).unwrap());
    let refused_by = |at: &str, value: Value| {
        let mut bad = good.clone();
        let (parent, field) = at.rsplit_once('/').unwrap();
        let field = field.replace("~1", "/");
        let parent = bad.pointer_mut(parent).unwrap_or_else(|| panic!("no {at}"));
        match parent {
            Value::Array(items) => match field.parse::<usize>().unwrap() {
                i if i < items.len() => items[i] = value,
                _ => items.push(value),
            },
            _ if value.is_null() => {
                parent.as_object_mut().unwrap().remove(&field);
            }
            _ => parent[&field] = value,
        }
        refusals(&policy, "CREATE", &bad)
    };
    const POD: &str = "/spec/template/spec";
    const CONTAINER: &str = "/spec/template/spec/containers/0";
    let what = "the keeper's Job in tenir-models-support fetches";
    let account = "the fetch's Job runs as tenir-fetch";
    let container = "the fetch's Job runs one container";
    let user = "the fetch's Job runs as user 10001";
    let once = "the fetch's Job runs one pod at a time";
    let after = "the fetch's Job starts a pod once the one before it has ended";
    let failure = "/spec/podFailurePolicy/rules";
    let pod = "the fetch's Job has no other container";
    let volume = "the fetch's Job mounts one volume";
    let labels = "the fetch's Job and its pod carry the labels";
    let secret = |name: &str, key: &str| json!({ "name": key, "valueFrom": { "secretKeyRef": { "name": name, "key": key } } });
    let mut wrong: Vec<(String, Value, &str)> = vec![
        ("/metadata/name".into(), json!("mine"), what),
        // The volume of another model of the team's.
        (
            format!("{POD}/volumes/0/persistentVolumeClaim/claimName"),
            json!("triage-checkpoints"),
            what,
        ),
        (format!("{CONTAINER}/args/0"), json!("keeper"), what),
        (
            format!("{CONTAINER}/args/2"),
            json!("hf://someone/else:9c925d64d72725edaf899c6cb9c377fd0709d9c5"),
            what,
        ),
        (
            format!("{CONTAINER}/args/4"),
            json!("/checkpoints/other"),
            what,
        ),
        (format!("{CONTAINER}/args/7"), json!("--more"), what),
        // Without its folder among those that are kept, the files of a version
        // that serves would go.
        (format!("{CONTAINER}/args/6"), json!("000000000000"), what),
        (
            format!("{CONTAINER}/args"),
            json!(good.pointer(CONTAINER).unwrap()["args"].as_array().unwrap()[..5]),
            what,
        ),
        (format!("{CONTAINER}/args"), Value::Null, what),
        (
            format!("{POD}/serviceAccountName"),
            json!("tenir-proof"),
            account,
        ),
        (
            format!("{POD}/serviceAccount"),
            json!("tenir-proof"),
            account,
        ),
        (
            format!("{POD}/automountServiceAccountToken"),
            json!(true),
            account,
        ),
        (
            format!("{POD}/automountServiceAccountToken"),
            Value::Null,
            account,
        ),
        (
            format!("{CONTAINER}/image"),
            json!("docker.io/library/busybox"),
            container,
        ),
        (
            format!("{POD}/containers/1"),
            good.pointer(CONTAINER).unwrap().clone(),
            container,
        ),
        (format!("{CONTAINER}/resources"), Value::Null, container),
        (
            format!("{CONTAINER}/resources/limits/nvidia.com~1gpu"),
            json!("1"),
            container,
        ),
        (
            format!("{CONTAINER}/resources/requests/nvidia.com~1gpu"),
            json!("1"),
            container,
        ),
        (
            format!("{CONTAINER}/resources/requests/cpu"),
            json!("64"),
            container,
        ),
        (
            format!("{CONTAINER}/resources/requests/cpu"),
            Value::Null,
            container,
        ),
        (
            format!("{CONTAINER}/resources/requests/memory"),
            json!("1Ti"),
            container,
        ),
        (
            format!("{CONTAINER}/resources/limits/memory"),
            json!("1Ti"),
            container,
        ),
        (
            format!("{CONTAINER}/resources/limits/cpu"),
            json!("1"),
            container,
        ),
        (
            format!("{CONTAINER}/resources/claims"),
            json!([{ "name": "gpu" }]),
            container,
        ),
        (
            format!("{CONTAINER}/env/0"),
            json!({ "name": "HF_TOKEN", "value": "x" }),
            container,
        ),
        (format!("{CONTAINER}/env/0/value"), json!("x"), container),
        (
            format!("{CONTAINER}/env/0"),
            secret("other", "HF_TOKEN"),
            container,
        ),
        (
            format!("{CONTAINER}/env/1"),
            secret("hf-token", "LD_PRELOAD"),
            container,
        ),
        (
            format!("{CONTAINER}/env/0/valueFrom/secretKeyRef/key"),
            json!("AWS_REGION"),
            container,
        ),
        (
            format!("{CONTAINER}/env/0/valueFrom"),
            json!({ "fieldRef": { "fieldPath": "metadata.name" } }),
            container,
        ),
        (
            format!("{CONTAINER}/volumeMounts/0/mountPath"),
            json!("/usr"),
            container,
        ),
        (
            format!("{CONTAINER}/volumeMounts/0/name"),
            json!("other"),
            container,
        ),
        (
            format!("{CONTAINER}/volumeMounts/0/subPath"),
            json!("x"),
            container,
        ),
        (
            format!("{CONTAINER}/volumeMounts/0/subPathExpr"),
            json!("x"),
            container,
        ),
        (
            format!("{CONTAINER}/volumeMounts/0/mountPropagation"),
            json!("Bidirectional"),
            container,
        ),
        (
            format!("{CONTAINER}/volumeMounts/1"),
            json!({ "name": "checkpoints", "mountPath": "/usr" }),
            container,
        ),
        (format!("{POD}/restartPolicy"), json!("OnFailure"), once),
        ("/spec/backoffLimit".into(), json!(100), once),
        ("/spec/backoffLimit".into(), Value::Null, once),
        ("/spec/activeDeadlineSeconds".into(), json!(1_000_000), once),
        ("/spec/activeDeadlineSeconds".into(), Value::Null, once),
        ("/spec/parallelism".into(), json!(9), once),
        ("/spec/completions".into(), json!(9), once),
        ("/spec/manualSelector".into(), json!(true), once),
        ("/spec/suspend".into(), json!(true), once),
        ("/spec/managedBy".into(), json!("someone"), once),
        (
            "/spec/podReplacementPolicy".into(),
            json!("TerminatingOrFailed"),
            after,
        ),
        ("/spec/podReplacementPolicy".into(), Value::Null, after),
        ("/spec/podFailurePolicy".into(), Value::Null, after),
        (failure.into(), json!([]), after),
        (
            format!("{failure}/2"),
            json!({ "action": "Ignore", "onExitCodes": { "operator": "NotIn", "values": [0] } }),
            after,
        ),
        (format!("{failure}/0/action"), json!("Ignore"), after),
        (format!("{failure}/0/onExitCodes"), Value::Null, after),
        (
            format!("{failure}/0/onExitCodes/containerName"),
            Value::Null,
            after,
        ),
        (
            format!("{failure}/0/onExitCodes/operator"),
            json!("NotIn"),
            after,
        ),
        (
            format!("{failure}/0/onExitCodes/values/1"),
            json!(75),
            after,
        ),
        (format!("{failure}/1/action"), json!("Count"), after),
        (format!("{failure}/1/onPodConditions"), Value::Null, after),
        (
            format!("{failure}/1/onPodConditions/0/type"),
            json!("PodScheduled"),
            after,
        ),
        (
            format!("{failure}/1/onPodConditions/0/status"),
            json!("False"),
            after,
        ),
        (
            format!("{failure}/1/onPodConditions/1"),
            json!({ "type": "Ready", "status": "False" }),
            after,
        ),
        ("/spec/successPolicy".into(), json!({ "rules": [] }), once),
        ("/spec/backoffLimitPerIndex".into(), json!(9), once),
        (
            format!("{POD}/terminationGracePeriodSeconds"),
            json!(86_400),
            pod,
        ),
        (
            format!("{POD}/terminationGracePeriodSeconds"),
            json!(0),
            pod,
        ),
        (format!("{POD}/dnsPolicy"), json!("None"), pod),
        (format!("{POD}/schedulerName"), json!("mine"), pod),
        (
            format!("{POD}/volumes/0"),
            json!({ "name": "checkpoints", "secret": { "secretName": "hf-token" } }),
            volume,
        ),
        (
            format!("{POD}/volumes/1"),
            json!({ "name": "more", "secret": { "secretName": "hf-token" } }),
            volume,
        ),
        (format!("{POD}/volumes/0/name"), json!("other"), volume),
        // The door finds a model's pods by labels such as this one.
        (
            "/spec/template/metadata/labels/app.kubernetes.io~1name".into(),
            json!("support-assistant-fa78ff25"),
            labels,
        ),
        (
            "/metadata/labels/kserve.io~1component".into(),
            json!("workload"),
            labels,
        ),
        (
            "/spec/template/metadata/labels/tenir.dev~1model".into(),
            json!("triage"),
            labels,
        ),
        (
            "/spec/template/metadata/annotations".into(),
            json!({ "a": "b" }),
            labels,
        ),
    ];
    for at in ["/metadata", "/spec/template/metadata"] {
        wrong.push((format!("{at}/finalizers"), json!(["acme.dev/x"]), labels));
        let owner = json!([{ "apiVersion": "v1", "kind": "ConfigMap", "name": "x", "uid": "u" }]);
        wrong.push((format!("{at}/ownerReferences"), owner, labels));
    }
    for at in ["/metadata/labels", "/spec/template/metadata/labels"] {
        for label in [
            "app.kubernetes.io~1managed-by",
            "tenir.dev~1team",
            "tenir.dev~1job",
        ] {
            wrong.push((format!("{at}/{label}"), json!("other"), labels));
            wrong.push((format!("{at}/{label}"), Value::Null, labels));
        }
    }
    for field in [
        "command",
        "workingDir",
        "envFrom",
        "lifecycle",
        "livenessProbe",
        "readinessProbe",
        "startupProbe",
        "ports",
        "volumeDevices",
        "restartPolicy",
        "restartPolicyRules",
    ] {
        wrong.push((format!("{CONTAINER}/{field}"), json!(["x"]), container));
    }
    let security = format!("{CONTAINER}/securityContext");
    for (field, value) in [
        ("allowPrivilegeEscalation", json!(true)),
        ("allowPrivilegeEscalation", Value::Null),
        ("readOnlyRootFilesystem", json!(false)),
        ("readOnlyRootFilesystem", Value::Null),
        ("capabilities", Value::Null),
        (
            "capabilities",
            json!({ "drop": ["ALL"], "add": ["NET_ADMIN"] }),
        ),
        ("capabilities", json!({})),
        ("capabilities", json!({ "drop": ["CHOWN"] })),
        ("procMount", json!("Unmasked")),
        ("privileged", json!(true)),
        ("runAsUser", json!(0)),
        ("runAsGroup", json!(0)),
        ("runAsNonRoot", json!(false)),
        ("seccompProfile", json!({ "type": "Unconfined" })),
        ("seLinuxOptions", json!({ "type": "x" })),
        ("windowsOptions", json!({ "hostProcess": true })),
        ("appArmorProfile", json!({ "type": "Unconfined" })),
    ] {
        wrong.push((format!("{security}/{field}"), value, user));
    }
    wrong.push((security, Value::Null, user));
    let security = format!("{POD}/securityContext");
    for (field, value) in [
        ("runAsNonRoot", json!(false)),
        ("runAsUser", json!(2000)),
        ("runAsGroup", json!(0)),
        ("fsGroup", json!(0)),
        ("seccompProfile", json!({ "type": "Unconfined" })),
        ("supplementalGroups", json!([0])),
        ("sysctls", json!([])),
        ("seLinuxOptions", json!({ "type": "x" })),
        ("windowsOptions", json!({ "hostProcess": true })),
        ("appArmorProfile", json!({ "type": "Unconfined" })),
    ] {
        wrong.push((format!("{security}/{field}"), value, user));
    }
    wrong.push((security, Value::Null, user));
    for field in [
        "initContainers",
        "ephemeralContainers",
        "nodeName",
        "nodeSelector",
        "affinity",
        "tolerations",
        "topologySpreadConstraints",
        "schedulingGroup",
        "priority",
        "priorityClassName",
        "preemptionPolicy",
        "readinessGates",
        "os",
        "overhead",
        "setHostnameAsFQDN",
        "runtimeClassName",
        "resourceClaims",
        "resources",
        "schedulingGates",
        "imagePullSecrets",
        "hostAliases",
        "hostUsers",
        "hostname",
        "hostnameOverride",
        "subdomain",
        "dnsConfig",
    ] {
        wrong.push((format!("{POD}/{field}"), json!(["x"]), pod));
    }
    for field in ["hostNetwork", "hostPID", "hostIPC", "shareProcessNamespace"] {
        wrong.push((format!("{POD}/{field}"), json!(true), pod));
    }
    for (at, value, rule) in wrong {
        let said = refused_by(&at, value.clone());
        assert!(
            said.iter().any(|s| s.starts_with(rule)),
            "{at} = {value} is refused by {said:#?}"
        );
    }
    // Each part belongs to its version, and none goes with another's.
    let other = as_stored(job_of(&placed, 1, true).unwrap());
    for (job, from) in [(&good, &other), (&other, &good)] {
        for parts in [
            vec!["/metadata/name".to_owned()],
            vec![format!("{CONTAINER}/args")],
            vec![format!("{POD}/volumes/0/persistentVolumeClaim/claimName")],
            vec![
                "/metadata/labels/tenir.dev~1model".to_owned(),
                "/spec/template/metadata/labels/tenir.dev~1model".to_owned(),
            ],
        ] {
            let mut mixed = job.clone();
            for part in &parts {
                *mixed.pointer_mut(part).unwrap() = from.pointer(part).unwrap().clone();
            }
            let said = refusals(&policy, "CREATE", &mixed);
            assert_eq!(said.len(), 1, "{parts:?}: {said:#?}");
            assert!(said[0].starts_with(what), "{parts:?}: {said:#?}");
        }
    }
    // A name of its own in place of the one that the files have.
    let mut generated = good.clone();
    let metadata = generated["metadata"].as_object_mut().unwrap();
    metadata.remove("name");
    metadata.insert("generateName".into(), json!("fetch-"));
    assert!(!refusals(&policy, "CREATE", &generated).is_empty());
}

/// Reads the names of a type's fields: it is what each type of Kubernetes
/// asks a deserializer for first.
struct Fields;

#[derive(Debug)]
struct Asked(&'static [&'static str]);

impl std::fmt::Display for Asked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.0)
    }
}

impl std::error::Error for Asked {}

impl serde::de::Error for Asked {
    fn custom<T: std::fmt::Display>(said: T) -> Self {
        panic!("{said}")
    }
}

impl<'de> serde::Deserializer<'de> for Fields {
    type Error = Asked;

    fn deserialize_struct<V: serde::de::Visitor<'de>>(
        self,
        _: &'static str,
        fields: &'static [&'static str],
        _: V,
    ) -> Result<V::Value, Asked> {
        Err(Asked(fields))
    }

    fn deserialize_any<V: serde::de::Visitor<'de>>(self, _: V) -> Result<V::Value, Asked> {
        panic!("not a type with fields")
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple
        tuple_struct map enum identifier ignored_any
    }
}

fn fields_of<T: serde::de::DeserializeOwned>() -> &'static [&'static str] {
    match T::deserialize(Fields) {
        Err(Asked(fields)) => fields,
        Ok(_) => panic!("read from nothing"),
    }
}

/// Every field that a Job can have in this version of Kubernetes is one that
/// the guard speaks of, or is here with the reason that it does no harm. A
/// field that a later version adds is neither, and fails this test.
#[test]
fn the_guard_knows_every_field_of_a_job() {
    use k8s_openapi::api::batch::v1::{Job, JobSpec};
    use k8s_openapi::api::core::v1 as core;
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;

    let tree = rendered(|_, _| {});
    let policy = object(&tree, FETCH, "ValidatingAdmissionPolicy");
    let rules = policy["spec"]["validations"].as_array().unwrap();
    let rules: Vec<&str> = rules
        .iter()
        .map(|rule| rule["expression"].as_str().unwrap())
        .collect();
    let rules = rules
        .join("\n")
        .replace("object.spec.template.spec", "pod")
        .replace("object.spec.template.metadata", "podMeta")
        .replace("pod.containers[0]", "c")
        .replace("pod.volumes[0]", "v")
        .replace("c.volumeMounts[0]", "m");
    let named = |at: &str, field: &str| {
        let path = format!("{at}.{field}");
        let whole = |c: Option<char>| !c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '.');
        rules.match_indices(&path).any(|(i, _)| {
            whole(rules[..i].chars().next_back())
                && !rules[i + path.len()..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric())
        })
    };

    let written = "the API server writes it, whatever the request says";
    let made = "the Job's controller gives each pod its own";
    let one_kind = "Kubernetes takes one kind for a volume, and the rule asks for a claim";
    let one_source =
        "Kubernetes takes one source for a value, and the rule asks for a Secret's key";
    let sooner = "it can only end the fetch, or take its Job away, sooner";
    let less = "it can only take from the pod what the fetch needs";
    let volume = "it says how the files of the one volume become the group's, and gives no right";
    let output = "it says where the container's last words and its terminal are";
    type Walk<'a> = (
        &'a str,
        &'static [&'static str],
        Vec<(&'a str, &'a [&'a str])>,
    );
    let walks: Vec<Walk<'_>> = vec![
        (
            "object",
            fields_of::<Job>(),
            vec![
                ("the policy is on Jobs alone", &["apiVersion", "kind"]),
                (written, &["status"]),
            ],
        ),
        (
            "object.metadata",
            fields_of::<ObjectMeta>(),
            vec![
                ("nothing reads them of a Job", &["annotations"]),
                (
                    "the name is held, so nothing is made from it",
                    &["generateName"],
                ),
                ("the policy is on one namespace", &["namespace"]),
                (
                    written,
                    &[
                        "creationTimestamp",
                        "deletionGracePeriodSeconds",
                        "deletionTimestamp",
                        "generation",
                        "managedFields",
                        "resourceVersion",
                        "selfLink",
                        "uid",
                    ],
                ),
            ],
        ),
        (
            "object.spec",
            fields_of::<JobSpec>(),
            vec![
                (
                    "a Job of one pod is the same in both modes",
                    &["completionMode"],
                ),
                (
                    "it counts with backoffLimitPerIndex alone",
                    &["maxFailedIndexes"],
                ),
                (
                    "without manualSelector the API server writes it",
                    &["selector"],
                ),
                (sooner, &["ttlSecondsAfterFinished"]),
                ("its own fields are below", &["template"]),
            ],
        ),
        (
            "podMeta",
            fields_of::<ObjectMeta>(),
            vec![(
                made,
                &[
                    "creationTimestamp",
                    "deletionGracePeriodSeconds",
                    "deletionTimestamp",
                    "generateName",
                    "generation",
                    "managedFields",
                    "name",
                    "namespace",
                    "resourceVersion",
                    "selfLink",
                    "uid",
                ],
            )],
        ),
        (
            "pod",
            fields_of::<core::PodSpec>(),
            vec![
                (sooner, &["activeDeadlineSeconds"]),
                (
                    "it only adds the names of the namespace's Services",
                    &["enableServiceLinks"],
                ),
            ],
        ),
        (
            "pod.securityContext",
            fields_of::<core::PodSecurityContext>(),
            vec![
                (volume, &["fsGroupChangePolicy", "seLinuxChangePolicy"]),
                (
                    "the image's user has no other group",
                    &["supplementalGroupsPolicy"],
                ),
            ],
        ),
        (
            "pod.securityContext.seccompProfile",
            fields_of::<core::SeccompProfile>(),
            vec![(
                "it counts with the type Localhost alone",
                &["localhostProfile"],
            )],
        ),
        (
            "c",
            fields_of::<core::Container>(),
            vec![
                ("a name alone", &["name"]),
                ("the image is held", &["imagePullPolicy"]),
                (
                    "it counts when a running pod gets another size",
                    &["resizePolicy"],
                ),
                (
                    output,
                    &[
                        "stdin",
                        "stdinOnce",
                        "terminationMessagePath",
                        "terminationMessagePolicy",
                        "tty",
                    ],
                ),
            ],
        ),
        (
            "c.resources",
            fields_of::<core::ResourceRequirements>(),
            vec![],
        ),
        (
            "c.securityContext",
            fields_of::<core::SecurityContext>(),
            vec![],
        ),
        (
            "c.securityContext.capabilities",
            fields_of::<core::Capabilities>(),
            vec![],
        ),
        (
            "m",
            fields_of::<core::VolumeMount>(),
            vec![(less, &["readOnly", "recursiveReadOnly"])],
        ),
        ("e", fields_of::<core::EnvVar>(), vec![]),
        (
            "e.valueFrom",
            fields_of::<core::EnvVarSource>(),
            vec![(
                one_source,
                &[
                    "configMapKeyRef",
                    "fieldRef",
                    "fileKeyRef",
                    "resourceFieldRef",
                ],
            )],
        ),
        (
            "e.valueFrom.secretKeyRef",
            fields_of::<core::SecretKeySelector>(),
            vec![("without it the fetch does not start", &["optional"])],
        ),
        (
            "v",
            fields_of::<core::Volume>(),
            vec![(
                one_kind,
                &[
                    "awsElasticBlockStore",
                    "azureDisk",
                    "azureFile",
                    "cephfs",
                    "cinder",
                    "configMap",
                    "csi",
                    "downwardAPI",
                    "emptyDir",
                    "ephemeral",
                    "fc",
                    "flexVolume",
                    "flocker",
                    "gcePersistentDisk",
                    "gitRepo",
                    "glusterfs",
                    "hostPath",
                    "image",
                    "iscsi",
                    "nfs",
                    "photonPersistentDisk",
                    "portworxVolume",
                    "projected",
                    "quobyte",
                    "rbd",
                    "scaleIO",
                    "secret",
                    "storageos",
                    "vsphereVolume",
                ],
            )],
        ),
        (
            "v.persistentVolumeClaim",
            fields_of::<core::PersistentVolumeClaimVolumeSource>(),
            vec![(less, &["readOnly"])],
        ),
    ];
    let mut wrong = Vec::new();
    for (at, fields, harmless) in walks {
        assert!(!fields.is_empty(), "{at}");
        let harmless: Vec<&str> = harmless
            .iter()
            .flat_map(|(_, f)| f.iter().copied())
            .collect();
        for field in fields {
            match (named(at, field), harmless.contains(field)) {
                (true, true) => wrong.push(format!("{at}.{field} is held, and listed as harmless")),
                (false, false) => wrong.push(format!("{at}.{field} is neither held nor listed")),
                _ => {}
            }
        }
        for field in harmless.iter().filter(|field| !fields.contains(field)) {
            wrong.push(format!("{at}.{field} is listed, and is no field of a Job"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The keeper deletes a fetch's Job, whatever became of its version, and no
/// other.
#[test]
fn the_guard_lets_the_keeper_delete_a_fetch_alone() {
    let placed = record(|_, _| {});
    let tree = attempt(&placed).unwrap();
    let policy = object(&tree, FETCH, "ValidatingAdmissionPolicy");
    let mut old = job_of(&placed, 0, false).unwrap();
    old["metadata"]["name"] = json!("support-assistant-fetch-000000000000");
    assert_eq!(refusals(&policy, "DELETE", &old), Vec::<String>::new());
    let words = ["the keeper deletes in tenir-models-support the Job of a fetch alone"];
    old["metadata"]["labels"]["tenir.dev/job"] = json!("other");
    assert_eq!(refusals(&policy, "DELETE", &old), words);
    old["metadata"].as_object_mut().unwrap().remove("labels");
    assert_eq!(refusals(&policy, "DELETE", &old), words);
}

/// The volume and the fetch are the class's that the charter names.
#[test]
fn the_volume_has_the_charter_s_class() {
    let tree = rendered(|platform, charter| {
        fetching(platform, charter);
        charter.checkpoints.as_mut().unwrap().storage_class =
            Some(StorageClassName::parse("premium-rwx").unwrap());
    });
    let volume = objects(&tree, "platform/lab/models/support/triage/checkpoints.yaml");
    assert_eq!(volume[0]["spec"]["storageClassName"], "premium-rwx");
    assert_eq!(
        volume[0]["metadata"]["name"],
        model::checkpoints_claim(&Name::new("triage").unwrap())
    );
}
