// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! An image made of a base and one file, read from one registry in this
//! process and pushed to another that asks for credentials.

mod support;

use std::io::Write as _;

use base64::Engine as _;
use serde_json::{Value, json};
use support::{ANYTHING, Holds, Served, sha256};
use tenir_oci::append::File;
use tenir_oci::{Access, Append, AppendError, Appended, CredentialSource, WrapError, append};

const USER: &str = "robot";
const TOKEN: &str = "stand-in-token-never-shown-0123456789";
const AGENT: &[u8] = b"#!/bin/sh\necho the agent\n";
const OCI_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
const OCI_INDEX: &str = "application/vnd.oci.image.index.v1+json";

/// What the base has, and what the stand-in gets wrong about it.
#[derive(Default)]
struct Base {
    docker: bool,
    /// Wrong bytes in place of these, under their digest.
    lies_about: Option<Lie>,
    no_history: bool,
}

#[derive(Clone, Copy)]
enum Lie {
    Index,
    Manifest,
    Config,
    Layer,
}

const BASE_LAYERS: [&[u8]; 2] = [b"the first layer, gzipped", b"the second one"];

/// Puts the base into `holds`, for amd64 and arm64, and gives its index's
/// digest.
fn put_base(holds: &mut Holds, base: &Base) -> String {
    let (manifest_type, config_type, layer_type) = if base.docker {
        (
            "application/vnd.docker.distribution.manifest.v2+json",
            "application/vnd.docker.container.image.v1+json",
            "application/vnd.docker.image.rootfs.diff.tar.gzip",
        )
    } else {
        (
            OCI_MANIFEST,
            "application/vnd.oci.image.config.v1+json",
            "application/vnd.oci.image.layer.v1.tar+gzip",
        )
    };
    let mut entries = Vec::new();
    for architecture in ["amd64", "arm64"] {
        let mut config = json!({
            "architecture": architecture, "os": "linux", "variant": "v8",
            "created": "2026-11-05T18:01:07Z",
            "config": {
                "Env": ["PATH=/usr/bin:/bin"], "Cmd": ["/bin/sh"], "WorkingDir": "/",
                "Labels": { "base": "kept" },
            },
            "rootfs": { "type": "layers", "diff_ids": ["sha256:d1", "sha256:d2"] },
            "history": [{ "created_by": "ADD a" }, { "created_by": "ADD b" }],
        });
        if base.no_history {
            config.as_object_mut().expect("config").remove("history");
        }
        let config = serde_json::to_vec(&config).expect("JSON");
        let config_digest = holds.put_blob(&config);
        let layers: Vec<Value> = BASE_LAYERS
            .iter()
            .map(|layer| {
                let digest = holds.put_blob(layer);
                json!({ "mediaType": layer_type, "digest": digest, "size": layer.len() })
            })
            .collect();
        let manifest = serde_json::to_vec(&json!({
            "schemaVersion": 2, "mediaType": manifest_type,
            "config": { "mediaType": config_type, "digest": config_digest, "size": config.len() },
            "layers": layers,
            "annotations": { "what": "the base" },
        }))
        .expect("JSON");
        let digest = holds.put_manifest("library/alpine", manifest_type, &manifest);
        entries.push(json!({
            "mediaType": manifest_type, "digest": digest, "size": manifest.len(),
            "platform": { "os": "linux", "architecture": architecture },
        }));
        match base.lies_about {
            Some(Lie::Manifest) => {
                let key = ("library/alpine".to_owned(), digest);
                let held = holds.manifests.get_mut(&key).expect("the manifest");
                held.1.push(b' ');
            }
            Some(Lie::Config) => {
                // Still JSON, and still the platform's: its bytes alone differ.
                holds.blobs.get_mut(&config_digest).expect("it").push(b' ');
            }
            _ => {}
        }
    }
    if let Some(Lie::Layer) = base.lies_about {
        let digest = sha256(BASE_LAYERS[1]);
        holds.blobs.insert(digest, b"another one".to_vec());
    }
    let index = serde_json::to_vec(&json!({
        "schemaVersion": 2, "mediaType": OCI_INDEX, "manifests": entries,
    }))
    .expect("JSON");
    let digest = holds.put_manifest("library/alpine", OCI_INDEX, &index);
    if let Some(Lie::Index) = base.lies_about {
        let key = ("library/alpine".to_owned(), digest.clone());
        holds
            .manifests
            .get_mut(&key)
            .expect("the index")
            .1
            .push(b' ');
    }
    digest
}

/// The base's registry, which anyone reads, and the person's, which asks
/// for credentials.
struct Registries {
    from: Served,
    to: Served,
    base: String,
}

impl Registries {
    async fn new(base: &Base) -> Self {
        let from = Served::open().await;
        let digest = put_base(&mut from.holds(), base);
        let to = Served::asking(USER, TOKEN).await;
        let base = format!("docker.io/library/alpine:3.22@{digest}");
        Self { from, to, base }
    }

    async fn made(
        &self,
        architecture: &str,
        credentials: &CredentialSource,
    ) -> Result<Appended, AppendError> {
        let labels = [
            ("dev.tenir.pass".to_owned(), "2 of 2".to_owned()),
            ("base2".to_owned(), "it's new".to_owned()),
        ];
        append(&Append {
            base: &self.base,
            to: &format!("{}/lab/echo:1.0", self.to.host()),
            architecture,
            file: File {
                from: "agent",
                path: "/usr/local/bin/agent",
                mode: 0o755,
                contents: AGENT,
            },
            labels: &labels,
            entrypoint: &["/usr/local/bin/agent".to_owned()],
            credentials,
            endpoints: &[format!("docker.io=http://{}", self.from.host())
                .parse()
                .expect("an endpoint")],
        })
        .await
    }

    fn file(&self) -> tempfile::NamedTempFile {
        let mut file = tempfile::NamedTempFile::new().expect("temp file");
        file.write_all(format!("{USER}:{TOKEN}").as_bytes())
            .expect("write");
        file
    }

    async fn pushed(&self) -> Result<Appended, AppendError> {
        self.pushed_for("arm64").await
    }

    async fn pushed_for(&self, architecture: &str) -> Result<Appended, AppendError> {
        let file = self.file();
        let credentials = CredentialSource::Registry {
            path: file.path().to_owned(),
            host: self.to.host(),
        };
        self.made(architecture, &credentials).await
    }
}

#[tokio::test]
async fn the_image_is_the_base_s_with_one_layer_its_labels_and_its_command() {
    let registries = Registries::new(&Base::default()).await;
    let made = registries.pushed().await.expect("made");
    let to = registries.to.holds();
    // Under its tag and its digest alike, and what was said of it.
    let (manifest, digest) = to.manifest("lab/echo", "1.0");
    assert_eq!(to.manifest("lab/echo", &digest).1, digest);
    assert_eq!(made.digest, digest);
    assert_eq!(
        made.image,
        format!("{}/lab/echo:1.0@{digest}", registries.to.host())
    );
    assert_eq!(made.pushed, 4, "two base layers, the file's and the config");
    assert_eq!(manifest["mediaType"], OCI_MANIFEST);
    assert!(manifest.get("annotations").is_none(), "{manifest:#}");
    // The base's layers, byte for byte, and one more.
    let layers = manifest["layers"].as_array().expect("layers");
    assert_eq!(layers.len(), 3);
    for (layer, bytes) in layers.iter().zip(BASE_LAYERS) {
        assert_eq!(layer["digest"], sha256(bytes).as_str());
        assert_eq!(to.blobs[&sha256(bytes)], bytes);
    }
    let last = layers[2]["digest"].as_str().expect("digest");
    assert_eq!(last, made.layer);
    assert_eq!(
        layers[2]["mediaType"],
        "application/vnd.oci.image.layer.v1.tar+gzip"
    );
    assert_eq!(layers[2]["size"], to.blobs[last].len());

    // gunzip, as another program reads it, and the tar inside.
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(dir.path().join("layer.tar.gz"), &to.blobs[last]).expect("layer");
    let run = |program: &str, args: &[&str]| {
        let output = std::process::Command::new(program)
            .args(args)
            .current_dir(dir.path())
            .output()
            .expect(program);
        assert!(output.status.success(), "{output:?}");
        output.stdout
    };
    let tar = run("gzip", &["-dc", "layer.tar.gz"]);
    assert_eq!(
        run("tar", &["-xzOf", "layer.tar.gz", "usr/local/bin/agent"]),
        AGENT
    );
    // The last header: the mode, root, and the size.
    let at = tar.len() - 1024 - 512 - 512;
    let field = |from: usize, to: usize| {
        String::from_utf8(tar[at + from..at + to].to_vec())
            .expect("text")
            .trim_end_matches('\0')
            .to_owned()
    };
    assert_eq!(field(0, 100), "usr/local/bin/agent");
    assert_eq!(field(100, 108), "0000755");
    assert_eq!(field(108, 116), "0000000");
    assert_eq!(field(116, 124), "0000000");

    // The base's config, with the layer's digest uncompressed.
    let config_digest = manifest["config"]["digest"].as_str().expect("digest");
    let config_bytes = &to.blobs[config_digest];
    assert_eq!(manifest["config"]["size"], config_bytes.len());
    let config: Value = serde_json::from_slice(config_bytes).expect("JSON");
    assert_eq!(
        config,
        json!({
            "architecture": "arm64", "os": "linux", "variant": "v8",
            "created": "2026-11-05T18:01:07Z",
            // An ENTRYPOINT drops the base's CMD, as a builder does.
            "config": {
                "Env": ["PATH=/usr/bin:/bin"], "WorkingDir": "/",
                "Entrypoint": ["/usr/local/bin/agent"],
                "Labels": { "base": "kept", "base2": "it's new", "dev.tenir.pass": "2 of 2" },
            },
            "rootfs": { "type": "layers", "diff_ids": ["sha256:d1", "sha256:d2", sha256(&tar)] },
            "history": [
                { "created_by": "ADD a" },
                { "created_by": "ADD b" },
                { "created_by": "COPY agent /usr/local/bin/agent", "comment": "tenir" },
                { "created_by": "LABEL dev.tenir.pass=2 of 2", "comment": "tenir", "empty_layer": true },
                { "created_by": "LABEL base2=it's new", "comment": "tenir", "empty_layer": true },
                { "created_by": "ENTRYPOINT [\"/usr/local/bin/agent\"]", "comment": "tenir", "empty_layer": true },
            ],
        })
    );
}

#[tokio::test]
async fn the_base_is_read_as_anyone_and_the_push_is_signed() {
    let registries = Registries::new(&Base::default()).await;
    // The file has credentials for Docker Hub too, which stay here.
    let both = tempfile::NamedTempFile::new().expect("temp file");
    let auth = base64::engine::general_purpose::STANDARD.encode(format!("{USER}:{TOKEN}"));
    let auths = json!({ "auths": {
        "https://index.docker.io/v1/": { "auth": auth },
        registries.to.host(): { "auth": auth },
    } });
    std::fs::write(both.path(), auths.to_string()).expect("write");
    let made = registries
        .made("arm64", &CredentialSource::File(both.path().to_owned()))
        .await
        .expect("made");
    for request in registries.from.requests().await {
        assert!(
            request.headers.get("authorization").is_none(),
            "{request:?}"
        );
    }
    assert!(!format!("{made:?}").contains(TOKEN));
    // Even a base that asks for credentials gets none of the file's.
    let asking = Served::asking(USER, TOKEN).await;
    put_base(&mut asking.holds(), &Base::default());
    let registries = Registries {
        from: asking,
        ..registries
    };
    let error = registries
        .made("arm64", &CredentialSource::File(both.path().to_owned()))
        .await
        .expect_err("read as anyone");
    assert!(
        matches!(
            &error,
            AppendError::Base(WrapError::Unreadable {
                access: Access::Denied { .. },
                ..
            })
        ),
        "{error:?}"
    );
    for request in registries.from.requests().await {
        assert!(request.headers.get("authorization").is_none());
    }
    let registries = Registries::new(&Base::default()).await;

    // Without the credentials nothing is pushed, and what is said does not
    // hold them; nor does it when they are wrong.
    let wrong = tempfile::NamedTempFile::new().expect("temp file");
    std::fs::write(wrong.path(), format!("{USER}:{TOKEN}-of-another")).expect("write");
    let to = Served::asking(USER, TOKEN).await;
    let registries = Registries { to, ..registries };
    for credentials in [
        CredentialSource::None,
        CredentialSource::Registry {
            path: wrong.path().to_owned(),
            host: registries.to.host(),
        },
    ] {
        let error = registries
            .made("arm64", &credentials)
            .await
            .expect_err("refused");
        assert!(
            matches!(
                &error,
                AppendError::Unwritable {
                    access: Access::Denied { .. },
                    ..
                }
            ),
            "{error:?}"
        );
        assert!(!format!("{error} {error:?}").contains(TOKEN), "{error:?}");
    }
    assert!(registries.to.holds().blobs.is_empty());
    assert!(registries.to.holds().manifests.is_empty());
}

#[tokio::test]
async fn the_image_goes_to_a_registry_that_takes_one_request_a_blob() {
    let registries = Registries {
        to: Served::asking_and_taking(USER, TOKEN, ANYTHING).await,
        ..Registries::new(&Base::default()).await
    };
    let made = registries.pushed().await.expect("made");
    assert_eq!(made.pushed, 4);
    let (_, digest) = registries.to.holds().manifest("lab/echo", "1.0");
    assert_eq!(digest, made.digest);
}

#[tokio::test]
async fn the_same_again_gives_the_same_digest_and_pushes_no_blob() {
    let registries = Registries::new(&Base::default()).await;
    let first = registries.pushed().await.expect("made");
    let again = registries.pushed().await.expect("made again");
    assert_eq!(again.digest, first.digest);
    assert_eq!(again.pushed, 0);
    // Another architecture has another config, and the same layers here.
    let amd64 = registries.pushed_for("amd64").await.expect("amd64");
    assert_ne!(amd64.digest, first.digest);
    assert_eq!((amd64.layer, amd64.pushed), (first.layer, 1));
}

#[tokio::test]
async fn a_base_that_is_not_its_digest_is_refused_before_a_push() {
    for lie in [Lie::Index, Lie::Manifest, Lie::Config, Lie::Layer] {
        let registries = Registries::new(&Base {
            lies_about: Some(lie),
            ..Base::default()
        })
        .await;
        let error = registries.pushed().await.expect_err("refused");
        match lie {
            Lie::Layer => assert!(
                matches!(&error, AppendError::Digest { wanted, found, .. }
                    if *wanted == sha256(BASE_LAYERS[1]) && *found == sha256(b"another one")),
                "{error:?}"
            ),
            _ => assert!(
                matches!(&error, AppendError::Base(WrapError::Unreadable { .. }))
                    && error.to_string().contains("igest"),
                "{error:?}"
            ),
        }
        assert_eq!(registries.to.writes().await, Vec::<String>::new());
    }
    // A base whose digest nobody serves is refused the same way.
    let mut registries = Registries::new(&Base::default()).await;
    registries.base = format!("docker.io/library/alpine:3.22@{}", sha256(b"no such base"));
    let error = registries.pushed().await.expect_err("refused");
    assert!(
        matches!(
            &error,
            AppendError::Base(WrapError::Unreadable {
                access: Access::Missing,
                ..
            })
        ),
        "{error:?}"
    );
    assert_eq!(registries.to.writes().await, Vec::<String>::new());
    registries.base = "docker.io/library/alpine:3.22".to_owned();
    let error = registries.pushed().await.expect_err("refused");
    assert!(matches!(error, AppendError::NotPinned { .. }), "{error:?}");
}

#[tokio::test]
async fn an_architecture_the_base_lacks_is_refused_with_those_it_has() {
    let registries = Registries::new(&Base::default()).await;
    let error = registries.pushed_for("loong64").await.expect_err("refused");
    assert!(
        matches!(&error, AppendError::Base(WrapError::NoPlatform { wanted, found, .. })
            if wanted == "loong64" && *found == ["linux/amd64", "linux/arm64"]),
        "{error:?}"
    );
    assert_eq!(registries.to.writes().await, Vec::<String>::new());
}

#[tokio::test]
async fn a_docker_base_gives_a_docker_image_and_no_history_stays_none() {
    let registries = Registries::new(&Base {
        docker: true,
        no_history: true,
        ..Base::default()
    })
    .await;
    registries.pushed().await.expect("made");
    let to = registries.to.holds();
    let (manifest, _) = to.manifest("lab/echo", "1.0");
    let types: Vec<&str> = std::iter::once(&manifest)
        .chain([&manifest["config"]])
        .chain(manifest["layers"].as_array().expect("layers"))
        .filter_map(|d| d["mediaType"].as_str())
        .collect();
    let gzip = "application/vnd.docker.image.rootfs.diff.tar.gzip";
    assert_eq!(
        types,
        [
            "application/vnd.docker.distribution.manifest.v2+json",
            "application/vnd.docker.container.image.v1+json",
            gzip,
            gzip,
            gzip,
        ]
    );
    let held = &to.blobs[manifest["config"]["digest"].as_str().expect("digest")];
    let config: Value = serde_json::from_slice(held).expect("JSON");
    assert!(config.get("history").is_none());
}

/// The sample's own base, from Docker Hub as anyone: run with
/// `--ignored`.
#[tokio::test]
#[ignore = "reads Docker Hub"]
async fn the_sample_s_base_is_read_from_docker_hub() {
    let dockerfile = include_str!("../../../fixtures/agents/echo/Dockerfile");
    let base = dockerfile
        .lines()
        .find_map(|line| line.strip_prefix("FROM "))
        .expect("FROM");
    let to = Served::open().await;
    for architecture in ["amd64", "arm64"] {
        let made = append(&Append {
            base,
            to: &format!("{}/lab/echo:{architecture}", to.host()),
            architecture,
            file: File {
                from: "agent",
                path: "/usr/local/bin/agent",
                mode: 0o755,
                contents: AGENT,
            },
            labels: &[],
            entrypoint: &["/usr/local/bin/agent".to_owned()],
            credentials: &CredentialSource::None,
            endpoints: &[],
        })
        .await
        .expect("made");
        let holds = to.holds();
        let (manifest, digest) = holds.manifest("lab/echo", architecture);
        assert_eq!(digest, made.digest);
        for layer in manifest["layers"].as_array().expect("layers") {
            let digest = layer["digest"].as_str().expect("digest");
            assert_eq!(layer["size"], holds.blobs[digest].len());
        }
        let config = &holds.blobs[manifest["config"]["digest"].as_str().expect("digest")];
        let config: Value = serde_json::from_slice(config).expect("JSON");
        assert_eq!(config["architecture"], architecture);
        // The base's layer, uncompressed, is what its config says it is.
        let base = manifest["layers"][0]["digest"].as_str().expect("digest");
        let dir = tempfile::tempdir().expect("temp dir");
        let at = dir.path().join("base.gz");
        std::fs::write(&at, &holds.blobs[base]).expect("layer");
        let tar = std::process::Command::new("gzip")
            .arg("-dc")
            .arg(&at)
            .output()
            .expect("gzip");
        assert_eq!(
            config["rootfs"]["diff_ids"][0],
            sha256(&tar.stdout).as_str()
        );
    }
}
