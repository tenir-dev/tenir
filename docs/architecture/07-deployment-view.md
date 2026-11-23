# 7. Deployment view

This page says where each of Tenir's parts runs. It is for operators installing Tenir, and for anyone reviewing what it puts on a cluster.

## Namespaces

| Namespace | What lives there |
| --- | --- |
| `tenir-system` | The keeper, its settings and Secrets, and the wrap, trial and engine Jobs. Pod Security level `restricted`. |
| `tenir-runs-<team>` | One per team: its quota, the run driver's account, the workloads' task templates and CronJobs, the run Jobs, and the team's credentials. Pod Security level `restricted`. |
| `tenir-workers` | The worker pool. |
| `tenir-install` | Agent Substrate's install, upgrade and access-policy Jobs, and the account they run under. |
| `ate-system` | Agent Substrate's control plane, router, egress gateway and credential provider. |
| `ax-system` | AX's server and its PostgreSQL. |
| `argocd` | Argo CD, when Tenir installed it. |
