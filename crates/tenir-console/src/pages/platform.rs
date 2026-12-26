// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The Platform page: what Tenir built here, why, and what it wants from
//! ops. In this order: the sentence about Tenir; the decisions that wait for
//! ops; the changes on their way; the components; what the charter's pins
//! hold back; the charter, as its card; and each team's allocation with
//! what its workloads use of it.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, Method, Uri};
use axum::response::Response;
use serde::Serialize;
use tenir_api::leaving::gpus;
use tenir_chat::MatterKind;
use tenir_record::Name;
use tenir_record::charter::{Authority, Charter};
use tenir_record::values::Quantity;

use super::facts::record_facts;
use super::home::{MatterLine, joined, line_of};
use super::tenir::{Sentence, sentence};
use super::workload::Row;
use super::{Looked, Shell};
use crate::server::{Console, no_session};

#[derive(Debug, Clone, Serialize)]
pub struct ComponentRow {
    pub name: String,
    pub version: String,
    pub why: String,
    pub more: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OnItsWay {
    pub summary: String,
    pub class: String,
    pub workloads: String,
    pub waits: String,
    pub href: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Share {
    pub team: String,
    pub share: String,
    pub used: String,
}

#[derive(Serialize)]
struct Page {
    title: &'static str,
    shell: Shell,
    read: bool,
    /// Whether ops hold Tenir.
    held: bool,
    tenir: Option<Sentence>,
    for_ops: Vec<MatterLine>,
    on_its_way: Vec<OnItsWay>,
    components: Vec<ComponentRow>,
    blocked: Vec<String>,
    charter: Vec<Row>,
    charter_file: Option<String>,
    shares: Vec<Share>,
}

fn classes(charter: &Charter, authority: Authority) -> String {
    let names: Vec<String> = charter
        .classes()
        .filter(|c| charter.authority(*c) == authority)
        .map(|c| c.as_str().to_owned())
        .collect();
    if names.is_empty() {
        "nothing".to_owned()
    } else {
        names.join(", ")
    }
}

/// The charter's card, in the website's rows, with the console's own.
pub fn charter_card(charter: &Charter) -> Vec<Row> {
    let row = |label: &str, value: String| Row {
        label: label.to_owned(),
        value,
    };
    let may_run: Vec<String> = charter
        .may_run
        .iter()
        .map(|m| {
            format!(
                "{} in {}",
                serde_json::to_value(m.kind)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default(),
                serde_json::to_value(m.sandbox)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default()
            )
        })
        .collect();
    let allocations: Vec<String> = charter
        .allocations
        .iter()
        .map(|(team, a)| {
            let expires = a
                .expires_after
                .as_ref()
                .map_or(String::new(), |d| format!(", for {d}"));
            format!(
                "{team}: {} CPU, {} memory, {} at once{expires}",
                a.cpu, a.memory, a.at_once
            )
        })
        .collect();
    let reach: Vec<String> = charter
        .reach
        .iter()
        .map(|(team, r)| {
            let mut what: Vec<String> = r
                .credentials
                .iter()
                .map(|c| format!("credential {c}"))
                .collect();
            what.extend(r.hosts.iter().map(|h| h.to_string()));
            format!(
                "{team}: {}",
                if what.is_empty() {
                    "nothing".to_owned()
                } else {
                    what.join(", ")
                }
            )
        })
        .collect();
    let mut reuse = Vec::new();
    if let Some(gitops) = &charter.must_reuse.gitops {
        reuse.push(format!(
            "GitOps: {}",
            serde_json::to_value(gitops)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default()
        ));
    }
    if let Some(registry) = charter.registry() {
        reuse.push(format!("registry: {}", registry.wraps()));
        if let Some(mirror) = registry.mirror().filter(|m| *m != registry.wraps()) {
            reuse.push(format!("pack images from: {mirror}"));
        }
    }
    let console = match &charter.console {
        Some(c) if c.act_for_people => {
            format!("at {}; people act there in their own name", c.address)
        }
        Some(c) => format!(
            "at {}; people look, ask and ask for things there, and act in their own name elsewhere",
            c.address
        ),
        None => "none".to_owned(),
    };
    vec![
        row("May run", may_run.join(", ")),
        row(
            "Allocations",
            if allocations.is_empty() {
                "none".into()
            } else {
                allocations.join("; ")
            },
        ),
        row(
            "May reach",
            if reach.is_empty() {
                "nothing beyond the platform".into()
            } else {
                reach.join("; ")
            },
        ),
        row(
            "Must reuse",
            if reuse.is_empty() {
                "nothing".into()
            } else {
                reuse.join("; ")
            },
        ),
        row("Tenir alone", classes(charter, Authority::Alone)),
        row("Ask ops first", classes(charter, Authority::Ask)),
        row("Never", classes(charter, Authority::Never)),
        row(
            "Tenir",
            format!(
                "{} as {}",
                if charter.is_held() {
                    "held by ops"
                } else {
                    "active"
                },
                charter.bot
            ),
        ),
        row("Console", console),
    ]
}

fn add(total: &mut (u128, u128, u32), cpu: &Quantity, memory: &Quantity, at_once: u32) {
    total.0 += cpu.millis();
    total.1 += memory.millis();
    total.2 += at_once;
}

fn cpu_words(millis: u128) -> String {
    if millis.is_multiple_of(1000) {
        format!("{}", millis / 1000)
    } else {
        format!("{millis}m")
    }
}

fn memory_words(millis: u128) -> String {
    let bytes = millis / 1000;
    let gib = 1u128 << 30;
    let mib = 1u128 << 20;
    if bytes.is_multiple_of(gib) {
        format!("{}Gi", bytes / gib)
    } else if bytes.is_multiple_of(mib) {
        format!("{}Mi", bytes / mib)
    } else {
        format!("{bytes} bytes")
    }
}

/// `GET /platform`.
pub async fn page(
    State(console): State<Arc<Console>>,
    method: Method,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let Some(reader) = console.reader(&headers) else {
        return no_session(&console, &method, &headers, &uri);
    };
    let looked = Looked::read(&console).await;
    let shell = Shell::new(&console, &reader, "platform", &looked);
    let (Ok(status), Ok(record)) = (&looked.status, &looked.record) else {
        return console.views.ok(
            "platform.html",
            &Page {
                title: "Platform",
                shell,
                read: false,
                held: false,
                tenir: None,
                for_ops: Vec::new(),
                on_its_way: Vec::new(),
                components: Vec::new(),
                blocked: Vec::new(),
                charter: Vec::new(),
                charter_file: None,
                shares: Vec::new(),
            },
        );
    };
    let facts = record_facts(record, &console.config.cluster);
    let for_ops: Vec<MatterLine> = looked
        .open_matters()
        .into_iter()
        .filter(|m| match m.kind {
            MatterKind::Change => m
                .waiting
                .as_ref()
                .is_some_and(|w| w.waits_for.contains("from ops")),
            _ => m
                .asked
                .as_ref()
                .is_some_and(|a| a.is_open() && a.owner == "ops"),
        })
        .map(|matter| line_of(record, matter))
        .collect();
    let on_its_way: Vec<OnItsWay> = facts
        .entries()
        .into_iter()
        .filter(|(_, e)| e.outcome.is_none() && !e.summary.starts_with("Prove "))
        .map(|(id, entry)| {
            let change = entry.steps.iter().rev().find_map(|s| s.change.clone());
            let number = change
                .as_deref()
                .and_then(|c| c.rsplit_once('#'))
                .and_then(|(_, n)| n.parse::<u64>().ok());
            let gate = number.and_then(|n| status.changes.iter().find(|c| c.number == n));
            let step = entry.steps.last();
            OnItsWay {
                summary: entry.summary.clone(),
                class: entry.class.to_string(),
                workloads: joined(
                    &entry
                        .workloads
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>(),
                ),
                waits: match (gate, step) {
                    (Some(c), _) if c.gate_run.is_some() => {
                        format!("at #{}, which is not judged yet", c.number)
                    }
                    (Some(c), _) if c.gate == "pending" => {
                        format!("at #{}, which waits for its checks", c.number)
                    }
                    (Some(c), _) if c.gate == "passed" => {
                        format!("at #{}, which waits to merge", c.number)
                    }
                    (Some(c), _) => format!("at #{}: {}", c.number, c.gate),
                    (None, Some(step)) => match step.result {
                        Some(tenir_record::changelog::StepResult::Passed) => {
                            format!("after its step {}, which passed", step.id)
                        }
                        Some(_) => format!("at its step {}, which did not pass", step.id),
                        None => format!("at its step {}", step.id),
                    },
                    (None, None) => "being planned".to_owned(),
                },
                href: format!("/changelog/{id}"),
            }
        })
        .collect();
    let components: Vec<ComponentRow> = status
        .components
        .iter()
        .map(|c| {
            let mut more = Vec::new();
            if let Some(pin) = &c.pin {
                more.push(format!("pinned at {pin}"));
            }
            if let Some(changing) = &c.changing {
                more.push(format!("changing: {changing}"));
            }
            ComponentRow {
                name: c.name.clone(),
                version: c.version.clone(),
                why: c.reason.clone(),
                more,
            }
        })
        .collect();
    let charter = facts.charter();
    let mut used: BTreeMap<String, (u128, u128, u32)> = BTreeMap::new();
    let mut held: BTreeMap<String, BTreeMap<Name, u32>> = BTreeMap::new();
    for (w, dir) in &record.workloads {
        for (kind, count) in dir.workload.model.iter().flat_map(|model| &model.gpus) {
            let of = held.entry(w.team.to_string()).or_default();
            *of.entry(kind.clone()).or_default() += count;
        }
        if let Some(a) = &dir.workload.allocation {
            add(
                used.entry(w.team.to_string()).or_default(),
                &a.cpu,
                &a.memory,
                a.at_once,
            );
        }
    }
    let shares: Vec<Share> = charter
        .map(|c| {
            c.allocations
                .iter()
                .filter(|(team, _)| team.as_str() != tenir_record::charter::DRAFT)
                .map(|(team, a)| {
                    let (cpu, memory, at_once) =
                        used.get(team.as_str()).copied().unwrap_or_default();
                    // Only a team that may serve models has GPUs.
                    let and = |of: Option<&BTreeMap<Name, u32>>| {
                        let of = of.and_then(gpus);
                        of.map_or_else(String::new, |of| format!(", {of}"))
                    };
                    Share {
                        team: team.to_string(),
                        share: format!(
                            "{} CPU, {} memory, {} at once{}",
                            a.cpu,
                            a.memory,
                            a.at_once,
                            and(Some(&a.gpus))
                        ),
                        used: format!(
                            "{} CPU, {} memory, {} at once{}, by its workloads at their most",
                            cpu_words(cpu),
                            memory_words(memory),
                            at_once,
                            and(held.get(team.as_str()))
                        ),
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let charter_file = charter.map(|c| {
        format!(
            "{}/blob/main/charter/{}.yaml",
            console.config.repository.url(),
            c.cluster
        )
    });
    console.views.ok(
        "platform.html",
        &Page {
            title: "Platform",
            shell,
            read: true,
            held: status.last["status"] == "held" || charter.is_some_and(Charter::is_held),
            tenir: Some(sentence(status)),
            for_ops,
            on_its_way,
            components,
            blocked: status.blocked.clone(),
            charter: charter.map(charter_card).unwrap_or_default(),
            charter_file,
            shares,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantities_add_up_in_kubernetes_words() {
        assert_eq!(cpu_words(4000), "4");
        assert_eq!(cpu_words(1500), "1500m");
        assert_eq!(memory_words(8u128 * (1 << 30) * 1000), "8Gi");
        assert_eq!(memory_words(896u128 * (1 << 20) * 1000), "896Mi");
    }
}
