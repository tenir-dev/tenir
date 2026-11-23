# 7. Deployment view

This page says where each of Tenir's parts runs. It is for operators installing Tenir, and for anyone reviewing what it puts on a cluster.

## Namespaces

| Namespace | What lives there |
| --- | --- |
| `tenir-system` | The keeper, its settings and Secrets, and the wrap, trial and engine Jobs. Pod Security level `restricted`. |
| `tenir-runs-<team>` | One per team: its quota, the run driver's account, the workloads' task templates and CronJobs, the run Jobs, and the team's credentials. Pod Security level `restricted`. |
| `tenir-workers` | The worker pool. |
| `tenir-install` | Agent Substrate's install, upgrade, uninstall and access-policy Jobs, the account they run under, and the Job that restarts the credential provider. |
| `ate-system` | Agent Substrate's control plane, router, egress gateway and credential provider, and the backup Job of its upgrade. |
| `ax-system` | AX's server, its PostgreSQL, and the Job that creates the database's password. |
| `argocd` | Argo CD, when Tenir installed it; in every case, Tenir's two projects and applications and the record's Secret. |
