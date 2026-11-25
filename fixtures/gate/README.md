# Gate fixtures

Each directory is one pull request for `tenir verify`. `case.yaml` names:

- `base`: a tree under `fixtures/records/trees/`, the record at the pull
  request's base;
- `head`: optional, another case whose `head/` overlay this one reuses;
- `remove`: files the pull request deletes;
- `author` and `approvals`: logins, as the Git host reports them;
- `pushed`: optional, the logins that pushed to the pull request. It is
  the author alone when left out;
- `pushersUnknown`: optional, `true` when the Git host cannot say who
  pushed, as for a pull request from a fork. It goes without `pushed`;
- `passes`: whether the gate lets the pull request merge;
- `expect`: one entry per change, with the change as `tenir verify` prints
  it, its `outcome` (`allowed`, `needs` or `refused`), and optionally the
  crews it still `needs`, its `class` and part of its reason (`why`);
- `now`: optional, the moment the change is judged at, in RFC 3339. It is
  `2026-11-21T09:00:00Z` when left out, so that no verdict turns with the
  day the tests run.

The head revision is the base, minus the removed files, with the case's
`head/` directory laid over it.
