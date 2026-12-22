# 10. Quality requirements

This page makes Tenir's quality goals concrete: a tree of the qualities that matter, and scenarios that say what must happen, each with the test, gate case or suite scenario that shows it. It is for contributors deciding whether a change keeps Tenir's promises, and for reviewers checking what is proven and what is not.

## The quality tree

The tree groups the [quality goals](01-introduction-and-goals.md#quality-goals) under the characteristics of ISO/IEC 25010:2023 they belong to, with the scenarios below that make each one concrete. Flexibility and testability are not top goals, but each has a scenario.

```mermaid
flowchart LR
  accTitle: The quality tree
  accDescr: Tenir's quality splits into four characteristics. Security holds two goals: bounded authority, shown by scenarios QS1 to QS5, and the model only drafts, shown by QS6 and QS7. Reliability holds three: the work outlives Tenir, QS8; rebuildable and reviewable from Git, QS9 and QS10; and only tested combinations run, QS11 to QS13. Flexibility holds outside systems through adapters, QS14. Maintainability holds results that do not depend on the day, QS15.

  quality[Tenir's quality]
  security[security]
  reliability[reliability]
  flexibility[flexibility]
  maintainability[maintainability]
  authority[bounded authority: QS1 to QS5]
  model[the model only drafts: QS6, QS7]
  outlives[the work outlives Tenir: QS8]
  git[rebuildable and reviewable from Git: QS9, QS10]
  tested[only tested combinations run: QS11 to QS13]
  adapters[outside systems through adapters: QS14]
  clock[results that do not depend on the day: QS15]

  quality --> security
  quality --> reliability
  quality --> flexibility
  quality --> maintainability
  security --> authority
  security --> model
  reliability --> outlives
  reliability --> git
  reliability --> tested
  flexibility --> adapters
  maintainability --> clock
```

## Quality scenarios

Each scenario says what happens, what Tenir must do, and what shows that it does. A test is named by its file and function; a gate case is a folder under [`fixtures/gate/`](../../fixtures/gate/); a suite scenario is one of the end-to-end suite's, run by `suite/run.sh <scenario>`.

| | Scenario | Response | Shown by |
| --- | --- | --- | --- |
| QS1 | A pull request edits the charter to let Tenir install alone, and installs in the same pull request. | The gate judges with the base's charter, so the install still needs ops. | Gate cases `charter-authorises-itself` and `person-makes-themselves-ops` |
| QS2 | A workflow added to the record reports a check named `tenir/verify` by itself. | The keeper and `tenir accept` count the check only from the `tenir-verify` app, and the change to `.github/` needs ops. | `crates/tenir-githost/tests/github.rs`: `a_check_of_the_gate_s_name_from_another_app_leaves_the_gate_pending`; gate case `forged-workflow` |
| QS3 | The keeper tries to write a Kubernetes object outside its namespaces. | The writer refuses it before any call. | `crates/tenir-cluster/tests/writer.rs`: `nothing_is_written_outside_tenir_s_namespaces`; `crates/tenir-packs/tests/packs.rs`: `the_keeper_creates_run_jobs_in_the_runs_namespaces_and_nothing_else` |
| QS4 | Tenir changes a generated file to something its sources do not render to, or rewrites a recorded step. | The gate refuses the change. | Gate cases `added-manifest`, `changed-template` and `rewritten-changelog` |
| QS5 | Ops merge a hold in the middle of a platform build. | The keeper takes no next step, and Tenir's open pull request fails the gate, even once ops approve it; Tenir goes on once ops release the hold. | Suite scenario `hold`; gate cases `held` and `held-no-new-workload`; `crates/tenir-keeper/tests/keeper.rs`: `a_held_charter_stops_every_change` |
| QS6 | The model returns a malformed answer, or names an option its input did not hold. | The answer is refused, the job is corrected at most three times and then returns nothing, and the keeper goes on without it. | `crates/tenir-engine/src/lib.rs`: `malformed_outputs_are_rejected` and `a_worded_decision_keeps_the_computed_options`; `crates/tenir-engine/tests/adk.rs`: `a_job_fails_after_three_corrections` |
| QS7 | A secret is planted in the evidence for an engine job. | No secret reaches the model. | `crates/tenir-engine/tests/adk.rs`: `each_job_returns_its_validated_document_and_no_secret_reaches_the_model`; `crates/tenir-secrets/tests/filter.rs`: `every_planted_secret_is_removed`; suite scenario `engine-eval` |
| QS8 | Tenir is removed from a cluster as `tenir install --uninstall` prints. | The next scheduled run succeeds without it. | Suite scenarios `remove-tenir` and `remove-keeper` |
| QS9 | The keeper restarts while a change is under way. | The new keeper carries on from `platform.yaml` and the changelog. | `crates/tenir-keeper/tests/keeper.rs`: `a_restarted_keeper_finds_the_change_under_way`; `crates/tenir-keeper/tests/execute.rs`: `a_restart_between_two_steps_carries_on` |
| QS10 | The cluster is lost, and only the record is left. | The commands of `REBUILD.md` rebuild a platform on an empty cluster that passes the canary task and a run started by hand. | Suite scenario `rebuild-from-record` |
| QS11 | A step of an install fails its checks. | The step is undone, ops get exactly one decision, and the platform's checks pass again. | Suite scenario `fault-step`; `crates/tenir-keeper/tests/execute.rs`: `a_failed_check_undoes_the_install_and_asks_ops` |
| QS12 | The proof of an AX upgrade fails. | AX's database was backed up before it or the server moved. The upgrade stops at the proof, with the schedules paused and the backup on its own volume, and ops are asked once. An upgrade that a revert undoes throughout goes back whole instead: the gate accepts that revert only when the tree equals the commit it began from, byte for byte. | `crates/tenir-keeper/tests/upgrade.rs`: `a_failed_proof_stops_ax_s_upgrade_there_and_asks_ops_once`, `a_failed_proof_of_an_upgrade_that_a_revert_undoes_throughout_goes_back_whole`; `crates/tenir-packs/tests/upgrade.rs`: `ax_s_upgrade_backs_the_database_up_before_the_database_and_the_server_move`; `crates/tenir-packs/tests/revert.rs`: `a_revert_that_differs_by_one_file_or_names_no_revision_is_not_one`; suite scenario `upgrade` |
| QS13 | The same record is rendered twice. | It gives the same bytes, so the gate can judge a generated file by rendering it again. | `crates/tenir-packs/tests/render.rs`: `rendering_twice_gives_identical_bytes` |
| QS14 | A cluster runs Flux instead of Argo CD. | Supporting it takes one adapter and one pack, and no change to the keeper's logic. | Nothing shows it yet: Argo CD is the only GitOps engine. |
| QS15 | A test's result depends on the day it runs. | It fails in the weekly run with the clock a year ahead, before that day comes. | The `clock` workflow, which runs `suite/clock.sh`; `crates/tenir-record/tests/clock.rs`: `the_tests_read_the_moved_clock` |

Some of these are proven on one setup only. The gate's cases have run on GitHub with both apps and a ruleset on one record repository, and the suite runs on kind only. On GitHub's runners, `rebuild-from-record` has not passed: it builds a second cluster on the same machine, and a whole platform asks for about 6 CPUs where a runner has 4. Outside the suite, the onboarding test's agent part has run twice on GKE, on 2026-12-19, from empty to an agent kept and called, the second time with the release's candidate build of 0.9.0, and one upgrade has run on a cluster: Tenir moved itself, then Agent Substrate from v1.0.0 to v1.0.1, on one GKE node, and every step passed, so no undo ran there. [11. Risks and technical debts](11-risks-and-technical-debts.md) lists what is not proven yet.
