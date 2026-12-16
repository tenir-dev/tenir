# Record of the lab cluster, with a placed agent

Tenir keeps this repository. See charter/lab.yaml for its limits. Growth's
release-helper is accepted and placed: it reaches a model, and no task runs
here, so growth is listed in the credential provider's policy because of an
agent. Growth's notes (the sample agent of fixtures/agents/notes) and claims'
intake are accepted and not placed yet; the tests place them, for a team with
two agents and a team of its own.

The platform file and everything under platform/lab/ are what the planner
and the renderer build for this record, with Tenir itself in it: Agent
Substrate with both teams' atespaces, the worker pool, the door and the
`tenir` component, and release-helper placed as accepted. The test
`the_agents_placed_fixture_is_the_platform_the_planner_and_the_renderer_build`
in crates/tenir-keeper/tests/place_agent.rs checks it; to write it again, as
after a release moves a pack's pin, run that test with
`TENIR_UPDATE_FIXTURES=1`.
