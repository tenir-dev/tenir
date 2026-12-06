//! C9: a Rust client of ateapi.proto v1.0.1 calls the control API over TLS
//! with a service account token. Usage:
//!
//!   c9-client <host:port> <ca.pem> <token file> <sample image> [<viewer token file>]
//!
//! It prints one line per call: `C9 <call> <ms> <ok|code: message>`.

use std::time::Instant;

use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint};
use tonic::{Request, Status};

pub mod pb {
    tonic::include_proto!("substrate.ateapi.v1");
}
use pb::control_client::ControlClient;
use pb::*;

type Client = ControlClient<
    tonic::service::interceptor::InterceptedService<
        Channel,
        Box<dyn FnMut(Request<()>) -> Result<Request<()>, Status> + Send>,
    >,
>;

async fn channel(host: &str, ca: &[u8]) -> Result<Channel, Box<dyn std::error::Error>> {
    // The serving certificate names Services, not addresses: the server name
    // is the Service's, whatever address is dialled.
    let tls = ClientTlsConfig::new()
        .ca_certificate(Certificate::from_pem(ca))
        .domain_name("api.ate-system.svc");
    Ok(Endpoint::from_shared(format!("https://{host}"))?
        .tls_config(tls)?
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(300))
        .connect()
        .await?)
}

fn client(channel: Channel, token_file: Option<String>) -> Client {
    let add: Box<dyn FnMut(Request<()>) -> Result<Request<()>, Status> + Send> =
        Box::new(move |mut req: Request<()>| {
            if let Some(file) = &token_file {
                // Read on every call: the kubelet rotates the projected token.
                let token = std::fs::read_to_string(file)
                    .map_err(|e| Status::internal(format!("token file: {e}")))?;
                let value = format!("Bearer {}", token.trim())
                    .parse()
                    .map_err(|_| Status::internal("bad token"))?;
                req.metadata_mut().insert("authorization", value);
            }
            Ok(req)
        });
    ControlClient::with_interceptor(channel, add)
}

fn say<T>(what: &str, started: Instant, result: &Result<tonic::Response<T>, Status>) {
    let ms = started.elapsed().as_millis();
    match result {
        Ok(_) => println!("C9 {what} {ms}ms ok"),
        Err(s) => println!("C9 {what} {ms}ms {:?}: {}", s.code(), s.message()),
    }
}

fn actor_ref(atespace: &str, name: &str) -> Option<ObjectRef> {
    Some(ObjectRef { atespace: atespace.into(), name: name.into() })
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 5 {
        eprintln!("usage: c9-client <host:port> <ca.pem> <token file> <sample image> [<viewer token file>]");
        std::process::exit(64);
    }
    let (host, ca_file, token_file, image) = (&args[1], &args[2], &args[3], &args[4]);
    let ca = std::fs::read(ca_file)?;
    let ch = channel(host, &ca).await?;
    println!("C9 tls connect ok to {host}");
    let mut owner = client(ch.clone(), Some(token_file.clone()));
    let atespace = "c9";

    let t = Instant::now();
    let r = owner.list_atespaces(ListAtespacesRequest::default()).await;
    say("ListAtespaces", t, &r);

    let t = Instant::now();
    let r = owner
        .create_atespace(CreateAtespaceRequest {
            atespace: Some(Atespace {
                metadata: Some(ResourceMetadata { name: atespace.into(), ..Default::default() }),
            }),
        })
        .await;
    say("CreateAtespace", t, &r);

    let template = ActorTemplate {
        metadata: Some(ResourceMetadata { atespace: atespace.into(), name: "t1".into(), ..Default::default() }),
        containers: vec![Container {
            name: "agent".into(),
            image: image.clone(),
            env: vec![EnvVar { name: "PORT".into(), value: "80".into() }],
            wakeup_probe: Some(WakeupProbe {
                http_get: Some(HttpGetAction { path: "/healthz".into(), port: 80 }),
                timeout_seconds: 30,
            }),
            volume_mounts: vec![VolumeMount { name: "keep-0".into(), mount_path: "/data".into() }],
            ..Default::default()
        }],
        volumes: vec![Volume {
            name: "keep-0".into(),
            durable_dir: Some(DurableDirVolumeSource {}),
            ..Default::default()
        }],
        snapshot_config: Some(SnapshotConfig {
            preferred_fidelity: SnapshotFidelity::Volumes as i32,
            golden_snapshot_config: Some(GoldenSnapshotConfig {
                mode: GoldenSnapshotMode::Disabled as i32,
            }),
            ..Default::default()
        }),
        resources: Some(ResourceRequirements {
            limits: Some(Resources { cpu_millicores: 250, memory_bytes: 256 * 1024 * 1024 }),
        }),
        ..Default::default()
    };
    let t = Instant::now();
    let r = owner.create_actor_template(CreateActorTemplateRequest { actor_template: Some(template) }).await;
    say("CreateActorTemplate", t, &r);

    let t = Instant::now();
    let r = owner
        .create_actor(CreateActorRequest {
            actor: Some(Actor {
                metadata: Some(ResourceMetadata { atespace: atespace.into(), name: "a1".into(), ..Default::default() }),
                actor_template: actor_ref(atespace, "t1"),
                ..Default::default()
            }),
        })
        .await;
    say("CreateActor", t, &r);

    let state = |a: &Actor| {
        ActorState::try_from(a.status.as_ref().map(|s| s.state).unwrap_or(0))
            .map(|s| s.as_str_name())
            .unwrap_or("?")
    };
    let t = Instant::now();
    let r = owner.resume_actor(ResumeActorRequest { actor: actor_ref(atespace, "a1") }).await;
    say("ResumeActor (first start)", t, &r);
    if let Ok(resp) = &r {
        if let Some(a) = &resp.get_ref().actor {
            println!("C9 actor after resume: {}", state(a));
        }
    }

    let t = Instant::now();
    let r = owner
        .suspend_actor(SuspendActorRequest {
            actor: actor_ref(atespace, "a1"),
            options: Some(SuspendOptions { mode: DurabilityMode::Synchronous as i32 }),
        })
        .await;
    say("SuspendActor (synchronous)", t, &r);
    if let Ok(resp) = &r {
        if let Some(a) = &resp.get_ref().actor {
            println!(
                "C9 actor after suspend: {}, {} snapshot(s)",
                state(a),
                a.status.as_ref().map(|s| s.snapshots.len()).unwrap_or(0)
            );
        }
    }

    let t = Instant::now();
    let r = owner.resume_actor(ResumeActorRequest { actor: actor_ref(atespace, "a1") }).await;
    say("ResumeActor (from a snapshot)", t, &r);

    let t = Instant::now();
    let r = owner.revert_actor(RevertActorRequest { actor: actor_ref(atespace, "a1") }).await;
    say("RevertActor (of a running actor)", t, &r);

    let t = Instant::now();
    let r = owner.get_actor(GetActorRequest { actor: actor_ref(atespace, "a1") }).await;
    say("GetActor", t, &r);
    if let Ok(resp) = &r {
        println!("C9 actor now: {}", state(resp.get_ref()));
    }

    let t = Instant::now();
    let r = owner.list_actors(ListActorsRequest { atespace: atespace.into(), ..Default::default() }).await;
    say("ListActors", t, &r);

    // Without a token, and with another account's token.
    let mut nobody = client(ch.clone(), None);
    let t = Instant::now();
    let r = nobody.list_atespaces(ListAtespacesRequest::default()).await;
    say("ListAtespaces without a token", t, &r);
    if let Some(viewer) = args.get(5) {
        let mut v = client(ch.clone(), Some(viewer.clone()));
        let t = Instant::now();
        let r = v.create_atespace(CreateAtespaceRequest {
            atespace: Some(Atespace {
                metadata: Some(ResourceMetadata { name: "c9-not-allowed".into(), ..Default::default() }),
            }),
        })
        .await;
        say("CreateAtespace with a token that holds no role", t, &r);
        let t = Instant::now();
        let r = v.list_actors(ListActorsRequest { atespace: atespace.into(), ..Default::default() }).await;
        say("ListActors with a token that holds no role", t, &r);
    }

    let t = Instant::now();
    let r = owner
        .delete_actor(DeleteActorRequest { actor: actor_ref(atespace, "a1"), options: None })
        .await;
    say("DeleteActor", t, &r);
    let t = Instant::now();
    let r = owner
        .delete_actor_template(DeleteActorTemplateRequest {
            actor_template: actor_ref(atespace, "t1"),
            options: None,
        })
        .await;
    say("DeleteActorTemplate", t, &r);
    let t = Instant::now();
    let r = owner
        .delete_atespace(DeleteAtespaceRequest { atespace: actor_ref(atespace, atespace), options: None })
        .await;
    say("DeleteAtespace", t, &r);
    Ok(())
}
