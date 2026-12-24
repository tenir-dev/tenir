// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The packs the suite's keeper and gate use: those that ship with Tenir,
//! and the packs a scenario adds for a fault of its own.

use std::path::Path;
use std::sync::Mutex;

use anyhow::Context as _;
use tenir_packs::Index;

static ADDED: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// Adds the pack under `suite/packs/<name>` to what the keeper and the gate
/// load from now on.
pub fn add(name: &str) -> anyhow::Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("packs");
    let mut files = Vec::new();
    for entry in walk(&root.join(name))? {
        let relative = entry
            .strip_prefix(&root)?
            .to_string_lossy()
            .replace('\\', "/");
        files.push((relative, std::fs::read_to_string(&entry)?));
    }
    ADDED.lock().expect("the packs").extend(files);
    Ok(())
}

fn walk(dir: &Path) -> anyhow::Result<Vec<std::path::PathBuf>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            out.extend(walk(&path)?);
        } else {
            out.push(path);
        }
    }
    Ok(out)
}

/// Puts the previous release's `name` pack, kept under
/// `suite/packs/previous/<name>`, in place of this release's, until
/// `forget(name)`.
pub fn previous(name: &str) -> anyhow::Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("packs/previous");
    let mut files = Vec::new();
    for entry in walk(&root.join(name))? {
        let relative = entry
            .strip_prefix(&root)?
            .to_string_lossy()
            .replace('\\', "/");
        files.push((relative, std::fs::read_to_string(&entry)?));
    }
    anyhow::ensure!(!files.is_empty(), "no previous {name} pack");
    ADDED.lock().expect("the packs").extend(files);
    Ok(())
}

/// Puts llm-d's inference simulator where the kserve pack pins the model
/// server's image, and says so: `suite/cluster/models-engine.sh` pushed it
/// under the server's own name and tag, so the digest alone changes. Only the
/// suite's copy of the pack does, until [`forget_all`]: no charter, flag or
/// variable of Tenir's names another server.
pub fn simulated_engine(image: &str) -> anyhow::Result<()> {
    let digest = image
        .split_once('@')
        .map(|(_, digest)| digest)
        .with_context(|| format!("{image} names no digest"))?;
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../packs/kserve/pack.yaml");
    let (pack, server) = with_server_at(&std::fs::read_to_string(file)?, digest)?;
    println!("  SIMULATED: in place of the model server {server} runs {image}");
    ADDED
        .lock()
        .expect("the packs")
        .push(("kserve/pack.yaml".to_owned(), pack));
    Ok(())
}

/// The kserve pack's text with the model server's image at `digest`, and the
/// image it named before.
fn with_server_at(pack: &str, digest: &str) -> anyhow::Result<(String, String)> {
    let servers: Vec<&str> = pack
        .lines()
        .filter_map(|line| line.strip_prefix("  server: "))
        .collect();
    let [server] = servers[..] else {
        anyhow::bail!("the kserve pack pins {} images named server", servers.len());
    };
    let (name, _) = server
        .split_once('@')
        .with_context(|| format!("{server} names no digest"))?;
    Ok((
        pack.replace(server, &format!("{name}@{digest}")),
        server.to_owned(),
    ))
}

/// Takes the keeper's Deployment out of the suite's copy of the tenir pack,
/// with the check that it runs, until [`forget_all`]. A scenario whose keeper
/// carries the component `tenir`, as `tenir keeper` does, then has all of a
/// real installation on its cluster, the keeper's rights with it, while the
/// one keeper there is the suite's own process.
pub fn without_the_keeper() -> anyhow::Result<()> {
    let file = |name: &str| {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../packs/tenir");
        std::fs::read_to_string(root.join(name)).with_context(|| format!("the tenir pack's {name}"))
    };
    let (pack, keeper) =
        without_its_deployment(&file("pack.yaml")?, &file("templates/keeper.yaml")?)?;
    println!("  LEFT OUT: the Deployment tenir-keeper, since the keeper is this process");
    ADDED.lock().expect("the packs").extend([
        ("tenir/pack.yaml".to_owned(), pack),
        ("tenir/templates/keeper.yaml".to_owned(), keeper),
    ]);
    Ok(())
}

/// The tenir pack's text without the check of the keeper's Deployment, and
/// the text of the template with that Deployment without it.
fn without_its_deployment(pack: &str, keeper: &str) -> anyhow::Result<(String, String)> {
    const DEPLOYMENT: &str = "---\napiVersion: apps/v1\nkind: Deployment\n";
    let (settings, deployment) = keeper
        .split_once(DEPLOYMENT)
        .context("the tenir pack's keeper.yaml has no Deployment")?;
    anyhow::ensure!(
        !deployment.contains("\n---\n"),
        "the tenir pack's keeper.yaml has more than a Deployment after it"
    );
    let (steps, checks) = pack
        .split_once("\nchecks:\n")
        .context("the tenir pack has no checks")?;
    anyhow::ensure!(
        checks.matches("- id: ").count() == 1 && checks.contains("name: tenir-keeper }"),
        "the tenir pack checks more than the keeper's Deployment:\n{checks}"
    );
    let steps = steps.replace("      checks: [keeper]\n", "");
    anyhow::ensure!(
        !steps.contains(" checks: "),
        "a step of the tenir pack has other checks"
    );
    Ok((format!("{steps}\n"), settings.to_owned()))
}

/// Drops every pack a scenario added or put in place, so that one
/// scenario's packs, even one that failed, never reach the next.
pub fn forget_all() {
    ADDED.lock().expect("the packs").clear();
}

/// Drops what was put in place of `name`'s pack.
pub fn forget(name: &str) {
    let prefix = format!("{name}/");
    ADDED
        .lock()
        .expect("the packs")
        .retain(|(path, _)| !path.starts_with(&prefix));
}

pub fn index() -> anyhow::Result<Index> {
    Index::builtin_with(ADDED.lock().expect("the packs").clone())
        .map_err(|e| anyhow::anyhow!("the packs: {e:?}"))
}

#[cfg(test)]
mod tests {
    use super::{with_server_at, without_its_deployment};

    /// The simulator takes the server's place under the server's own name and
    /// tag, by which the preset's image is found, and nothing else changes.
    #[test]
    fn the_simulator_changes_the_servers_digest_alone() {
        let digest = format!("sha256:{}", "5".repeat(64));
        let pack = include_str!("../../packs/kserve/pack.yaml");
        let (changed, server) = with_server_at(pack, &digest).expect("the pack pins a server");
        let differs: Vec<(&str, &str)> = pack
            .lines()
            .zip(changed.lines())
            .filter(|(before, after)| before != after)
            .collect();
        let (name, _) = server.split_once('@').expect("pinned by digest");
        assert_eq!(
            differs,
            [(
                format!("  server: {server}").as_str(),
                format!("  server: {name}@{digest}").as_str()
            )]
        );
        assert_eq!(pack.lines().count(), changed.lines().count());
    }

    /// The Deployment and its check go, and nothing else of the pack.
    #[test]
    fn the_tenir_pack_loses_the_keepers_deployment_alone() {
        let pack = include_str!("../../packs/tenir/pack.yaml");
        let keeper = include_str!("../../packs/tenir/templates/keeper.yaml");
        let (less, settings) = without_its_deployment(pack, keeper).expect("the tenir pack");
        assert!(settings.contains("kind: ConfigMap") && !settings.contains("Deployment"));
        let gone: Vec<&str> = pack.lines().filter(|l| !less.contains(l)).collect();
        let of_the_check = ["checks:", "      checks: [keeper]"];
        assert!(
            gone.iter()
                .all(|l| of_the_check.contains(l) || l.contains("name: tenir-keeper }")),
            "{gone:?}"
        );
        let index = tenir_packs::Index::builtin_with([
            ("tenir/pack.yaml".to_owned(), less),
            ("tenir/templates/keeper.yaml".to_owned(), settings),
        ])
        .expect("the packs");
        let tenir = index.get("tenir").expect("the tenir pack");
        assert!(tenir.checks.is_empty());
        assert_eq!(tenir.steps.install[0].renders.len(), 8);
    }
}
