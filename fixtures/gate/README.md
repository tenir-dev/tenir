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
- `errors`: optional, errors the head must have, each as part of one
  error's message. Without it, the head must at least read without errors,
  as `tenir-charter`'s own matrix checks before it judges;
- `modelsServed`: optional, `true` for a case about the rules of a model.
  `tenir-charter`'s own matrix judges it as if this build served models. No
  command can ask for that: through `tenir verify` each change is judged the
  same, and the pull request fails with one error more, that models are not
  ready. The field goes with that error;
- `servicesServed`: optional, the same for a case about the rules of a
  service. A case may have both;
- `now`: optional, the moment the change is judged at, in RFC 3339. It is
  `2026-11-21T09:00:00Z` when left out, so that no verdict turns with the
  day the tests run.

The head revision is the base, minus the removed files, with the case's
`head/` directory laid over it.

In a head, the commit id `0000000000000000000000000000000000000000` stands
for the base's commit, which a case cannot know, such as the `build.from` of
a first build that opens. The matrix through `tenir verify` writes the base's
commit in its place before it commits the head, and so does
`suite/gate/run.sh` on GitHub. The matrix of
`tenir-charter`'s own tests, which makes no commit, takes that id for the
base's commit.
