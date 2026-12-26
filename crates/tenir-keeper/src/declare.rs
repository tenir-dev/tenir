// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Declarations: open pull requests that add an incomplete workload file,
//! from `tenir declare` or written by hand, of a task or of an agent. One
//! from a member of the workload's team is picked up for drafting; one from
//! anyone else gets a comment that says why, and nothing else. Each is picked up once: Tenir's
//! comment carries a mark, so a restarted keeper does not pick it up again,
//! and the draft finds the declarations that wait for it by their
//! `drafting` mark.

use tenir_githost::{ChangeRef, ChangeStatus, Comment, GitHost, Revision};
use tenir_record::charter::{Charter, WorkloadType};
use tenir_record::layout::RecordPath;
use tenir_record::values::WorkloadRef;
use tenir_record::workload::{Completeness, Workload};

use crate::{Error, RecordSource};

/// On Tenir's comment on a declaration it drafts.
pub const DRAFTING: &str = "<!-- tenir:declaration drafting -->";
/// On Tenir's comment on a declaration it refuses.
pub const REFUSED: &str = "<!-- tenir:declaration refused -->";
/// On Tenir's comment on a declaration of an agent, beside [`DRAFTING`]: the
/// status of its pull request says what an agent's draft waits for. A
/// keeper before this one wrote it alone, on a declaration it did not
/// draft; such a declaration is picked up again and drafted.
pub const AGENT: &str = "<!-- tenir:declaration agent -->";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declaration {
    pub change: ChangeRef,
    pub workload: WorkloadRef,
    pub author: String,
    /// The pull request's head, which holds the workload file.
    pub head: Revision,
    /// The image as declared.
    pub image: String,
    /// The workload file as declared.
    pub declared: Workload,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickedUp {
    /// From a member of the team: Tenir drafts it.
    Draft(Box<Declaration>),
    /// From someone else: the reason is on the pull request, and nothing else happens.
    Refused {
        change: ChangeRef,
        workload: WorkloadRef,
        author: String,
        reason: String,
    },
}

/// Whether a comment by the charter's bot carries `mark`. A mark that
/// anyone else writes counts for nothing.
pub fn marked(comments: &[Comment], charter: &Charter, mark: &str) -> bool {
    comments
        .iter()
        .any(|c| charter.bot.matches(&c.author) && c.body.contains(mark))
}

/// Whether Tenir has already answered this declaration. An agent that an
/// older keeper said it did not draft is not answered: it is drafted now.
pub fn answered(comments: &[Comment], charter: &Charter) -> bool {
    marked(comments, charter, DRAFTING) || marked(comments, charter, REFUSED)
}

/// Whether Tenir drafts a declaration of this type from its image. A model
/// has none, and [`crate::model::declared`] answers for it. Until models are
/// ready it adds nothing, and the gate says why on the pull request, as it
/// does for a service until services are.
pub fn drafts(kind: WorkloadType) -> bool {
    match kind {
        WorkloadType::Task | WorkloadType::Agent => true,
        WorkloadType::Model | WorkloadType::Service => false,
    }
}

/// Why Tenir does not draft `workload` for `author`, when it does not:
/// the author is not on the workload's team in the charter.
pub fn refusal(charter: &Charter, workload: &WorkloadRef, author: &str) -> Option<String> {
    let members = charter.people.teams.get(&workload.team);
    if members.is_some_and(|m| m.iter().any(|login| login.matches(author))) {
        return None;
    }
    Some(match members {
        Some(_) => format!(
            "{author} is not a member of {} in the charter, so Tenir does not draft `{workload}`. Ops can add them under `people.teams.{}`.",
            workload.team, workload.team
        ),
        None => format!(
            "{} is not a team in the charter, so Tenir does not draft `{workload}`.",
            workload.team
        ),
    })
}

/// Picks up the declarations that no comment of Tenir's answers yet, with
/// the charter that the main branch holds.
pub async fn pick_up<H, S>(host: &H, source: &S, charter: &Charter) -> Result<Vec<PickedUp>, Error>
where
    H: GitHost + Sync,
    S: RecordSource + Sync,
{
    pick_up_from(host.all_open_changes().await?, host, source, charter).await
}

/// [`pick_up`], from the open pull requests as the tick read them.
pub async fn pick_up_from<H, S>(
    open: Vec<ChangeStatus>,
    host: &H,
    source: &S,
    charter: &Charter,
) -> Result<Vec<PickedUp>, Error>
where
    H: GitHost + Sync,
    S: RecordSource + Sync,
{
    let mut picked = Vec::new();
    for status in open {
        if charter.bot.matches(&status.author) {
            continue;
        }
        let workloads: Vec<WorkloadRef> = status
            .paths
            .iter()
            .filter_map(|p| match RecordPath::parse(p) {
                Ok(RecordPath::Workload { team, name }) => Some(WorkloadRef { team, name }),
                _ => None,
            })
            .collect();
        if workloads.is_empty() {
            continue;
        }
        if answered(&host.comments(&status.change).await?, charter) {
            continue;
        }
        let (record, errors) = source.record(&status.head).await?;
        if !errors.is_empty() {
            // The gate reports what is wrong; Tenir answers once the file reads.
            continue;
        }
        for workload in workloads {
            let Some(dir) = record.workload(workload.team.as_str(), workload.name.as_str()) else {
                continue;
            };
            if dir.workload.completeness(dir.scenarios.len()) != Completeness::Declared {
                continue;
            }
            if !drafts(dir.workload.workload_type) {
                continue;
            }
            // Only a model names no image, and it is answered elsewhere.
            let Some(image) = dir.workload.image.as_ref().map(ToString::to_string) else {
                continue;
            };
            let refused = refusal(charter, &workload, &status.author);
            if let Some(reason) = refused {
                host.comment(&status.change, &format!("{reason}\n\n{REFUSED}"))
                    .await?;
                picked.push(PickedUp::Refused {
                    change: status.change.clone(),
                    workload,
                    author: status.author.clone(),
                    reason,
                });
            } else {
                let said = match dir.workload.workload_type {
                    WorkloadType::Agent => {
                        let stage = match charter.registry() {
                            Some(registry) => format!(
                                "copies it into {} by its digest with nothing added",
                                registry.wraps()
                            ),
                            None => {
                                "does not copy it, since the charter names no registry".to_owned()
                            }
                        };
                        format!(
                            "Tenir is drafting the agent `{workload}`: it inspects `{image}`, {stage}, tries it once where the trial needs nothing a person must approve, and posts the completed workload file on this pull request with what it read and what the trial found, or why it was not tried.\n\n{DRAFTING}\n{AGENT}"
                        )
                    }
                    WorkloadType::Task | WorkloadType::Model | WorkloadType::Service => {
                        format!(
                            "Tenir is drafting `{workload}`: it inspects `{image}`, wraps it, runs it once under the draft allocation, then posts its card here with the drafted files, which `tenir accept` commits in your name.\n\n{DRAFTING}"
                        )
                    }
                };
                host.comment(&status.change, &said).await?;
                picked.push(PickedUp::Draft(Box::new(Declaration {
                    change: status.change.clone(),
                    workload,
                    author: status.author.clone(),
                    head: status.head.clone(),
                    image,
                    declared: dir.workload.clone(),
                })));
            }
            // One answer per pull request.
            break;
        }
    }
    Ok(picked)
}
